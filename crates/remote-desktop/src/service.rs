//! The service: answers on the ticked networks' own addresses while
//! Remote Desktop is on and nothing otherwise, runs each connection's
//! handshake, gives one device the session at a time, and says what it
//! is doing (`olo_protocol::remote_desktop::State`). It waits on what
//! changes (its settings, the networks, connections) and on nothing else.
//!
//! It runs one of two ways (design 4.11). Usually the person's session
//! starts it, and it ends with the session. With “Allow connections
//! before sign-in” ticked and the person enrolled, the person's own user
//! unit (`--before-sign-in`) serves instead, from the computer's start:
//! the session's copy writes what NLA needs, starts the unit and stands
//! by, and takes over again once the box is unticked and the unit has
//! stopped. Either switch waits until no device is connected. The unit
//! takes a device to the person's own session if they're signed in, and
//! to the login screen through `olo-login` otherwise.

use std::{
    collections::{BTreeMap, HashMap},
    io::Write as _,
    net::{IpAddr, SocketAddr},
    os::{
        fd::{FromRawFd as _, OwnedFd},
        unix::net::UnixStream,
    },
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use ironrdp_server::{PendingSession, RdpServer, ServerError, ServerEvent};
use olo_greet::remote::{self as login, FromLogin, RemoteDevice, ToLogin};
use olo_protocol::remote_desktop::{self as rd, CantListen, CantStart, Connected, Connection, Device, Listening, Network, Present, Recent, Refusal, Settings, State, Status};
use tokio::{
    io::{AsyncBufReadExt as _, BufReader},
    net::{TcpListener, TcpStream},
    sync::{mpsc, watch},
    task::{AbortHandle, JoinHandle},
};
use zeroize::Zeroizing;

use crate::{
    cert,
    limits::Limits,
    net,
    notices::{self, Told},
    secret, server,
    session::{Attach, Place, Session, SoundAt},
    tailscale,
};

/// How long `olo-login` may take to answer, and to close its connection
/// once the device has gone: only hang guards.
const LOGIN_GUARD: Duration = Duration::from_secs(30);
/// How long a device that passed the password waits for the one before
/// it to give the computer back: past that it is turned away, since
/// app_server takes one remote session at a time.
const TAKEOVER_GUARD: Duration = Duration::from_secs(30);
/// How long the session's task may take to give the computer back once
/// the connection has ended: only a hang guard.
const CLOSE_GUARD: Duration = Duration::from_secs(30);
/// Connections accepted and not yet looked at, at most: more are closed
/// at once (the limits turn most away anyway).
const ACCEPTED: usize = 16;
/// How long app_server may take to answer `KeepAwake`: only a hang
/// guard.
const AWAKE_GUARD: Duration = Duration::from_secs(10);
/// How long after the unit's process ended, while systemd starts it
/// again, the service looks at the unit again.
const UNIT_RECHECK: Duration = Duration::from_secs(10);

/// Which copy of the service this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// The person's session's child.
    Session,
    /// The person's user unit, before sign-in (`--before-sign-in`).
    Unit,
}

/// What wakes the service from other threads.
#[derive(Debug)]
pub enum Wake {
    /// The settings changed.
    Settings,
    /// The keyring's file changed (it was unlocked, or locked).
    Keyring,
    /// Preferences stored a new password (`rd::new_password_path`), or,
    /// for the unit, the password's file changed.
    NewPassword,
    /// Who may answer before sign-in on this computer changed.
    Enrolled,
    /// An address or a link changed.
    Network,
    /// The Wi-Fi networks joined: each adapter and its network's name.
    Wifi(Vec<(String, String)>),
    /// `olo-remote-desktop --disconnect` (SIGUSR1).
    Disconnect,
    /// The state file changed: the unit started or stopped serving (the
    /// session's copy alone heeds it, while it stands by).
    Unit,
    /// The lock screen told of a wrong password
    /// (`rd::lock_wrong_path` grew).
    WrongAtLockScreen,
    /// The person came back to the computer (`rd::seen_path` changed).
    Seen,
    /// This program's file was replaced (an upgrade): the unit starts
    /// again as the new one once no device is connected or at the
    /// password.
    Upgrade,
    /// The service is asked to end (SIGTERM, SIGINT).
    Stop,
}

/// How the service ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// Asked to, or (the unit) no longer wanted.
    Stopped,
    /// To start again as the program's new file ([`Wake::Upgrade`]).
    Upgrade,
}

/// A connection a listener took.
struct Accepted {
    stream: TcpStream,
    peer: SocketAddr,
    /// The address it came to (its listener's).
    local: SocketAddr,
}

/// What the service's own tasks tell it.
enum Done {
    Handshake {
        peer: SocketAddr,
        local: SocketAddr,
        network: Network,
        session: Arc<Session>,
        server: Box<RdpServer>,
        result: Result<Box<PendingSession>, Failed>,
    },
    /// A listener stopped on an error it can't wait out.
    ListenFailed {
        addr: SocketAddr,
        error: String,
    },
    /// Connection `id` has ended and the computer is given back; it came
    /// to the login screen and never signed in there.
    Ended {
        id: u64,
        did_not_sign_in: bool,
    },
    /// A wrong password at the login screen, from device `id`
    /// (`olo-login` counts them, and tells nothing else).
    WrongAtLoginScreen {
        id: u64,
    },
    /// Whether the computer's speakers are silent, or where device `id`
    /// wants the sound, changed.
    Speakers {
        id: u64,
    },
    /// A handshake's task ended without saying how (a panic in IronRDP,
    /// or stopped).
    Lost,
    /// The unit's process `pid` has ended.
    UnitGone {
        pid: i32,
    },
    /// Time to look at the unit again, while systemd starts it again.
    UnitCheck,
}

/// Held by a handshake's task: if the task ends without its answer (a
/// panic on what a client sent, or stopped), the service still gives back
/// its place among those waiting at the password.
struct Handshaking(Option<mpsc::UnboundedSender<Done>>);

impl Handshaking {
    fn answer(mut self, done: Done) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(done);
        }
    }
}

impl Drop for Handshaking {
    fn drop(&mut self) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(Done::Lost);
        }
    }
}

/// Held by a session's task: however it ends (a panic too), the session
/// stops and the service hears it ended.
struct Over {
    id: u64,
    session: Arc<Session>,
    ended: watch::Sender<bool>,
    done: mpsc::UnboundedSender<Done>,
}

impl Drop for Over {
    fn drop(&mut self) {
        self.session.stop();
        let _ = self.ended.send(true);
        let _ = self.done.send(Done::Ended { id: self.id, did_not_sign_in: did_not_sign_in(&self.session) });
    }
}

/// Whether a connection came to the login screen and never signed in.
fn did_not_sign_in(session: &Session) -> bool {
    session.at_login.load(SeqCst) && !session.signed_in.load(SeqCst)
}

enum Failed {
    /// A wrong user name or password.
    WrongPassword,
    /// Anything else: a dropped connection, a client that doesn't speak
    /// NLA, the time up.
    Other,
}

/// The device connected now.
struct Current {
    id: u64,
    session: Arc<Session>,
    address: IpAddr,
    connected: Connected,
    /// True once its connection has ended and app_server has given the
    /// computer back.
    ended: watch::Receiver<bool>,
}

/// A listener on one address.
struct Listener {
    /// The network its connections come over (another Wi-Fi network can
    /// give the same address, and the listener stays).
    network: Network,
    task: JoinHandle<()>,
}

/// What NLA checks and TLS shows, while Remote Desktop is on.
pub struct Keys {
    pub tls: Arc<rustls::ServerConfig>,
    pub public_key: Vec<u8>,
    pub fingerprint: String,
    pub credential: Zeroizing<String>,
}

/// Every network the computer is on and its addresses, given the Wi-Fi
/// networks joined (each adapter and its network's name).
pub type Addresses = dyn Fn(&[(String, String)]) -> BTreeMap<Network, Vec<IpAddr>> + Send + Sync;

/// How the unit stands, as systemd says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitRun {
    /// Running, or starting (again).
    Running,
    /// Stopped or failed: systemd won't start it again by itself.
    Stopped,
}

/// What the service reads and reaches outside itself: the person's
/// files and sockets, the system's addresses, the keyring. A test gives
/// it a world of its own, so it touches nothing of the person's session.
pub struct World {
    pub mode: Mode,
    pub settings: PathBuf,
    pub state: PathBuf,
    pub recent: PathBuf,
    /// app_server's Remote Desktop socket.
    pub app_server: PathBuf,
    /// The Wayland display REMOTE-1 is captured from (None:
    /// `WAYLAND_DISPLAY`'s).
    pub wayland: Option<String>,
    pub port: u16,
    pub present: Box<Addresses>,
    /// The keys, or why they can't be had.
    pub keys: Box<dyn Fn() -> Result<Keys, (CantStart, String)> + Send + Sync>,
    pub tailscale_name: Box<dyn Fn() -> Option<String> + Send + Sync>,
    pub whois: Box<dyn Fn(SocketAddr) -> Option<String> + Send + Sync>,
    /// Keep the computer awake until what it returns is dropped.
    pub keep_awake: Box<dyn Fn() -> Option<Box<dyn Send>> + Send + Sync>,
    /// Told each state as it's published.
    pub published: Box<dyn Fn(&State) + Send + Sync>,
    /// Where the person's sessions offer their app_server's socket: the
    /// unit attaches to one there, or waits there for the session the
    /// person signs in to.
    pub runtime: PathBuf,
    /// `olo-login`'s socket for the login screen.
    pub login: PathBuf,
    /// What NLA checks before sign-in (`rd::nla_path`).
    pub nla: PathBuf,
    /// Who may answer before sign-in on this computer.
    pub enrolled: Box<dyn Fn() -> Option<String> + Send + Sync>,
    /// The unit started and set to start with the computer (true), or set
    /// not to (false).
    pub unit: Box<dyn Fn(bool) -> Result<(), String> + Send + Sync>,
    /// How the unit stands now.
    pub unit_state: Box<dyn Fn() -> UnitRun + Send + Sync>,
    /// Where the lock screen tells of wrong passwords
    /// (`rd::lock_wrong_path`).
    pub lock_wrong: PathBuf,
    /// When the person last came back to the computer (`rd::seen_path`).
    pub seen: PathBuf,
    /// Whether the person is at the computer's desktop now, unlocked
    /// (app_server says).
    pub at_desktop: Box<dyn Fn() -> bool + Send + Sync>,
    /// Show a notice.
    pub notice: Box<dyn Fn(Told) + Send + Sync>,
}

impl World {
    /// The person's own, for the session's child or the unit.
    pub fn real(mode: Mode) -> World {
        World {
            mode,
            settings: Settings::path(),
            state: State::path(),
            recent: Recent::path(),
            app_server: rd::socket(&olo_xdg::runtime_dir(), &olo_xdg::display_name()),
            wayland: None,
            port: rd::PORT,
            present: Box::new(net::present),
            keys: Box::new(move || {
                let identity = cert::load_or_make(&rd::kept_dir()).map_err(|e| (CantStart::Certificate, e))?;
                // (The unit can't open the keyring: it reads the file the
                // session's copy wrote from it.)
                let credential = match mode {
                    Mode::Session => secret::credential(&secret::load_or_make().map_err(|e| (CantStart::Password, e))?),
                    Mode::Unit => read_nla(&rd::nla_path()).map_err(|e| (CantStart::Password, e))?,
                };
                Ok(Keys { tls: identity.tls, public_key: identity.public_key, fingerprint: identity.fingerprint, credential })
            }),
            tailscale_name: Box::new(tailscale::own_name),
            whois: Box::new(tailscale::whois),
            keep_awake: Box::new(move || keep_awake(mode)),
            published: Box::new(|_| {}),
            runtime: olo_xdg::runtime_dir(),
            login: PathBuf::from(login::SOCKET),
            nla: rd::nla_path(),
            enrolled: Box::new(|| login::enrolled(Path::new("/"), true)),
            unit: Box::new(|on| if on { start_unit() } else { olo_system::systemd::user_disable(rd::UNIT).map_err(|e| e.to_string()) }),
            unit_state: Box::new(|| match olo_system::systemd::user_unit(rd::UNIT) {
                Ok(u) if !u.loaded || u.active == "failed" || u.active == "inactive" => UnitRun::Stopped,
                // (Can't be asked now: looked at again.)
                _ => UnitRun::Running,
            }),
            lock_wrong: rd::lock_wrong_path(),
            seen: rd::seen_path(),
            at_desktop: Box::new(|| {
                let Ok(mut c) = olo_protocol::Client::connect() else { return false };
                matches!(c.request(&olo_protocol::Request::PowerStatus), Ok(olo_protocol::Reply::Power { status }) if !status.locked)
            }),
            notice: Box::new(show_notice),
        }
    }
}

/// What keeps the computer awake for Remote Desktop. The session's copy:
/// its app_server's `KeepAwake` for sleep alone, so the computer doesn't
/// sleep for idleness while the displays still dim, turn off and lock on
/// their own timers. The unit: logind's locks, which let a person still
/// put the computer to sleep (`block-weak`), and the same `KeepAwake` of
/// the session the person is signed in to, when there is one.
fn keep_awake(mode: Mode) -> Option<Box<dyn Send>> {
    match mode {
        Mode::Session => {
            let socket = olo_protocol::socket_path()?;
            let watched = socket.clone();
            Some(Box::new(app_server_awake(move || Some(socket.clone()), watched)))
        }
        Mode::Unit => {
            let (who, why) = ("Olo Remote Desktop", "A device may connect over Remote Desktop");
            let sleep = olo_system::power::sleep_lock(who, why).map_err(|e| eprintln!("olo-remote-desktop: the computer can't be kept from sleeping: {e}")).ok();
            let idle = olo_system::power::inhibit("idle", who, why, true).map_err(|e| eprintln!("olo-remote-desktop: the computer can't be kept from idling: {e}")).ok();
            let runtime = olo_xdg::runtime_dir();
            let find = {
                let runtime = runtime.clone();
                move || live_socket(&runtime).map(|(_, display)| runtime.join(format!("olo-{display}.sock")))
            };
            Some(Box::new((sleep, idle, app_server_awake(find, runtime))))
        }
    }
}

/// A connection to a session's app_server holding `KeepAwake`, while it
/// lives: made again when app_server starts again (a reload closes it),
/// and when a session comes. Dropping it lets go.
struct AppServerAwake {
    stop: Arc<AtomicBool>,
    /// The connection held, to shut it as this is dropped.
    held: Arc<Mutex<Option<UnixStream>>>,
    poke: std::sync::mpsc::SyncSender<()>,
}

impl Drop for AppServerAwake {
    fn drop(&mut self) {
        self.stop.store(true, SeqCst);
        if let Some(held) = self.held.lock().unwrap().take() {
            let _ = held.shutdown(std::net::Shutdown::Both);
        }
        let _ = self.poke.try_send(());
    }
}

/// Hold `KeepAwake` on the app_server `find` names, on a thread of its
/// own: waits on the connection held, and while there is none, on
/// `watched` changing (where the socket would come).
fn app_server_awake(find: impl Fn() -> Option<PathBuf> + Send + 'static, watched: PathBuf) -> AppServerAwake {
    let (poke, poked) = std::sync::mpsc::sync_channel(1);
    let (stop, held) = (Arc::new(AtomicBool::new(false)), Arc::new(Mutex::new(None)));
    let (stopping, holding, changed) = (Arc::clone(&stop), Arc::clone(&held), poke.clone());
    let started = std::thread::Builder::new().name("rd-awake".into()).spawn(move || {
        let _watch = olo_watch::watch([watched], move |_| {
            let _ = changed.try_send(());
        });
        while !stopping.load(SeqCst) {
            // (A hang guard on the ask alone; the connection is then held.)
            let client = find().and_then(|path| olo_protocol::Client::connect_to_until(&path, Instant::now() + AWAKE_GUARD).ok()).and_then(|mut c| {
                c.request(&olo_protocol::Request::KeepAwake { why: "Remote Desktop".into(), sleep_only: true }).ok()?;
                c.clear_deadline().ok()?;
                Some(c)
            });
            let Some(mut client) = client else {
                // (None there now: until something changes where it would be.)
                let _ = poked.recv();
                continue;
            };
            *holding.lock().unwrap() = client.closer().ok();
            // (Dropped meanwhile: it saw no connection to shut.)
            if stopping.load(SeqCst) {
                break;
            }
            // Held until app_server closes it (or it is shut here); then
            // at once again, for an app_server that started again in place.
            while client.read().is_ok() {}
            *holding.lock().unwrap() = None;
            let _ = poked.try_recv();
        }
    });
    if let Err(e) = started {
        eprintln!("olo-remote-desktop: the screens can't be kept awake: {e}");
    }
    AppServerAwake { stop, held, poke }
}

/// A notice, as Remote Desktop's: its monitor, and a click that opens
/// its panel.
fn show_notice(told: Told) {
    use olo_kit_base::notify::{Note, NoteEvent, Notifier};
    static NOTES: std::sync::OnceLock<Notifier> = std::sync::OnceLock::new();
    let notes = NOTES.get_or_init(|| {
        Notifier::with_events("Remote Desktop", "olo-preferences", |e| {
            if let NoteEvent::Action { key, .. } = e
                && key == "default"
            {
                let _ = olo_xdg::spawn_detached("olo-preferences remote-desktop");
            }
        })
    });
    notes.show(None, Note::new(told.title).body(told.body).icon("remote-desktop").shows(["remote-desktop"]).sticky(told.sticky));
}

/// The unit's file (in the person's systemd folder, naming this
/// program) written, the unit set to start with the computer, and
/// started.
fn start_unit() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe = exe.to_string_lossy().trim_end_matches(" (deleted)").replace('%', "%%").replace('"', "\\\"");
    let dir = olo_xdg::config_dir().parent().map(|c| c.join("systemd/user")).ok_or("no settings folder")?;
    let text = format!(
        "[Unit]\nDescription=Olo Remote Desktop, before sign-in\n\n[Service]\nExecStart=\"{exe}\" --before-sign-in\nExecStopPost=\"{exe}\" --restore-sound\nRestart=on-failure\n\n[Install]\nWantedBy=default.target\n"
    );
    let path = dir.join(rd::UNIT);
    if std::fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    olo_system::systemd::user_enable(rd::UNIT).map_err(|e| e.to_string())
}

/// What NLA checks, written for the unit: the person's alone (0600),
/// whole or not at all. Never logged (the design's invariant 10).
fn write_nla(path: &Path, credential: &str) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let dir = path.parent().ok_or("no folder")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let part = path.with_extension("part");
    let _ = std::fs::remove_file(&part);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&part).map_err(|e| format!("{}: {e}", part.display()))?;
    f.write_all(credential.as_bytes()).and_then(|()| f.sync_all()).map_err(|e| format!("{}: {e}", part.display()))?;
    std::fs::rename(&part, path).map_err(|e| format!("{}: {e}", path.display()))
}

fn read_nla(path: &Path) -> Result<Zeroizing<String>, String> {
    let text = Zeroizing::new(std::fs::read_to_string(path).map_err(|_| "the password for before sign-in isn't there".to_owned())?);
    let credential = Zeroizing::new(text.trim().to_owned());
    if !credential.starts_with("$NTLM$:") || credential.len() != 39 {
        return Err("the password for before sign-in is damaged".into());
    }
    Ok(credential)
}

/// A session's app_server socket in `runtime` that something listens on
/// (`/proc/net/unix`: a socket left by one that crashed has no listener),
/// and its display.
pub fn live_socket(runtime: &Path) -> Option<(PathBuf, String)> {
    use std::os::unix::ffi::OsStrExt as _;
    // (Bytes: another program's socket may have a name that isn't UTF-8.)
    let listening = std::fs::read("/proc/net/unix").ok()?;
    std::fs::read_dir(runtime).ok()?.flatten().find_map(|entry| {
        let path = entry.path();
        let display = rd::display_of(&path)?;
        let name = path.as_os_str().as_bytes();
        // (Flags 00010000: a listening socket. Its path ends the line.)
        let live = listening.split(|&b| b == b'\n').any(|l| {
            let flags = l.split(|&b| b == b' ').filter(|f| !f.is_empty()).nth(3);
            flags == Some(b"00010000".as_slice()) && l.strip_suffix(name).is_some_and(|head| head.ends_with(b" "))
        });
        live.then_some((path, display))
    })
}

/// What `olo-login` answered.
enum LoginScreen {
    /// The login screen for the device: `olo-login`'s connection, which
    /// goes on to say each wrong password and the sign-in, and one to the
    /// login screen's app_server.
    Attached(UnixStream, UnixStream),
    Refused(login::Refusal),
    Failed(String),
}

fn ask_login(path: &Path, device: &Device) -> LoginScreen {
    let ask = || -> Result<LoginScreen, String> {
        let stream = UnixStream::connect(path).map_err(|e| format!("{}: {e}", path.display()))?;
        stream.set_read_timeout(Some(LOGIN_GUARD)).map_err(|e| e.to_string())?;
        let device = RemoteDevice { name: device.name.clone(), network: device.network.clone() };
        // (`olo-login` turns a caller it won't serve away as it connects,
        // so the ask may meet a closed connection with the answer in it.)
        let asked = (&stream).write_all(&login::line(&ToLogin::LoginScreen { device }));
        let (line, fd) = rd::read_line_with_fd(&stream, login::MOST_LINE).map_err(|e| asked.err().map_or_else(|| e.to_string(), |a| a.to_string()))?;
        match serde_json::from_slice::<FromLogin>(&line) {
            Ok(FromLogin::Attached) => {
                let fd = fd.ok_or("no connection came with the answer")?;
                stream.set_read_timeout(None).map_err(|e| e.to_string())?;
                Ok(LoginScreen::Attached(stream, UnixStream::from(fd)))
            }
            Ok(FromLogin::Refused { why }) => Ok(LoginScreen::Refused(why)),
            _ => Err("olo-login gave no answer".into()),
        }
    };
    ask().unwrap_or_else(LoginScreen::Failed)
}

/// Before sign-in: the person's own session if they are signed in, the
/// login screen otherwise, through `olo-login`; turned away when someone
/// else is signed in. Only once the device before it has gone, since
/// either holds one device at a time.
async fn attach_before_sign_in(world: &Arc<World>, session: &Arc<Session>, id: u64, done: &mpsc::UnboundedSender<Done>) {
    let attach = if let Some((socket, display)) = live_socket(&world.runtime) {
        Attach::Desktop { socket, display: Some(display) }
    } else {
        let (path, device) = (world.login.clone(), session.device());
        match tokio::task::spawn_blocking(move || ask_login(&path, &device)).await.unwrap_or_else(|e| LoginScreen::Failed(e.to_string())) {
            LoginScreen::Attached(stream, app_server) => {
                follow_login(stream, Arc::clone(session), id, done.clone());
                Attach::LoginScreen { app_server, runtime: world.runtime.clone() }
            }
            LoginScreen::Refused(login::Refusal::SomeoneSignedIn) => {
                record(&world.recent, |r| {
                    if let Some(e) = r.connections.iter_mut().rev().find(|e| e.id == id) {
                        e.refused = Some(Refusal::SomeoneSignedIn);
                    }
                });
                Attach::Denied
            }
            LoginScreen::Refused(why) => {
                eprintln!("olo-remote-desktop: olo-login didn't give the login screen: {why:?}");
                Attach::Denied
            }
            LoginScreen::Failed(e) => {
                eprintln!("olo-remote-desktop: the login screen can't be reached: {e}");
                Attach::Denied
            }
        }
    };
    *session.attach.lock().unwrap() = Some(attach);
}

/// What `olo-login` says while the device is at the login screen: each
/// wrong password, to the service; the sign-in, to the session. Its
/// connection is closed when the device goes, which gives the login
/// screen back to everyone.
fn follow_login(stream: UnixStream, session: Arc<Session>, id: u64, done: mpsc::UnboundedSender<Done>) {
    session.at_login.store(true, SeqCst);
    session.login_open.send_replace(true);
    tokio::task::spawn_local(async move {
        let stream = stream.set_nonblocking(true).ok().and_then(|()| tokio::net::UnixStream::from_std(stream).ok());
        if let Some(stream) = stream {
            let mut lines = BufReader::new(stream).lines();
            let mut place = session.place.subscribe();
            loop {
                tokio::select! {
                    line = lines.next_line() => match line {
                        Ok(Some(line)) => match serde_json::from_str::<FromLogin>(&line) {
                            Ok(FromLogin::WrongPassword) => {
                                let _ = done.send(Done::WrongAtLoginScreen { id });
                            }
                            Ok(FromLogin::SignedIn) => session.signed_in.store(true, SeqCst),
                            _ => {}
                        },
                        _ => break,
                    },
                    _ = place.wait_for(|p| *p == Place::Nowhere && session.stopping()) => break,
                }
            }
        }
        session.login_open.send_replace(false);
    });
}

/// Change the connections of late, newest last, at most
/// [`Recent::MOST`].
fn record(path: &Path, change: impl FnOnce(&mut Recent)) {
    let mut recent = Recent::load_from(path);
    change(&mut recent);
    let extra = recent.connections.len().saturating_sub(Recent::MOST);
    recent.connections.drain(..extra);
    if let Err(e) = recent.save_to(path) {
        eprintln!("olo-remote-desktop: recent connections can't be written: {e}");
    }
}

/// Whether the state file is the unit's, and its process is there.
fn unit_serving(state: &Path) -> bool {
    let s = State::load_from(state);
    // SAFETY: signal 0 only asks whether the process is there.
    i32::try_from(s.pid).is_ok_and(|pid| pid > 0 && unsafe { libc::kill(pid, 0) } == 0)
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The account's user name, which a device signs in with.
pub fn user() -> String {
    // SAFETY: getpwuid_r into a buffer of ours.
    unsafe {
        let mut pw: libc::passwd = std::mem::zeroed();
        let mut out: *mut libc::passwd = std::ptr::null_mut();
        let mut buf = vec![0 as libc::c_char; 4096];
        if libc::getpwuid_r(libc::getuid(), &mut pw, buf.as_mut_ptr(), buf.len(), &mut out) == 0 && !out.is_null() {
            return std::ffi::CStr::from_ptr(pw.pw_name).to_string_lossy().into_owned();
        }
    }
    std::env::var("USER").unwrap_or_default()
}

/// Whether a handshake ended on a wrong user name or password: sspi's
/// `LogonDenied` or `NoCredentials`, anywhere in the error's chain.
pub fn wrong_password(error: &ServerError) -> bool {
    let mut at: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(e) = at {
        if let Some(sspi) = e.downcast_ref::<sspi::Error>() {
            return matches!(sspi.error_type, sspi::ErrorKind::LogonDenied | sspi::ErrorKind::NoCredentials);
        }
        at = e.source();
    }
    false
}

/// TCP keepalive: a device that vanished (a laptop shut) is noticed in
/// about a minute.
fn keepalive(stream: &TcpStream) {
    use std::os::fd::AsRawFd as _;
    let fd = stream.as_raw_fd();
    let set = |level, name, value: libc::c_int| {
        // SAFETY: an int option on our own socket.
        unsafe { libc::setsockopt(fd, level, name, (&raw const value).cast(), size_of::<libc::c_int>() as libc::socklen_t) };
    };
    set(libc::SOL_SOCKET, libc::SO_KEEPALIVE, 1);
    set(libc::IPPROTO_TCP, libc::TCP_KEEPIDLE, 30);
    set(libc::IPPROTO_TCP, libc::TCP_KEEPINTVL, 10);
    set(libc::IPPROTO_TCP, libc::TCP_KEEPCNT, 3);
}

pub struct Service {
    settings: Settings,
    wifi: Vec<(String, String)>,
    present: BTreeMap<Network, Vec<IpAddr>>,
    listeners: HashMap<SocketAddr, Listener>,
    accepted: mpsc::Sender<Accepted>,
    cant: Option<(String, CantListen)>,
    keys: Option<Keys>,
    /// Why the keys can't be had, while they can't.
    cant_start: Option<CantStart>,
    tailscale_name: Option<String>,
    limits: Limits,
    current: Option<Current>,
    /// The connections this copy began whose rows haven't ended yet.
    open_rows: HashMap<u64, Arc<Session>>,
    /// The last connection's number ([`Service::new_id`]).
    last_id: u64,
    /// The handshakes under way, to stop as the unit takes over.
    handshakes: Vec<AbortHandle>,
    done: mpsc::UnboundedSender<Done>,
    awake: Option<Box<dyn Send>>,
    user: String,
    world: Arc<World>,
    /// The session's copy, while the unit serves.
    standing_by: bool,
    /// The unit couldn't be started, or stopped for good: this copy
    /// serves until the settings change.
    unit_failed: bool,
    /// The unit's copy of the password is older than the keyring's: written
    /// again at the next chance.
    nla_stale: bool,
    /// The unit's process followed, and whether a look at it is due.
    unit_pid: Option<i32>,
    unit_recheck: bool,
    /// The unit, once it is to end.
    quit: bool,
    /// The unit, once its program has been replaced.
    upgrade: bool,
    /// How far the lock screen's word of wrong passwords has been read
    /// (`World::lock_wrong`).
    lock_wrong: u64,
    /// When the person last came back to the computer, as last read.
    seen: Option<u64>,
}

impl Service {
    /// Run until asked to stop. `wake` carries what other threads saw.
    pub async fn run(world: World, mut wake: mpsc::UnboundedReceiver<Wake>) -> Exit {
        let (done_tx, mut done) = mpsc::unbounded_channel();
        let (accepted_tx, mut accepted) = mpsc::channel(ACCEPTED);
        let mut s = Service {
            settings: Settings::load_from(&world.settings),
            wifi: Vec::new(),
            present: BTreeMap::new(),
            listeners: HashMap::new(),
            accepted: accepted_tx,
            cant: None,
            keys: None,
            cant_start: None,
            tailscale_name: None,
            limits: Limits::default(),
            current: None,
            open_rows: HashMap::new(),
            last_id: 0,
            handshakes: Vec::new(),
            done: done_tx,
            awake: None,
            user: user(),
            world: Arc::new(world),
            standing_by: false,
            unit_failed: false,
            nla_stale: false,
            unit_pid: None,
            unit_recheck: false,
            quit: false,
            upgrade: false,
            lock_wrong: 0,
            seen: None,
        };
        // (What the lock screen told of before this start counts for no one.)
        s.lock_wrong = rd::wrong_at_lock_since(&s.world.lock_wrong, 0).1;
        s.seen = rd::seen_at(&s.world.seen);
        s.apply().await;
        // (The person signed in, or the service started again in their
        // session.)
        if s.world.mode == Mode::Session {
            s.back_at_the_computer().await;
        }
        let exit = loop {
            if s.quit {
                break Exit::Stopped;
            }
            if s.upgrade && s.idle() {
                break Exit::Upgrade;
            }
            tokio::select! {
                w = wake.recv() => match w {
                    Some(Wake::Stop) | None => break Exit::Stopped,
                    Some(w) => s.woken(w).await,
                },
                Some(a) = accepted.recv() => s.accepted(a),
                Some(d) = done.recv() => s.done(d).await,
            }
        };
        s.settings.enabled = false;
        s.disconnect();
        s.stop_listening().await;
        s.abort_handshakes();
        if let Some(c) = s.current.take() {
            let mut ended = c.ended;
            let _ = tokio::time::timeout(CLOSE_GUARD, ended.wait_for(|e| *e)).await;
        }
        // Every connection's row ends: as it ended, or now.
        while let Ok(d) = done.try_recv() {
            if let Done::Ended { id, did_not_sign_in } = d {
                s.end_row(id, did_not_sign_in);
            }
        }
        let open: Vec<(u64, bool)> = s.open_rows.iter().map(|(id, session)| (*id, did_not_sign_in(session))).collect();
        for (id, did_not_sign_in) in open {
            s.end_row(id, did_not_sign_in);
        }
        // (While the unit serves, the state is the unit's.)
        if !s.standing_by {
            let _ = std::fs::remove_file(&s.world.state);
        }
        exit
    }

    /// No device is connected or at the password.
    fn idle(&mut self) -> bool {
        self.handshakes.retain(|h| !h.is_finished());
        self.current.is_none() && self.handshakes.is_empty()
    }

    async fn woken(&mut self, w: Wake) {
        match w {
            Wake::Settings => {
                self.settings = Settings::load_from(&self.world.settings);
                self.unit_failed = false;
                if !self.settings.enabled && self.world.mode == Mode::Session {
                    self.keys = None;
                }
                // (Sound and the clipboard follow their boxes at once.)
                if let Some(c) = &self.current {
                    c.session.follow(self.settings.sound, self.settings.clipboard);
                }
                self.apply().await;
            }
            // (Unlocked: the keys can be read now.)
            Wake::Keyring => {
                if self.keys.is_none() {
                    self.apply().await;
                }
            }
            Wake::NewPassword => self.keys_again().await,
            Wake::Enrolled => {
                self.unit_failed = false;
                self.apply().await;
            }
            Wake::Unit => {
                if self.standing_by {
                    self.apply().await;
                }
            }
            Wake::Network => self.apply().await,
            Wake::Wifi(wifi) => {
                if wifi != self.wifi {
                    self.wifi = wifi;
                    self.apply().await;
                }
            }
            Wake::Disconnect => self.disconnect(),
            Wake::WrongAtLockScreen => self.wrong_at_lock_screen(),
            Wake::Seen => {
                if self.world.mode == Mode::Session {
                    self.seen_again();
                }
            }
            Wake::Upgrade => self.upgrade = self.world.mode == Mode::Unit,
            Wake::Stop => {}
        }
    }

    /// A number for a new connection, larger than any before it: the
    /// time in nanoseconds, so the session's copy and the unit, which
    /// keep the same Recent Connections, never give the same one.
    fn new_id(&mut self) -> u64 {
        let at = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
        self.last_id = at.max(self.last_id + 1);
        self.last_id
    }

    /// Whether the unit is the copy that serves: “Allow connections before
    /// sign-in” ticked, Remote Desktop on, and this person the one enrolled.
    fn before_sign_in(&self) -> bool {
        self.settings.enabled && self.settings.before_sign_in && (self.world.enrolled)().as_deref() == Some(self.user.as_str())
    }

    /// The session's copy: stand by while the unit serves. True while it
    /// does. It stands by only once the unit can serve (the password's
    /// file written, the unit started); otherwise it goes on serving.
    async fn stand_by(&mut self) -> bool {
        if self.before_sign_in() && !self.unit_failed {
            // (Its device first: the unit takes over once it has gone.)
            if self.current.is_some() {
                return false;
            }
            if !self.standing_by {
                // What NLA checks before sign-in, from the keyring.
                if self.keys.is_none() {
                    self.load_keys().await;
                }
                let Some(keys) = &self.keys else { return false };
                if let Err(e) = write_nla(&self.world.nla, &keys.credential) {
                    eprintln!("olo-remote-desktop: the password for before sign-in can't be written: {e}");
                    return false;
                }
                // (Nothing of this copy's answers from here on: what was
                // at the password goes.)
                self.stop_listening().await;
                self.abort_handshakes();
                self.awake = None;
                if State::load_from(&self.world.state).pid == std::process::id() {
                    let _ = std::fs::remove_file(&self.world.state);
                }
                self.standing_by = true;
                self.nla_stale = false;
                let world = Arc::clone(&self.world);
                if let Err(e) = tokio::task::spawn_blocking(move || (world.unit)(true)).await.map_err(|e| e.to_string()).and_then(|r| r) {
                    eprintln!("olo-remote-desktop: the service for before sign-in can't be started ({e}): this copy answers until the settings change");
                    self.unit_failed = true;
                    self.standing_by = false;
                    self.leave_before_sign_in().await;
                    return false;
                }
            } else if self.nla_stale {
                self.renew_nla().await;
            }
            self.follow_unit();
            return true;
        }
        if self.standing_by {
            // (The unit keeps its device until it goes, then ends.)
            if unit_serving(&self.world.state) {
                self.follow_unit();
                return true;
            }
            self.standing_by = false;
        }
        // (Left from before sign-in, by a unit that couldn't clear it.)
        if self.world.nla.exists() {
            self.leave_before_sign_in().await;
        }
        false
    }

    /// The unit's copy of the password written again from the keyring,
    /// and the keys kept only once it is: what fails is tried again at the
    /// next change.
    async fn renew_nla(&mut self) {
        let world = Arc::clone(&self.world);
        let Ok(Ok(keys)) = tokio::task::spawn_blocking(move || (world.keys)()).await else { return };
        match write_nla(&self.world.nla, &keys.credential) {
            Ok(()) => {
                self.keys = Some(keys);
                self.nla_stale = false;
            }
            Err(e) => eprintln!("olo-remote-desktop: the password for before sign-in can't be written: {e}"),
        }
    }

    /// Follow the unit's process as its state names it: its end is heard
    /// at once (a pidfd), and the service looks at how the unit stands.
    fn follow_unit(&mut self) {
        let Ok(pid) = i32::try_from(State::load_from(&self.world.state).pid) else { return };
        if pid <= 0 || pid.cast_unsigned() == std::process::id() || self.unit_pid == Some(pid) {
            return;
        }
        self.unit_pid = Some(pid);
        let done = self.done.clone();
        // SAFETY: pidfd_open of a process id, its descriptor owned from here.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
        let Ok(fd) = i32::try_from(fd).map_err(drop).and_then(|fd| if fd < 0 { Err(()) } else { Ok(fd) }) else {
            // (Gone already.)
            let _ = done.send(Done::UnitGone { pid });
            return;
        };
        // SAFETY: the descriptor pidfd_open made.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        tokio::task::spawn_local(async move {
            // (Readable once the process has ended.)
            // SAFETY: the AsyncFd owns the descriptor, open until it drops.
            if let Ok(fd) = unsafe { tokio::io::unix::AsyncFd::register_with_interest(fd, tokio::io::Interest::READABLE) } {
                let _ = fd.readable().await;
            }
            let _ = done.send(Done::UnitGone { pid });
        });
    }

    /// The unit's process ended, or it is time to look again: a new one
    /// serving is followed; one systemd starts again is looked at again
    /// soon; one stopped for good leaves this copy to serve.
    async fn unit_check(&mut self) {
        if !self.standing_by {
            return;
        }
        if unit_serving(&self.world.state) {
            self.follow_unit();
            return;
        }
        let world = Arc::clone(&self.world);
        match tokio::task::spawn_blocking(move || (world.unit_state)()).await.unwrap_or(UnitRun::Running) {
            UnitRun::Running => {
                if !self.unit_recheck {
                    self.unit_recheck = true;
                    let done = self.done.clone();
                    tokio::task::spawn_local(async move {
                        tokio::time::sleep(UNIT_RECHECK).await;
                        let _ = done.send(Done::UnitCheck);
                    });
                }
            }
            UnitRun::Stopped => {
                if self.before_sign_in() {
                    eprintln!("olo-remote-desktop: the service for before sign-in stopped: this copy answers until the settings change");
                    self.unit_failed = true;
                }
                self.apply().await;
            }
        }
    }

    /// The unit's file and NLA's, which only the unit needs, gone.
    async fn leave_before_sign_in(&mut self) {
        let _ = std::fs::remove_file(&self.world.nla);
        let world = Arc::clone(&self.world);
        if let Err(e) = tokio::task::spawn_blocking(move || (world.unit)(false)).await.map_err(|e| e.to_string()).and_then(|r| r) {
            eprintln!("olo-remote-desktop: the service for before sign-in can't be stopped: {e}");
        }
    }

    /// The keys read again, after Preferences made a new password (the
    /// old ones kept if they can't be: the keyring locked since). While
    /// the unit serves, its copy of the password is written first.
    async fn keys_again(&mut self) {
        match self.world.mode {
            // (The unit reads its password's file again.)
            Mode::Unit => self.keys = None,
            Mode::Session if self.standing_by => self.nla_stale = true,
            Mode::Session => {
                let world = Arc::clone(&self.world);
                if let Ok(Ok(keys)) = tokio::task::spawn_blocking(move || (world.keys)()).await {
                    self.keys = Some(keys);
                    self.cant_start = None;
                }
            }
        }
        self.apply().await;
    }

    /// The session's copy, as it starts: if the person is at their
    /// desktop now, they are back at the computer. What came while they
    /// were away is said, and the mark moves to now.
    async fn back_at_the_computer(&mut self) {
        if self.current.is_some() || State::load_from(&self.world.state).connected.is_some() {
            return;
        }
        let world = Arc::clone(&self.world);
        if !tokio::task::spawn_blocking(move || (world.at_desktop)()).await.unwrap_or(false) {
            return;
        }
        let at = now();
        self.tell_away(at);
        if let Err(e) = rd::mark_seen(&self.world.seen, at) {
            eprintln!("olo-remote-desktop: {}: {e}", self.world.seen.display());
        }
    }

    /// The lock screen moved the mark: the person unlocked the computer,
    /// with no device connected.
    fn seen_again(&mut self) {
        if let Some(at) = rd::seen_at(&self.world.seen)
            && self.seen.is_none_or(|was| at > was)
        {
            self.tell_away(at);
        }
    }

    /// The notices for what came between the last mark and `to`. (No
    /// mark yet: the service has never run while the person was here, so
    /// no device can have come.)
    fn tell_away(&mut self, to: u64) {
        let Some(from) = self.seen.replace(to) else { return };
        for told in notices::away(&Recent::load_from(&self.world.recent), from, to, now()) {
            (self.world.notice)(told);
        }
    }

    /// The lock screen told of wrong passwords: each typed while the
    /// device connected now was there counts against it, as its wrong
    /// Remote Desktop passwords do, and the fifth ends its connection.
    fn wrong_at_lock_screen(&mut self) {
        let (ids, next) = rd::wrong_at_lock_since(&self.world.lock_wrong, self.lock_wrong);
        self.lock_wrong = next;
        let Some(c) = &self.current else { return };
        let told = ids.iter().filter(|&&id| id == c.id).count();
        let (address, network, name, session) = (c.address, c.connected.network.clone(), c.connected.name.clone(), Arc::clone(&c.session));
        for _ in 0..told {
            if self.wrong(address, network.clone(), Some(name.clone())) {
                session.send(ServerEvent::Quit("five wrong passwords at the lock screen".into()));
                break;
            }
        }
    }

    async fn load_keys(&mut self) {
        let world = Arc::clone(&self.world);
        let keys = tokio::task::spawn_blocking(move || (world.keys)()).await.unwrap_or_else(|e| Err((CantStart::Password, e.to_string())));
        match keys {
            Ok(keys) => {
                self.keys = Some(keys);
                self.cant_start = None;
            }
            Err((why, e)) => {
                eprintln!("olo-remote-desktop: {e}");
                self.keys = None;
                self.cant_start = Some(why);
            }
        }
    }

    /// Bring everything in line with the settings and the networks.
    async fn apply(&mut self) {
        match self.world.mode {
            Mode::Session => {
                if self.stand_by().await {
                    return;
                }
            }
            // The unit ends once it isn't wanted and no device is
            // connected; the session's copy takes over.
            Mode::Unit if !self.before_sign_in() && self.current.is_none() => {
                self.leave_before_sign_in().await;
                self.quit = true;
                return;
            }
            Mode::Unit => {}
        }
        self.present = (self.world.present)(&self.wifi);
        if self.settings.enabled && self.keys.is_none() {
            self.load_keys().await;
        }
        if !self.settings.enabled {
            self.disconnect();
            self.cant_start = None;
        }
        self.listen().await;
        self.keep_awake();
        // (Asked only while Remote Desktop answers over Tailscale. While
        // Tailscale is away, the name it last had stays: a device will use
        // it once Tailscale is back, and the panel shows it.)
        if self.settings.enabled && self.settings.ticked().contains(&Network::Tailscale) && self.present.contains_key(&Network::Tailscale) {
            let world = Arc::clone(&self.world);
            self.tailscale_name = tokio::task::spawn_blocking(move || (world.tailscale_name)()).await.ok().flatten();
        }
        self.publish();
    }

    /// Listen on exactly the ticked networks' addresses while on and able
    /// to check a password; on none otherwise. A listener taken away is
    /// closed before another binds, so the same address can be bound
    /// again at once.
    async fn listen(&mut self) {
        let mut wanted: Vec<(SocketAddr, Network)> = Vec::new();
        if self.settings.enabled && self.keys.is_some() {
            for network in self.settings.ticked() {
                for ip in self.present.get(&network).into_iter().flatten() {
                    wanted.push((SocketAddr::new(*ip, self.world.port), network.clone()));
                }
            }
        }
        let stale: Vec<SocketAddr> = self.listeners.keys().filter(|a| !wanted.iter().any(|(w, _)| w == *a)).copied().collect();
        for addr in stale {
            if let Some(l) = self.listeners.remove(&addr) {
                l.task.abort();
                let _ = l.task.await;
            }
        }
        self.cant = None;
        for (addr, network) in wanted {
            if let Some(l) = self.listeners.get_mut(&addr) {
                l.network = network;
                continue;
            }
            match bind(addr) {
                Ok(listener) => {
                    let task = tokio::task::spawn_local(listen_on(listener, addr, self.accepted.clone(), self.done.clone()));
                    self.listeners.insert(addr, Listener { network, task });
                }
                Err(e) => {
                    let why = if e.kind() == std::io::ErrorKind::AddrInUse { CantListen::PortTaken } else { CantListen::Refused };
                    eprintln!("olo-remote-desktop: {addr} can't be listened on: {e}");
                    self.cant.get_or_insert((addr.ip().to_string(), why));
                }
            }
        }
    }

    /// Every listener closed before this returns: the other copy may bind
    /// the same addresses at once.
    async fn stop_listening(&mut self) {
        for (_, l) in self.listeners.drain() {
            l.task.abort();
            let _ = l.task.await;
        }
    }

    /// Every handshake under way stopped: the device at the password goes.
    fn abort_handshakes(&mut self) {
        for h in self.handshakes.drain(..) {
            h.abort();
        }
    }

    /// Whether a connection that came to `local` over `network` may go on
    /// now: on, its network ticked and still its listener's, and this copy
    /// serving.
    fn answers_on(&self, local: &SocketAddr, network: &Network) -> bool {
        self.settings.enabled && !self.standing_by && self.settings.ticked().contains(network) && self.listeners.get(local).is_some_and(|l| l.network == *network)
    }

    fn keep_awake(&mut self) {
        let want = self.settings.enabled && self.settings.keep_awake;
        if want && self.awake.is_none() {
            self.awake = (self.world.keep_awake)();
        } else if !want {
            self.awake = None;
        }
    }

    fn disconnect(&mut self) {
        if let Some(c) = &self.current {
            c.session.send(ServerEvent::Quit("disconnected at this computer".into()));
        }
    }

    async fn done(&mut self, d: Done) {
        match d {
            Done::Handshake { peer, local, network, session, server, result } => {
                self.limits.done();
                match result {
                    Err(Failed::WrongPassword) => {
                        self.wrong(peer.ip(), network, None);
                    }
                    Err(Failed::Other) => {}
                    // (Turned off, its network unticked, or the unit
                    // taking over, while it was at the password: let it go.)
                    Ok(_) if !self.answers_on(&local, &network) => {}
                    Ok(pending) => {
                        self.limits.right(peer.ip());
                        self.begin(peer, network, session, server, pending).await;
                    }
                }
            }
            Done::ListenFailed { addr, error } => {
                eprintln!("olo-remote-desktop: {addr} stopped listening: {error}");
                if self.listeners.remove(&addr).is_some() {
                    self.cant.get_or_insert((addr.ip().to_string(), CantListen::Refused));
                    self.publish();
                }
            }
            Done::Lost => self.limits.done(),
            Done::WrongAtLoginScreen { id } => {
                if let Some(c) = self.current.as_ref().filter(|c| c.id == id) {
                    let (address, network, name, session) = (c.address, c.connected.network.clone(), c.connected.name.clone(), Arc::clone(&c.session));
                    if self.wrong(address, network, Some(name)) {
                        session.send(ServerEvent::Quit("five wrong passwords at the login screen".into()));
                    }
                }
            }
            Done::Speakers { id } => {
                if let Some(c) = self.current.as_mut().filter(|c| c.id == id) {
                    c.connected.speakers_silent = *c.session.speakers_silent.borrow();
                    c.connected.takes_sound = *c.session.sound_at.borrow() == SoundAt::Device;
                    self.publish();
                }
            }
            Done::Ended { id, did_not_sign_in } => {
                self.end_row(id, did_not_sign_in);
                if self.current.as_ref().is_some_and(|c| c.id == id) {
                    self.current = None;
                }
                // (A switch between the session's copy and the unit waited
                // for this.)
                self.apply().await;
            }
            Done::UnitGone { pid } => {
                if self.unit_pid == Some(pid) {
                    self.unit_check().await;
                }
            }
            Done::UnitCheck => {
                self.unit_recheck = false;
                self.unit_check().await;
            }
        }
    }

    /// Connection `id`'s row says when it ended (once).
    fn end_row(&mut self, id: u64, did_not_sign_in: bool) {
        if self.open_rows.remove(&id).is_none() {
            return;
        }
        let at = now();
        self.record(|r| {
            if let Some(e) = r.connections.iter_mut().rev().find(|e| e.id == id && e.refused.is_none()) {
                e.ended.get_or_insert(at);
                e.did_not_sign_in = did_not_sign_in;
            }
        });
    }

    /// `ip` (the device `from`, once it has a name) gave a wrong
    /// password. Recent Connections keeps one row for an address's wrong
    /// passwords while they count toward turning it away (“3 failed
    /// sign-ins”): a new one once those have aged out, or after a
    /// connection from it. The fifth, which turns the address away, takes
    /// its place. True when it is turned away.
    fn wrong(&mut self, ip: IpAddr, network: Network, from: Option<String>) -> bool {
        let at_instant = Instant::now();
        let refused = self.limits.wrong(ip, at_instant);
        let counting = self.limits.counting(ip, at_instant);
        let (address, at) = (ip.to_string(), now());
        let from = from.unwrap_or_else(|| address.clone());
        self.record(|r| {
            // (The address's last row, if it is one of wrong passwords.)
            let open = r.connections.iter().rposition(|e| e.address == address).filter(|&i| r.connections[i].failed > 0 && r.connections[i].refused.is_none() && r.connections[i].id == 0);
            let row = |refused, failed| Connection { id: 0, at, from, address, network, ended: None, refused, did_not_sign_in: false, failed };
            if refused {
                if let Some(i) = open {
                    r.connections.remove(i);
                }
                r.connections.push(row(Some(Refusal::WrongPasswords), crate::limits::WRONG as u32));
            } else if let Some(i) = open.filter(|_| counting > 1) {
                r.connections[i].failed += 1;
            } else {
                r.connections.push(row(None, 1));
            }
        });
        if refused {
            self.publish();
        }
        refused
    }

    fn accepted(&mut self, a: Accepted) {
        let Accepted { stream, peer, local } = a;
        let Some(network) = self.listeners.get(&local).map(|l| l.network.clone()) else { return };
        // (Refused: the address gave too many wrong passwords, or enough
        // connections are at the password already. Closed at once.)
        if !self.answers_on(&local, &network) || !self.limits.admit(peer.ip(), Instant::now()) {
            return;
        }
        let Some(keys) = &self.keys else {
            self.limits.done();
            return;
        };
        keepalive(&stream);
        let device = Device { name: peer.ip().to_string(), network: net::label(&network) };
        let Ok(session) = Session::new(device, self.settings.sound, self.settings.clipboard) else {
            self.limits.done();
            return;
        };
        let identity = server::Identity { tls: Arc::clone(&keys.tls), public_key: keys.public_key.clone(), user: &self.user, credential: &keys.credential };
        let mut server = Box::new(server::build(&identity, &session, crate::limits::HANDSHAKE));
        let handshaking = Handshaking(Some(self.done.clone()));
        let task = tokio::task::spawn_local(async move {
            let result = match tokio::time::timeout(crate::limits::HANDSHAKE, server.run_connection_handshake(stream)).await {
                Ok(Ok(pending)) => Ok(Box::new(pending)),
                Ok(Err(e)) if wrong_password(&e) => Err(Failed::WrongPassword),
                _ => Err(Failed::Other),
            };
            handshaking.answer(Done::Handshake { peer, local, network, session, server, result });
        });
        self.handshakes.retain(|h| !h.is_finished());
        self.handshakes.push(task.abort_handle());
    }

    /// A device passed the password: the one before it is let go, then
    /// this one gets the session.
    async fn begin(&mut self, peer: SocketAddr, network: Network, session: Arc<Session>, mut server: Box<RdpServer>, pending: Box<PendingSession>) {
        let before = self.current.take().map(|c| {
            c.session.send(ServerEvent::EvictedByOtherConnection);
            c.ended
        });
        let id = self.new_id();
        let name = if network == Network::Tailscale {
            let world = Arc::clone(&self.world);
            tokio::task::spawn_blocking(move || (world.whois)(peer)).await.ok().flatten()
        } else {
            None
        };
        let name = name.unwrap_or_else(|| peer.ip().to_string());
        // (The curtain names it; the name an RDP client claims is never used.)
        session.set_device(Device { name: name.clone(), network: net::label(&network) });
        // (Its boxes as they are now: they may have changed while it was at
        // the password.)
        session.follow(self.settings.sound, self.settings.clipboard);
        let since = now();
        let takes_sound = *session.sound_at.borrow() == SoundAt::Device;
        let connected = Connected { id, name: name.clone(), address: peer.ip().to_string(), network: network.clone(), since, speakers_silent: *session.speakers_silent.borrow(), takes_sound };
        self.record(|r| {
            r.connections.push(Connection {
                id,
                at: since,
                from: name.clone(),
                address: peer.ip().to_string(),
                network: network.clone(),
                ended: None,
                refused: None,
                did_not_sign_in: false,
                failed: 0,
            })
        });
        // (Only what the lock screen tells from now on can be this one's.)
        self.lock_wrong = rd::wrong_at_lock_since(&self.world.lock_wrong, self.lock_wrong).1;
        // A notice once it passes the lock screen or the login screen.
        let (mut passed, world, label) = (session.passed.subscribe(), Arc::clone(&self.world), net::label(&network));
        tokio::task::spawn_local(async move {
            if passed.wait_for(|p| *p).await.is_ok() {
                (world.notice)(notices::connected(&name, &label, since, now()));
            }
        });
        // Whether the speakers are silent and where the device wants the
        // sound, for the panel, as they change. (The device says where in
        // the connection's sequence, after the password: later than this.)
        let (mut silent, mut at, done) = (session.speakers_silent.subscribe(), session.sound_at.subscribe(), self.done.clone());
        tokio::task::spawn_local(async move {
            loop {
                let changed = tokio::select! {
                    r = silent.changed() => r,
                    r = at.changed() => r,
                };
                if changed.is_err() || done.send(Done::Speakers { id }).is_err() {
                    break;
                }
            }
        });
        let (ended_tx, ended) = watch::channel(false);
        self.open_rows.insert(id, Arc::clone(&session));
        self.current = Some(Current { id, session: Arc::clone(&session), address: peer.ip(), connected, ended });
        self.publish();
        let over = Over { id, session: Arc::clone(&session), ended: ended_tx, done: self.done.clone() };
        let (world, done) = (Arc::clone(&self.world), self.done.clone());
        if world.mode == Mode::Session {
            *session.attach.lock().unwrap() = Some(Attach::Desktop { socket: world.app_server.clone(), display: world.wayland.clone() });
        }
        tokio::task::spawn_local(async move {
            // app_server takes one remote session at a time: the device
            // before goes first, or this one is turned away.
            let free = match before {
                Some(mut before) => tokio::time::timeout(TAKEOVER_GUARD, before.wait_for(|e| *e)).await.is_ok_and(|r| r.is_ok()),
                None => true,
            };
            if !free {
                eprintln!("olo-remote-desktop: the device before didn't give the computer back: the next one is turned away");
                *session.attach.lock().unwrap() = Some(Attach::Denied);
            } else if world.mode == Mode::Unit {
                attach_before_sign_in(&world, &session, id, &done).await;
            }
            let _ = server.run_connection_session(*pending).await;
            session.stop();
            let _ = tokio::time::timeout(CLOSE_GUARD, session.closed()).await;
            // (olo-login's connection closes as the device goes: only then
            // is the login screen free for the next.)
            let mut login_open = session.login_open.subscribe();
            let _ = tokio::time::timeout(LOGIN_GUARD, login_open.wait_for(|open| !open)).await;
            // (Sound comes back as the server's handlers go.)
            drop(server);
            drop(over);
        });
    }

    fn record(&self, change: impl FnOnce(&mut Recent)) {
        record(&self.world.recent, change);
    }

    fn publish(&self) {
        // (The unit says what it is doing, while it serves.)
        if self.standing_by {
            return;
        }
        let status = if !self.settings.enabled {
            Status::Off
        } else if self.settings.ticked().is_empty() {
            Status::NoNetwork
        } else if let Some(why) = self.cant_start.filter(|_| self.keys.is_none()) {
            Status::CantStart { why }
        } else if let Some((address, why)) = &self.cant {
            Status::CantListen { address: address.clone(), why: *why }
        } else if self.listeners.is_empty() {
            Status::Waiting { network: self.settings.ticked()[0].clone() }
        } else {
            Status::Listening
        };
        let mut listening: Vec<Listening> = self.listeners.iter().map(|(a, l)| Listening { network: l.network.clone(), address: a.ip().to_string() }).collect();
        listening.sort_by(|a, b| (&a.network, &a.address).cmp(&(&b.network, &b.address)));
        let state = State {
            pid: std::process::id(),
            status,
            listening,
            networks: self.present.iter().map(|(n, a)| Present { network: n.clone(), addresses: a.iter().map(ToString::to_string).collect() }).collect(),
            tailscale_name: self.tailscale_name.clone(),
            user: self.user.clone(),
            fingerprint: self.keys.as_ref().map(|k| k.fingerprint.clone()),
            connected: self.current.as_ref().map(|c| c.connected.clone()),
            password_unreadable: self.settings.enabled && self.cant_start == Some(CantStart::Password),
        };
        if let Err(e) = state.save_to(&self.world.state) {
            eprintln!("olo-remote-desktop: the state can't be written: {e}");
        }
        (self.world.published)(&state);
    }
}

/// A listener on exactly `addr`.
fn bind(addr: SocketAddr) -> std::io::Result<TcpListener> {
    let std = std::net::TcpListener::bind(addr)?;
    std.set_nonblocking(true)?;
    TcpListener::from_std(std)
}

/// Take connections on `listener` until stopped, each on to the service
/// (closed at once when too many wait). An error that passes (out of
/// descriptors or memory for a moment, a connection gone before it was
/// taken) is waited out; any other stops it, and the service hears why.
async fn listen_on(listener: TcpListener, addr: SocketAddr, accepted: mpsc::Sender<Accepted>, done: mpsc::UnboundedSender<Done>) {
    use mpsc::error::TrySendError;
    const SHORTEST: Duration = Duration::from_millis(50);
    let mut pause = SHORTEST;
    loop {
        match listener.accept().await {
            Ok((stream, peer)) => {
                pause = SHORTEST;
                if let Err(TrySendError::Closed(_)) = accepted.try_send(Accepted { stream, peer, local: addr }) {
                    return;
                }
            }
            Err(e) => match e.raw_os_error() {
                Some(libc::ECONNABORTED | libc::EINTR | libc::EPROTO | libc::EPERM) => {}
                Some(libc::EMFILE | libc::ENFILE | libc::ENOBUFS | libc::ENOMEM) => {
                    tokio::time::sleep(pause).await;
                    pause = (pause * 2).min(Duration::from_secs(2));
                }
                _ => {
                    let _ = done.send(Done::ListenFailed { addr, error: e.to_string() });
                    return;
                }
            },
        }
    }
}
