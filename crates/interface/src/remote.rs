//! A program here whose windows show on another computer, drawn by it (a
//! prototype: docs/designs/remote-windows.md).
//!
//! The program's end is the *host*: started by `olo-outside`, with
//! `OLO_REMOTE=session`, it opens no windows here and listens on a socket
//! ([`session`]). `ssh` runs a relay to that socket, so the program outlives
//! the connection. Its windows' loopers run as they always do; each window's
//! stage sends what the looper commits ([`FarEnd`]).
//!
//! The person's end is the *viewer* ([`view`], the `olo-remote` program):
//! it opens a window for each of the host's, under the same number, gives
//! its stage the host's commits, and sends the host what the stage would
//! have told a looper. A connection that's lost is made again ([`link`]),
//! and goes on where it was ([`resume`]); a viewer that's new to the program
//! is told of its windows afresh.
//!
//! A message is its length, its kind and its bytes: JSON, a commit
//! (`scene::wire`), or a piece of what's pasted (`olo_remote_clip`).

mod link;
mod resume;
mod session;

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet},
    io::{self, Read, Write},
    os::fd::FromRawFd as _,
    rc::Rc,
    sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError, mpsc},
    time::{Duration, Instant},
};

use anyhow::{Context as _, anyhow, bail};
use olo_app::Looper;
use olo_protocol::far::host_name;
use olo_remote_clip::{Clip, Clipboard, Desktop, Near, Passing};
use raw_window_handle as rwh;
use serde::{Deserialize, Serialize};

pub use link::{Connect, Connection};
use link::{Came, Link};
use resume::{Message, Sending};

use crate::{
    Bounds, Dialog, GpuSpecs, ImeInput, Pixels, PlatformAtlas, PlatformDisplay, PlatformInput, PlatformWindow, RequestFrameOptions, Scene, Size, TextPurpose, TextRendering,
    WindowBackgroundAppearance, WindowDecorations, WindowId, WindowKind, WindowParams,
    display::display,
    point, px,
    scene::wire::{self, KeptTiles, Receiver, Sender, Unpack},
    stage::{Commit, ScrollReport, WindowEvent, WindowLink, WindowState},
};

/// Both ends must be of one build's making: what a commit holds changes
/// with the kit. Raised with any change to what crosses.
const VERSION: u32 = 13;

/// The longest message taken.
const LONGEST: usize = 64 << 20;

/// How many commits go without word that the far end took them. Past that
/// the window's newest waits, and stands for those before it: a slow link
/// shows the latest, late by what is on its way and no more.
const ON_THE_WAY: usize = 16;

/// How soon after a commit what changes by itself (an animation, a flood of
/// output) makes the next. The program's end keeps this time: waiting for
/// the far window's own frames made each one cost a trip there and back, 4
/// a second to a server 230 ms away.
const FRAME: Duration = Duration::from_millis(16);

/// How long what's pasted may take to come over.
const PASTE: Duration = Duration::from_secs(60);

const JSON: u8 = 0;
const COMMIT: u8 = 1;
/// Of copying and pasting: what's said's length, what's said (JSON), and a
/// piece of what's pasted.
const CLIP: u8 = 2;
/// Of the connection itself, and not counted: how many messages came; a
/// question how many did; the first each way; and that the program ended.
const GOT: u8 = 3;
const PING: u8 = 4;
const HELLO: u8 = 5;
const BYE: u8 = 6;

// ---- What crosses ----

/// What the viewer says first, by each connection.
#[derive(Serialize, Deserialize)]
struct Hello {
    version: u32,
    viewer: u64,
    /// How many messages it has, if it was here before.
    got: Option<u64>,
    displays: Vec<(Option<String>, Bounds<Pixels>)>,
}

/// What it's answered.
#[derive(Serialize, Deserialize)]
struct Welcome {
    session: String,
    got: u64,
    refused: Option<String>,
}

/// What the viewer says.
#[derive(Serialize, Deserialize)]
enum ToHost {
    Event(u64, Event),
    /// It took a commit of this window's.
    Took(u64),
    /// An agent's question of the program (a line of `olo_kit::commands`),
    /// under a number its answer comes back with.
    Agent(u64, String),
}

/// What the host says, besides commits.
#[derive(Serialize, Deserialize)]
enum ToViewer {
    Open(u64, Box<Opening>),
    Ask(u64, Ask),
    Close(u64),
    /// Nothing more to show came of a window's input up to this number.
    Answered(u64, u64),
    /// The program started another, a command of words: run it there too,
    /// and show it where this one shows.
    Start(Vec<String>),
    /// The program's answer to an agent's question (empty: none).
    AgentAnswer(u64, String),
}

/// A [`WindowEvent`] that can cross.
#[derive(Serialize, Deserialize)]
enum Event {
    Input(Input, u64, bool, Option<u32>),
    InsertText(String),
    SetMarkedText(String),
    UnmarkText,
    DeleteText,
    Resized(Size<Pixels>, f32),
    Active(bool),
    Hovered(bool),
    Moved,
    CloseRequested,
    Closed,
    TextRendering(TextRendering),
    Frame,
    FrameDue,
    Display(Option<Bounds<Pixels>>, u32),
    Scrolled(Vec<ScrollReport>),
    State(WindowState),
    Sized,
}

/// A [`PlatformInput`] that can cross: not files dropped, whose paths are
/// the other computer's.
#[derive(Serialize, Deserialize)]
enum Input {
    KeyDown(crate::KeyDownEvent),
    KeyUp(crate::KeyUpEvent),
    ModifiersChanged(crate::ModifiersChangedEvent),
    MouseDown(crate::MouseDownEvent),
    MouseUp(crate::MouseUpEvent),
    MouseMove(crate::MouseMoveEvent),
    MouseExited(crate::MouseExitEvent),
    ScrollWheel(crate::ScrollWheelEvent),
    Pinch(crate::PinchEvent),
    PointerArrived(crate::MouseMoveEvent),
}

impl Event {
    fn of(event: WindowEvent) -> Option<Event> {
        Some(match event {
            WindowEvent::Input(input, number, command, keycode) => Event::Input(
                match input {
                    PlatformInput::KeyDown(e) => Input::KeyDown(e),
                    PlatformInput::KeyUp(e) => Input::KeyUp(e),
                    PlatformInput::ModifiersChanged(e) => Input::ModifiersChanged(e),
                    PlatformInput::MouseDown(e) => Input::MouseDown(e),
                    PlatformInput::MouseUp(e) => Input::MouseUp(e),
                    PlatformInput::MouseMove(e) => Input::MouseMove(e),
                    PlatformInput::MouseExited(e) => Input::MouseExited(e),
                    PlatformInput::ScrollWheel(e) => Input::ScrollWheel(e),
                    PlatformInput::Pinch(e) => Input::Pinch(e),
                    PlatformInput::PointerArrived(e) => Input::PointerArrived(e),
                    PlatformInput::FileDrop(_) => return None,
                },
                number,
                command,
                keycode,
            ),
            WindowEvent::Ime(ImeInput::InsertText(text)) => Event::InsertText(text),
            WindowEvent::Ime(ImeInput::SetMarkedText(text)) => Event::SetMarkedText(text),
            WindowEvent::Ime(ImeInput::UnmarkText) => Event::UnmarkText,
            WindowEvent::Ime(ImeInput::DeleteText) => Event::DeleteText,
            // (Only where the text round the caret was told, which isn't.)
            WindowEvent::Ime(ImeInput::ReplaceSurrounding { .. }) | WindowEvent::Drawn(_) => return None,
            WindowEvent::Resized { size, scale } => Event::Resized(size, scale),
            WindowEvent::Active(on) => Event::Active(on),
            WindowEvent::Hovered(on) => Event::Hovered(on),
            WindowEvent::Moved => Event::Moved,
            WindowEvent::CloseRequested => Event::CloseRequested,
            WindowEvent::Closed => Event::Closed,
            WindowEvent::TextRendering(how) => Event::TextRendering(how),
            WindowEvent::Frame => Event::Frame,
            WindowEvent::FrameDue => Event::FrameDue,
            WindowEvent::Display(bounds, mhz) => Event::Display(bounds, mhz),
            WindowEvent::Scrolled(report) => Event::Scrolled(report),
            WindowEvent::State(state) => Event::State(state),
            WindowEvent::Sized => Event::Sized,
        })
    }

    fn into_window_event(self) -> WindowEvent {
        match self {
            Event::Input(input, number, command, keycode) => WindowEvent::Input(
                match input {
                    Input::KeyDown(e) => PlatformInput::KeyDown(e),
                    Input::KeyUp(e) => PlatformInput::KeyUp(e),
                    Input::ModifiersChanged(e) => PlatformInput::ModifiersChanged(e),
                    Input::MouseDown(e) => PlatformInput::MouseDown(e),
                    Input::MouseUp(e) => PlatformInput::MouseUp(e),
                    Input::MouseMove(e) => PlatformInput::MouseMove(e),
                    Input::MouseExited(e) => PlatformInput::MouseExited(e),
                    Input::ScrollWheel(e) => PlatformInput::ScrollWheel(e),
                    Input::Pinch(e) => PlatformInput::Pinch(e),
                    Input::PointerArrived(e) => PlatformInput::PointerArrived(e),
                },
                number,
                command,
                keycode,
            ),
            Event::InsertText(text) => WindowEvent::Ime(ImeInput::InsertText(text)),
            Event::SetMarkedText(text) => WindowEvent::Ime(ImeInput::SetMarkedText(text)),
            Event::UnmarkText => WindowEvent::Ime(ImeInput::UnmarkText),
            Event::DeleteText => WindowEvent::Ime(ImeInput::DeleteText),
            Event::Resized(size, scale) => WindowEvent::Resized { size, scale },
            Event::Active(on) => WindowEvent::Active(on),
            Event::Hovered(on) => WindowEvent::Hovered(on),
            Event::Moved => WindowEvent::Moved,
            Event::CloseRequested => WindowEvent::CloseRequested,
            Event::Closed => WindowEvent::Closed,
            Event::TextRendering(how) => WindowEvent::TextRendering(how),
            Event::Frame => WindowEvent::Frame,
            Event::FrameDue => WindowEvent::FrameDue,
            Event::Display(bounds, mhz) => WindowEvent::Display(bounds, mhz),
            Event::Scrolled(report) => WindowEvent::Scrolled(report),
            Event::State(state) => WindowEvent::State(state),
            Event::Sized => WindowEvent::Sized,
        }
    }
}

/// A window to open: what of its [`WindowParams`] means something there.
#[derive(Clone, Serialize, Deserialize)]
struct Opening {
    title: String,
    /// The program's, so that its windows are its own here too: grouped,
    /// named and drawn in Deskbar as that program's are.
    app_id: String,
    size: Size<Pixels>,
    min_size: Option<Size<Pixels>>,
    max_size: Option<Size<Pixels>>,
    kind: WindowKind,
    resizable: bool,
    toplevel_tag: Option<String>,
    dialog: Option<Dialog>,
    fullscreen: bool,
    opener: Option<WindowId>,
    background: WindowBackgroundAppearance,
    #[serde(default)]
    no_parent: bool,
    #[serde(default)]
    closes_with_parent: bool,
}

/// What a looper asks of its window.
#[derive(Clone, Serialize, Deserialize)]
enum Ask {
    Title(String),
    Resize(Size<Pixels>),
    Activate,
    ToggleFullscreen,
    StartMove,
    KeepAwake(bool),
    TextInput(Option<TextPurpose>),
    ImePosition(Bounds<Pixels>),
}

fn message(kind: u8, bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + 5);
    out.extend((bytes.len() as u32).to_le_bytes());
    out.push(kind);
    out.extend(bytes);
    out
}

fn json(what: &impl Serialize) -> Vec<u8> {
    message(JSON, &serde_json::to_vec(what).expect("a message is plain data"))
}

fn clip_message(clip: &Clip, piece: &[u8]) -> Vec<u8> {
    let said = serde_json::to_vec(clip).expect("a message is plain data");
    message(CLIP, &[&(said.len() as u32).to_le_bytes()[..], &said, piece].concat())
}

fn clip_said(bytes: &[u8]) -> Option<(Clip, Vec<u8>)> {
    let (length, rest) = bytes.split_first_chunk()?;
    let (said, piece) = rest.split_at_checked(u32::from_le_bytes(*length) as usize)?;
    Some((serde_json::from_slice(said).ok()?, piece.to_vec()))
}

/// The next message; None at the connection's end.
fn next_message(from: &mut impl Read) -> anyhow::Result<Option<(u8, Vec<u8>)>> {
    let mut head = [0; 5];
    match from.read_exact(&mut head[..1]) {
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        other => other?,
    }
    from.read_exact(&mut head[1..])?;
    let length = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
    if length > LONGEST {
        bail!("what came isn't a message (its first bytes: {:?})", String::from_utf8_lossy(&head));
    }
    let mut bytes = vec![0; length];
    from.read_exact(&mut bytes)?;
    Ok(Some((head[4], bytes)))
}

/// How many messages came, as [`GOT`] says it.
fn count(bytes: &[u8]) -> anyhow::Result<u64> {
    Ok(u64::from_le_bytes(bytes.try_into().context("a count that isn't one")?))
}

// ---- The host ----

/// What a session says of itself, to one that doesn't show it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Standing {
    /// Its windows' titles, without those of their dialogs.
    pub titles: Vec<String>,
    /// Someone shows it now.
    pub shown: bool,
    /// How many seconds nobody has.
    pub left: u64,
}

/// The program's end of the connection.
pub(crate) struct Host {
    /// The session's name, for a viewer to come back to.
    session: String,
    sending: Arc<Mutex<Sending>>,
    receiving: Mutex<session::Receiving>,
    shown: Mutex<session::Shown>,
    /// Its windows and their titles, and whether each is another's.
    windows: Mutex<BTreeMap<u64, (String, bool)>>,
    /// Who waits to hear whether the viewer is there.
    asks: Mutex<Option<mpsc::Sender<()>>>,
    /// When each window may make its next commit by itself.
    pace: mpsc::Sender<(Instant, WindowId)>,
    /// The first viewer's displays, as it began.
    displays: OnceLock<Vec<(Option<String>, Bounds<Pixels>)>>,
    /// The scale and the text's rendering there, as last told of a window.
    last: Mutex<(Option<f32>, Option<TextRendering>)>,
    passing: Mutex<Passing>,
}

static HOST: OnceLock<Host> = OnceLock::new();

/// The connection, if this program's windows show on another computer.
pub(crate) fn host() -> Option<&'static Host> {
    HOST.get()
}

/// Waits for a viewer, if the program was started to be shown on another
/// computer (`OLO_REMOTE=session`, by `olo-outside`). The program ends if
/// none comes: it has nowhere to show anything.
pub(crate) fn begin() {
    if std::env::var_os("OLO_REMOTE").is_none_or(|v| v != "session") || HOST.get().is_some() {
        return;
    }
    if let Err(e) = meet_viewer() {
        eprintln!("no viewer to show windows on: {e:#}");
        std::process::exit(1);
    }
}

/// The program is about to end.
pub(crate) fn finish() {
    if let Some(host) = host() {
        host.finish();
    }
}

fn meet_viewer() -> anyhow::Result<()> {
    let listener = session::listener()?;
    let at = listener.local_addr()?;
    let session = at.as_pathname().and_then(|p| p.file_stem()).context("its socket has no name")?.to_string_lossy().into_owned();
    let (pace, due) = mpsc::channel::<(Instant, WindowId)>();
    std::thread::Builder::new().name("remote-pace".into()).spawn(move || {
        // (In the order they're due: each is as long after its commit.)
        for (at, id) in due {
            std::thread::sleep(at.saturating_duration_since(Instant::now()));
            display().post(move |on| {
                if let Some(stage) = on.stage(id) {
                    stage.far_frame();
                }
            });
        }
    })?;
    let sending = Arc::<Mutex<Sending>>::default();
    let out = sending.clone();
    let passing = Mutex::new(Passing::new(move |clip, piece| out.lock().unwrap_or_else(PoisonError::into_inner).send(clip_message(&clip, &piece))));
    let host = HOST.get_or_init(|| Host {
        session,
        sending,
        receiving: Mutex::default(),
        shown: Mutex::default(),
        windows: Mutex::default(),
        asks: Mutex::default(),
        pace,
        displays: OnceLock::new(),
        last: Mutex::default(),
        passing,
    });
    // (What it starts runs here, as it does, and shows where it shows.)
    olo_xdg::start_elsewhere(move |command| {
        host.say(&ToViewer::Start(command));
        true
    });
    host.serve(listener)
}

fn heard(said: ToHost) {
    if let (ToHost::Event(_, event), Some(host)) = (&said, host()) {
        let mut last = host.last.lock().unwrap_or_else(PoisonError::into_inner);
        match event {
            Event::Resized(_, scale) => last.0 = Some(*scale),
            Event::TextRendering(how) => last.1 = Some(*how),
            _ => {}
        }
    }
    let (id, then): (u64, Box<dyn FnOnce(&crate::stage::Stage) + Send>) = match said {
        ToHost::Event(id, event) => (id, Box::new(move |stage| stage.event_from_afar(event.into_window_event()))),
        ToHost::Took(id) => (id, Box::new(|stage| stage.far_took())),
        ToHost::Agent(number, line) => return answer_agent(number, line),
    };
    display().post(move |on| {
        if let Some(stage) = on.stage(WindowId(id)) {
            then(&stage);
        }
    });
}

/// The longest an agent's question waits for the program here: more than
/// any of them takes (`olo_kit::commands`, a tree's 1.5 s).
const AGENT_WAIT: Duration = Duration::from_secs(5);

/// Asks this program what the viewer's agent asked, on the program's own
/// socket for agents, and sends its answer back. Off the thread that reads
/// the connection: the program may take a frame or two.
fn answer_agent(number: u64, line: String) {
    let ask = move || -> io::Result<String> {
        let mut socket = std::os::unix::net::UnixStream::connect(olo_protocol::far::agent_socket(std::process::id()))?;
        socket.set_read_timeout(Some(AGENT_WAIT))?;
        socket.set_write_timeout(Some(AGENT_WAIT))?;
        socket.write_all(line.trim_end().as_bytes())?;
        socket.write_all(b"\n")?;
        let mut answer = String::new();
        io::BufRead::read_line(&mut io::BufReader::new(socket.take(LONGEST as u64)), &mut answer)?;
        Ok(answer.trim_end().to_owned())
    };
    let _ = std::thread::Builder::new().name("remote-agent".into()).spawn(move || {
        let answer = ask().unwrap_or_default();
        if let Some(host) = host() {
            host.say(&ToViewer::AgentAnswer(number, answer));
        }
    });
}

/// One atlas for every window, as a display's are.
static ATLAS: LazyLock<Arc<KeptTiles>> = LazyLock::new(|| Arc::new(KeptTiles::over(Arc::new(wire::FarAtlas::default()))));

impl Host {
    pub(crate) fn displays(&self) -> &[(Option<String>, Bounds<Pixels>)] {
        self.displays.get().map_or(&[], Vec::as_slice)
    }

    fn sending(&self) -> std::sync::MutexGuard<'_, Sending> {
        self.sending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn passing(&self) -> std::sync::MutexGuard<'_, Passing> {
        self.passing.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn clip(&self, clip: Clip, piece: Vec<u8>) {
        match clip {
            Clip::Holds(types) => {
                self.passing().changed();
                crate::clipboard::holds_afar(types);
            }
            Clip::Wants(number, mime) => match crate::clipboard::copied_as(&mime) {
                Some(bytes) => self.passing().give(number, io::Cursor::new(bytes)),
                None => self.passing().refuse(number),
            },
            Clip::Piece { number, last } => self.passing().piece(number, last, piece),
            Clip::Took { number, more } => self.passing().took(number, more),
        }
    }

    /// This program copied something, or took it back (no types).
    pub(crate) fn copied(&self, types: &[String]) {
        self.passing().say(Clip::Holds(olo_remote_clip::crossing(types)));
    }

    /// What the viewer's clipboard holds as `mime`: asked for now, and read
    /// where waiting holds nothing up.
    pub(crate) fn paste(&self, mime: &str, most: usize) -> impl FnOnce() -> crate::clipboard::Transfer + Send + use<> {
        let (done, all) = mpsc::channel();
        self.passing().ask(mime.to_owned(), Pasted { bytes: Vec::new(), most, done });
        move || all.recv_timeout(PASTE).unwrap_or(Err(crate::clipboard::ReadError::Unavailable))
    }

    fn windows(&self) -> std::sync::MutexGuard<'_, BTreeMap<u64, (String, bool)>> {
        self.windows.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn say(&self, what: &ToViewer) {
        self.sending().send(json(what));
    }

    pub(crate) fn open_window(&'static self, id: WindowId, params: WindowParams) -> anyhow::Result<FarWindow> {
        if matches!(params.kind, WindowKind::LayerShell | WindowKind::SessionLock) {
            bail!("a part of the desktop can't show on another computer");
        }
        let size = params.bounds.size;
        let opening = Opening {
            title: params.titlebar.and_then(|t| t.title).map(|t| t.to_string()).unwrap_or_default(),
            app_id: params.app_id.unwrap_or_default(),
            size,
            min_size: params.window_min_size,
            max_size: params.window_max_size,
            kind: params.kind,
            resizable: params.is_resizable,
            toplevel_tag: params.toplevel_tag,
            dialog: params.dialog,
            fullscreen: params.fullscreen,
            opener: params.opener,
            background: params.background,
            no_parent: params.no_parent,
            closes_with_parent: params.closes_with_parent,
        };
        if !matches!(opening.kind, WindowKind::Popup { .. } | WindowKind::Tip { .. }) {
            self.windows().insert(id.0, (opening.title.clone(), opening.opener.is_some() || opening.dialog.is_some()));
        }
        self.say(&ToViewer::Open(id.0, Box::new(opening.clone())));
        let (scale, text) = *self.last.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(FarWindow { host: self, id, size, scale, text: text.unwrap_or_default(), opening, asked: RefCell::default() })
    }
}

/// Keeps what's pasted until it's all there.
struct Pasted {
    bytes: Vec<u8>,
    most: usize,
    done: mpsc::Sender<crate::clipboard::Transfer>,
}

impl Write for Pasted {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.most - self.bytes.len() {
            let _ = self.done.send(Err(crate::clipboard::ReadError::TooLarge));
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        self.bytes.extend(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for Pasted {
    fn drop(&mut self) {
        let all = std::mem::take(&mut self.bytes);
        let _ = self.done.send(if all.is_empty() { Err(crate::clipboard::ReadError::Unavailable) } else { Ok(all) });
    }
}

/// A window of this program's that shows on another computer.
pub(crate) struct FarWindow {
    host: &'static Host,
    id: WindowId,
    size: Size<Pixels>,
    /// What the last window had there (None: this is the first).
    scale: Option<f32>,
    text: TextRendering,
    opening: Opening,
    /// What was last asked of it of each kind that lasts.
    asked: RefCell<Vec<Ask>>,
}

impl FarWindow {
    fn ask(&self, what: Ask) {
        if let Ask::Title(title) = &what
            && let Some(its) = self.host.windows().get_mut(&self.id.0)
        {
            its.0.clone_from(title);
        }
        if matches!(what, Ask::Title(_) | Ask::KeepAwake(_) | Ask::TextInput(_) | Ask::ImePosition(_)) {
            let mut asked = self.asked.borrow_mut();
            asked.retain(|a| std::mem::discriminant(a) != std::mem::discriminant(&what));
            asked.push(what.clone());
        }
        self.host.say(&ToViewer::Ask(self.id.0, what));
    }
}

impl Drop for FarWindow {
    fn drop(&mut self) {
        self.host.windows().remove(&self.id.0);
        self.host.say(&ToViewer::Close(self.id.0));
    }
}

impl rwh::HasWindowHandle for FarWindow {
    fn window_handle(&self) -> Result<rwh::WindowHandle<'_>, rwh::HandleError> {
        Err(rwh::HandleError::Unavailable)
    }
}

impl rwh::HasDisplayHandle for FarWindow {
    fn display_handle(&self) -> Result<rwh::DisplayHandle<'_>, rwh::HandleError> {
        Err(rwh::HandleError::Unavailable)
    }
}

/// (What happens to it comes from the viewer's stage, straight to its
/// looper: none of the callbacks is ever called.)
impl PlatformWindow for FarWindow {
    /// (A number of its own, as agents name a window: no `wl_surface` here
    /// has it. Its viewer tells theirs for it: [`far_window`].)
    fn surface_id(&self) -> Option<u32> {
        Some(far_surface(self.id))
    }
    fn far_end(&self) -> Option<FarEnd> {
        Some(FarEnd { host: self.host, id: self.id, sender: Sender::new().ok()?, on_the_way: 0, waiting: None, before: 0 })
    }
    /// (A menu or a tip was of a press the new viewer knows nothing of.)
    fn open_afresh(&self, size: Size<Pixels>) -> bool {
        if matches!(self.opening.kind, WindowKind::Popup { .. } | WindowKind::Tip { .. }) {
            return false;
        }
        self.host.say(&ToViewer::Open(self.id.0, Box::new(Opening { size, ..self.opening.clone() })));
        for what in &*self.asked.borrow() {
            self.host.say(&ToViewer::Ask(self.id.0, what.clone()));
        }
        true
    }
    fn is_maximized(&self) -> bool {
        false
    }
    fn content_size(&self) -> Size<Pixels> {
        self.size
    }
    /// (The first waits for the viewer to say its scale. The rest are drawn
    /// at once, at the size asked for and the last one's scale: a menu
    /// opens a trip there and back sooner. Given another, they're told.)
    fn awaits_size(&self) -> bool {
        self.scale.is_none()
    }
    fn text_rendering(&self) -> TextRendering {
        self.text
    }
    fn resize(&mut self, size: Size<Pixels>) {
        self.ask(Ask::Resize(size));
    }
    fn scale_factor(&self) -> f32 {
        self.scale.unwrap_or(1.0)
    }
    fn display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        None
    }
    fn activate(&self) {
        self.ask(Ask::Activate);
    }
    fn set_title(&mut self, title: &str) {
        self.ask(Ask::Title(title.to_owned()));
    }
    fn set_keep_awake(&self, on: bool) {
        self.ask(Ask::KeepAwake(on));
    }
    fn toggle_fullscreen(&self) {
        self.ask(Ask::ToggleFullscreen);
    }
    fn is_fullscreen(&self) -> bool {
        false
    }
    /// (There are frames, so what's drawn once a frame waits for one.)
    fn frame_waker(&self) -> Option<Rc<dyn Fn(bool)>> {
        Some(Rc::new(|_| {}))
    }
    fn on_request_frame(&self, _: Box<dyn FnMut(RequestFrameOptions) -> bool>) {}
    fn on_input(&self, _: Box<dyn FnMut(PlatformInput)>) {}
    fn on_active_status_change(&self, _: Box<dyn FnMut(bool)>) {}
    fn on_hover_status_change(&self, _: Box<dyn FnMut(bool)>) {}
    fn on_resize(&self, _: Box<dyn FnMut(Size<Pixels>, f32)>) {}
    fn on_moved(&self, _: Box<dyn FnMut()>) {}
    fn on_should_close(&self, _: Box<dyn FnMut() -> bool>) {}
    fn on_close(&self, _: Box<dyn FnOnce()>) {}
    fn on_appearance_changed(&self, _: Box<dyn FnMut()>) {}
    fn draw(&self, _: &Scene) -> bool {
        true
    }
    fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> {
        ATLAS.clone()
    }
    fn start_window_move(&self) {
        self.ask(Ask::StartMove);
    }
    fn gpu_specs(&self) -> Option<GpuSpecs> {
        None
    }
    fn update_ime_position(&self, bounds: Bounds<Pixels>) {
        self.ask(Ask::ImePosition(bounds));
    }
    fn set_text_input(&self, purpose: Option<TextPurpose>) {
        self.ask(Ask::TextInput(purpose));
    }
}

/// Where a window's commits go.
pub(crate) struct FarEnd {
    host: &'static Host,
    id: WindowId,
    sender: Sender,
    /// Sent, and not yet said to be taken.
    on_the_way: usize,
    /// The newest, once there are enough of those.
    waiting: Option<Commit>,
    /// The last input of the viewers before this one, whose own count starts
    /// from nothing.
    before: u64,
}

impl FarEnd {
    /// Another viewer has the window, and nothing of it yet.
    pub(crate) fn afresh(&mut self, before: u64) -> io::Result<()> {
        *self = FarEnd { sender: Sender::new()?, on_the_way: 0, waiting: None, before, ..*self };
        Ok(())
    }

    /// The number an input has here, of the one its viewer gave it.
    pub(crate) fn number(&self, its: u64) -> u64 {
        self.before + its
    }

    pub(crate) fn commit(&mut self, mut commit: Commit) {
        if let Some(before) = self.waiting.take() {
            stand_for(&mut commit, &before);
        }
        if self.on_the_way >= ON_THE_WAY {
            self.waiting = Some(commit);
            return;
        }
        let answered = commit.answered;
        commit.answered = answered.saturating_sub(self.before);
        match self.sender.commit(&commit, &ATLAS) {
            Ok((packed, sent)) => {
                let mut bytes = Vec::with_capacity(packed.len() + 12);
                bytes.extend(self.id.0.to_le_bytes());
                bytes.extend((sent.plain as u32).to_le_bytes());
                bytes.extend(packed);
                self.host.sending().send(message(COMMIT, &bytes));
                self.on_the_way += 1;
                let _ = self.host.pace.send((Instant::now() + FRAME, self.id));
            }
            Err(e) => eprintln!("a commit couldn't be written: {e}"),
        }
    }

    /// The looper took input up to `upto`, with nothing to show for it.
    pub(crate) fn answer(&mut self, upto: u64) {
        match &mut self.waiting {
            // (After what it did show.)
            Some(commit) => commit.answered = commit.answered.max(upto),
            None => self.host.say(&ToViewer::Answered(self.id.0, upto.saturating_sub(self.before))),
        }
    }

    pub(crate) fn took(&mut self) {
        self.on_the_way = self.on_the_way.saturating_sub(1);
        if let Some(commit) = self.waiting.take() {
            self.commit(commit);
        }
    }

    /// Whether another commit would go at once.
    pub(crate) fn has_room(&self) -> bool {
        self.waiting.is_none() && self.on_the_way < ON_THE_WAY
    }
}

/// `commit` goes in place of `before`, which never went: what that one said
/// once, this one says.
fn stand_for(commit: &mut Commit, before: &Commit) {
    commit.everything |= before.everything;
    for layer in &mut commit.layers {
        layer.set |= before.layers.iter().any(|l| l.id == layer.id && l.set);
    }
}

// ---- The viewer ----

/// What the viewer keeps, on its app's looper.
struct Viewer {
    to: mpsc::Sender<Came>,
    /// Where it runs: each window's title says its name, and its tag.
    host: String,
    windows: HashMap<WindowId, Seen>,
    clip: Near,
    /// Which windows have the keyboard.
    active: HashSet<WindowId>,
}

/// A window of the host's, here.
struct Seen {
    receiver: Receiver,
    unpack: Unpack,
    atlas: Arc<dyn PlatformAtlas>,
    /// A menu or a tip: its title is nobody's to read.
    popup: bool,
}

impl Viewer {
    fn say(&self, what: &ToHost) {
        let _ = self.to.send(Came::Say(json(what)));
    }
}

/// Shows the windows of a program on another computer until it ends, by the
/// connections that `connect` makes. `host` is where it runs, said after
/// each window's title. Takes the thread, as [`crate::run`] does.
/// The session a viewer shows, once the program's end has said which:
/// what to show again after this program starts over.
static SHOWN: Mutex<Option<String>> = Mutex::new(None);

/// The session this viewer shows, if the program's end has said it.
pub fn shown_session() -> Option<String> {
    SHOWN.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// What agents ask of the program there, as it goes: the way to it, the
/// questions waiting for an answer by their numbers, and each window's
/// surface here.
#[derive(Default)]
struct Agents {
    to: Option<mpsc::Sender<Came>>,
    next: u64,
    waiting: HashMap<u64, mpsc::Sender<String>>,
    surfaces: HashMap<WindowId, u32>,
}

static AGENTS: LazyLock<Mutex<Agents>> = LazyLock::new(Mutex::default);

fn agents() -> std::sync::MutexGuard<'static, Agents> {
    AGENTS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The number a window there goes by for agents, in place of a surface
/// (no client here makes two billion objects to reach it).
fn far_surface(id: WindowId) -> u32 {
    0x8000_0000 | (id.0 as u32 & 0x7fff_ffff)
}

/// Asks the program there `line`, an agent's question
/// (`olo_kit::commands`), and waits up to `wait` for its answer. None
/// without a connection, or past `wait`.
pub fn ask_far(line: &str, wait: Duration) -> Option<String> {
    let (answer, answered) = mpsc::channel();
    let number = {
        let mut agents = agents();
        let to = agents.to.clone()?;
        agents.next += 1;
        let number = agents.next;
        agents.waiting.insert(number, answer);
        to.send(Came::Say(json(&ToHost::Agent(number, line.to_owned())))).ok()?;
        number
    };
    let got = answered.recv_timeout(wait).ok().filter(|a| !a.is_empty());
    agents().waiting.remove(&number);
    got
}

/// The number the program there knows the window with surface `surface`
/// here by, if it's one of its.
pub fn far_window(surface: u32) -> Option<u32> {
    agents().surfaces.iter().find(|(_, s)| **s == surface).map(|(id, _)| far_surface(*id))
}

/// The surface here of the window the program there knows as `far`.
pub fn surface_here(far: u32) -> Option<u32> {
    agents().surfaces.iter().find(|(id, _)| far_surface(**id) == far).map(|(_, s)| *s)
}

pub fn view(host: String, connect: Arc<Connect>) -> anyhow::Result<()> {
    let why = Arc::<Mutex<Option<String>>>::default();
    let ended = why.clone();
    crate::run("olo.remote", move |app| {
        crate::stay_resident();
        let (to, came) = mpsc::channel();
        let displays = crate::display_names().into_iter().zip(crate::displays()).collect();
        let link = Link::new(connect, to.clone(), host_name(&host).to_owned(), displays);
        let looper = app.looper.handle();
        let its = looper.clone();
        let clipboard = Desktop::open(move |event| {
            its.post(move |looper| {
                if let Some(viewer) = looper.state_mut::<Viewer>() {
                    viewer.clip.event(event);
                }
            });
        });
        let out = to.clone();
        let clip = Near::new(clipboard.map(|d| Box::new(d) as Box<dyn Clipboard + Send>), move |clip, piece| drop(out.send(Came::Say(clip_message(&clip, &piece)))));
        agents().to = Some(to.clone());
        app.looper.set_state(Viewer { to, host, windows: HashMap::new(), clip, active: HashSet::new() });
        let run = move || {
            let its = ended.clone();
            let said = link.run(&came, |kind, bytes| {
                let ended = its.clone();
                looper.post(move |looper| {
                    if let Err(e) = shown(looper, kind, &bytes) {
                        *ended.lock().unwrap_or_else(PoisonError::into_inner) = Some(format!("{e:#}"));
                        crate::quit();
                    }
                });
            });
            // (After what came before it has been taken.)
            looper.post(move |_| {
                ended.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_with(|| said.unwrap_or_default());
                crate::quit();
            });
        };
        std::thread::Builder::new().name("remote-link".into()).spawn(run).expect("no thread to connect with");
    });
    let why = why.lock().unwrap_or_else(PoisonError::into_inner).take().unwrap_or_default();
    if why.is_empty() { Ok(()) } else { bail!(why) }
}

/// An event a stage has for a window's looper: sent to the host, in a
/// viewer; else handed back.
pub(crate) fn send_event(looper: &mut Looper, id: WindowId, event: WindowEvent) -> Option<WindowEvent> {
    let Some(viewer) = looper.state_mut::<Viewer>() else { return Some(event) };
    match &event {
        WindowEvent::Input(PlatformInput::KeyDown(_) | PlatformInput::KeyUp(_) | PlatformInput::MouseDown(_) | PlatformInput::MouseUp(_), ..) => viewer.clip.touched(),
        WindowEvent::Active(on) => {
            let _ = if *on { viewer.active.insert(id) } else { viewer.active.remove(&id) };
            viewer.clip.active(!viewer.active.is_empty());
        }
        _ => {}
    }
    if let Some(event) = Event::of(event) {
        viewer.say(&ToHost::Event(id.0, event));
    }
    None
}

/// The viewer takes a message.
fn shown(looper: &mut Looper, kind: u8, bytes: &[u8]) -> anyhow::Result<()> {
    let handle = looper.handle();
    let viewer = looper.state_mut::<Viewer>().context("no viewer")?;
    if kind == COMMIT {
        let (Some(id), Some(plain)) = (bytes.get(..8), bytes.get(8..12)) else { bail!("a commit cut short") };
        let id = WindowId(u64::from_le_bytes(id.try_into()?));
        let plain = u32::from_le_bytes(plain.try_into()?) as usize;
        // (One on its way as the window closed.)
        let Some(seen) = viewer.windows.get_mut(&id) else { return Ok(()) };
        let atlas = seen.atlas.clone();
        let commit = (seen.unpack.next(&bytes[12..], plain))
            .and_then(|plain| seen.receiver.commit(&plain, &mut |id, data| wire::place_tile(&*atlas, id, &data)))
            .map_err(|e| anyhow!("what the program drew couldn't be read: {e:?}"))?;
        let to = viewer.to.clone();
        display().post(move |on| {
            if let Some(stage) = on.stage(id) {
                stage.commit(commit);
            }
            let _ = to.send(Came::Say(json(&ToHost::Took(id.0))));
        });
        return Ok(());
    }
    if kind == CLIP {
        let (clip, piece) = clip_said(bytes).context("the program said something not understood of the clipboard")?;
        viewer.clip.heard(clip, piece);
        return Ok(());
    }
    let said: ToViewer = serde_json::from_slice(bytes).context("the program said something not understood")?;
    match said {
        ToViewer::Open(id, opening) => {
            let id = WindowId(id);
            if matches!(opening.kind, WindowKind::LayerShell | WindowKind::SessionLock | WindowKind::Offscreen { .. }) {
                bail!("the program asked for a part of the desktop");
            }
            let popup = matches!(opening.kind, WindowKind::Popup { .. } | WindowKind::Tip { .. });
            let params = opening.params(&viewer.host);
            let title = params.titlebar.as_ref().and_then(|t| t.title.clone()).filter(|_| !popup);
            match display().open_window(id, params, WindowLink { looper: handle, id }) {
                Ok(opened) => {
                    display().post(move |on| {
                        let Some(stage) = on.stage(id) else { return };
                        if let Some(title) = title {
                            stage.title_afar(title.to_string());
                        }
                        if let Some(surface) = stage.with_window(|w| w.surface_id()).flatten() {
                            agents().surfaces.insert(id, surface);
                        }
                    });
                    viewer.windows.insert(id, Seen { receiver: Receiver::default(), unpack: Unpack::new()?, atlas: opened.atlas, popup });
                    let mut tell = |event| {
                        viewer.say(&ToHost::Event(id.0, event));
                    };
                    tell(Event::Display(opened.display, opened.refresh_mhz));
                    tell(Event::TextRendering(opened.text_rendering));
                    tell(Event::Resized(opened.size, opened.scale));
                    if !opened.awaits_size {
                        tell(Event::Sized);
                    }
                }
                Err(e) => {
                    eprintln!("olo-remote: a window couldn't open: {e:#}");
                    viewer.say(&ToHost::Event(id.0, Event::Closed));
                }
            }
        }
        ToViewer::Ask(id, what) => {
            let id = WindowId(id);
            let Some(seen) = viewer.windows.get(&id) else { return Ok(()) };
            let what = match what {
                Ask::Title(title) if !seen.popup => Ask::Title(titled(&title, &viewer.host)),
                other => other,
            };
            display().post(move |on| {
                let Some(stage) = on.stage(id) else { return };
                stage.with_window(|w| match what {
                    Ask::Title(title) => {
                        stage.title_afar(title.clone());
                        w.set_title(&title);
                    }
                    Ask::Resize(size) => w.resize(sane(size)),
                    Ask::Activate => w.activate(),
                    Ask::ToggleFullscreen => w.toggle_fullscreen(),
                    Ask::StartMove => w.start_window_move(),
                    Ask::KeepAwake(on) => w.set_keep_awake(on),
                    Ask::TextInput(purpose) => w.set_text_input(purpose),
                    Ask::ImePosition(bounds) => w.update_ime_position(bounds),
                });
            });
        }
        ToViewer::Answered(id, upto) => {
            display().post(move |on| {
                if let Some(stage) = on.stage(WindowId(id)) {
                    stage.answered_afar(upto);
                }
            });
        }
        ToViewer::Start(command) => {
            // (Only a program: what it asks runs there, as `olo-remote`
            // runs anything, and nothing here.)
            if command.first().is_none_or(|program| program.is_empty() || program.starts_with('-')) {
                eprintln!("olo-remote: the program asked to start something that isn't a program");
                return Ok(());
            }
            let me = std::env::current_exe()?;
            let words: Vec<std::ffi::OsString> = [me.into_os_string(), "--tell".into(), viewer.host.clone().into()].into_iter().chain(command.into_iter().map(Into::into)).collect();
            if let Err(e) = olo_xdg::open::spawn(&words) {
                eprintln!("olo-remote: what the program started couldn't be shown: {e}");
            }
        }
        ToViewer::AgentAnswer(number, answer) => {
            if let Some(waiting) = agents().waiting.remove(&number) {
                let _ = waiting.send(answer);
            }
        }
        ToViewer::Close(id) => {
            let id = WindowId(id);
            agents().surfaces.remove(&id);
            viewer.windows.remove(&id);
            viewer.active.remove(&id);
            display().post(move |on| {
                if let Some(stage) = on.stages.remove(&id) {
                    stage.close();
                }
            });
        }
    }
    Ok(())
}

/// A window's title, and where its program runs.
fn titled(title: &str, host: &str) -> String {
    format!("{title} on {}", host_name(host))
}

/// A size a window can have, whatever was asked for.
fn sane(size: Size<Pixels>) -> Size<Pixels> {
    let side = |p: Pixels| px(p.0.clamp(1.0, 16384.0));
    Size { width: side(size.width), height: side(size.height) }
}

impl Opening {
    fn params(self, host: &str) -> WindowParams {
        let popup = matches!(self.kind, WindowKind::Popup { .. } | WindowKind::Tip { .. });
        let title = if popup { self.title } else { titled(&self.title, host) };
        WindowParams {
            bounds: Bounds { origin: point(px(0.), px(0.)), size: sane(self.size) },
            titlebar: Some(crate::TitlebarOptions { title: Some(title.into()), appears_transparent: false, traffic_light_position: None }),
            kind: self.kind,
            is_resizable: self.resizable,
            toplevel_tag: Some(olo_protocol::far::tag(self.toplevel_tag.as_deref(), host)),
            app_id: Some(self.app_id.chars().filter(|c| !c.is_control()).take(200).collect()).filter(|id: &String| !id.is_empty()),
            layer_shell: None,
            dialog: self.dialog,
            fullscreen: self.fullscreen,
            foreign_parent: None,
            opener: self.opener,
            session_lock_output: None,
            background: self.background,
            decorations: WindowDecorations::Server,
            window_min_size: self.min_size.map(sane),
            window_max_size: self.max_size.map(sane),
            // (A group raised as one is of this computer's windows.)
            raise_group: None,
            no_parent: self.no_parent,
            closes_with_parent: self.closes_with_parent,
        }
    }
}

#[cfg(test)]
mod tests;
