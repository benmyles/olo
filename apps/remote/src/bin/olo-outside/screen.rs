//! The screen the program sees: a Wayland compositor with no display and no
//! GPU. Each of its windows' surfaces are put together in memory and go to
//! the viewer as what changed of them. What the program waits for (a size, a
//! frame's turn, a popup's place) is answered here, not a trip away.

use std::{
    collections::{HashMap, VecDeque},
    fs,
    io::Write as _,
    os::{
        fd::OwnedFd,
        unix::net::{UnixListener, UnixStream},
    },
    path::Path,
    process::{Command, ExitStatus, Stdio},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use anyhow::Context as _;
use calloop::{
    EventLoop, Interest, Mode as Poll, PostAction,
    channel::{self, Event as Heard},
    generic::Generic,
};
use olo_interface::remote::Standing;
use olo_remote::{
    pixels::{self, Picture, Rect, Sent},
    wire::{self, Ask, Caret, Cursor, Frame, LARGEST, Popup, Said, Told, Top, VERSION},
};
use olo_remote_clip::{Clip, Passing};
use smithay::{
    backend::input::{Axis, AxisSource, ButtonState, InputTime, KeyState},
    delegate_dispatch2,
    input::{
        Seat, SeatHandler, SeatState,
        dnd::{DnDGrab, DndGrabHandler, GrabType, Source},
        keyboard::{FilterResult, Keycode, XkbConfig},
        pointer::{AxisFrame, ButtonEvent, CursorImageStatus, CursorImageSurfaceData, Focus, MotionEvent},
    },
    input::tablet::TabletSeatHandler,
    output::{Mode, Output, PhysicalProperties, Scale, Subpixel},
    reexports::{
        wayland_protocols::wp::text_input::zv3::server::zwp_text_input_v3::{ContentHint, ContentPurpose},
        wayland_protocols::xdg::{decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as Deco, shell::server::xdg_toplevel::{ResizeEdge, State as Is}},
        wayland_protocols_misc::server_decoration::server::{org_kde_kwin_server_decoration::{Mode as KdeMode, OrgKdeKwinServerDecoration}, org_kde_kwin_server_decoration_manager::Mode as KdeDefault},
        wayland_server::{
            Client, Display, DisplayHandle, Resource as _, WEnum,
            backend::{ClientData, ClientId, DisconnectReason, ObjectId},
            protocol::{wl_buffer::WlBuffer, wl_callback::WlCallback, wl_output::WlOutput, wl_seat::WlSeat, wl_shm, wl_surface::WlSurface},
        },
    },
    utils::{Logical, Point, SERIAL_COUNTER, Serial, Size, Transform},
    wayland::{
        buffer::BufferHandler,
        compositor::{
            BufferAssignment, CompositorClientState, CompositorHandler, CompositorState, Damage, RectangleKind, SubsurfaceCachedState, SurfaceAttributes, TraversalAction, get_parent, send_surface_state, with_states,
            with_surface_tree_upward,
        },
        cursor_shape::CursorShapeManagerState,
        fractional_scale::{FractionalScaleHandler, FractionalScaleManagerState, with_fractional_scale},
        output::{OutputHandler, OutputManagerState},
        pointer_constraints::PointerConstraintsHandler,
        selection::{
            SelectionHandler, SelectionSource, SelectionTarget,
            data_device::{DataDeviceHandler, DataDeviceState, WaylandDndGrabHandler, clear_data_device_selection, current_data_device_selection_userdata, request_data_device_client_selection, set_data_device_focus, set_data_device_selection},
            primary_selection::{PrimarySelectionHandler, PrimarySelectionState, set_primary_focus},
        },
        shell::{
            kde::decoration::{KdeDecorationHandler, KdeDecorationState},
            xdg::{
                PopupSurface, PositionerState, ShellClient, SurfaceCachedState, ToplevelSurface, XdgShellHandler, XdgShellState, XdgToplevelSurfaceData,
                decoration::{XdgDecorationHandler, XdgDecorationState},
            },
        },
        shm::{ShmHandler, ShmState, with_buffer_contents},
        single_pixel_buffer::{SinglePixelBufferState, get_single_pixel_buffer},
        text_input::{TextInputActivation, TextInputManagerState, TextInputSeat as _},
        viewporter::{ViewportCachedState, ViewporterState},
        xdg_activation::{XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData},
    },
};

/// How long a program waits to start for a viewer that says nothing.
const HELLO: Duration = Duration::from_secs(10);
/// How often a program may draw.
const FRAME: Duration = Duration::from_millis(16);
/// How long a viewer that says nothing is taken to be there.
const GONE: Duration = Duration::from_secs(20);
/// How long after a program took a key its drawing may take.
const DRAWS: Duration = Duration::from_millis(50);
/// How long after a key the caret stands still before it's taken to have
/// moved nothing.
const STILL: Duration = Duration::from_millis(200);
/// How many pictures of one window are on their way at once.
const PICTURES: usize = 12;
/// How many bytes are on their way while it isn't known how fast the line is.
const START: usize = 256 << 10;
/// A picture that takes so much longer than it must has waited in line. (The
/// viewer may take half of this to show the one before.)
const LATE: Duration = Duration::from_millis(50);
/// How long pieces are made before what came meanwhile is heard.
const LONG: Duration = Duration::from_millis(8);
/// How long after the person did something what comes of it goes ahead of
/// what moves by itself, and the line is kept clear for it.
const BUSY: Duration = Duration::from_millis(700);
/// How long the next picture of what moves waits to be made for that.
const FIRST: Duration = Duration::from_millis(60);
/// How long after a program took a key its drawing may take to be sent.
const SENT: Duration = Duration::from_secs(1);
/// A program that draws its own frame takes another size in steps (Firefox:
/// the frame, then what's in it). It's done when it has drawn nothing for so
/// long, or is taken to be.
const QUIET: Duration = Duration::from_millis(50);
const STEPS: Duration = Duration::from_millis(200);

enum Came {
    Viewer(UnixStream),
    Said(u64, Said, Vec<u8>),
    /// What there is to say of what's pasted.
    Pasting(Clip, Vec<u8>),
    /// A connection's end, by its number.
    Left(u64),
    Ended(std::io::Result<ExitStatus>),
    /// A window's picture, made beside all this: by which number.
    Made(u64, Vec<u8>),
    /// What the windows show, read beside all this: for which question.
    Read(u64, Vec<(u32, olo_kit::commands::WindowTree)>),
}

/// The viewer, while there is one.
struct Viewer {
    number: u64,
    stream: UnixStream,
    to: mpsc::Sender<Vec<u8>>,
    writer: JoinHandle<()>,
    /// Everything said goes through it, so what was sent once is short again.
    squeeze: zstd::stream::write::Encoder<'static, Vec<u8>>,
    /// It said who it is: there's something to send it.
    ready: bool,
    heard: Instant,
    /// Pieces it hasn't said it took.
    going: VecDeque<Going>,
    pace: Pace,
}

/// How fast the line is, by what arrived of what was sent: so many bytes are
/// kept on their way that it's never idle, and no more than that, for a
/// click's answer stands behind them all. How long a piece took says little
/// by itself: a connection that was idle starts slowly, whatever the line.
struct Pace {
    quickest: Duration,
    /// All that arrived, and when the last of it did.
    arrived: usize,
    at: Instant,
    /// The fastest of each of the last round trips that had the line full, in
    /// bytes a second, and what had arrived when the next one is over.
    rates: VecDeque<f64>,
    round: usize,
    /// How many bytes may be on their way with none of them waiting in line:
    /// more while they arrive on time, fewer when they're late.
    calm: usize,
    eased: Instant,
}

/// So many round trips say how fast the line is. (A connection that was idle
/// takes several to be as fast as it was.)
const ROUNDS: usize = 8;

impl Pace {
    fn new(now: Instant) -> Pace {
        Pace { quickest: Duration::MAX, arrived: 0, at: now, rates: VecDeque::new(), round: 0, calm: START, eased: now }
    }

    /// How many bytes the line holds, if that's known yet.
    fn holds(&self) -> Option<usize> {
        let rate = self.rates.iter().copied().reduce(f64::max)?;
        Some((rate * self.quickest.as_secs_f64()) as usize)
    }

    /// How many may be on their way: twice what it holds, or it couldn't be
    /// seen to be faster than was thought.
    fn room(&self) -> usize {
        self.holds().map_or(START, |n| (2 * n).clamp(64 << 10, 8 << 20))
    }

    /// How many, of what may take its time: nothing comes to wait for it.
    fn spare(&self) -> usize {
        self.holds().map_or(START / 8, |n| (n / 2).clamp(16 << 10, 2 << 20))
    }

    /// `left` bytes were still on their way after it.
    fn took(&mut self, g: &Going, left: usize, now: Instant) {
        self.arrived += g.bytes;
        self.at = now;
        let took = now - g.since;
        self.quickest = self.quickest.min(took);
        let itself = self.holds().map_or(Duration::ZERO, |n| self.quickest.mul_f64(g.bytes as f64 / n.max(1) as f64));
        if took > self.quickest + itself + LATE {
            if now - self.eased > took {
                (self.calm, self.eased) = ((self.calm * 7 / 8).max(64 << 10), now);
            }
        } else if g.line * 2 > self.calm {
            self.calm = (self.calm + g.bytes / 4).min(8 << 20);
        }
        let rate = (self.arrived - g.arrived) as f64 / (now - g.at).max(self.quickest).as_secs_f64();
        // (A line that wasn't full is no slower for that.)
        if !g.full && self.rates.iter().all(|r| *r >= rate) {
            return;
        }
        if g.arrived >= self.round || self.rates.is_empty() {
            self.round = self.arrived + left;
            self.rates.push_back(rate);
            if self.rates.len() > ROUNDS {
                self.rates.pop_front();
            }
        } else if let Some(last) = self.rates.back_mut() {
            *last = last.max(rate);
        }
    }
}

struct Going {
    number: u64,
    window: u32,
    bytes: usize,
    since: Instant,
    /// It's to be shown.
    ends: bool,
    /// What had arrived when it went, and when that did.
    arrived: usize,
    at: Instant,
    /// The line had all it may with it; and what it had.
    full: bool,
    line: usize,
}

impl Viewer {
    fn say(&mut self, what: &Told, after: &[u8]) -> usize {
        let _ = wire::put(&mut self.squeeze, what, after).and_then(|()| self.squeeze.flush());
        let bytes = std::mem::take(self.squeeze.get_mut());
        let n = bytes.len();
        let _ = self.to.send(bytes);
        n
    }

    /// `clear`: nothing is to wait in line, for an answer may come after it.
    fn has_room(&self, id: u32, clear: bool) -> bool {
        let room = if clear { self.pace.calm.min(self.pace.room()) } else { self.pace.room() };
        self.line() < room && self.ready && self.going.iter().filter(|g| g.window == id && g.ends).count() < PICTURES
    }

    /// How many bytes are on their way.
    fn line(&self) -> usize {
        self.going.iter().map(|g| g.bytes).sum()
    }

    fn sent(&mut self, number: u64, window: u32, bytes: usize, ends: bool) {
        let now = Instant::now();
        if self.going.is_empty() {
            self.pace.at = now;
        }
        let line = self.line() + bytes;
        let full = line >= self.pace.room();
        self.going.push_back(Going { number, window, bytes, since: now, ends, arrived: self.pace.arrived, at: self.pace.at, full, line });
    }

    /// A picture arrived.
    fn took(&mut self, number: u64) {
        let now = Instant::now();
        while let Some(g) = self.going.pop_front_if(|g| g.number <= number) {
            let left = self.line();
            self.pace.took(&g, left, now);
        }
    }
}

enum Role {
    Top(ToplevelSurface),
    Popup(PopupSurface, bool),
}

struct Window {
    id: u32,
    role: Role,
    /// The program leaves its frame to the desktop.
    framed: bool,
    /// It has a picture, and the viewer was told of it and as what.
    shown: bool,
    told: Option<Top>,
    picture: Picture,
    sent: Sent,
    /// A picture of it is being made.
    making: Option<u64>,
    /// The window as its picture has it.
    drawn: Looks,
    /// When it was last given something to show, and since when it has been
    /// taking another size.
    given: Instant,
    reframes: Option<Instant>,
    changed: Rect,
    dirty: bool,
    size: (i32, i32),
    /// Its surfaces, the farthest back first.
    parts: Vec<Part>,
    callbacks: Vec<WlCallback>,
    called: Instant,
    /// It drew since it was looked over for what goes ahead.
    fresh: bool,
}

/// A surface in a window: where it is and how large, in points.
#[derive(Clone, PartialEq)]
struct Part {
    surface: ObjectId,
    at: (i32, i32),
    size: (i32, i32),
}

/// What a picture is of: see [`Frame`].
#[derive(Clone, Default, PartialEq)]
struct Looks {
    size: (i32, i32),
    inner: Rect,
    input: Option<Vec<Rect>>,
    asked: (i32, i32),
}

impl Window {
    fn surface(&self) -> &WlSurface {
        match &self.role {
            Role::Top(t) => t.wl_surface(),
            Role::Popup(p, _) => p.wl_surface(),
        }
    }
    /// Until when it's given to finish taking another size.
    fn steps(&mut self, now: Instant) -> Option<Instant> {
        if !self.dirty || self.framed || self.told.is_none() || self.drawn.size == (0, 0) {
            return None;
        }
        let looks = self.looks();
        if self.reframes.is_none() && (looks.size, looks.inner) == (self.drawn.size, self.drawn.inner) {
            return None;
        }
        let since = *self.reframes.get_or_insert(now);
        Some((self.given + QUIET).min(since + STEPS)).filter(|at| *at > now)
    }
    /// How it is to be shown now: see [`Window::drawn`].
    fn looks(&self) -> Looks {
        let surface = self.surface();
        let (inner, input) = with_states(surface, |s| {
            let inner = s.cached_state.get::<SurfaceCachedState>().current().geometry;
            let input = s.cached_state.get::<SurfaceAttributes>().current().input_region.clone();
            (inner, input)
        });
        let all = Rect::new(0, 0, self.size.0, self.size.1);
        let rect = |r: smithay::utils::Rectangle<i32, Logical>| Rect::new(r.loc.x, r.loc.y, r.size.w, r.size.h);
        let inner = inner.map(|r| rect(r).within(&all)).filter(|r| !r.is_empty()).unwrap_or(all);
        // (What's taken away from a region is let be: it's rare.)
        let input = input.map(|r| r.rects.iter().filter(|r| matches!(r.0, RectangleKind::Add)).map(|r| rect(r.1).within(&all)).take(64).collect());
        let asked = match &self.role {
            Role::Top(top) => top.with_committed_state(|s| s.and_then(|s| s.size)).map_or((0, 0), |s| (s.w, s.h)),
            Role::Popup(..) => (0, 0),
        };
        Looks { size: self.size, inner, input, asked }
    }
    fn client(&self) -> ShellClient {
        match &self.role {
            Role::Top(t) => t.client(),
            Role::Popup(p, _) => p.client(),
        }
    }
}

/// A field with the caret in it.
struct Field {
    id: u32,
    at: Rect,
    text: Option<(String, usize)>,
    from: Option<usize>,
}

/// What a surface shows, kept here: the program has its buffer back at once.
#[derive(Default)]
struct Content {
    pixels: Picture,
    size: (i32, i32),
    /// The part of its buffer that shows, if not all.
    crop: Option<Rect>,
    opaque: bool,
}

struct Outside {
    display: DisplayHandle,
    compositor: CompositorState,
    xdg: XdgShellState,
    shm: ShmState,
    seats: SeatState<Outside>,
    seat: Seat<Outside>,
    data: DataDeviceState,
    passing: Passing,
    primary: PrimarySelectionState,
    activation: XdgActivationState,
    kde: KdeDecorationState,
    output: Output,
    scale: f64,
    screen: (i32, i32),
    session: String,
    viewer: Option<Viewer>,
    /// When the last one was heard from, or this began.
    left: Instant,
    connections: u64,
    windows: Vec<Window>,
    contents: HashMap<ObjectId, Content>,
    next: u32,
    pictures: u64,
    cursor: CursorImageStatus,
    cursor_said: bool,
    caret: Option<Caret>,
    /// The field it's in, as it last said: the text, where in it, and where
    /// in it it was as its place was last said.
    field: Option<Field>,
    /// Where it has moved to, by which input, since when: said with the
    /// picture that shows it.
    moved: Option<(Option<Caret>, u64, Instant)>,
    /// Input given to the program, and the last whose letter is drawn.
    given: VecDeque<(u64, Instant)>,
    shows: u64,
    /// The last input, the last the program took, and the last it was asked
    /// about; when its drawing is taken to have come.
    input: u64,
    /// How many pictures were made on threads, and where they go from there.
    made: u64,
    tell: channel::Sender<Came>,
    /// When the person last did something.
    did: Option<Instant>,
    scrolled: Option<Instant>,
    /// Since when something may be about to come of it.
    awaits: Option<Instant>,
    answered: u64,
    asked: Option<u64>,
    taken: Option<(u64, Instant)>,
    drawn_since: bool,
    /// How many programs are connected.
    clients: Arc<AtomicUsize>,
    keymap: String,
    ended: Option<String>,
    began: Instant,
}

struct Its {
    compositor: CompositorClientState,
    clients: Arc<AtomicUsize>,
}
impl ClientData for Its {
    fn initialized(&self, _: ClientId) {}
    fn disconnected(&self, _: ClientId, _: DisconnectReason) {
        self.clients.fetch_sub(1, Ordering::Relaxed);
    }
}

pub fn serve(folder: &Path, session: &str, program: &[String]) -> anyhow::Result<()> {
    let mut events: EventLoop<Outside> = EventLoop::try_new()?;
    let display: Display<Outside> = Display::new()?;
    let dh = display.handle();
    let (tell, told) = channel::channel::<Came>();

    let programs = folder.join(format!("{session}.way"));
    let listener = crate::listen(&programs)?;
    let mut seats = SeatState::new();
    let mut seat = seats.new_wl_seat(&dh, "seat0");
    seat.add_pointer();
    // (No repeats from here: a key held is held there, and one let go late,
    // as the network has it, would repeat meanwhile.)
    seat.add_keyboard(XkbConfig::default(), 400, 0).map_err(|e| anyhow::anyhow!("no keyboard ({e}): is libxkbcommon installed?"))?;
    seat.text_input().set_compositor_input_method(true);
    let output = Output::new("olo-outside".into(), PhysicalProperties { size: (0, 0).into(), subpixel: Subpixel::Unknown, make: "Olo".into(), model: "Remote".into(), serial_number: String::new() });
    output.create_global::<Outside>(&dh);
    let _ = OutputManagerState::new_with_xdg_output::<Outside>(&dh);
    XdgDecorationState::new::<Outside>(&dh);
    ViewporterState::new::<Outside>(&dh);
    FractionalScaleManagerState::new::<Outside>(&dh);
    CursorShapeManagerState::new::<Outside>(&dh);
    SinglePixelBufferState::new::<Outside>(&dh);
    TextInputManagerState::new::<Outside>(&dh);
    let mut state = Outside {
        compositor: CompositorState::new_v6::<Outside>(&dh),
        xdg: XdgShellState::new::<Outside>(&dh),
        shm: ShmState::new::<Outside>(&dh, []),
        data: DataDeviceState::new::<Outside>(&dh),
        passing: Passing::new({
            let tell = tell.clone();
            move |clip, after| drop(tell.send(Came::Pasting(clip, after)))
        }),
        primary: PrimarySelectionState::new::<Outside>(&dh),
        activation: XdgActivationState::new::<Outside>(&dh),
        kde: KdeDecorationState::new::<Outside>(&dh, KdeDefault::Server),
        display: dh.clone(),
        seats,
        seat,
        output,
        scale: 1.,
        screen: (1280, 800),
        session: session.to_owned(),
        viewer: None,
        left: Instant::now(),
        connections: 0,
        windows: Vec::new(),
        contents: HashMap::new(),
        next: 1,
        pictures: 0,
        cursor: CursorImageStatus::default_named(),
        cursor_said: false,
        caret: None,
        field: None,
        moved: None,
        given: VecDeque::new(),
        shows: 0,
        input: 0,
        made: 0,
        tell: tell.clone(),
        did: None,
        scrolled: None,
        awaits: None,
        answered: 0,
        asked: None,
        taken: None,
        drawn_since: false,
        clients: Arc::default(),
        keymap: String::new(),
        ended: None,
        began: Instant::now(),
    };
    state.scaled();

    let handle = events.handle();
    handle
        .insert_source(Generic::new(listener, Interest::READ, Poll::Level), |_, listener: &mut calloop::generic::NoIoDrop<UnixListener>, state: &mut Outside| {
            while let Ok((stream, _)) = listener.accept() {
                let its = Its { compositor: CompositorClientState::default(), clients: state.clients.clone() };
                match state.display.insert_client(stream, Arc::new(its)) {
                    Ok(_) => {
                        state.clients.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(e) => eprintln!("a program couldn't connect: {e}"),
                }
            }
            Ok(PostAction::Continue)
        })
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    handle
        .insert_source(Generic::new(display, Interest::READ, Poll::Level), |_, display, state| {
            // SAFETY: the display isn't dropped while the loop has it.
            unsafe { display.get_mut().dispatch_clients(state)? };
            Ok(PostAction::Continue)
        })
        .map_err(|e| anyhow::anyhow!("{e}"))?;

    // The viewer comes by a socket of the session's, through a relay.
    let door = crate::listen(&folder.join(format!("{session}.sock")))?;
    let to_tell = tell.clone();
    handle
        .insert_source(Generic::new(door, Interest::READ, Poll::Level), move |_, door: &mut calloop::generic::NoIoDrop<UnixListener>, _| {
            while let Ok((stream, _)) = door.accept() {
                let _ = to_tell.send(Came::Viewer(stream));
            }
            Ok(PostAction::Continue)
        })
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let listening = tell.clone();
    handle
        .insert_source(told, move |came, _, state| {
            if let Heard::Msg(came) = came {
                state.came(came, &listening);
            }
        })
        .map_err(|e| anyhow::anyhow!("{e}"))?;

    let log = folder.join(format!("{session}.log"));
    // The program starts once the viewer has said how large its screen is:
    // one picks its first size by that.
    let mut starts = Some(tell);

    loop {
        let mut wait = state.turn();
        let hello = state.viewer.as_ref().is_some_and(|v| v.ready);
        let left = HELLO.saturating_sub(state.began.elapsed());
        if let Some(tell) = starts.take_if(|_| hello || left.is_zero()) {
            match start(program, &programs, folder) {
                Ok(mut child) => {
                    std::thread::spawn(move || {
                        let _ = tell.send(Came::Ended(child.wait()));
                    });
                }
                Err(e) => state.ended = Some(format!("{e:#}")),
            }
        } else if starts.is_some() {
            wait = Some(wait.map_or(left, |w| w.min(left)));
        }
        // (One that ended at once has someone coming to hear why.)
        let heard = state.connections > 0 || state.began.elapsed() > Duration::from_secs(10);
        if state.ended.is_some() && !heard {
            wait = Some(wait.map_or(Duration::from_secs(1), |w| w.min(Duration::from_secs(1))));
        }
        state.display.flush_clients()?;
        if let Some(how) = &state.ended
            && state.clients.load(Ordering::Relaxed) == 0
            && heard
        {
            // (What it said last, if it went wrong.)
            let said = fs::read_to_string(&log).unwrap_or_default();
            let why = ended_why(how, state.next == 1, &said);
            if let Some(mut v) = state.viewer.take() {
                v.say(&Told::Bye(why), &[]);
                // (Its writer ends once all is written, or it's stuck.)
                let _ = v.stream.set_write_timeout(Some(Duration::from_secs(5)));
                let Viewer { to, writer, .. } = v;
                drop(to);
                let _ = writer.join();
            }
            break;
        }
        events.dispatch(wait, &mut state)?;
    }
    for what in ["sock", "way", "log"] {
        let _ = fs::remove_file(folder.join(format!("{session}.{what}")));
    }
    Ok(())
}

/// Why a program's session ended, for the person: how it ended, if that went
/// wrong, or that it never opened a window (`windowless`), with the last of
/// what it printed. None: it ended as programs do.
fn ended_why(how: &str, windowless: bool, said: &str) -> Option<String> {
    let lines: Vec<String> = said.lines().map(str::trim_end).filter(|l| !l.trim().is_empty()).map(|l| l.chars().take(200).collect()).collect();
    let printed = lines[lines.len().saturating_sub(8)..].join("\n");
    if !how.is_empty() {
        return Some(if printed.is_empty() { how.to_owned() } else { format!("{how}\n{printed}") });
    }
    if !windowless {
        return None;
    }
    let mut why = "the program ended without opening a window.".to_owned();
    // (A program for X11 alone finds no display here and says so, or prints
    // what it would have shown.)
    let x11 = ["cannot open display", "can't open display", "no display", "$display", "x11", "xlib"];
    if x11.iter().any(|word| said.to_lowercase().contains(word)) {
        why.push_str(" It may be a program for X11, which Olo doesn't show.");
    }
    if !printed.is_empty() {
        why.push_str(" What it printed last:\n");
        why.push_str(&printed);
    }
    Some(why)
}

fn start(program: &[String], display: &Path, folder: &Path) -> anyhow::Result<std::process::Child> {
    let mut command = Command::new(&program[0]);
    command.args(&program[1..]).stdin(Stdio::null()).env("WAYLAND_DISPLAY", display).env("XDG_SESSION_TYPE", "wayland").env_remove("DISPLAY").env_remove("WAYLAND_SOCKET");
    if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
        command.env("XDG_RUNTIME_DIR", folder);
    }
    // (Wayland, where a toolkit would look for X first; and nothing drawn by
    // a GPU this screen can't take a picture from.)
    for (key, value) in [
        ("GDK_BACKEND", "wayland"),
        ("QT_QPA_PLATFORM", "wayland"),
        ("SDL_VIDEODRIVER", "wayland"),
        ("MOZ_ENABLE_WAYLAND", "1"),
        ("ELECTRON_OZONE_PLATFORM_HINT", "wayland"),
        ("GSK_RENDERER", "cairo"),
        ("LIBGL_ALWAYS_SOFTWARE", "1"),
        // (Their widgets for agents, as Olo's Chrome has at home: Firefox
        // and Qt tell the accessibility bus only when asked to.)
        ("GNOME_ACCESSIBILITY", "1"),
        ("QT_LINUX_ACCESSIBILITY_ALWAYS_ON", "1"),
    ] {
        if std::env::var_os(key).is_none() {
            command.env(key, value);
        }
    }
    command.spawn().with_context(|| format!("couldn't start {}", program[0]))
}

impl Outside {
    fn came(&mut self, came: Came, tell: &channel::Sender<Came>) {
        match came {
            Came::Viewer(stream) => {
                if let Err(e) = self.viewer_came(stream, tell) {
                    eprintln!("a viewer couldn't connect: {e:#}");
                }
            }
            Came::Said(number, said, after) => {
                if let Some(v) = self.viewer.as_mut().filter(|v| v.number == number) {
                    v.heard = Instant::now();
                    self.said(said, after);
                }
            }
            Came::Pasting(clip, after) => {
                if let Some(v) = self.viewer.as_mut().filter(|v| v.ready) {
                    v.say(&Told::Clip(clip), &after);
                }
            }
            Came::Left(number) => {
                if self.viewer.as_ref().is_some_and(|v| v.number == number) {
                    self.viewer_left();
                }
            }
            Came::Made(number, bytes) => {
                if let Some(i) = self.windows.iter().position(|w| w.making == Some(number)) {
                    self.windows[i].making = None;
                    self.windows[i].sent.made();
                    self.tell(i, &bytes, false);
                    self.drawn_since = true;
                }
            }
            Came::Read(number, trees) => self.say(&Told::Trees(number, trees)),
            Came::Ended(status) => {
                self.ended = Some(match status {
                    Ok(s) if s.success() => String::new(),
                    Ok(s) => format!("the program ended: {s}"),
                    Err(e) => format!("the program was lost: {e}"),
                });
            }
        }
    }

    fn viewer_came(&mut self, mut stream: UnixStream, tell: &channel::Sender<Came>) -> anyhow::Result<()> {
        use std::io::Read as _;
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        let mut how = [0];
        // (Only to see whether a session is here: it says nothing.)
        if stream.read(&mut how)? == 0 {
            return Ok(());
        }
        stream.set_read_timeout(None)?;
        match how[0] {
            crate::STANDING => {
                stream.write_all(&serde_json::to_vec(&self.standing())?)?;
                return Ok(());
            }
            crate::CLOSE => {
                // (As the person would: it may ask something first.)
                self.tops().for_each(|top| top.send_close());
                stream.write_all(&[crate::YES])?;
                return Ok(());
            }
            _ => {}
        }
        if self.viewer.is_some() {
            self.viewer_left();
        }
        stream.write_all(&[crate::YES])?;
        self.connections += 1;
        let number = self.connections;
        let (to, bytes) = mpsc::channel::<Vec<u8>>();
        let mut writes = stream.try_clone()?;
        let writer = std::thread::spawn(move || {
            while let Ok(bytes) = bytes.recv() {
                if writes.write_all(&bytes).is_err() {
                    break;
                }
            }
            let _ = writes.shutdown(std::net::Shutdown::Write);
        });
        let (mut reads, tell) = (stream.try_clone()?, tell.clone());
        std::thread::spawn(move || {
            while let Ok(Some((said, after))) = wire::take::<Said>(&mut reads) {
                if tell.send(Came::Said(number, said, after)).is_err() {
                    return;
                }
            }
            let _ = tell.send(Came::Left(number));
        });
        let mut squeeze = zstd::stream::write::Encoder::new(Vec::new(), 6)?;
        squeeze.window_log(23)?;
        let now = Instant::now();
        let mut viewer = Viewer { number, stream, to, writer, squeeze, ready: false, heard: now, going: VecDeque::new(), pace: Pace::new(now) };
        viewer.say(&Told::Hello { version: VERSION, session: self.session.clone() }, &[]);
        self.viewer = Some(viewer);
        Ok(())
    }

    /// Its windows that aren't another's.
    fn tops(&self) -> impl Iterator<Item = &ToplevelSurface> {
        self.windows.iter().filter_map(|w| if let Role::Top(top) = &w.role { Some(top) } else { None }).filter(|top| top.parent().is_none())
    }

    fn standing(&self) -> Standing {
        let shown = self.viewer.as_ref().is_some_and(|v| v.heard.elapsed() < GONE);
        let left = self.viewer.as_ref().map_or(self.left, |v| v.heard);
        Standing { titles: self.tops().map(|top| named(top).0).collect(), shown, left: if shown { 0 } else { left.elapsed().as_secs() } }
    }

    fn viewer_left(&mut self) {
        if let Some(v) = self.viewer.take() {
            self.left = v.heard;
            let _ = v.stream.shutdown(std::net::Shutdown::Both);
        }
        for w in &mut self.windows {
            w.told = None;
        }
        self.passing.clear();
        self.focus(None);
        self.pointer(None);
        (self.asked, self.taken) = (None, None);
    }

    fn say(&mut self, what: &Told) {
        if let Some(v) = self.viewer.as_mut().filter(|v| v.ready) {
            v.say(what, &[]);
        }
    }

    fn window(&self, id: u32) -> Option<&Window> {
        self.windows.iter().find(|w| w.id == id)
    }

    /// The window a surface is in.
    fn of(&self, surface: &WlSurface) -> Option<usize> {
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        self.windows.iter().position(|w| *w.surface() == root)
    }

    fn said(&mut self, said: Said, after: Vec<u8>) {
        let now = Instant::now();
        let time = InputTime::now();
        if matches!(said, Said::Pointer(_) | Said::Key { .. } | Said::Button { .. } | Said::Scroll(_)) {
            self.did = Some(now);
            self.awaits.get_or_insert(now);
            if matches!(said, Said::Scroll(_)) {
                self.scrolled = Some(now);
            }
        }
        match said {
            Said::Hello { version, scale, screen } => {
                if version != VERSION {
                    if let Some(v) = &mut self.viewer {
                        v.say(&Told::Bye(Some(format!("olo-remote speaks version {version}, and olo-outside here {VERSION}: give both computers the same build"))), &[]);
                    }
                    return;
                }
                if let Some(v) = &mut self.viewer {
                    v.ready = true;
                }
                (self.screen, self.scale) = ((screen.0.clamp(1, LARGEST), screen.1.clamp(1, LARGEST)), scale.clamp(0.5, 4.));
                self.scaled();
                self.cursor_said = false;
                self.answered = 0;
                self.input = 0;
                self.drawn_since = false;
                // (All of it again, parents before their own.)
                for i in 0..self.windows.len() {
                    self.introduce(i);
                }
                self.say(&Told::Those);
                (self.moved, self.shows) = (None, 0);
                self.given.clear();
                let caret = self.caret.clone();
                self.say(&Told::Caret(caret, 0));
            }
            Said::Scale(scale) => {
                self.scale = scale.clamp(0.5, 4.);
                self.scaled();
            }
            Said::Keymap(keymap) => {
                if keymap != self.keymap
                    && let Some(keyboard) = self.seat.get_keyboard()
                {
                    if let Err(e) = keyboard.set_keymap_from_string(self, keymap.clone()) {
                        eprintln!("the viewer's keymap wasn't understood: {e}");
                    }
                    self.keymap = keymap;
                }
            }
            Said::Sized { id, size, active, maximized, fullscreen, tiled } => {
                let Some(Role::Top(top)) = self.window(id).map(|w| &w.role) else { return };
                top.with_pending_state(|s| {
                    s.size = (size.0 > 0 && size.1 > 0).then(|| (size.0.min(LARGEST), size.1.min(LARGEST)).into());
                    for (is, on) in [(Is::Activated, active), (Is::Maximized, maximized), (Is::Fullscreen, fullscreen), (Is::TiledLeft, tiled), (Is::TiledRight, tiled), (Is::TiledTop, tiled), (Is::TiledBottom, tiled)] {
                        if on {
                            s.states.set(is);
                        } else {
                            s.states.unset(is);
                        }
                    }
                });
                if top.is_initial_configure_sent() {
                    top.send_pending_configure();
                }
            }
            Said::Placed(id, r) => {
                let Some(Role::Popup(popup, _)) = self.window(id).map(|w| &w.role) else { return };
                // (Made smaller to fit: it's drawn again. Only moved, it
                // needn't know.)
                let resized = popup.with_pending_state(|s| {
                    let other = s.geometry.size != Size::from((r.w, r.h));
                    s.geometry = smithay::utils::Rectangle::new((r.x, r.y).into(), (r.w.clamp(1, LARGEST), r.h.clamp(1, LARGEST)).into());
                    other
                });
                if resized {
                    let _ = popup.send_configure();
                }
            }
            Said::Close(id) => {
                if let Some(Role::Top(top)) = self.window(id).map(|w| &w.role) {
                    top.send_close();
                }
            }
            Said::Dismissed(id) => {
                if let Some(Role::Popup(popup, _)) = self.window(id).map(|w| &w.role) {
                    popup.send_popup_done();
                }
            }
            Said::Focus(id) => self.focus(id),
            Said::Key { number, code, down, again } => {
                self.input = number;
                if down {
                    self.given.push_back((number, now));
                }
                let Some(keyboard) = self.seat.get_keyboard() else { return };
                let code = Keycode::new(code.saturating_add(8));
                let held = keyboard.pressed_keys().contains(&code);
                if (again || !down) && !held {
                    return;
                }
                for state in if again { &[KeyState::Released, KeyState::Pressed][..] } else if down { &[KeyState::Pressed] } else { &[KeyState::Released] } {
                    keyboard.input::<(), _>(self, code, *state, SERIAL_COUNTER.next_serial(), time, |_, _, _| FilterResult::Forward);
                }
            }
            Said::Modifiers { held, latched, locked, group } => {
                if let Some(keyboard) = self.seat.get_keyboard() {
                    keyboard.with_xkb_state(self, |mut xkb| xkb.set_modifier_mask(held, latched, locked, group));
                }
            }
            Said::Pointer(at) => self.pointer(at),
            Said::Button { number, code, down } => {
                self.input = number;
                let Some(pointer) = self.seat.get_pointer() else { return };
                let state = if down { ButtonState::Pressed } else { ButtonState::Released };
                pointer.button(self, &ButtonEvent { serial: SERIAL_COUNTER.next_serial(), time, button: code, state });
                pointer.frame(self);
            }
            Said::Scroll(s) => {
                let Some(pointer) = self.seat.get_pointer() else { return };
                let mut frame = AxisFrame::new(time);
                if let Some(source) = s.source {
                    frame = frame.source(match source {
                        0 => AxisSource::Wheel,
                        1 => AxisSource::Finger,
                        3 => AxisSource::WheelTilt,
                        _ => AxisSource::Continuous,
                    });
                }
                for (axis, by, notches, stopped) in [(Axis::Horizontal, s.by.0, s.notches.0, s.stopped.0), (Axis::Vertical, s.by.1, s.notches.1, s.stopped.1)] {
                    if by != 0. {
                        frame = frame.value(axis, by);
                    }
                    if notches != 0 {
                        frame = frame.v120(axis, notches);
                    }
                    if stopped {
                        frame = frame.stop(axis);
                    }
                }
                pointer.axis(self, frame);
                pointer.frame(self);
            }
            Said::Took(number) => {
                if let Some(v) = &mut self.viewer {
                    v.took(number);
                }
            }
            Said::Here => self.say(&Told::Here),
            Said::Clip(clip) => self.clip(clip, after),
            Said::Trees(number) => self.read_trees(number),
        }
    }

    /// Reads what each window shows, from its program's accessibility (a
    /// few calls to it for each widget: beside all this), and tells the
    /// viewer. Each of its program's frames there goes to the window here
    /// of its title.
    fn read_trees(&mut self, number: u64) {
        use smithay::reexports::wayland_server::Resource as _;
        let windows: Vec<(u32, String, i32)> = self
            .windows
            .iter()
            .filter_map(|w| {
                let Role::Top(top) = &w.role else { return None };
                let pid = top.wl_surface().client()?.get_credentials(&self.display).ok()?.pid;
                Some((w.id, named(top).0, pid))
            })
            .collect();
        let tell = self.tell.clone();
        let read = move || {
            let mut frames: HashMap<i32, Vec<olo_kit::commands::WindowTree>> = HashMap::new();
            let mut trees = Vec::new();
            for (id, title, pid) in &windows {
                let theirs = frames.entry(*pid).or_insert_with(|| u32::try_from(*pid).ok().and_then(olo_kit::atspi::trees).unwrap_or_default());
                let mine = windows.iter().filter(|w| w.2 == *pid).count();
                // (By its title; else the one frame of a program with one window.)
                let at = theirs.iter().position(|t| t.title == *title).or((mine == 1 && theirs.len() == 1).then_some(0));
                if let Some(at) = at {
                    trees.push((*id, theirs.remove(at)));
                }
            }
            let _ = tell.send(Came::Read(number, trees));
        };
        if let Err(e) = std::thread::Builder::new().name("trees".into()).spawn(read) {
            eprintln!("what the windows show couldn't be read: {e}");
        }
    }

    fn clip(&mut self, clip: Clip, after: Vec<u8>) {
        if matches!(clip, Clip::Holds(_)) {
            self.passing.changed();
        }
        match clip {
            Clip::Holds(types) if types.is_empty() => {
                // (Not what a program here copied.)
                if current_data_device_selection_userdata(&self.seat).is_some() {
                    clear_data_device_selection(&self.display, &self.seat);
                }
            }
            Clip::Holds(types) => set_data_device_selection(&self.display, &self.seat, types, ()),
            Clip::Wants(number, mime) => {
                let from = olo_remote_clip::pipe().ok().and_then(|(from, to)| request_data_device_client_selection(&self.seat, mime, to).ok().map(|()| from));
                match from {
                    Some(from) => self.passing.give(number, from),
                    None => self.passing.refuse(number),
                }
            }
            Clip::Piece { number, last } => self.passing.piece(number, last, after),
            Clip::Took { number, more } => self.passing.took(number, more),
        }
    }

    fn focus(&mut self, id: Option<u32>) {
        let Some(keyboard) = self.seat.get_keyboard() else { return };
        let to = id.and_then(|id| self.window(id)).map(|w| w.surface().clone());
        if to.is_none() {
            // (Let go of elsewhere.)
            for code in keyboard.pressed_keys() {
                keyboard.input::<(), _>(self, code, KeyState::Released, SERIAL_COUNTER.next_serial(), InputTime::now(), |_, _, _| FilterResult::Forward);
            }
        }
        keyboard.set_focus(self, to, SERIAL_COUNTER.next_serial());
    }

    fn pointer(&mut self, at: Option<(u32, f64, f64)>) {
        let Some(pointer) = self.seat.get_pointer() else { return };
        let under = at.and_then(|(id, x, y)| {
            let w = self.window(id)?;
            // (The front one that takes it.)
            w.parts.iter().rev().find_map(|part| {
                let (px, py) = (x - f64::from(part.at.0), y - f64::from(part.at.1));
                if px < 0. || py < 0. || px >= f64::from(part.size.0) || py >= f64::from(part.size.1) {
                    return None;
                }
                let surface = w.surface().id().eq(&part.surface).then(|| w.surface().clone()).or_else(|| surface_of(w.surface(), &part.surface))?;
                let takes = with_states(&surface, |s| s.cached_state.get::<SurfaceAttributes>().current().input_region.as_ref().is_none_or(|r| r.contains((px as i32, py as i32))));
                takes.then(|| (surface, Point::<f64, Logical>::from((f64::from(part.at.0), f64::from(part.at.1)))))
            })
        });
        // (While a button is held, the window it was pressed in hears it.)
        let location = at.map_or((-1e6, -1e6), |(_, x, y)| (x, y)).into();
        pointer.motion(self, under, &MotionEvent { location, serial: SERIAL_COUNTER.next_serial(), time: InputTime::now() });
        pointer.frame(self);
    }

    /// The viewer's scale or screen is another.
    fn scaled(&mut self) {
        let size = ((f64::from(self.screen.0) * self.scale).round() as i32, (f64::from(self.screen.1) * self.scale).round() as i32);
        let mode = Mode { size: size.into(), refresh: 60_000 };
        self.output.change_current_state(Some(mode), Some(Transform::Normal), Some(Scale::Fractional(self.scale)), Some((0, 0).into()));
        self.output.set_preferred(mode);
        let mut all = Vec::new();
        for w in &self.windows {
            with_surface_tree_upward(w.surface(), (), |_, _, ()| TraversalAction::DoChildren(()), |s, _, ()| all.push(s.clone()), |_, _, ()| true);
        }
        for surface in &all {
            self.tell_scale(surface);
        }
        for i in 0..self.windows.len() {
            self.lay_out(i);
        }
    }

    fn tell_scale(&self, surface: &WlSurface) {
        with_states(surface, |states| {
            send_surface_state(surface, states, self.scale.ceil() as i32, Transform::Normal);
            with_fractional_scale(states, |f| f.set_preferred_scale(self.scale));
        });
    }

    /// Says a window's there, if it is.
    fn introduce(&mut self, i: usize) {
        let w = &mut self.windows[i];
        w.told = None;
        (w.dirty, w.sent, w.making) = (true, Sent::default(), None);
        if w.shown {
            self.say_window(i);
        }
    }

    fn say_window(&mut self, i: usize) {
        if !self.viewer.as_ref().is_some_and(|v| v.ready) {
            return;
        }
        let w = &self.windows[i];
        let id = w.id;
        let of = |surface: Option<WlSurface>| surface.and_then(|s| self.windows.iter().find(|w| *w.surface() == s)).map(|w| w.id);
        match &w.role {
            Role::Top(top) => {
                let (title, app_id) = named(top);
                let (least, most) = with_states(top.wl_surface(), |s| {
                    let mut its = s.cached_state.get::<SurfaceCachedState>();
                    let its = its.current();
                    ((its.min_size.w, its.min_size.h), (its.max_size.w, its.max_size.h))
                });
                let now = Top { title, app_id, parent: of(top.parent()), least, most, framed: w.framed };
                if w.told.as_ref() != Some(&now) {
                    self.windows[i].told = Some(now.clone());
                    self.say(&Told::Window(id, now));
                }
            }
            Role::Popup(popup, grabs) => {
                if w.told.is_none()
                    && let Some(parent) = of(popup.get_parent_surface())
                {
                    let place = placed(parent, &popup.with_pending_state(|s| s.positioner), *grabs);
                    self.windows[i].told = Some(Top::default());
                    self.say(&Told::Popup(id, place));
                }
            }
        }
    }

    /// Where each surface of a window is, and what of its picture that changes.
    // (An id's hash is of what never changes in it.)
    #[allow(clippy::mutable_key_type)]
    fn lay_out(&mut self, i: usize) {
        let contents = &self.contents;
        let root = self.windows[i].surface().clone();
        let mut parts = Vec::new();
        let at = |states: &smithay::wayland::compositor::SurfaceData, from: (i32, i32)| {
            if !states.cached_state.has::<SubsurfaceCachedState>() {
                return from;
            }
            let by = states.cached_state.get::<SubsurfaceCachedState>().current().location;
            (from.0 + by.x, from.1 + by.y)
        };
        with_surface_tree_upward(
            &root,
            (0, 0),
            |s, states, from| if contents.contains_key(&s.id()) { TraversalAction::DoChildren(at(states, *from)) } else { TraversalAction::SkipChildren },
            |s, states, from| {
                if let Some(c) = contents.get(&s.id()) {
                    parts.push(Part { surface: s.id(), at: at(states, *from), size: c.size });
                }
            },
            |_, _, _| true,
        );
        let size = contents.get(&root.id()).map_or((0, 0), |c| c.size);
        let pixels = self.in_pixels(size);
        let w = &mut self.windows[i];
        if w.parts != parts || w.size != size || (w.picture.w, w.picture.h) != pixels {
            // (Firefox moves what's in its frame before it changes that.)
            let main = |parts: &[Part]| parts.iter().filter(|p| p.surface != root.id()).max_by_key(|p| p.size.0 * p.size.1).map(|p| p.at);
            if !w.framed && main(&w.parts) != main(&parts) {
                w.reframes.get_or_insert_with(Instant::now);
            }
            (w.parts, w.size, w.dirty, w.given) = (parts, size, true, Instant::now());
            w.changed = Rect::new(0, 0, pixels.0, pixels.1);
        }
    }

    fn in_pixels(&self, (w, h): (i32, i32)) -> (i32, i32) {
        let side = |v: i32| ((f64::from(v) * self.scale).round() as i32).clamp(0, LARGEST);
        (side(w), side(h))
    }

    /// Puts together the part of a window's picture that changed.
    fn draw(&mut self, i: usize) {
        let scale = self.scale;
        let pixels = self.in_pixels(self.windows[i].size);
        let w = &mut self.windows[i];
        if (w.picture.w, w.picture.h) != pixels {
            w.picture = Picture::new(pixels.0, pixels.1);
            w.changed = w.picture.bounds();
        }
        let area = w.changed.within(&w.picture.bounds());
        for y in area.y..area.y + area.h {
            w.picture.row_mut(y, area.x, area.w).fill(0);
        }
        for part in &w.parts {
            let Some(c) = self.contents.get(&part.surface) else { continue };
            let px = |v: i32| (f64::from(v) * scale).round() as i32;
            let (x, y) = (px(part.at.0), px(part.at.1));
            let its = Rect::new(x, y, px(part.at.0 + part.size.0) - x, px(part.at.1 + part.size.1) - y);
            let on = its.within(&area);
            let from = c.crop.unwrap_or(c.pixels.bounds());
            if on.is_empty() || from.is_empty() {
                continue;
            }
            let exact = (from.w, from.h) == (its.w, its.h) || (c.crop.is_none() && (from.w - its.w).abs() <= 1 && (from.h - its.h).abs() <= 1);
            for row in on.y..on.y + on.h {
                let to = w.picture.row_mut(row, on.x, on.w);
                if exact {
                    // (A side may be a pixel short: how it was rounded.)
                    let n = on.w.min(from.w - (on.x - its.x));
                    if row - its.y >= from.h || n <= 0 {
                        continue;
                    }
                    let source = c.pixels.row(from.y + row - its.y, from.x + on.x - its.x, n);
                    if c.opaque {
                        to[..n as usize].copy_from_slice(source);
                    } else {
                        to.iter_mut().zip(source).for_each(|(to, from)| *to = over(*from, *to));
                    }
                } else {
                    for (n, to) in to.iter_mut().enumerate() {
                        let at = |v: i32, side: i32, of: i32| ((f64::from(v) + 0.5) * f64::from(of) / f64::from(side) - 0.5).clamp(0., f64::from(of - 1));
                        let p = between(&c.pixels, &from, at(on.x + n as i32 - its.x, its.w, from.w), at(row - its.y, its.h, from.h));
                        *to = over(p, *to);
                    }
                }
            }
        }
    }

    /// What's due now: pictures, the programs' turns to draw, answers. How
    /// long until something is again.
    fn turn(&mut self) -> Option<Duration> {
        let now = Instant::now();
        let mut due: Option<Instant> = None;
        let mut wake = |at: Instant| due = Some(due.map_or(at, |d| d.min(at)));
        self.see_caret(now);
        let mut drawn = false;
        for i in 0..self.windows.len() {
            if !self.windows[i].shown {
                continue;
            }
            if self.windows[i].dirty {
                self.say_window(i);
            }
            let id = self.windows[i].id;
            // (All this is for a window with something in it that moves by
            // itself, not by the wheel.)
            let moves = self.scrolled.is_none_or(|t| now - t > BUSY) && self.windows[i].sent.moves(now);
            let busy = moves && self.did.is_some_and(|t| now - t < BUSY);
            let room = self.windows[i].told.is_some() && self.windows[i].making.is_none() && self.viewer.as_ref().is_some_and(|v| v.has_room(id, moves));
            let steps = self.windows[i].steps(now);
            if let Some(at) = steps {
                wake(at);
            }
            if busy && self.windows[i].dirty && steps.is_none() {
                drawn |= self.send_ahead(i, now);
            }
            let first = self.awaits.map(|t| t + FIRST).filter(|at| *at > now && moves);
            if let Some(at) = first {
                wake(at);
            }
            if room && self.windows[i].dirty && steps.is_none() && first.is_none() {
                self.awaits = None;
                self.send(i, now);
                drawn = true;
            }
            // (Its turn to draw again: as the last was sent, and no sooner;
            // but what the person did may show at any time.)
            let w = &mut self.windows[i];
            if (busy || room && (!w.dirty || steps.is_some())) && !w.callbacks.is_empty() {
                let at = w.called + FRAME;
                if at <= now {
                    w.called = now;
                    let time = self.began.elapsed().as_millis() as u32;
                    w.callbacks.drain(..).for_each(|c| c.done(time));
                } else {
                    wake(at);
                }
            }
        }
        // What went roughly, better, a piece of each window in turn.
        loop {
            let mut went = false;
            for i in 0..self.windows.len() {
                let Some(v) = self.viewer.as_ref().filter(|v| v.ready) else { break };
                let full = v.line() >= v.pace.spare();
                let w = &mut self.windows[i];
                if full || !w.shown || w.told.is_none() || w.dirty || w.making.is_some() {
                    continue;
                }
                match w.sent.due() {
                    Some(at) if at > now => wake(at),
                    Some(at) if now.elapsed() > LONG => wake(at),
                    Some(_) => {
                        if let Some((bytes, more)) = w.sent.sharpen(&w.picture, now) {
                            self.tell(i, &bytes, more);
                            went = true;
                        }
                    }
                    None => {}
                }
            }
            if !went {
                break;
            }
        }
        self.say_cursor();
        if let Some(by) = self.say_caret(now, drawn) {
            wake(by);
        }
        // Whether the program has taken the input so far: it answers a ping
        // when it has, and what came of it is drawn soon after.
        if let Some((number, by)) = self.taken {
            let late = by + SENT;
            let drawing = self.windows.iter().any(|w| w.shown && (w.dirty || w.making.is_some()));
            if drawing && now < late {
                wake(late);
            }
            if !drawing && (self.drawn_since || by <= now) {
                self.taken = None;
                self.answered = number;
                self.say(&Told::Answered(number));
            } else if !drawing {
                wake(by);
            }
        }
        if self.input > self.answered && self.asked.is_none() && self.taken.is_none() && self.viewer.is_some() {
            let focus = self.seat.get_keyboard().and_then(|k| k.current_focus()).and_then(|s| self.of(&s));
            let client = focus.or((!self.windows.is_empty()).then_some(0)).map(|i| self.windows[i].client());
            let number = self.input;
            match client.map(|c| c.send_ping(SERIAL_COUNTER.next_serial())) {
                Some(Ok(())) => self.asked = Some(number),
                _ => {
                    self.taken = Some((number, now + DRAWS));
                    wake(now + DRAWS);
                }
            }
        }
        if let Some(v) = &self.viewer {
            if v.heard.elapsed() > GONE {
                self.viewer_left();
            } else {
                wake(v.heard + GONE);
            }
        }
        due.map(|at| at.saturating_duration_since(now))
    }

    /// Sends what changed of a window's picture.
    fn send(&mut self, i: usize, now: Instant) {
        self.draw(i);
        let w = &mut self.windows[i];
        let changed = std::mem::take(&mut w.changed);
        (w.dirty, w.reframes) = (false, None);
        let looks = w.looks();
        let others = looks != w.drawn;
        w.drawn = looks;
        // (A window may look as it did, at a size it was asked to take.)
        let bytes = match w.sent.change(&w.picture, &changed, now) {
            // (What comes of the person's input needn't wait for it.)
            Some(making) if making.may_wait() && !others => {
                self.made += 1;
                w.making = Some(self.made);
                let (number, tell) = (self.made, self.tell.clone());
                std::thread::spawn(move || {
                    let _ = tell.send(Came::Made(number, making.make()));
                });
                return;
            }
            Some(making) => making.make(),
            None if others => pixels::nothing(),
            None => return,
        };
        w.sent.made();
        self.tell(i, &bytes, false);
        self.drawn_since = true;
    }

    /// Sends what is small and new beside what moves, if there's some.
    fn send_ahead(&mut self, i: usize, now: Instant) -> bool {
        let w = &mut self.windows[i];
        if !w.fresh || w.told.is_none() || w.looks() != w.drawn || !self.viewer.as_ref().is_some_and(|v| v.ready) {
            return false;
        }
        w.fresh = false;
        self.draw(i);
        let w = &mut self.windows[i];
        let Some(bytes) = w.sent.ahead(&w.picture, &w.changed, now) else { return false };
        self.tell(i, &bytes, false);
        self.drawn_since = true;
        self.awaits = None;
        true
    }

    fn tell(&mut self, i: usize, changes: &[u8], more: bool) {
        self.pictures += 1;
        let w = &self.windows[i];
        let Looks { size, inner, input, asked } = w.drawn.clone();
        let frame = Frame { id: w.id, number: self.pictures, pixels: (w.picture.w, w.picture.h), size, inner, asked, input, more };
        let id = w.id;
        if let Some(v) = &mut self.viewer {
            let bytes = v.say(&Told::Frame(frame), changes);
            v.sent(self.pictures, id, bytes, !more);
        }
    }

    fn say_cursor(&mut self) {
        if self.cursor_said || !self.viewer.as_ref().is_some_and(|v| v.ready) {
            return;
        }
        self.cursor_said = true;
        let (cursor, picture) = match &self.cursor {
            CursorImageStatus::Hidden => (Cursor::Hidden, Vec::new()),
            CursorImageStatus::Named(icon) => (Cursor::Shape(shape(icon.name())), Vec::new()),
            CursorImageStatus::Surface(surface) => {
                let Some(c) = self.contents.get(&surface.id()).filter(|c| c.pixels.w > 0 && c.pixels.w <= 512 && c.pixels.h <= 512) else { return };
                let scale = (c.pixels.w / c.size.0.max(1)).max(1);
                let hot = with_states(surface, |s| s.data_map.get::<CursorImageSurfaceData>().map(|d| d.lock().unwrap().hotspot).unwrap_or_default());
                let bytes = c.pixels.px.iter().flat_map(|p| p.to_le_bytes()).collect();
                (Cursor::Picture { size: (c.pixels.w, c.pixels.h), hot: (hot.x, hot.y), scale }, bytes)
            }
        };
        if let Some(v) = &mut self.viewer {
            v.say(&Told::Cursor(cursor), &picture);
        }
    }

    /// Where the caret is, where a field says so and what's typed in it
    /// shows. A letter moves it, so one that moved tells which letters the
    /// next picture has.
    fn see_caret(&mut self, now: Instant) {
        let caret = self.seat.text_input().active_state().and_then(|field| {
            let hidden = field.content_type.is_some_and(|(hint, purpose)| {
                hint.intersects(ContentHint::HiddenText | ContentHint::SensitiveData) || matches!(purpose, ContentPurpose::Password | ContentPurpose::Pin | ContentPurpose::Terminal)
            });
            let r = field.cursor_rectangle.filter(|_| !hidden)?;
            let w = &self.windows[self.of(&field.surface)?];
            let at = w.parts.iter().find(|p| p.surface == field.surface.id())?.at;
            Some((w.id, Rect::new(r.loc.x + at.0, r.loc.y + at.1, r.size.w, r.size.h), field.surrounding_text.map(|t| (t.0, t.1 as usize))))
        });
        let (caret, typed) = match caret {
            None => (None, false),
            Some((id, at, text)) => {
                let last = self.field.take().filter(|f| f.id == id);
                let stood = last.as_ref().is_some_and(|f| f.at == at);
                // (Where the text is known, a letter's in when it's in it.)
                let typed = last.as_ref().is_some_and(|f| if text.is_some() { f.text != text } else { !stood });
                let from = last.filter(|_| stood).and_then(|f| f.from).or(text.as_ref().map(|t| t.1));
                let past = text.as_ref().zip(from).and_then(|((text, to), from)| text.get(from..*to)).filter(|p| p.chars().count() <= 16 && !p.chars().any(char::is_control)).unwrap_or_default().to_owned();
                self.field = Some(Field { id, at, text, from });
                (Some(Caret { id, at, past }), typed)
            }
        };
        let last = self.moved.as_ref().map_or(&self.caret, |m| &m.0);
        if caret != *last || typed {
            let (by, since) = self.moved.as_ref().map_or((self.shows, now), |m| (m.1, m.2));
            // (One given this moment can't have moved it; the oldest did,
            // if none else.)
            let new = self.given.iter().rev().find(|g| now - g.1 >= Duration::from_millis(1)).or(self.given.front()).filter(|_| typed);
            self.moved = Some((caret, new.map_or(by, |g| g.0.max(by)), since));
        }
    }

    /// Says the caret moved, with the picture that shows it; or soon, if
    /// none comes. When it's due.
    fn say_caret(&mut self, now: Instant, drawn: bool) -> Option<Instant> {
        if let Some((caret, by, since)) = self.moved.take() {
            if !drawn && now < since + DRAWS {
                self.moved = Some((caret, by, since));
                return Some(since + DRAWS);
            }
            (self.caret, self.shows) = (caret, by);
        } else {
            // (A key that was taken and moved nothing.)
            let by = self.given.iter().rev().find(|g| g.0 <= self.answered && now >= g.1 + STILL).map(|g| g.0);
            let Some(by) = by else { return self.given.front().filter(|g| g.0 <= self.answered).map(|g| g.1 + STILL) };
            self.shows = by;
        }
        self.given.retain(|g| g.0 > self.shows);
        let (caret, shows) = (self.caret.clone(), self.shows);
        self.say(&Told::Caret(caret, shows));
        None
    }

    /// Takes what a surface was given to show. Where it's another, in its pixels.
    fn take(&mut self, surface: &WlSurface) -> Option<Rect> {
        let (buffer, damage, scale, viewport) = with_states(surface, |s| {
            let viewport = *s.cached_state.get::<ViewportCachedState>().current();
            let mut its = s.cached_state.get::<SurfaceAttributes>();
            let its = its.current();
            (its.buffer.take(), std::mem::take(&mut its.damage), its.buffer_scale.max(1), viewport)
        });
        let id = surface.id();
        let mut changed = None;
        match buffer {
            Some(BufferAssignment::Removed) => {
                self.contents.remove(&id);
                return Some(Rect::default());
            }
            Some(BufferAssignment::NewBuffer(buffer)) => {
                let c = self.contents.entry(id.clone()).or_default();
                changed = Some(read(&buffer, c, &damage, scale, &viewport));
                buffer.release();
            }
            None => {}
        }
        let c = self.contents.get_mut(&id)?;
        let whole = (c.pixels.w / scale, c.pixels.h / scale);
        let size = viewport.size().map_or(whole, |s| (s.w, s.h));
        c.size = (size.0.clamp(0, LARGEST), size.1.clamp(0, LARGEST));
        c.crop = viewport.src.map(|r| {
            let px = |v: f64| (v * f64::from(scale)).round() as i32;
            Rect::new(px(r.loc.x), px(r.loc.y), px(r.size.w), px(r.size.h)).within(&c.pixels.bounds())
        });
        changed
    }

    fn gone(&mut self, surface: &WlSurface) {
        if let Some(i) = self.windows.iter().position(|w| w.surface() == surface) {
            let w = self.windows.remove(i);
            if w.told.is_some() {
                self.say(&Told::Closed(w.id));
            }
        }
    }

    fn opened(&mut self, role: Role) {
        let id = self.next;
        self.next += 1;
        let now = Instant::now();
        self.windows.push(Window {
            id,
            role,
            framed: false,
            shown: false,
            told: None,
            picture: Picture::default(),
            sent: Sent::default(),
            making: None,
            drawn: Default::default(),
            given: now,
            reframes: None,
            changed: Rect::default(),
            dirty: false,
            size: (0, 0),
            parts: Vec::new(),
            callbacks: Vec::new(),
            called: now - FRAME,
            fresh: true,
        });
    }

    fn ask(&mut self, surface: &WlSurface, ask: Ask) {
        if let Some(i) = self.of(surface) {
            let id = self.windows[i].id;
            self.say(&Told::Ask(id, ask));
        }
    }

    fn frame(&mut self, surface: &WlSurface, framed: bool) {
        if let Some(i) = self.of(surface) {
            self.windows[i].framed = framed;
            if self.windows[i].shown {
                self.say_window(i);
            }
        }
    }
}

/// A window's title and its program's name for itself.
fn named(top: &ToplevelSurface) -> (String, String) {
    with_states(top.wl_surface(), |s| {
        let its = s.data_map.get::<XdgToplevelSurfaceData>().map(|d| d.lock().unwrap());
        its.map_or_else(Default::default, |d| (d.title.clone().unwrap_or_default(), d.app_id.clone().unwrap_or_default()))
    })
}

/// The surface of `root`'s tree with this id.
fn surface_of(root: &WlSurface, id: &ObjectId) -> Option<WlSurface> {
    let mut found = None;
    with_surface_tree_upward(
        root,
        (),
        |_, _, ()| TraversalAction::DoChildren(()),
        |s, _, ()| {
            if s.id() == *id {
                found = Some(s.clone());
            }
        },
        |_, _, ()| true,
    );
    found
}

fn placed(parent: u32, p: &PositionerState, grabs: bool) -> Popup {
    let a = p.anchor_rect;
    Popup {
        parent,
        size: (p.rect_size.w, p.rect_size.h),
        anchor: Rect::new(a.loc.x, a.loc.y, a.size.w, a.size.h),
        edge: p.anchor_edges.into(),
        gravity: p.gravity.into(),
        adjust: p.constraint_adjustment.bits(),
        offset: (p.offset.x, p.offset.y),
        grabs,
    }
}

/// Copies what changed of a buffer. Where.
fn read(buffer: &WlBuffer, to: &mut Content, damage: &[Damage], scale: i32, viewport: &ViewportCachedState) -> Rect {
    if let Ok(pixel) = get_single_pixel_buffer(buffer) {
        let [r, g, b, a] = pixel.rgba8888();
        (to.pixels, to.opaque) = (Picture { w: 1, h: 1, px: vec![u32::from_be_bytes([a, r, g, b])] }, a == 255);
        return to.pixels.bounds();
    }
    let read = with_buffer_contents(buffer, |from, len, its| {
        let (w, h, stride) = (its.width, its.height, its.stride);
        let end = i64::from(its.offset) + i64::from(stride) * i64::from(h);
        if w <= 0 || h <= 0 || w > LARGEST || h > LARGEST || its.offset < 0 || i64::from(stride) < i64::from(w) * 4 || end > len as i64 {
            return Rect::default();
        }
        let anew = (to.pixels.w, to.pixels.h) != (w, h);
        if anew {
            to.pixels = Picture::new(w, h);
        }
        to.opaque = its.format == wl_shm::Format::Xrgb8888;
        let all = to.pixels.bounds();
        let mut changed = Rect::default();
        for d in damage {
            let r = match d {
                Damage::Buffer(r) => Rect::new(r.loc.x, r.loc.y, r.size.w, r.size.h),
                // (In points: cropped or drawn larger, all of it is as good.)
                Damage::Surface(_) if viewport.src.is_some() || viewport.dst.is_some() => all,
                Damage::Surface(r) => Rect::new(r.loc.x.saturating_mul(scale), r.loc.y.saturating_mul(scale), r.size.w.saturating_mul(scale), r.size.h.saturating_mul(scale)),
            };
            changed = changed.with(&r.within(&all));
        }
        let changed = if anew { all } else { changed };
        for y in changed.y..changed.y + changed.h {
            let row = to.pixels.row_mut(y, changed.x, changed.w);
            let at = its.offset as usize + y as usize * stride as usize + changed.x as usize * 4;
            // SAFETY: inside the pool, as checked above. The program may
            // write there meanwhile: it's copied as bytes, whatever they are.
            unsafe { std::ptr::copy_nonoverlapping(from.add(at), row.as_mut_ptr().cast::<u8>(), row.len() * 4) };
            if to.opaque {
                row.iter_mut().for_each(|p| *p |= 0xff00_0000);
            }
        }
        changed
    });
    read.unwrap_or_default()
}

/// A premultiplied pixel over another.
fn over(p: u32, on: u32) -> u32 {
    let a = p >> 24;
    if a == 255 || on == 0 {
        return p;
    }
    if p == 0 {
        return on;
    }
    let keep = 255 - a;
    let two = |v: u32| {
        let t = v * keep + 0x0080_0080;
        ((t + ((t >> 8) & 0x00ff_00ff)) >> 8) & 0x00ff_00ff
    };
    p.wrapping_add(two(on & 0x00ff_00ff) | two((on >> 8) & 0x00ff_00ff) << 8)
}

/// The colour between four pixels.
fn between(p: &Picture, r: &Rect, x: f64, y: f64) -> u32 {
    let (x0, y0) = (x as i32, y as i32);
    let (fx, fy) = (((x - f64::from(x0)) * 256.) as u32, ((y - f64::from(y0)) * 256.) as u32);
    let at = |x: i32, y: i32| p.row(r.y + y.min(r.h - 1), r.x + x.min(r.w - 1), 1)[0];
    let (a, b, c, d) = (at(x0, y0), at(x0 + 1, y0), at(x0, y0 + 1), at(x0 + 1, y0 + 1));
    (0..4).fold(0, |out, i| {
        let v = |p: u32| p >> (i * 8) & 255;
        let (top, low) = (v(a) * (256 - fx) + v(b) * fx, v(c) * (256 - fx) + v(d) * fx);
        out | ((top * (256 - fy) + low * fy + 0x8000) >> 16) << (i * 8)
    })
}

/// `wp_cursor_shape_device_v1`'s number for a cursor's CSS name.
fn shape(name: &str) -> u32 {
    const NAMES: [&str; 34] = [
        "default", "context-menu", "help", "pointer", "progress", "wait", "cell", "crosshair", "text", "vertical-text", "alias", "copy", "move", "no-drop", "not-allowed", "grab", "grabbing", "e-resize", "n-resize",
        "ne-resize", "nw-resize", "s-resize", "se-resize", "sw-resize", "w-resize", "ew-resize", "ns-resize", "nesw-resize", "nwse-resize", "col-resize", "row-resize", "all-scroll", "zoom-in", "zoom-out",
    ];
    NAMES.iter().position(|n| *n == name).map_or(1, |i| i as u32 + 1)
}

impl CompositorHandler for Outside {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor
    }
    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client.get_data::<Its>().expect("every program came with it").compositor
    }
    fn new_surface(&mut self, surface: &WlSurface) {
        self.tell_scale(surface);
    }
    fn commit(&mut self, surface: &WlSurface) {
        let changed = self.take(surface);
        let callbacks = with_states(surface, |s| std::mem::take(&mut s.cached_state.get::<SurfaceAttributes>().current().frame_callbacks));
        let Some(i) = self.of(surface) else {
            if matches!(&self.cursor, CursorImageStatus::Surface(s) if s == surface) && changed.is_some() {
                self.cursor_said = false;
            }
            let time = self.began.elapsed().as_millis() as u32;
            callbacks.into_iter().for_each(|c| c.done(time));
            return;
        };
        self.windows[i].callbacks.extend(callbacks);
        let root = self.windows[i].surface().clone();
        // The first commit asks for a size: the program's own choice, until
        // the viewer's desktop says another.
        match &self.windows[i].role {
            Role::Top(top) if !top.is_initial_configure_sent() => {
                let screen = self.screen;
                top.with_pending_state(|s| {
                    s.states.set(Is::Activated);
                    s.bounds = Some(screen.into());
                });
                top.send_configure();
            }
            Role::Popup(popup, _) if !popup.is_initial_configure_sent() => {
                let _ = popup.send_configure();
            }
            _ => {}
        }
        self.lay_out(i);
        let there = self.contents.get(&root.id()).is_some_and(|c| c.size.0 > 0 && c.size.1 > 0);
        // (Told sooner, Firefox opens at its least size.)
        if there {
            self.output.enter(surface);
        }
        let w = &mut self.windows[i];
        if w.shown != there {
            w.shown = there;
            let (id, told) = (w.id, w.told.is_some());
            if there {
                self.introduce(i);
            } else if told {
                w.told = None;
                self.say(&Told::Hidden(id));
            }
        } else if there
            && let Some(r) = changed.filter(|r| !r.is_empty())
            && let Some(part) = w.parts.iter().find(|p| p.surface == surface.id())
            && let Some(c) = self.contents.get(&part.surface)
        {
            let from = c.crop.unwrap_or(c.pixels.bounds());
            let side = |v: i32, off: i32, of: i32, at: i32, long: i32, up: bool| {
                let v = (f64::from(at) + f64::from(v - off) * f64::from(long) / f64::from(of.max(1))) * self.scale;
                if up { v.ceil() as i32 + 1 } else { v.floor() as i32 - 1 }
            };
            let (x, y) = (side(r.x, from.x, from.w, part.at.0, part.size.0, false), side(r.y, from.y, from.h, part.at.1, part.size.1, false));
            let (right, low) = (side(r.x + r.w, from.x, from.w, part.at.0, part.size.0, true), side(r.y + r.h, from.y, from.h, part.at.1, part.size.1, true));
            w.changed = w.changed.with(&Rect::new(x, y, right - x, low - y));
            w.fresh = true;
            (w.dirty, w.given) = (true, Instant::now());
        } else if there {
            // (Its least size may be another.)
            self.say_window(i);
        }
    }
    fn destroyed(&mut self, surface: &WlSurface) {
        self.contents.remove(&surface.id());
        if matches!(&self.cursor, CursorImageStatus::Surface(s) if s == surface) {
            self.cursor = CursorImageStatus::default_named();
            self.cursor_said = false;
        }
    }
}

impl XdgShellHandler for Outside {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg
    }
    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        self.opened(Role::Top(surface));
    }
    fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        surface.with_pending_state(|s| s.geometry = positioner.get_geometry());
        self.opened(Role::Popup(surface, false));
    }
    fn grab(&mut self, surface: PopupSurface, _: WlSeat, _: Serial) {
        if let Some(i) = self.of(surface.wl_surface())
            && let Role::Popup(_, grabs) = &mut self.windows[i].role
        {
            *grabs = true;
        }
    }
    fn reposition_request(&mut self, surface: PopupSurface, positioner: PositionerState, token: u32) {
        surface.with_pending_state(|s| {
            s.geometry = positioner.get_geometry();
            s.positioner = positioner;
        });
        surface.send_repositioned(token);
        let parent = surface.get_parent_surface().and_then(|s| self.of(&s)).map(|i| self.windows[i].id);
        if let (Some(i), Some(parent)) = (self.of(surface.wl_surface()), parent)
            && self.windows[i].told.is_some()
        {
            let id = self.windows[i].id;
            self.say(&Told::Moved(id, placed(parent, &positioner, false)));
        }
    }
    fn client_pong(&mut self, _: ShellClient) {
        if let Some(number) = self.asked.take() {
            self.drawn_since = false;
            self.taken = Some((number, Instant::now() + DRAWS));
        }
    }
    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        // (Asked of one that has gone, the next is asked.)
        self.asked = None;
        self.gone(surface.wl_surface());
    }
    fn popup_destroyed(&mut self, surface: PopupSurface) {
        self.gone(surface.wl_surface());
    }
    fn title_changed(&mut self, surface: ToplevelSurface) {
        if let Some(i) = self.of(surface.wl_surface()).filter(|i| self.windows[*i].shown) {
            self.say_window(i);
        }
    }
    fn app_id_changed(&mut self, surface: ToplevelSurface) {
        self.title_changed(surface);
    }
    fn parent_changed(&mut self, surface: ToplevelSurface) {
        self.title_changed(surface);
    }
    fn move_request(&mut self, surface: ToplevelSurface, _: WlSeat, _: Serial) {
        self.ask(surface.wl_surface(), Ask::Move);
    }
    fn resize_request(&mut self, surface: ToplevelSurface, _: WlSeat, _: Serial, edges: ResizeEdge) {
        self.ask(surface.wl_surface(), Ask::Resize(edges.into()));
    }
    fn show_window_menu(&mut self, surface: ToplevelSurface, _: WlSeat, _: Serial, at: Point<i32, Logical>) {
        self.ask(surface.wl_surface(), Ask::Menu(at.x, at.y));
    }
    fn maximize_request(&mut self, surface: ToplevelSurface) {
        self.ask(surface.wl_surface(), Ask::Maximize(true));
    }
    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        self.ask(surface.wl_surface(), Ask::Maximize(false));
    }
    fn fullscreen_request(&mut self, surface: ToplevelSurface, _: Option<WlOutput>) {
        self.ask(surface.wl_surface(), Ask::Fullscreen(true));
    }
    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        self.ask(surface.wl_surface(), Ask::Fullscreen(false));
    }
    fn minimize_request(&mut self, surface: ToplevelSurface) {
        self.ask(surface.wl_surface(), Ask::Minimize);
    }
}

impl XdgDecorationHandler for Outside {
    fn new_decoration(&mut self, top: ToplevelSurface) {
        XdgDecorationHandler::request_mode(self, top, Deco::ServerSide);
    }
    fn request_mode(&mut self, top: ToplevelSurface, _: Deco) {
        // (The desktop's frame, whatever it would rather: as at home.)
        top.with_pending_state(|s| s.decoration_mode = Some(Deco::ServerSide));
        if top.is_initial_configure_sent() {
            top.send_pending_configure();
        }
        self.frame(top.wl_surface(), true);
    }
    fn unset_mode(&mut self, top: ToplevelSurface) {
        XdgDecorationHandler::request_mode(self, top, Deco::ServerSide);
    }
}

impl KdeDecorationHandler for Outside {
    fn kde_decoration_state(&self) -> &KdeDecorationState {
        &self.kde
    }
    fn new_decoration(&mut self, surface: &WlSurface, _: &OrgKdeKwinServerDecoration) {
        self.frame(surface, true);
    }
    fn request_mode(&mut self, surface: &WlSurface, decoration: &OrgKdeKwinServerDecoration, mode: WEnum<KdeMode>) {
        if let WEnum::Value(mode) = mode {
            decoration.mode(mode);
            self.frame(surface, mode == KdeMode::Server);
        }
    }
}

impl SeatHandler for Outside {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;
    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seats
    }
    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&WlSurface>) {
        let client = focused.and_then(|s| self.display.get_client(s.id()).ok());
        set_data_device_focus(&self.display, seat, client.clone());
        set_primary_focus(&self.display, seat, client);
    }
    fn cursor_image(&mut self, _: &Seat<Self>, image: CursorImageStatus) {
        if image != self.cursor {
            self.cursor = image;
            self.cursor_said = false;
        }
    }
}

impl WaylandDndGrabHandler for Outside {
    fn dnd_requested<S: Source>(&mut self, source: S, _icon: Option<WlSurface>, seat: Seat<Self>, serial: Serial, type_: GrabType) {
        if let (GrabType::Pointer, Some(pointer)) = (type_, seat.get_pointer())
            && let Some(start) = pointer.grab_start_data()
        {
            let grab = DnDGrab::new_pointer(&self.display, start, source, seat);
            pointer.set_grab(self, grab, serial, Focus::Keep);
        }
    }
}
impl DndGrabHandler for Outside {}
impl SelectionHandler for Outside {
    type SelectionUserData = ();
    fn new_selection(&mut self, what: SelectionTarget, source: Option<SelectionSource>, _: Seat<Self>) {
        if what == SelectionTarget::Clipboard {
            self.say(&Told::Clip(Clip::Holds(source.map(|s| olo_remote_clip::crossing(&s.mime_types())).unwrap_or_default())));
        }
    }
    fn send_selection(&mut self, what: SelectionTarget, mime: String, to: OwnedFd, _: Seat<Self>, (): &()) {
        if what == SelectionTarget::Clipboard && self.viewer.as_ref().is_some_and(|v| v.ready) {
            self.passing.ask(mime, olo_remote_clip::to_paste(to));
        }
    }
}
impl DataDeviceHandler for Outside {
    fn data_device_state(&mut self) -> &mut DataDeviceState {
        &mut self.data
    }
}
impl PrimarySelectionHandler for Outside {
    fn primary_selection_state(&mut self) -> &mut PrimarySelectionState {
        &mut self.primary
    }
}
impl XdgActivationHandler for Outside {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.activation
    }
    fn request_activation(&mut self, _: XdgActivationToken, _: XdgActivationTokenData, _: WlSurface) {}
}
impl BufferHandler for Outside {
    fn buffer_destroyed(&mut self, _: &WlBuffer) {}
}
impl ShmHandler for Outside {
    fn shm_state(&self) -> &ShmState {
        &self.shm
    }
}
impl FractionalScaleHandler for Outside {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        self.tell_scale(&surface);
    }
}
impl OutputHandler for Outside {}
impl TabletSeatHandler for Outside {
    type ToolFocus = WlSurface;
}
impl TextInputActivation for Outside {
    fn activated(&mut self, _: Option<(ContentHint, ContentPurpose)>) {
        self.see_caret(Instant::now());
    }
    fn text_input_updated(&mut self) {
        self.see_caret(Instant::now());
    }
    fn deactivated(&mut self) {
        self.see_caret(Instant::now());
    }
}
impl PointerConstraintsHandler for Outside {}

delegate_dispatch2!(Outside);
