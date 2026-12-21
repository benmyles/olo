//! The windows of a program that isn't Olo's, running on another computer:
//! each of them a window of this desktop's, showing the picture
//! `olo-outside` sends of it (docs/designs/remote-windows.md).
//!
//! What needn't wait for that computer is done here: a window moves, is
//! stacked and takes its new size at once, and the pointer keeps its shape.
//! What's typed shows at the caret as not there yet, until it is.

mod bubble;
mod link;

use std::{
    collections::{HashMap, VecDeque},
    os::fd::{AsFd as _, OwnedFd},
    time::{Duration, Instant},
};

use anyhow::Context as _;
use calloop::{EventLoop, channel::Event as Heard};
use calloop_wayland_source::WaylandSource;
use olo_remote::{
    pixels::{self, Picture, Rect},
    wire::{Ask, Caret, Cursor, Frame, LARGEST, Popup, Said, Scroll, Told, Top, VERSION},
};
use olo_protocol::far::host_name;
use olo_remote_clip::{Clipboard, Desktop, Near};
use wayland_client::{
    Connection, Dispatch, Proxy as _, QueueHandle, WEnum, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer::{self, WlBuffer},
        wl_compositor::WlCompositor,
        wl_keyboard::{self, WlKeyboard},
        wl_output::{self, WlOutput},
        wl_pointer::{self, WlPointer},
        wl_region::WlRegion,
        wl_registry::{self, WlRegistry},
        wl_seat::{self, WlSeat},
        wl_shm::{self, WlShm},
        wl_shm_pool::WlShmPool,
        wl_subcompositor::WlSubcompositor,
        wl_subsurface::WlSubsurface,
        wl_surface::{self, WlSurface},
    },
};
use wayland_protocols::{
    wp::{
        cursor_shape::v1::client::{
            wp_cursor_shape_device_v1::{Shape, WpCursorShapeDeviceV1},
            wp_cursor_shape_manager_v1::WpCursorShapeManagerV1,
        },
        fractional_scale::v1::client::{
            wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
            wp_fractional_scale_v1::{self, WpFractionalScaleV1},
        },
        viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
    },
    xdg::{
        decoration::zv1::client::{
            zxdg_decoration_manager_v1::ZxdgDecorationManagerV1,
            zxdg_toplevel_decoration_v1::{Mode as Deco, ZxdgToplevelDecorationV1},
        },
        shell::client::{
            xdg_popup::{self, XdgPopup},
            xdg_positioner::XdgPositioner,
            xdg_surface::{self, XdgSurface},
            xdg_toplevel::{self, XdgToplevel},
            xdg_wm_base::{self, XdgWmBase},
        },
        toplevel_tag::v1::client::xdg_toplevel_tag_manager_v1::XdgToplevelTagManagerV1,
    },
};
use xkbcommon::xkb;

use link::{Came, Link};

/// All of a sheet, whatever its size.
const ALL: Rect = Rect { x: 0, y: 0, w: i32::MAX, h: i32::MAX };

/// How long that computer is given before its windows say they wait. (Past
/// what a busy program takes: it says that something is wrong, not that
/// there is a distance.)
const WAITING: Duration = Duration::from_secs(4);
/// How long an input goes unanswered before that computer, not its program,
/// is asked for an answer; how late that may be before another connection is
/// made beside this one; and how long until the next.
const ASK: Duration = Duration::from_secs(1);
const STUCK: Duration = Duration::from_millis(2500);
const APART: Duration = Duration::from_secs(20);
/// How often it hears from here, to know someone's there.
const HERE: Duration = Duration::from_secs(7);

struct Globals {
    compositor: WlCompositor,
    subcompositor: Option<WlSubcompositor>,
    shm: WlShm,
    shell: XdgWmBase,
    decorations: Option<ZxdgDecorationManagerV1>,
    viewporter: Option<WpViewporter>,
    scales: Option<WpFractionalScaleManagerV1>,
    shapes: Option<WpCursorShapeManagerV1>,
    tags: Option<XdgToplevelTagManagerV1>,
}

enum Role {
    Top { top: XdgToplevel, deco: Option<ZxdgToplevelDecorationV1> },
    Popup(XdgPopup),
}

/// A window of that computer's, and what shows it here.
struct Window {
    what: What,
    picture: Picture,
    frame: Option<Frame>,
    here: Option<Here>,
    /// Put away here; gone there once that's heard.
    dismissed: bool,
}

enum What {
    Top(Top),
    Popup(Popup),
}

struct Here {
    surface: WlSurface,
    viewport: Option<WpViewport>,
    scale: Option<WpFractionalScaleV1>,
    xdg: XdgSurface,
    role: Role,
    /// The desktop has said what size it is to be (0: as it likes).
    ready: bool,
    asked: (i32, i32),
    state: State,
    told: Option<((i32, i32), State)>,
    sheets: Vec<Sheet>,
    /// What's shown where a picture isn't drawn yet ([`blank`]), and of which
    /// picture that is.
    blank: Option<(u64, u32)>,
    /// What's to be drawn again, or all.
    dirty: bool,
    whole: bool,
    title: String,
    /// What it says of the connection, where the program draws its own title.
    note: Option<(&'static str, bubble::Note)>,
}

#[derive(Clone, Copy, Default, PartialEq)]
struct State {
    active: bool,
    maximized: bool,
    fullscreen: bool,
    tiled: bool,
}

/// A buffer of a window's.
struct Sheet {
    buffer: WlBuffer,
    /// Its memory: as much as it needs, or more while a window is resized.
    pool: WlShmPool,
    map: memmap2::MmapMut,
    size: (i32, i32),
    busy: bool,
    /// What changed since it was drawn.
    old: Rect,
}

impl Drop for Sheet {
    fn drop(&mut self) {
        self.buffer.destroy();
        self.pool.destroy();
    }
}

impl Drop for Here {
    fn drop(&mut self) {
        self.sheets.clear();
        self.note = None;
        match &self.role {
            Role::Top { top, deco } => {
                if let Some(deco) = deco {
                    deco.destroy();
                }
                top.destroy();
            }
            Role::Popup(popup) => popup.destroy(),
        }
        self.xdg.destroy();
        if let Some(scale) = &self.scale {
            scale.destroy();
        }
        if let Some(viewport) = &self.viewport {
            viewport.destroy();
        }
        self.surface.destroy();
    }
}

/// The key that repeats while it's held.
struct Repeats {
    code: u32,
    at: Instant,
}

struct Show {
    qh: QueueHandle<Show>,
    globals: Globals,
    place: String,
    /// What says on each window where its program runs.
    tag: String,
    link: Link,
    /// Its session there, once it said: what to come back to.
    session: Option<String>,
    back: Option<Instant>,
    tries: u32,
    windows: HashMap<u32, Window>,
    /// The windows it said since it came back.
    named: Option<Vec<u32>>,
    scale: f64,
    screen: (i32, i32),
    seat: Option<WlSeat>,
    pointer: Option<WlPointer>,
    shapes: Option<WpCursorShapeDeviceV1>,
    keyboard: Option<WlKeyboard>,
    keymap: Option<(String, xkb::State)>,
    repeat: (i32, i32),
    repeats: Option<Repeats>,
    /// Where the pointer is, what it was last said to be, and what it did
    /// since the last frame of its events.
    at: Option<(u32, f64, f64)>,
    moved: bool,
    scroll: Scroll,
    entered: u32,
    pressed: u32,
    cursor: (Cursor, Vec<u8>),
    cursor_picture: Option<(WlSurface, Sheet)>,
    number: u64,
    /// Input that isn't answered: its number and when.
    waits: VecDeque<(u64, Instant)>,
    waiting: bool,
    focus: Option<u32>,
    caret: Option<Caret>,
    bubble: bubble::Bubble,
    clip: Near,
    said_here: Instant,
    /// It hasn't been answered.
    asked: bool,
    /// When another connection was last made beside the one there was.
    raced: Option<Instant>,
    ended: Option<Option<String>>,
    /// What agents asked of the windows there, by number: answered as the
    /// program there says what they show ([`Told::Trees`]).
    agents: HashMap<u64, (Option<Vec<u32>>, std::sync::mpsc::Sender<String>)>,
    agents_asked: u64,
}

/// Shows the windows of `words`, a program on `host`, until it ends.
/// The desktop's connection: app_server's own socket in an Olo session, as
/// Olo's programs have (`olo_interface`'s `connect`), which offers what
/// marks a window as another computer's; through a restart of it this
/// program starts over ([`crate::show_again`]). Elsewhere, `WAYLAND_DISPLAY`.
fn desktop() -> Result<Connection, wayland_client::ConnectError> {
    if std::env::var_os("OLO_SESSION").is_some()
        && let (Some(dir), Ok(display)) = (std::env::var_os("XDG_RUNTIME_DIR"), std::env::var("WAYLAND_DISPLAY"))
        && !display.starts_with('/')
        && let Ok(stream) = std::os::unix::net::UnixStream::connect(std::path::Path::new(&dir).join(format!("olo-{display}-direct")))
    {
        return Connection::from_socket(stream);
    }
    Connection::connect_to_env()
}

pub fn show(host: &str, words: &[String]) -> anyhow::Result<()> {
    let connection = desktop().context("no desktop to show windows on")?;
    let (registry, queue) = registry_queue_init::<Show>(&connection)?;
    let qh = queue.handle();
    let globals = Globals {
        compositor: registry.bind(&qh, 4..=6, ()).context("the desktop has no wl_compositor")?,
        subcompositor: registry.bind(&qh, 1..=1, ()).ok(),
        shm: registry.bind(&qh, 1..=1, ()).context("the desktop has no wl_shm")?,
        shell: registry.bind(&qh, 1..=6, ()).context("the desktop has no xdg_wm_base")?,
        decorations: registry.bind(&qh, 1..=1, ()).ok(),
        viewporter: registry.bind(&qh, 1..=1, ()).ok(),
        scales: registry.bind(&qh, 1..=1, ()).ok(),
        shapes: registry.bind(&qh, 1..=1, ()).ok(),
        tags: registry.bind(&qh, 1..=1, ()).ok(),
    };
    let _: Option<WlSeat> = registry.bind(&qh, 5..=8, ()).ok();
    let _: Option<WlOutput> = registry.bind(&qh, 2..=4, ()).ok();

    let mut events: EventLoop<Show> = EventLoop::try_new()?;
    let (tell, told) = calloop::channel::channel::<Came>();
    let its = tell.clone();
    let clipboard = Desktop::open(move |event| drop(its.send(Came::Clipboard(event)))).map(|d| Box::new(d) as Box<dyn Clipboard + Send>);
    let its = tell.clone();
    let clip = Near::new(clipboard, move |clip, after| drop(its.send(Came::Pasting(clip, after))));
    let place = host_name(host).to_owned();
    let its = tell.clone();
    crate::agents::serve(move |ask| {
        use olo_kit::commands::Ask;
        match ask {
            Ask::Tree(_) | Ask::Hints(_) => {
                let (answer, answered) = std::sync::mpsc::channel();
                its.send(Came::Agent(ask, answer)).ok()?;
                answered.recv_timeout(crate::agents::WAIT).ok()
            }
            // (As a program not on the kit: the one asking falls back to
            // the tree.)
            Ask::TreeAfterInput(_) => Some(r#"{"error":"app does not support an after-input tree"}"#.into()),
            _ => None,
        }
    });
    let mut show = Show {
        qh: qh.clone(),
        globals,
        place,
        tag: olo_protocol::far::tag(None, host),
        link: Link::new(host.to_owned(), words.to_vec(), tell),
        session: None,
        back: None,
        tries: 0,
        windows: HashMap::new(),
        named: None,
        scale: 0.,
        screen: (1280, 800),
        seat: None,
        pointer: None,
        shapes: None,
        keyboard: None,
        keymap: None,
        repeat: (0, 0),
        repeats: None,
        at: None,
        moved: false,
        scroll: Scroll::default(),
        entered: 0,
        pressed: 0,
        cursor: (Cursor::Shape(1), Vec::new()),
        cursor_picture: None,
        number: 0,
        waits: VecDeque::new(),
        waiting: false,
        focus: None,
        caret: None,
        bubble: bubble::Bubble::default(),
        clip,
        said_here: Instant::now(),
        asked: false,
        raced: None,
        ended: None,
        agents: HashMap::new(),
        agents_asked: 0,
    };
    // A surface that never shows, to learn the scale by: the first picture
    // is made for it.
    let mut queue = queue;
    let probe = show.globals.compositor.create_surface(&qh, ());
    let asks = show.globals.scales.as_ref().map(|s| s.get_fractional_scale(&probe, &qh, ()));
    queue.roundtrip(&mut show)?;
    queue.roundtrip(&mut show)?;
    if let Some(asks) = asks {
        asks.destroy();
    }
    probe.destroy();
    show.scale = if show.scale > 0. { show.scale } else { 1. };
    show.link.start(None);

    let handle = events.handle();
    let desktop = connection.clone();
    WaylandSource::new(connection, queue).insert(handle.clone()).map_err(|e| anyhow::anyhow!("{e}"))?;
    handle
        .insert_source(told, |came, _, show| {
            if let Heard::Msg(came) = came {
                show.came(came);
            }
        })
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    while show.ended.is_none() {
        let wait = show.turn();
        if let Err(e) = events.dispatch(wait, &mut show) {
            // (app_server restarted in place: shown again by a new self.
            // Not after a protocol error, which would come again.)
            if desktop.protocol_error().is_none()
                && let Some(session) = &show.session
            {
                crate::show_again(host, session);
            }
            return Err(e.into());
        }
    }
    match show.ended.take().flatten() {
        Some(why) => anyhow::bail!("{why}"),
        None => Ok(()),
    }
}

impl Show {
    fn came(&mut self, came: Came) {
        match came {
            Came::Clipboard(event) => self.clip.event(event),
            Came::Pasting(clip, after) => self.link.say_with(&Said::Clip(clip), &after),
            Came::Agent(ask, answer) => {
                self.agents_asked += 1;
                let only = if let olo_kit::commands::Ask::Hints(surfaces) = ask { Some(surfaces) } else { None };
                self.agents.insert(self.agents_asked, (only, answer));
                self.link.say(&Said::Trees(self.agents_asked));
            }
            Came::Told(n, told, after) if self.link.is_now(n) => self.told(told, after),
            Came::Told(n, told, after) if self.link.is_next(n) => {
                self.link.switch();
                self.told(told, after);
            }
            Came::Lost(n, _) if self.link.is_next(n) => self.link.drop_next(),
            Came::Lost(n, why) if self.link.is_now(n) => {
                // (The session went to the other connection, whose first
                // word is on its way.)
                if self.link.switch() {
                    self.back = Some(Instant::now() + Duration::from_secs(60));
                    return;
                }
                if self.session.is_none() {
                    self.ended = Some(Some(why.unwrap_or_else(|| "the connection closed before anything was said".into())));
                    return;
                }
                // (Its program is there still: back to it, sooner at first.)
                let wait = [1, 2, 4, 8, 15][self.tries.min(4) as usize];
                eprintln!("The connection to {} was lost. Trying again in {wait} s.", self.place);
                self.tries += 1;
                self.back = Some(Instant::now() + Duration::from_secs(wait));
                self.waits.clear();
                self.bubble.clear();
                self.titles();
            }
            _ => {}
        }
    }

    fn told(&mut self, told: Told, after: Vec<u8>) {
        match told {
            Told::Hello { version, session } => {
                if version != VERSION {
                    self.ended = Some(Some(format!("olo-outside there speaks version {version}, and olo-remote {VERSION}: give both computers the same build")));
                    return;
                }
                if self.session.replace(session).is_some() {
                    eprintln!("Connected to {} again.", self.place);
                }
                (self.back, self.tries, self.named) = (None, 0, Some(Vec::new()));
                (self.asked, self.said_here) = (false, Instant::now());
                (self.number, self.caret) = (0, None);
                self.waits.clear();
                let hello = Said::Hello { version: VERSION, scale: self.scale, screen: self.screen };
                self.link.say(&hello);
                if let Some((keymap, _)) = &self.keymap {
                    self.link.say(&Said::Keymap(keymap.clone()));
                }
                for w in self.windows.values_mut() {
                    if let Some(h) = &mut w.here {
                        h.told = None;
                    }
                }
                self.link.say(&Said::Focus(self.focus));
                self.clip.again();
                self.titles();
            }
            Told::Here => self.asked = false,
            Told::Those => {
                if let Some(named) = self.named.take() {
                    let gone: Vec<u32> = self.windows.keys().filter(|id| !named.contains(id)).copied().collect();
                    gone.into_iter().for_each(|id| self.close(id));
                }
            }
            Told::Window(id, top) => {
                self.named.iter_mut().for_each(|n| n.push(id));
                match self.windows.get_mut(&id) {
                    Some(w) => w.what = What::Top(top),
                    None => {
                        self.windows.insert(id, Window { what: What::Top(top), picture: Picture::default(), frame: None, here: None, dismissed: false });
                    }
                }
                self.open(id);
                self.describe(id);
            }
            Told::Popup(id, popup) => {
                self.named.iter_mut().for_each(|n| n.push(id));
                match self.windows.get_mut(&id) {
                    Some(w) => w.what = What::Popup(popup),
                    None => {
                        self.windows.insert(id, Window { what: What::Popup(popup), picture: Picture::default(), frame: None, here: None, dismissed: false });
                    }
                }
            }
            Told::Moved(id, popup) => {
                if let Some(Window { what, here, .. }) = self.windows.get_mut(&id) {
                    if let Some(Here { role: Role::Popup(here), .. }) = here
                        && here.version() >= 3
                    {
                        let place = positioner(&self.globals.shell, &self.qh, &popup);
                        here.reposition(&place, 0);
                        place.destroy();
                    }
                    *what = What::Popup(popup);
                }
            }
            Told::Frame(frame) => self.frame(frame, &after),
            Told::Hidden(id) => {
                self.unshow(id);
                if let Some(w) = self.windows.get_mut(&id) {
                    (w.frame, w.dismissed) = (None, false);
                }
            }
            Told::Closed(id) => self.close(id),
            Told::Cursor(cursor) => {
                if let Cursor::Picture { size, .. } = cursor
                    && (size.0 <= 0 || size.1 <= 0 || size.0 > 512 || size.1 > 512 || after.len() != size.0 as usize * size.1 as usize * 4)
                {
                    return;
                }
                self.cursor = (cursor, after);
                self.show_cursor();
            }
            Told::Caret(caret, shows) => {
                self.caret = caret;
                self.bubble.shows(shows);
            }
            Told::Answered(number) => {
                while self.waits.front().is_some_and(|w| w.0 <= number) {
                    self.waits.pop_front();
                }
            }
            Told::Ask(id, ask) => self.asked(id, ask),
            Told::Clip(clip) => self.clip.heard(clip, after),
            Told::Bye(why) => self.ended = Some(why),
            Told::Trees(number, trees) => self.trees(number, trees),
        }
    }

    /// What the windows there show, for the agent who asked: each its
    /// window here's, by its surface and title.
    fn trees(&mut self, number: u64, trees: Vec<(u32, olo_kit::commands::WindowTree)>) {
        // (Those asked before and never answered: lost with a connection.
        // Their askers hear so as these go.)
        self.agents.retain(|n, _| *n >= number);
        let Some((only, answer)) = self.agents.remove(&number) else { return };
        let here: Vec<_> = trees
            .into_iter()
            .filter_map(|(id, mut tree)| {
                let Some(Window { what: What::Top(_), here: Some(h), .. }) = self.windows.get(&id) else { return None };
                let surface = h.surface.id().protocol_id();
                if only.as_ref().is_some_and(|only| !only.contains(&surface)) {
                    return None;
                }
                (tree.surface, tree.path) = (Some(surface), None);
                tree.title.clone_from(&h.title);
                tree.active = h.state.active;
                Some(tree)
            })
            .collect();
        let _ = answer.send(serde_json::to_string(&here).unwrap_or_default());
    }

    fn asked(&mut self, id: u32, ask: Ask) {
        let (Some(Here { role: Role::Top { top, .. }, .. }), Some(seat)) = (self.windows.get(&id).and_then(|w| w.here.as_ref()), &self.seat) else { return };
        match ask {
            Ask::Move => top._move(seat, self.pressed),
            Ask::Resize(edge) => {
                if let Ok(edge) = xdg_toplevel::ResizeEdge::try_from(edge) {
                    top.resize(seat, self.pressed, edge);
                }
            }
            Ask::Menu(x, y) => top.show_window_menu(seat, self.pressed, x, y),
            Ask::Maximize(true) => top.set_maximized(),
            Ask::Maximize(false) => top.unset_maximized(),
            Ask::Fullscreen(true) => top.set_fullscreen(None),
            Ask::Fullscreen(false) => top.unset_fullscreen(),
            Ask::Minimize => top.set_minimized(),
        }
    }

    fn frame(&mut self, frame: Frame, changes: &[u8]) {
        self.link.say(&Said::Took(frame.number));
        let id = frame.id;
        let Some(w) = self.windows.get_mut(&id) else { return };
        let (pw, ph) = frame.pixels;
        let sane = |v: i32| (1..=LARGEST).contains(&v);
        if !sane(pw) || !sane(ph) || i64::from(pw) * i64::from(ph) > 1 << 26 || !sane(frame.size.0) || !sane(frame.size.1) {
            return;
        }
        // (What's within the window is inside it, whatever it says.)
        let all = Rect::new(0, 0, frame.size.0, frame.size.1);
        let mut frame = frame;
        frame.inner = frame.inner.within(&all);
        if frame.inner.is_empty() {
            frame.inner = all;
        }
        let more = frame.more;
        let anew = (w.picture.w, w.picture.h) != frame.pixels;
        if anew {
            w.picture.resize(pw, ph);
        }
        let Some(changed) = pixels::apply(&mut w.picture, changes) else {
            eprintln!("a picture from {} made no sense", self.place);
            return;
        };
        let other = anew || w.frame.as_ref().is_none_or(|f| f.size != frame.size || f.inner != frame.inner || f.asked != frame.asked || f.input != frame.input);
        w.frame = Some(frame);
        if let Some(h) = &mut w.here {
            h.sheets.iter_mut().for_each(|s| s.old = s.old.with(&changed));
            h.dirty |= !more;
            h.whole |= other;
        } else if !w.dismissed {
            self.open(id);
        }
        self.draw(id);
    }

    /// Opens a window here for one there.
    fn open(&mut self, id: u32) {
        let Some(w) = self.windows.get(&id).filter(|w| w.here.is_none()) else { return };
        let (g, qh) = (&self.globals, &self.qh);
        let xdg_of = |id: &u32| self.windows.get(id).and_then(|w| w.here.as_ref());
        let parent = match &w.what {
            // (A popup with no picture yet has no size to open at; one whose
            // window isn't here has nowhere.)
            What::Popup(p) => match xdg_of(&p.parent).filter(|h| h.ready) {
                Some(parent) if w.frame.is_some() => Some(parent),
                _ => return,
            },
            What::Top(_) => None,
        };
        let surface = g.compositor.create_surface(qh, ());
        let viewport = g.viewporter.as_ref().map(|v| v.get_viewport(&surface, qh, ()));
        let scale = g.scales.as_ref().map(|s| s.get_fractional_scale(&surface, qh, ()));
        let xdg = g.shell.get_xdg_surface(&surface, qh, id);
        let role = match &w.what {
            What::Top(t) => {
                let top = xdg.get_toplevel(qh, id);
                if let Some(tags) = &g.tags {
                    tags.set_toplevel_tag(&top, self.tag.clone());
                }
                // (Asked of only for a program that leaves its frame to the
                // desktop: one that draws its own never asks at home.)
                let deco = g.decorations.as_ref().filter(|_| t.framed).map(|d| d.get_toplevel_decoration(&top, qh, ()));
                Role::Top { top, deco }
            }
            What::Popup(p) => {
                let place = positioner(&g.shell, qh, p);
                let popup = xdg.get_popup(parent.map(|h| &h.xdg), &place, qh, id);
                place.destroy();
                if p.grabs
                    && let Some(seat) = &self.seat
                {
                    popup.grab(seat, self.pressed);
                }
                Role::Popup(popup)
            }
        };
        let here = Here { surface, viewport, scale, xdg, role, ready: false, asked: (0, 0), state: State::default(), told: None, sheets: Vec::new(), blank: None, dirty: true, whole: true, title: String::new(), note: None };
        if let Some(w) = self.windows.get_mut(&id) {
            w.here = Some(here);
        }
        self.describe(id);
        if let Some(h) = self.windows.get(&id).and_then(|w| w.here.as_ref()) {
            h.surface.commit();
        }
    }

    /// Says a window's title and the like to the desktop.
    fn describe(&mut self, id: u32) {
        let title = |t: &Top| {
            let name: String = t.title.chars().filter(|c| !c.is_control()).take(500).collect();
            match self.state() {
                Some(state) => format!("({state}) {name} on {}", self.place),
                None => format!("{name} on {}", self.place),
            }
        };
        let Some(Window { what: What::Top(t), here: Some(h), .. }) = self.windows.get(&id) else { return };
        let title = title(t);
        let Role::Top { top, deco } = &h.role else { return };
        if h.title != title {
            top.set_title(title.clone());
        }
        top.set_app_id(t.app_id.chars().filter(|c| !c.is_control()).take(200).collect());
        let size = |(w, h): (i32, i32)| (w.clamp(0, LARGEST), h.clamp(0, LARGEST));
        let (least, most) = (size(t.least), size(t.most));
        top.set_min_size(least.0, least.1);
        // (One below the least is an error.)
        let side = |most: i32, least: i32| if most != 0 { most.max(least) } else { 0 };
        top.set_max_size(side(most.0, least.0), side(most.1, least.1));
        let parent = t.parent.filter(|p| *p != id).and_then(|p| self.windows.get(&p)).and_then(|w| w.here.as_ref());
        top.set_parent(parent.and_then(|h| if let Role::Top { top, .. } = &h.role { Some(top) } else { None }));
        if let Some(deco) = deco {
            deco.set_mode(Deco::ServerSide);
        }
        let (state, framed) = (self.state(), t.framed);
        if let Some(Window { frame, here: Some(h), .. }) = self.windows.get_mut(&id) {
            h.title = title;
            if framed || h.note.as_ref().map(|n| n.0) == state {
                return;
            }
            // (Anew, where the window is as wide as it is now.)
            h.note = None;
            h.surface.commit();
            if let (Some(what), Some(f)) = (state, frame) {
                h.note = self.bubble.note(&self.globals, &self.qh, (id, f.inner, &h.surface), what, self.scale).map(|n| (what, n));
            }
        }
    }

    /// What there is to say of the connection.
    fn state(&self) -> Option<&'static str> {
        if self.back.is_some() {
            Some("Reconnecting…")
        } else if self.waiting {
            Some("Waiting…")
        } else {
            None
        }
    }

    fn titles(&mut self) {
        let all: Vec<u32> = self.windows.keys().copied().collect();
        all.into_iter().for_each(|id| self.describe(id));
    }

    fn unshow(&mut self, id: u32) {
        // (Popups go before what they're on.)
        let on: Vec<u32> = self.windows.iter().filter(|(_, w)| w.here.is_some() && matches!(&w.what, What::Popup(p) if p.parent == id)).map(|(id, _)| *id).collect();
        on.into_iter().for_each(|id| self.unshow(id));
        self.bubble.off(id);
        if self.at.is_some_and(|at| at.0 == id) {
            self.at = None;
        }
        if self.focus == Some(id) {
            self.focus = None;
        }
        if let Some(w) = self.windows.get_mut(&id) {
            w.here = None;
        }
    }

    fn close(&mut self, id: u32) {
        self.unshow(id);
        self.windows.remove(&id);
    }

    /// Draws a window, if there's anything to and a buffer free for it.
    fn draw(&mut self, id: u32) {
        let Some(Window { what, picture, frame: Some(f), here: Some(h), .. }) = self.windows.get_mut(&id) else { return };
        if !h.ready || !h.dirty {
            return;
        }
        let scale = f64::from(picture.w) / f64::from(f.size.0);
        // A window takes the size it's given at once, its picture as it was
        // till the next comes: cut, or with its edge's colour past it. One
        // whose program draws its shadow has that go round the new size
        // ([`Sheet::fit`]), until the program has drawn for it: it may
        // choose another.
        let all = Rect::new(0, 0, f.size.0, f.size.1);
        let asked = (h.asked.0.min(LARGEST), h.asked.1.min(LARGEST));
        let given = asked.0 > 0 && asked.1 > 0;
        let (by, fits) = match what {
            What::Top(t) if t.framed && f.inner == all && given => ((asked.0 - f.size.0, asked.1 - f.size.1), false),
            What::Top(t) if !t.framed && given && f.asked != h.asked => ((asked.0 - f.inner.w, asked.1 - f.inner.h), true),
            _ => ((0, 0), false),
        };
        let size = (f.size.0 + by.0, f.size.1 + by.1);
        let fits = fits && by != (0, 0);
        let pixels = if size == f.size { (picture.w, picture.h) } else { ((f64::from(size.0) * scale).round().max(1.) as i32, (f64::from(size.1) * scale).round().max(1.) as i32) };
        // (One of another size is made anew of the same memory: a window being
        // resized has another at every step.)
        let (shm, qh) = (&self.globals.shm, &self.qh);
        let free = h.sheets.iter().position(|s| !s.busy && s.size == pixels).or_else(|| h.sheets.iter_mut().position(|s| !s.busy && s.becomes(qh, pixels, id)));
        let free = match free {
            Some(i) => i,
            None => {
                let before = h.sheets.len();
                h.sheets.retain(|s| s.busy);
                if h.sheets.len() >= 4 {
                    // (Drawn when the desktop lets go of one.)
                    return;
                }
                match sheet(shm, qh, pixels, Some(id), before > 0) {
                    Ok(s) => h.sheets.push(s),
                    Err(e) => {
                        eprintln!("no memory for a window: {e:#}");
                        return;
                    }
                }
                h.sheets.len() - 1
            }
        };
        let s = &mut h.sheets[free];
        let bounds = Rect::new(0, 0, pixels.0, pixels.1);
        let old = if fits || s.old == ALL { bounds } else { s.old.within(&bounds) };
        if fits {
            let i = &f.inner;
            let shadow = [i.x, i.y, f.size.0 - i.x - i.w, f.size.1 - i.y - i.h].map(|v| (f64::from(v) * scale).round() as i32);
            let blank = match h.blank {
                Some((of, blank)) if of == f.number => blank,
                _ => h.blank.insert((f.number, blank(picture, shadow[3]))).1,
            };
            s.fit(picture, shadow, blank);
            s.old = ALL;
        } else {
            s.put(picture, &old);
            s.old = Rect::default();
        }
        s.busy = true;
        h.surface.attach(Some(&s.buffer), 0, 0);
        // (What's new on the screen is what's new since the last, which
        // isn't kept: what's old in this sheet holds it.)
        h.surface.damage_buffer(old.x, old.y, old.w, old.h);
        if h.whole {
            if let Some(viewport) = &h.viewport {
                viewport.set_destination(size.0, size.1);
            }
            let wider = |r: &Rect| Rect::new(r.x, r.y, r.w + by.0, r.h + by.1);
            let inner = wider(&f.inner);
            h.xdg.set_window_geometry(inner.x, inner.y, inner.w, inner.h);
            if let Some(input) = f.input.as_ref().filter(|_| size == f.size || fits) {
                let region = self.globals.compositor.create_region(&self.qh, ());
                if fits {
                    let r = wider(&input.iter().fold(Rect::default(), |all, r| all.with(r)));
                    region.add(r.x, r.y, r.w, r.h);
                } else {
                    input.iter().for_each(|r| region.add(r.x, r.y, r.w, r.h));
                }
                h.surface.set_input_region(Some(&region));
                region.destroy();
            } else {
                h.surface.set_input_region(None);
            }
        }
        h.surface.commit();
        (h.dirty, h.whole) = (false, false);
    }

    /// What's due now, and how long until something is.
    fn turn(&mut self) -> Option<Duration> {
        let now = Instant::now();
        if let Some(at) = self.back {
            if at > now {
                return Some(at - now);
            }
            self.back = None;
            let session = self.session.clone();
            self.link.start(session.as_deref());
            // (Reconnecting until it says hello.)
            self.back = Some(now + Duration::from_secs(60));
            self.titles();
        }
        // It says it's here now and then, and when an answer is late: if
        // that isn't answered either, the line is bad, and another is tried.
        let late = self.waits.front().map(|w| (w.1 + ASK).max(self.said_here + ASK));
        let mut due = (self.said_here + HERE).min(late.unwrap_or(self.said_here + HERE));
        if self.asked {
            due = self.said_here + STUCK;
            if let Some(raced) = self.raced {
                due = due.max(raced + APART);
            }
            if due <= now {
                if let Some(session) = &self.session {
                    eprintln!("The connection to {} carries too little. Trying for a better one.", self.place);
                    self.link.again(session);
                }
                self.raced = Some(now);
                due = now + APART;
            }
        } else if due <= now {
            (self.said_here, self.asked) = (now, self.session.is_some());
            due = now + STUCK;
            self.link.say(&Said::Here);
        }
        while let Some(r) = self.repeats.as_mut().filter(|r| r.at <= now) {
            // (As many as fit: a stall isn't made up for.)
            r.at = now + Duration::from_secs(1) / self.repeat.0.max(1) as u32;
            let code = r.code;
            self.key(code, true, true);
        }
        if let Some(r) = &self.repeats {
            due = due.min(r.at);
        }
        let waits = self.waits.front().map(|w| w.1 + WAITING);
        let waiting = waits.is_some_and(|at| at <= now);
        if waiting != self.waiting {
            self.waiting = waiting;
            self.titles();
        }
        if let Some(at) = waits.filter(|_| !waiting) {
            due = due.min(at);
        }
        if let Some(at) = self.bubble(now) {
            due = due.min(at);
        }
        Some(due.saturating_duration_since(now))
    }

    /// What's typed and not there yet, at the caret.
    fn bubble(&mut self, now: Instant) -> Option<Instant> {
        let on = self.caret.as_ref().filter(|c| self.focus == Some(c.id)).and_then(|c| Some((c, self.windows.get(&c.id)?.here.as_ref()?.surface.clone())));
        let g = &self.globals;
        self.bubble.show(g, &self.qh, on, self.scale, now)
    }

    fn input(&mut self) -> u64 {
        self.number += 1;
        self.waits.push_back((self.number, Instant::now()));
        self.number
    }

    fn key(&mut self, code: u32, down: bool, again: bool) {
        if self.back.is_some() {
            return;
        }
        let number = self.input();
        self.link.say(&Said::Key { number, code, down, again });
        if !down {
            return;
        }
        if let Some((_, state)) = &self.keymap {
            let plain = !state.mod_name_is_active(xkb::MOD_NAME_CTRL, xkb::STATE_MODS_EFFECTIVE)
                && !state.mod_name_is_active(xkb::MOD_NAME_ALT, xkb::STATE_MODS_EFFECTIVE)
                && !state.mod_name_is_active(xkb::MOD_NAME_LOGO, xkb::STATE_MODS_EFFECTIVE);
            let key = xkb::Keycode::new(code + 8);
            self.bubble.typed(number, &state.key_get_utf8(key), state.key_get_one_sym(key), plain, Instant::now());
        }
    }

    fn show_cursor(&mut self) {
        let Some(pointer) = self.pointer.as_ref().filter(|_| self.at.is_some()) else { return };
        match &self.cursor.0 {
            Cursor::Hidden => pointer.set_cursor(self.entered, None, 0, 0),
            Cursor::Shape(n) => {
                if let (Some(shapes), Ok(shape)) = (&self.shapes, Shape::try_from(*n)) {
                    shapes.set_shape(self.entered, shape);
                }
            }
            Cursor::Picture { size, hot, scale } => {
                let Ok(mut s) = sheet(&self.globals.shm, &self.qh, *size, None, false) else { return };
                s.map.copy_from_slice(&self.cursor.1);
                let surface = self.globals.compositor.create_surface(&self.qh, ());
                surface.set_buffer_scale(if size.0 % scale == 0 && size.1 % scale == 0 { (*scale).clamp(1, 8) } else { 1 });
                surface.attach(Some(&s.buffer), 0, 0);
                surface.damage_buffer(0, 0, size.0, size.1);
                surface.commit();
                pointer.set_cursor(self.entered, Some(&surface), hot.0, hot.1);
                if let Some((old, _)) = self.cursor_picture.replace((surface, s)) {
                    old.destroy();
                }
            }
        }
    }

    fn window_of(&self, surface: &WlSurface) -> Option<u32> {
        self.windows.iter().find(|(_, w)| w.here.as_ref().is_some_and(|h| h.surface == *surface)).map(|(id, _)| *id)
    }
}

impl Sheet {
    /// Draws a picture at another size. Its shadow, so wide at each side
    /// (left, top, right, low), goes round this size. What is inside stays
    /// where it was, and past it is one colour: it isn't drawn yet.
    fn fit(&mut self, p: &Picture, [left, top, right, low]: [i32; 4], blank: u32) {
        let (w, h) = self.size;
        // Each half of the shadow goes with its side.
        let from = |at: i32, size: i32, was: i32| {
            let half = size.min(was) / 2;
            if at < half { at } else if at >= size - half { was - (size - at) } else { was / 2 }
        };
        let half = (w.min(p.w) / 2) as usize;
        let inside = left.min(w) as usize..(w - right).max(left).min(w) as usize;
        let its = (p.w - right).clamp(left, p.w) as usize;
        for (y, to) in (0..).zip(words(&mut self.map).chunks_exact_mut(w as usize).take(h as usize)) {
            let shadow = p.row(from(y, h, p.h), 0, p.w);
            let (first, last) = to.split_at_mut(w as usize - half);
            let (first, middle) = first.split_at_mut(half);
            if y >= top && y < h - low {
                // (Only its ends: what's between is drawn next.)
                let (l, r) = (half.min(inside.start), half.min(w as usize - inside.end));
                first[..l].copy_from_slice(&shadow[..l]);
                last[half - r..].copy_from_slice(&shadow[shadow.len() - r..]);
                let to = &mut to[inside.clone()];
                let have = if y < p.h - low { to.len().min(its - inside.start) } else { 0 };
                let (have, rest) = to.split_at_mut(have);
                // (Its round corners have shadow in them.)
                let all = blank >> 24 < 255;
                let from = if have.is_empty() { &[] } else { p.row(y, left, have.len() as i32) };
                have.iter_mut().zip(from).for_each(|(to, c)| *to = if all || c >> 24 == 255 { *c } else { blank });
                rest.fill(blank);
            } else {
                first.copy_from_slice(&shadow[..half]);
                middle.fill(shadow[shadow.len() / 2]);
                last.copy_from_slice(&shadow[shadow.len() - half..]);
            }
        }
    }

    /// Makes it one of another size, if its memory is enough for that and not
    /// far too much.
    fn becomes(&mut self, qh: &QueueHandle<Show>, size: (i32, i32), of: u32) -> bool {
        let len = size.0 as usize * size.1 as usize * 4;
        if len > self.map.len() || len < self.map.len() / 4 {
            return false;
        }
        self.buffer.destroy();
        self.buffer = self.pool.create_buffer(0, size.0, size.1, size.0 * 4, wl_shm::Format::Argb8888, qh, Some(of));
        (self.size, self.old) = (size, ALL);
        true
    }

    /// Draws a part of a picture, and past the picture its edge's colour.
    fn put(&mut self, p: &Picture, r: &Rect) {
        let width = self.size.0 as usize;
        let past = p.px.last().copied().unwrap_or(0);
        for y in r.y..r.y + r.h {
            let at = (y as usize * width + r.x as usize) * 4;
            let row = &mut self.map[at..at + r.w as usize * 4];
            let have = if y < p.h { (p.w - r.x).clamp(0, r.w) } else { 0 };
            let (from, rest) = row.split_at_mut(have as usize * 4);
            if have > 0 {
                from.as_chunks_mut::<4>().0.iter_mut().zip(p.row(y, r.x, have)).for_each(|(to, c)| *to = c.to_le_bytes());
            }
            rest.as_chunks_mut::<4>().0.iter_mut().for_each(|to| *to = past.to_le_bytes());
        }
    }
}

/// A map's pixels.
fn words(map: &mut [u8]) -> &mut [u32] {
    // SAFETY: any four bytes are a word; a map starts at a page, so none is
    // left over before the first.
    let (before, words, _) = unsafe { map.align_to_mut::<u32>() };
    debug_assert!(before.is_empty());
    words
}

/// What a window's lower half mostly is: a page's own colour.
fn blank(p: &Picture, low: i32) -> u32 {
    let mut colours: HashMap<u32, u32> = HashMap::new();
    let rows = (p.h / 2..p.h - low).step_by(5);
    rows.flat_map(|y| p.row(y, 0, p.w).iter().step_by(7)).filter(|c| *c >> 24 == 255).for_each(|c| *colours.entry(*c).or_default() += 1);
    colours.into_iter().max_by_key(|(c, n)| (*n, *c)).map_or(0, |(c, _)| c)
}

/// A buffer of memory shared with the desktop; whose, for when it's let go.
/// With room to grow, for one of a window being resized.
fn sheet(shm: &WlShm, qh: &QueueHandle<Show>, size: (i32, i32), of: Option<u32>, grows: bool) -> anyhow::Result<Sheet> {
    let len = size.0 as usize * size.1 as usize * 4;
    // (What isn't drawn in takes no memory.)
    let len = if grows { (len / 2 * 3).min(i32::MAX as usize).max(len) } else { len };
    let file: OwnedFd = rustix::fs::memfd_create("olo-remote", rustix::fs::MemfdFlags::CLOEXEC)?;
    rustix::fs::ftruncate(&file, len as u64)?;
    // SAFETY: only this program and the desktop, which reads it, have it.
    let map = unsafe { memmap2::MmapOptions::new().len(len).map_mut(&file)? };
    let pool = shm.create_pool(file.as_fd(), i32::try_from(len)?, qh, ());
    let buffer = pool.create_buffer(0, size.0, size.1, size.0 * 4, wl_shm::Format::Argb8888, qh, of);
    Ok(Sheet { buffer, pool, map, size, busy: false, old: ALL })
}

fn positioner(shell: &XdgWmBase, qh: &QueueHandle<Show>, p: &Popup) -> XdgPositioner {
    use wayland_protocols::xdg::shell::client::xdg_positioner::{Anchor, ConstraintAdjustment, Gravity};
    let place = shell.create_positioner(qh, ());
    let side = |v: i32| v.clamp(1, LARGEST);
    place.set_size(side(p.size.0), side(p.size.1));
    place.set_anchor_rect(p.anchor.x, p.anchor.y, p.anchor.w.clamp(0, LARGEST), p.anchor.h.clamp(0, LARGEST));
    place.set_anchor(Anchor::try_from(p.edge).unwrap_or(Anchor::None));
    place.set_gravity(Gravity::try_from(p.gravity).unwrap_or(Gravity::None));
    place.set_constraint_adjustment(ConstraintAdjustment::from_bits_truncate(p.adjust));
    place.set_offset(p.offset.0, p.offset.1);
    place
}

impl Dispatch<XdgSurface, u32> for Show {
    fn event(show: &mut Show, xdg: &XdgSurface, event: xdg_surface::Event, id: &u32, _: &Connection, _: &QueueHandle<Show>) {
        let xdg_surface::Event::Configure { serial } = event else { return };
        xdg.ack_configure(serial);
        let Some(h) = show.windows.get_mut(id).and_then(|w| w.here.as_mut()) else { return };
        h.ready = true;
        if matches!(h.role, Role::Top { .. }) && h.told != Some((h.asked, h.state)) {
            h.told = Some((h.asked, h.state));
            let State { active, maximized, fullscreen, tiled } = h.state;
            show.link.say(&Said::Sized { id: *id, size: h.asked, active, maximized, fullscreen, tiled });
        }
        (h.dirty, h.whole) = (true, true);
        show.draw(*id);
        // (Popups that came before it had a place.)
        let on: Vec<u32> = show.windows.iter().filter(|(_, w)| w.here.is_none() && !w.dismissed && matches!(&w.what, What::Popup(p) if p.parent == *id)).map(|(id, _)| *id).collect();
        on.into_iter().for_each(|id| show.open(id));
    }
}

impl Dispatch<XdgToplevel, u32> for Show {
    fn event(show: &mut Show, _: &XdgToplevel, event: xdg_toplevel::Event, id: &u32, _: &Connection, _: &QueueHandle<Show>) {
        match event {
            xdg_toplevel::Event::Configure { width, height, states } => {
                let Some(h) = show.windows.get_mut(id).and_then(|w| w.here.as_mut()) else { return };
                h.asked = (width, height);
                let on = |s: xdg_toplevel::State| states.as_chunks::<4>().0.iter().any(|b| u32::from_ne_bytes(*b) == s as u32);
                use xdg_toplevel::State as Is;
                h.state = State { active: on(Is::Activated), maximized: on(Is::Maximized), fullscreen: on(Is::Fullscreen), tiled: on(Is::TiledLeft) || on(Is::TiledRight) || on(Is::TiledTop) || on(Is::TiledBottom) };
            }
            xdg_toplevel::Event::Close => show.link.say(&Said::Close(*id)),
            _ => {}
        }
    }
}

impl Dispatch<XdgPopup, u32> for Show {
    fn event(show: &mut Show, _: &XdgPopup, event: xdg_popup::Event, id: &u32, _: &Connection, _: &QueueHandle<Show>) {
        match event {
            xdg_popup::Event::Configure { x, y, width, height } => {
                let inner = show.windows.get(id).and_then(|w| w.frame.as_ref()).map(|f| (f.inner.w, f.inner.h));
                if inner != Some((width, height)) {
                    show.link.say(&Said::Placed(*id, Rect::new(x, y, width, height)));
                }
            }
            xdg_popup::Event::PopupDone => {
                show.unshow(*id);
                if let Some(w) = show.windows.get_mut(id) {
                    w.dismissed = true;
                }
                show.link.say(&Said::Dismissed(*id));
            }
            _ => {}
        }
    }
}

impl Dispatch<WlBuffer, Option<u32>> for Show {
    fn event(show: &mut Show, buffer: &WlBuffer, event: wl_buffer::Event, of: &Option<u32>, _: &Connection, _: &QueueHandle<Show>) {
        let (wl_buffer::Event::Release, Some(id)) = (event, of) else { return };
        if let Some(s) = show.windows.get_mut(id).and_then(|w| w.here.as_mut()).and_then(|h| h.sheets.iter_mut().find(|s| s.buffer == *buffer)) {
            s.busy = false;
            show.draw(*id);
        }
    }
}

impl Dispatch<XdgWmBase, ()> for Show {
    fn event(_: &mut Show, shell: &XdgWmBase, event: xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<Show>) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            shell.pong(serial);
        }
    }
}

impl Dispatch<WpFractionalScaleV1, ()> for Show {
    fn event(show: &mut Show, _: &WpFractionalScaleV1, event: wp_fractional_scale_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Show>) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            let scale = f64::from(scale) / 120.;
            if scale > 0. && scale != show.scale {
                show.scale = scale;
                show.link.say(&Said::Scale(scale));
            }
        }
    }
}

impl Dispatch<WlOutput, ()> for Show {
    fn event(show: &mut Show, _: &WlOutput, event: wl_output::Event, _: &(), _: &Connection, _: &QueueHandle<Show>) {
        match event {
            wl_output::Event::Mode { flags: WEnum::Value(flags), width, height, .. } if flags.contains(wl_output::Mode::Current) && show.session.is_none() => show.screen = (width, height),
            wl_output::Event::Scale { factor } if show.session.is_none() => {
                // (The finer one, where it's known, came or comes.)
                let by = if show.scale > 0. { show.scale } else { f64::from(factor.max(1)) };
                if show.globals.scales.is_none() {
                    show.scale = by;
                }
                show.screen = ((f64::from(show.screen.0) / by) as i32, (f64::from(show.screen.1) / by) as i32);
            }
            _ => {}
        }
    }
}

impl Dispatch<WlSeat, ()> for Show {
    fn event(show: &mut Show, seat: &WlSeat, event: wl_seat::Event, _: &(), _: &Connection, qh: &QueueHandle<Show>) {
        let wl_seat::Event::Capabilities { capabilities: WEnum::Value(has) } = event else { return };
        show.seat = Some(seat.clone());
        if has.contains(wl_seat::Capability::Pointer) && show.pointer.is_none() {
            let pointer = seat.get_pointer(qh, ());
            show.shapes = show.globals.shapes.as_ref().map(|s| s.get_pointer(&pointer, qh, ()));
            show.pointer = Some(pointer);
        }
        if has.contains(wl_seat::Capability::Keyboard) && show.keyboard.is_none() {
            show.keyboard = Some(seat.get_keyboard(qh, ()));
        }
    }
}

impl Dispatch<WlPointer, ()> for Show {
    fn event(show: &mut Show, pointer: &WlPointer, event: wl_pointer::Event, _: &(), _: &Connection, _: &QueueHandle<Show>) {
        use wl_pointer::{Axis, Event};
        let frames = pointer.version() >= 5;
        let ends = matches!(event, Event::Frame);
        match event {
            Event::Enter { serial, surface, surface_x, surface_y } => {
                show.entered = serial;
                show.at = show.window_of(&surface).map(|id| (id, surface_x, surface_y));
                show.moved = true;
                show.show_cursor();
            }
            Event::Leave { .. } => (show.at, show.moved) = (None, true),
            Event::Motion { surface_x, surface_y, .. } => {
                if let Some((id, ..)) = show.at {
                    (show.at, show.moved) = (Some((id, surface_x, surface_y)), true);
                }
            }
            Event::Button { serial, button, state, .. } => {
                let down = state == WEnum::Value(wl_pointer::ButtonState::Pressed);
                show.clip.touched();
                if down {
                    show.pressed = serial;
                    show.bubble.clear();
                }
                // (Where it is comes before what it does there.)
                if std::mem::take(&mut show.moved) {
                    show.link.say(&Said::Pointer(show.at));
                }
                if show.back.is_none() {
                    let number = show.input();
                    show.link.say(&Said::Button { number, code: button, down });
                }
            }
            Event::Axis { axis: WEnum::Value(axis), value, .. } => *(if axis == Axis::VerticalScroll { &mut show.scroll.by.1 } else { &mut show.scroll.by.0 }) += value,
            Event::AxisValue120 { axis: WEnum::Value(axis), value120 } => *(if axis == Axis::VerticalScroll { &mut show.scroll.notches.1 } else { &mut show.scroll.notches.0 }) += value120,
            Event::AxisDiscrete { axis: WEnum::Value(axis), discrete } => *(if axis == Axis::VerticalScroll { &mut show.scroll.notches.1 } else { &mut show.scroll.notches.0 }) += discrete * 120,
            Event::AxisStop { axis: WEnum::Value(axis), .. } => *(if axis == Axis::VerticalScroll { &mut show.scroll.stopped.1 } else { &mut show.scroll.stopped.0 }) = true,
            Event::AxisSource { axis_source: WEnum::Value(source) } => show.scroll.source = Some(source as u32),
            Event::Frame => {}
            _ => return,
        }
        if frames && !ends {
            return;
        }
        if std::mem::take(&mut show.moved) {
            show.link.say(&Said::Pointer(show.at));
        }
        let scroll = std::mem::take(&mut show.scroll);
        if scroll != (Scroll { source: scroll.source, ..Default::default() }) {
            show.link.say(&Said::Scroll(scroll));
        }
    }
}

impl Dispatch<WlKeyboard, ()> for Show {
    fn event(show: &mut Show, _: &WlKeyboard, event: wl_keyboard::Event, _: &(), _: &Connection, _: &QueueHandle<Show>) {
        use wl_keyboard::{Event, KeyState, KeymapFormat};
        match event {
            Event::Keymap { format: WEnum::Value(KeymapFormat::XkbV1), fd, size } => {
                // SAFETY: the desktop's keymap, sealed or this client's own copy.
                let Ok(map) = (unsafe { memmap2::MmapOptions::new().len(size as usize).map_copy_read_only(&fd) }) else { return };
                let text = String::from_utf8_lossy(&map).trim_end_matches('\0').to_owned();
                let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
                let Some(keymap) = xkb::Keymap::new_from_string(&context, text.clone(), xkb::KEYMAP_FORMAT_TEXT_V1, xkb::KEYMAP_COMPILE_NO_FLAGS) else { return };
                show.link.say(&Said::Keymap(text.clone()));
                show.keymap = Some((text, xkb::State::new(&keymap)));
            }
            Event::Enter { surface, .. } => {
                show.focus = show.window_of(&surface);
                show.link.say(&Said::Focus(show.focus));
                show.clip.active(true);
            }
            Event::Leave { .. } => {
                (show.focus, show.repeats) = (None, None);
                show.bubble.clear();
                show.link.say(&Said::Focus(None));
                show.clip.active(false);
            }
            Event::Key { serial, key, state, .. } => {
                let down = state == WEnum::Value(KeyState::Pressed);
                show.clip.touched();
                if down {
                    show.pressed = serial;
                }
                show.key(key, down, false);
                let repeats = show.keymap.as_ref().is_some_and(|(_, s)| s.get_keymap().key_repeats(xkb::Keycode::new(key + 8)));
                if down && repeats && show.repeat.0 > 0 {
                    show.repeats = Some(Repeats { code: key, at: Instant::now() + Duration::from_millis(show.repeat.1.max(0) as u64) });
                } else if !down {
                    show.repeats.take_if(|r| r.code == key);
                }
            }
            Event::Modifiers { mods_depressed, mods_latched, mods_locked, group, .. } => {
                if let Some((_, state)) = &mut show.keymap {
                    state.update_mask(mods_depressed, mods_latched, mods_locked, 0, 0, group);
                }
                show.link.say(&Said::Modifiers { held: mods_depressed, latched: mods_latched, locked: mods_locked, group });
            }
            Event::RepeatInfo { rate, delay } => show.repeat = (rate, delay),
            _ => {}
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for Show {
    fn event(_: &mut Show, _: &WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Show>) {}
}
impl Dispatch<WlSurface, ()> for Show {
    fn event(_: &mut Show, _: &WlSurface, _: wl_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Show>) {}
}
delegate_noop!(Show: ignore WlCompositor);
delegate_noop!(Show: ignore WlSubcompositor);
delegate_noop!(Show: ignore WlSubsurface);
delegate_noop!(Show: ignore WlShm);
delegate_noop!(Show: ignore WlShmPool);
delegate_noop!(Show: ignore WlRegion);
delegate_noop!(Show: ignore XdgPositioner);
delegate_noop!(Show: ignore XdgToplevelTagManagerV1);
delegate_noop!(Show: ignore ZxdgDecorationManagerV1);
delegate_noop!(Show: ignore ZxdgToplevelDecorationV1);
delegate_noop!(Show: ignore WpViewporter);
delegate_noop!(Show: ignore WpViewport);
delegate_noop!(Show: ignore WpFractionalScaleManagerV1);
delegate_noop!(Show: ignore WpCursorShapeManagerV1);
delegate_noop!(Show: ignore WpCursorShapeDeviceV1);
