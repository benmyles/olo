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
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering::SeqCst},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use ironrdp_server::{PendingSession, RdpServer, ServerError, ServerEvent};
use olo_greet::remote::{self as login, FromLogin, RemoteDevice, ToLogin};
use olo_protocol::remote_desktop::{self as rd, CantListen, Connected, Connection, Device, Listening, Network, Present, Recent, Refusal, Settings, State, Status};
use tokio::{
    io::{AsyncBufReadExt as _, BufReader},
    net::{TcpListener, TcpStream},
    sync::{mpsc, watch},
    task::JoinHandle,
};
use zeroize::Zeroizing;

use crate::{
    cert,
    limits::Limits,
    net,
    notices::{self, Told},
    secret, server,
    session::{Attach, Place, Session},
    tailscale,
};

/// How long `olo-login` may take to answer: only a hang guard.
const LOGIN_GUARD: Duration = Duration::from_secs(30);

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
    /// The settings, or the keyring's lock, changed.
    Settings,
    /// An address or a link changed.
    Network,
    /// The Wi-Fi network joined: its adapter and its name.
    Wifi(Option<(String, String)>),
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
    /// The service is asked to end (SIGTERM, SIGINT).
    Stop,
}

/// What the service's own tasks tell it.
enum Done {
    Accepted(TcpStream, SocketAddr, Network),
    Handshake {
        peer: SocketAddr,
        network: Network,
        session: Arc<Session>,
        server: Box<RdpServer>,
        result: Result<Box<PendingSession>, Failed>,
    },
    Ended {
        id: u64,
    },
    /// A wrong password at the login screen, from device `id`
    /// (`olo-login` counts them, and tells nothing else).
    WrongAtLoginScreen {
        id: u64,
    },
    /// A handshake's task ended without saying how (a panic in IronRDP).
    Lost,
}

/// Held by a handshake's task: if the task ends without its answer (a
/// panic on what a client sent), the service still gives back its place
/// among those waiting at the password.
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
        let _ = self.done.send(Done::Ended { id: self.id });
    }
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
    since: u64,
    connected: Connected,
    /// True once its connection has ended and app_server has given the
    /// computer back.
    ended: watch::Receiver<bool>,
}

/// What NLA checks and TLS shows, while Remote Desktop is on.
pub struct Keys {
    pub tls: Arc<rustls::ServerConfig>,
    pub public_key: Vec<u8>,
    pub fingerprint: String,
    pub credential: Zeroizing<String>,
}

/// Every network the computer is on and its addresses, given the Wi-Fi
/// network joined (its adapter and name).
pub type Addresses = dyn Fn(Option<(&str, &str)>) -> BTreeMap<Network, Vec<IpAddr>> + Send + Sync;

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
    pub keys: Box<dyn Fn() -> Result<Keys, String> + Send + Sync>,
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
                let identity = cert::load_or_make(&rd::kept_dir())?;
                // (The unit can't open the keyring: it reads the file the
                // session's copy wrote from it.)
                let credential = match mode {
                    Mode::Session => secret::credential(&secret::load_or_make()?),
                    Mode::Unit => read_nla(&rd::nla_path())?,
                };
                Ok(Keys { tls: identity.tls, public_key: identity.public_key, fingerprint: identity.fingerprint, credential })
            }),
            tailscale_name: Box::new(tailscale::own_name),
            whois: Box::new(tailscale::whois),
            keep_awake: Box::new(move || match mode {
                Mode::Session => {
                    let mut c = olo_protocol::Client::connect().ok()?;
                    c.request(&olo_protocol::Request::KeepAwake { why: "Remote Desktop".into() }).ok()?;
                    Some(Box::new(c) as Box<dyn Send>)
                }
                // (No session to ask before sign-in: logind itself.)
                Mode::Unit => olo_system::power::inhibit("sleep:idle", "Olo Remote Desktop", "A device may connect over Remote Desktop", true)
                    .map_err(|e| eprintln!("olo-remote-desktop: the computer can't be kept awake: {e}"))
                    .ok()
                    .map(|i| Box::new(i) as Box<dyn Send>),
            }),
            published: Box::new(|_| {}),
            runtime: olo_xdg::runtime_dir(),
            login: PathBuf::from(login::SOCKET),
            nla: rd::nla_path(),
            enrolled: Box::new(|| login::enrolled(Path::new("/"), true)),
            unit: Box::new(|on| if on { start_unit() } else { olo_system::systemd::user_disable(rd::UNIT).map_err(|e| e.to_string()) }),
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
    let listening = std::fs::read_to_string("/proc/net/unix").ok()?;
    std::fs::read_dir(runtime).ok()?.flatten().find_map(|entry| {
        let path = entry.path();
        let display = rd::display_of(&path)?;
        let name = path.to_str()?;
        // (Flags 00010000: a listening socket.)
        let live = listening.lines().any(|l| {
            let fields: Vec<&str> = l.split_whitespace().collect();
            fields.len() >= 8 && fields[3] == "00010000" && fields[7..].join(" ") == name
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
async fn attach_before_sign_in(world: &Arc<World>, session: &Arc<Session>, id: u64, since: u64, done: &mpsc::UnboundedSender<Done>) {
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
                    if let Some(e) = r.connections.iter_mut().rev().find(|e| e.at == since && e.refused.is_none() && e.ended.is_none()) {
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
    wifi: Option<(String, String)>,
    present: BTreeMap<Network, Vec<IpAddr>>,
    listeners: HashMap<SocketAddr, (Network, JoinHandle<()>)>,
    cant: Option<(String, CantListen)>,
    keys: Option<Keys>,
    password_unreadable: bool,
    tailscale_name: Option<String>,
    limits: Limits,
    current: Option<Current>,
    next_id: u64,
    done: mpsc::UnboundedSender<Done>,
    awake: Option<Box<dyn Send>>,
    user: String,
    world: Arc<World>,
    /// The session's copy, while the unit serves.
    standing_by: bool,
    /// The unit, once it is to end.
    quit: bool,
    /// How much the lock screen had told of wrong passwords when last
    /// looked at (`World::lock_wrong`'s length).
    lock_wrong: u64,
    /// When the person last came back to the computer, as last read.
    seen: Option<u64>,
}

impl Service {
    /// Run until asked to stop. `wake` carries what other threads saw.
    pub async fn run(world: World, mut wake: mpsc::UnboundedReceiver<Wake>) {
        let (done_tx, mut done) = mpsc::unbounded_channel();
        let mut s = Service {
            settings: Settings::load_from(&world.settings),
            wifi: None,
            present: BTreeMap::new(),
            listeners: HashMap::new(),
            cant: None,
            keys: None,
            password_unreadable: false,
            tailscale_name: None,
            limits: Limits::default(),
            current: None,
            next_id: 1,
            done: done_tx,
            awake: None,
            user: user(),
            world: Arc::new(world),
            standing_by: false,
            quit: false,
            lock_wrong: 0,
            seen: None,
        };
        s.lock_wrong = file_len(&s.world.lock_wrong);
        s.seen = rd::seen_at(&s.world.seen);
        s.apply().await;
        // (The person signed in, or the service started again in their
        // session.)
        if s.world.mode == Mode::Session {
            s.back_at_the_computer().await;
        }
        while !s.quit {
            tokio::select! {
                w = wake.recv() => match w {
                    Some(Wake::Stop) | None => break,
                    Some(Wake::Settings) => {
                        s.settings = Settings::load_from(&s.world.settings);
                        match s.world.mode {
                            // (The unit reads its password's file again: it
                            // may be new.)
                            Mode::Unit => s.keys = None,
                            Mode::Session if !s.settings.enabled => s.keys = None,
                            // (Preferences saves the settings again with a
                            // new password.)
                            Mode::Session if s.keys.is_some() => s.keys_again().await,
                            Mode::Session => {}
                        }
                        s.apply().await;
                    }
                    Some(Wake::Unit) => if s.standing_by {
                        s.apply().await;
                    },
                    Some(Wake::Network) => s.apply().await,
                    Some(Wake::Wifi(wifi)) => {
                        s.wifi = wifi;
                        s.apply().await;
                    }
                    Some(Wake::Disconnect) => s.disconnect(),
                    Some(Wake::WrongAtLockScreen) => s.wrong_at_lock_screen(),
                    Some(Wake::Seen) => if s.world.mode == Mode::Session {
                        s.seen_again();
                    },
                },
                Some(d) = done.recv() => s.done(d).await,
            }
        }
        s.settings.enabled = false;
        s.disconnect();
        s.stop_listening().await;
        if let Some(c) = s.current.take() {
            let mut ended = c.ended;
            let _ = tokio::time::timeout(Duration::from_secs(30), ended.wait_for(|e| *e)).await;
        }
        // (While the unit serves, the state is the unit's.)
        if !s.standing_by {
            let _ = std::fs::remove_file(&s.world.state);
        }
    }

    /// Whether the unit is the copy that serves: “Allow connections before
    /// sign-in” ticked, Remote Desktop on, and this person the one enrolled.
    fn before_sign_in(&self) -> bool {
        self.settings.enabled && self.settings.before_sign_in && (self.world.enrolled)().as_deref() == Some(self.user.as_str())
    }

    /// The session's copy: stand by while the unit serves. True while it
    /// does.
    async fn stand_by(&mut self) -> bool {
        if self.before_sign_in() {
            // (Its device first: the unit takes over once it has gone.)
            if self.current.is_some() {
                return false;
            }
            if !self.standing_by {
                // What NLA checks before sign-in, from the keyring.
                if self.keys.is_none() {
                    self.load_keys().await;
                }
                match &self.keys {
                    Some(k) => {
                        if let Err(e) = write_nla(&self.world.nla, &k.credential) {
                            eprintln!("olo-remote-desktop: the password for before sign-in can't be written: {e}");
                        }
                    }
                    None => eprintln!("olo-remote-desktop: the password for before sign-in can't be written: the keyring can't be read"),
                }
                self.stop_listening().await;
                self.awake = None;
                if State::load_from(&self.world.state).pid == std::process::id() {
                    let _ = std::fs::remove_file(&self.world.state);
                }
                self.standing_by = true;
                let world = Arc::clone(&self.world);
                if let Err(e) = tokio::task::spawn_blocking(move || (world.unit)(true)).await.map_err(|e| e.to_string()).and_then(|r| r) {
                    eprintln!("olo-remote-desktop: the service for before sign-in can't be started: {e}");
                }
            }
            return true;
        }
        if self.standing_by {
            if unit_serving(&self.world.state) {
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

    /// The unit's file and NLA's, which only the unit needs, gone.
    async fn leave_before_sign_in(&mut self) {
        let _ = std::fs::remove_file(&self.world.nla);
        let world = Arc::clone(&self.world);
        if let Err(e) = tokio::task::spawn_blocking(move || (world.unit)(false)).await.map_err(|e| e.to_string()).and_then(|r| r) {
            eprintln!("olo-remote-desktop: the service for before sign-in can't be stopped: {e}");
        }
    }

    /// The keys read again, after Preferences made a new password: the
    /// old ones kept if they can't be (the keyring locked since), and the
    /// unit's copy of the password written again while it serves.
    async fn keys_again(&mut self) {
        let world = Arc::clone(&self.world);
        let Ok(Ok(keys)) = tokio::task::spawn_blocking(move || (world.keys)()).await else { return };
        let new = self.keys.as_ref().is_none_or(|k| *k.credential != *keys.credential);
        if new
            && self.standing_by
            && let Err(e) = write_nla(&self.world.nla, &keys.credential)
        {
            eprintln!("olo-remote-desktop: the password for before sign-in can't be written: {e}");
        }
        self.keys = Some(keys);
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

    /// The lock screen told of wrong passwords: each counts against the
    /// device connected, as its wrong Remote Desktop passwords do, and the
    /// fifth ends its connection.
    fn wrong_at_lock_screen(&mut self) {
        let len = file_len(&self.world.lock_wrong);
        let told = len.saturating_sub(self.lock_wrong);
        self.lock_wrong = len;
        let Some(c) = &self.current else { return };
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
        let keys = tokio::task::spawn_blocking(move || (world.keys)()).await.map_err(|e| e.to_string()).and_then(|k| k);
        self.keys = keys.map_err(|e| eprintln!("olo-remote-desktop: {e}")).ok();
        self.password_unreadable = self.keys.is_none();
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
        let wifi = self.wifi.as_ref().map(|(i, s)| (i.as_str(), s.as_str()));
        self.present = (self.world.present)(wifi);
        if self.settings.enabled && self.keys.is_none() {
            self.load_keys().await;
        }
        if !self.settings.enabled {
            self.disconnect();
        }
        self.listen();
        self.keep_awake();
        // (While Tailscale is away, the name it last had stays: a device
        // will use it once Tailscale is back, and the panel shows it.)
        if self.present.contains_key(&Network::Tailscale) {
            let world = Arc::clone(&self.world);
            self.tailscale_name = tokio::task::spawn_blocking(move || (world.tailscale_name)()).await.ok().flatten();
        }
        self.publish();
    }

    /// Listen on exactly the ticked networks' addresses while on and able
    /// to check a password; on none otherwise.
    fn listen(&mut self) {
        let mut wanted: Vec<(SocketAddr, Network)> = Vec::new();
        if self.settings.enabled && self.keys.is_some() {
            for network in self.settings.ticked() {
                for ip in self.present.get(&network).into_iter().flatten() {
                    wanted.push((SocketAddr::new(*ip, self.world.port), network.clone()));
                }
            }
        }
        self.listeners.retain(|addr, (network, task)| {
            let keep = wanted.iter().any(|(a, n)| a == addr && n == network);
            if !keep {
                task.abort();
            }
            keep
        });
        self.cant = None;
        for (addr, network) in wanted {
            if self.listeners.contains_key(&addr) {
                continue;
            }
            match bind(addr) {
                Ok(listener) => {
                    let done = self.done.clone();
                    let n = network.clone();
                    let task = tokio::task::spawn_local(async move {
                        while let Ok((stream, peer)) = listener.accept().await {
                            if done.send(Done::Accepted(stream, peer, n.clone())).is_err() {
                                break;
                            }
                        }
                    });
                    self.listeners.insert(addr, (network, task));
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
        for (_, (_, task)) in self.listeners.drain() {
            task.abort();
            let _ = task.await;
        }
    }

    /// Whether a connection over `network` may go on now.
    fn answers_on(&self, network: &Network) -> bool {
        self.settings.enabled && self.settings.ticked().contains(network)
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
            Done::Accepted(stream, peer, network) => self.accepted(stream, peer, network),
            Done::Handshake { peer, network, session, server, result } => {
                self.limits.done();
                match result {
                    Err(Failed::WrongPassword) => {
                        self.wrong(peer.ip(), network, None);
                    }
                    Err(Failed::Other) => {}
                    // (Turned off, or its network unticked, while it was
                    // at the password: let it go.)
                    Ok(_) if !self.answers_on(&network) => {}
                    Ok(pending) => {
                        self.limits.right(peer.ip());
                        self.begin(peer, network, session, server, pending).await;
                    }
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
            Done::Ended { id } => {
                if self.current.as_ref().is_some_and(|c| c.id == id) {
                    let c = self.current.take().unwrap();
                    let did_not_sign_in = c.session.at_login.load(SeqCst) && !c.session.signed_in.load(SeqCst);
                    self.record(|r| {
                        if let Some(e) = r.connections.iter_mut().rev().find(|e| e.at == c.since && e.address == c.address.to_string() && e.refused.is_none()) {
                            e.ended = Some(now());
                            e.did_not_sign_in = did_not_sign_in;
                        }
                    });
                }
                // (A switch between the session's copy and the unit waited
                // for this.)
                self.apply().await;
            }
        }
    }

    /// `ip` (the device `from`, once it has a name) gave a wrong
    /// password. Recent Connections keeps one row for an address's wrong
    /// passwords of the last ten minutes (“3 failed sign-ins”), and the
    /// fifth, which turns the address away, takes its place. True when it
    /// is turned away.
    fn wrong(&mut self, ip: IpAddr, network: Network, from: Option<String>) -> bool {
        let refused = self.limits.wrong(ip, Instant::now());
        let (address, at) = (ip.to_string(), now());
        let from = from.unwrap_or_else(|| address.clone());
        self.record(|r| {
            let open = r.connections.iter().rposition(|e| e.address == address && e.failed > 0 && e.refused.is_none() && at.saturating_sub(e.at) < crate::limits::WINDOW.as_secs());
            if refused {
                if let Some(i) = open {
                    r.connections.remove(i);
                }
                let failed = crate::limits::WRONG as u32;
                r.connections.push(Connection { at, from, address, network, ended: None, refused: Some(Refusal::WrongPasswords), did_not_sign_in: false, failed });
            } else if let Some(i) = open {
                r.connections[i].failed += 1;
            } else {
                r.connections.push(Connection { at, from, address, network, ended: None, refused: None, did_not_sign_in: false, failed: 1 });
            }
        });
        if refused {
            self.publish();
        }
        refused
    }

    fn accepted(&mut self, stream: TcpStream, peer: SocketAddr, network: Network) {
        // (Refused: the address gave too many wrong passwords, or enough
        // connections are at the password already. Closed at once.)
        if !self.answers_on(&network) || !self.limits.admit(peer.ip(), Instant::now()) {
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
        tokio::task::spawn_local(async move {
            let result = match tokio::time::timeout(crate::limits::HANDSHAKE, server.run_connection_handshake(stream)).await {
                Ok(Ok(pending)) => Ok(Box::new(pending)),
                Ok(Err(e)) if wrong_password(&e) => Err(Failed::WrongPassword),
                _ => Err(Failed::Other),
            };
            handshaking.answer(Done::Handshake { peer, network, session, server, result });
        });
    }

    /// A device passed the password: the one before it is let go, then
    /// this one gets the session.
    async fn begin(&mut self, peer: SocketAddr, network: Network, session: Arc<Session>, mut server: Box<RdpServer>, pending: Box<PendingSession>) {
        let before = self.current.take().map(|c| {
            c.session.send(ServerEvent::EvictedByOtherConnection);
            c.ended
        });
        let id = self.next_id;
        self.next_id += 1;
        let name = if network == Network::Tailscale {
            let world = Arc::clone(&self.world);
            tokio::task::spawn_blocking(move || (world.whois)(peer)).await.ok().flatten()
        } else {
            None
        };
        let name = name.unwrap_or_else(|| peer.ip().to_string());
        // (The curtain names it; the name an RDP client claims is never used.)
        session.set_device(Device { name: name.clone(), network: net::label(&network) });
        let since = now();
        let connected = Connected { name: name.clone(), address: peer.ip().to_string(), network: network.clone(), since };
        self.record(|r| {
            r.connections.push(Connection { at: since, from: name.clone(), address: peer.ip().to_string(), network: network.clone(), ended: None, refused: None, did_not_sign_in: false, failed: 0 })
        });
        // (Only the lock screen's wrong passwords from now on count.)
        self.lock_wrong = file_len(&self.world.lock_wrong);
        // A notice once it passes the lock screen or the login screen.
        let (mut passed, world, label) = (session.passed.subscribe(), Arc::clone(&self.world), net::label(&network));
        tokio::task::spawn_local(async move {
            if passed.wait_for(|p| *p).await.is_ok() {
                (world.notice)(notices::connected(&name, &label, since, now()));
            }
        });
        let (ended_tx, ended) = watch::channel(false);
        self.current = Some(Current { id, session: Arc::clone(&session), address: peer.ip(), since, connected, ended });
        self.publish();
        let over = Over { id, session: Arc::clone(&session), ended: ended_tx, done: self.done.clone() };
        let (world, done) = (Arc::clone(&self.world), self.done.clone());
        if world.mode == Mode::Session {
            *session.attach.lock().unwrap() = Some(Attach::Desktop { socket: world.app_server.clone(), display: world.wayland.clone() });
        }
        tokio::task::spawn_local(async move {
            // app_server takes one remote session at a time.
            if let Some(mut before) = before {
                let _ = tokio::time::timeout(Duration::from_secs(30), before.wait_for(|e| *e)).await;
            }
            if world.mode == Mode::Unit {
                attach_before_sign_in(&world, &session, id, since, &done).await;
            }
            let _ = server.run_connection_session(*pending).await;
            session.stop();
            let _ = tokio::time::timeout(Duration::from_secs(30), session.closed()).await;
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
        } else if let Some((address, why)) = &self.cant {
            Status::CantListen { address: address.clone(), why: *why }
        } else if self.listeners.is_empty() {
            Status::Waiting { network: self.settings.ticked()[0].clone() }
        } else {
            Status::Listening
        };
        let mut listening: Vec<Listening> = self.listeners.iter().map(|(a, (n, _))| Listening { network: n.clone(), address: a.ip().to_string() }).collect();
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
            password_unreadable: self.settings.enabled && self.password_unreadable,
        };
        if let Err(e) = state.save_to(&self.world.state) {
            eprintln!("olo-remote-desktop: the state can't be written: {e}");
        }
        (self.world.published)(&state);
    }
}

/// How long `path` is (0 when it isn't there).
fn file_len(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |m| m.len())
}

/// A listener on exactly `addr`.
fn bind(addr: SocketAddr) -> std::io::Result<TcpListener> {
    let std = std::net::TcpListener::bind(addr)?;
    std.set_nonblocking(true)?;
    TcpListener::from_std(std)
}
