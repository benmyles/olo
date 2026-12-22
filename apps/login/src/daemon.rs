//! The display manager: the seat's terminal, the greeter's session, the
//! workers of a login, and the person's session once they're in.
//!
//! One loop, fed by a thread for each thing that talks (the greeter's
//! connection, each worker's output, Remote Desktop's service), so
//! nothing waits on another.
//!
//! Before sign-in, the enrolled person's Remote Desktop service may take
//! a device to the login screen (`olo_greet::remote`). This daemon checks
//! who asks, passes it a connection to the login screen's app_server,
//! keeps the login screen to that person while the device is there, and
//! tells the service of each wrong password and of the sign-in. It never
//! reads the Remote Desktop password.

use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    os::{
        fd::{AsFd, AsRawFd, RawFd},
        unix::net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
};

use olo_greet::{
    Event, FromWorker, PromptKind, Request, ToWorker, Way,
    remote::{self, FromLogin, Refusal, RemoteDevice, ToLogin},
};

/// How the daemon runs.
pub struct Config {
    /// A test (`--test DIR`): no seat, terminal or greeter session of its
    /// own (the test runs the greeter); PAM's stack from `DIR/pam`, the
    /// people, sessions and Remote Desktop's enrolled person from
    /// `DIR/root`, the sockets `DIR/greeter.sock` and
    /// `DIR/remote-desktop.sock`, and the login screen's app_server's
    /// socket at `DIR/remote-greeter.sock` (the test's own).
    pub test: Option<PathBuf>,
    /// Where Olo's programs are (the greeter's session runs
    /// `olo-session` from there, as the greeter's user).
    pub programs: PathBuf,
    /// The seat's terminal.
    pub vt: u32,
}

/// A session to start: its worker, its command and its environment.
type Launch = (u64, Vec<String>, Vec<(String, String)>);

/// The greeter's own user (data/sysusers).
const GREETER_USER: &str = "olo-greeter";
/// The longest Plymouth's boot splash waits for the login screen before
/// it gives the console back (`plymouth.rs`).
const SPLASH_WAITS: std::time::Duration = std::time::Duration::from_secs(30);

enum Msg {
    Greeter(UnixStream),
    Asked(u64, Request),
    GreeterGone(u64),
    /// Remote Desktop's service connected, asked, went.
    Remote(UnixStream),
    RemoteAsked(u64, ToLogin),
    RemoteGone(u64),
    Worker(u64, FromWorker),
    WorkerGone(u64),
    /// The login screen hasn't come since Plymouth let go of the screen.
    SplashLate,
}

/// Plymouth's boot splash, as the login screen takes over from it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Splash {
    /// Gone (or never there: a test, a restart of the daemon).
    Gone,
    /// Showing the boot.
    Showing,
    /// Told to let go of the screen for the login screen's session.
    LetGo,
}

/// What a worker is for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Role {
    /// The greeter's own session.
    GreeterSession,
    /// A way in for the person logging in.
    Login(Way),
}

struct Worker {
    role: Role,
    child: Child,
    input: std::process::ChildStdin,
    /// It has been given an answer (a refusal after one is a wrong
    /// password).
    answered: bool,
    /// It said the person is in.
    authenticated: bool,
    /// Its session started.
    started: bool,
}

struct Daemon {
    config: Config,
    tx: mpsc::Sender<Msg>,
    workers: HashMap<u64, Worker>,
    next: u64,
    /// The greeter connected now (its number and where to write).
    greeter: Option<(u64, UnixStream)>,
    /// The person logging in.
    user: Option<String>,
    /// The session to start once the greeter has gone: the winning
    /// worker, the command and its environment.
    pending: Option<Launch>,
    /// The greeter's session, to start once its worker is in.
    pending_greeter: Option<Launch>,
    splash: Splash,
    /// The greeter's sessions in a row that ended with no greeter ever
    /// connecting (Olo can't draw here: no GPU it can render on).
    failed_greeters: u32,
    /// A greeter connected in the session now.
    greeter_seen: bool,
    /// Remote Desktop's services connected now, by number: where each
    /// is answered, till it asks.
    callers: HashMap<u64, UnixStream>,
    /// The device at the login screen now.
    remote: Option<Attached>,
}

/// A device at the login screen, through the enrolled person's service.
struct Attached {
    id: u64,
    /// The service's connection.
    stream: UnixStream,
    device: RemoteDevice,
    /// The enrolled person: who alone may sign in meanwhile.
    user: String,
}

/// Remote Desktop's connections open at once, at most: the enrolled
/// person's service needs one.
const MOST_CALLERS: usize = 4;

/// After this many greeter sessions in a row that never showed, the seat
/// goes to another login screen for this boot (`hand_over`).
const GREETER_TRIES: u32 = 3;
/// What olo-login exits with having handed over: systemd doesn't start it
/// again for it (`RestartPreventExitStatus`, data/systemd/olo-login.service).
pub const HANDED_OVER: i32 = 75;
/// Where it says why, for Olo Doctor.
pub const HANDED_OVER_NOTE: &str = "/run/olo-login/handed-over";

pub fn run(config: Config) -> i32 {
    let socket = match &config.test {
        Some(dir) => dir.join("greeter.sock"),
        None => olo_greet::socket_path(),
    };
    if let Some(dir) = socket.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::remove_file(&socket);
    let listener = match UnixListener::bind(&socket) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("olo-login: {}: {e}", socket.display());
            return 1;
        }
    };
    if config.test.is_none() {
        // Only the greeter's user may connect.
        give_to_greeter(&socket);
        // What an earlier run left of the greeter's sessions (they're
        // logind's, not this service's: restarted, olo-login started a
        // second greeter beside the first, both drawing): ended.
        if let Some(uid) = greeter_uid()
            && olo_system::power::terminate_user(uid).is_ok()
        {
            eprintln!("olo-login: ended the login screen's sessions left from before");
        }
    }
    let (tx, rx) = mpsc::channel();
    let accept = tx.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if accept.send(Msg::Greeter(stream)).is_err() {
                break;
            }
        }
    });
    // Remote Desktop's service: anyone may connect, and the peer's user
    // is checked against the enrolled person's (`remote_asked`).
    let remote_socket = match &config.test {
        Some(dir) => dir.join("remote-desktop.sock"),
        None => PathBuf::from(remote::SOCKET),
    };
    let _ = std::fs::remove_file(&remote_socket);
    match UnixListener::bind(&remote_socket) {
        Ok(listener) => {
            set_mode(&remote_socket, 0o666);
            let accept = tx.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    if accept.send(Msg::Remote(stream)).is_err() {
                        break;
                    }
                }
            });
        }
        Err(e) => eprintln!("olo-login: {}: {e} (Remote Desktop can't reach the login screen)", remote_socket.display()),
    }
    let splash = if config.test.is_none() && crate::plymouth::Splash::system().running() { Splash::Showing } else { Splash::Gone };
    let mut d = Daemon {
        config,
        tx,
        workers: HashMap::new(),
        next: 1,
        greeter: None,
        user: None,
        pending: None,
        pending_greeter: None,
        splash,
        failed_greeters: 0,
        greeter_seen: false,
        callers: HashMap::new(),
        remote: None,
    };
    d.greeter_session();
    for msg in rx {
        d.handle(msg);
    }
    0
}

fn set_mode(path: &Path, mode: libc::mode_t) {
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()) else { return };
    // SAFETY: chmod on our own path.
    unsafe { libc::chmod(c.as_ptr(), mode) };
}

/// The peer's user and process (`SO_PEERCRED`): who connected.
fn peer(stream: &UnixStream) -> Option<(u32, i32)> {
    // SAFETY: an all-zero ucred is valid, and getsockopt writes at most
    // `len` bytes into it.
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = size_of::<libc::ucred>() as libc::socklen_t;
    let got = unsafe { libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&raw mut cred).cast(), &mut len) };
    (got == 0).then_some((cred.uid, cred.pid))
}

/// User `uid`'s name: the system's (NSS), or a test's own `root/etc/passwd`.
fn name_of(uid: u32, test_root: Option<&Path>) -> Option<String> {
    if let Some(root) = test_root {
        let text = std::fs::read_to_string(root.join("etc/passwd")).ok()?;
        return text.lines().find_map(|l| {
            let f: Vec<&str> = l.split(':').collect();
            (f.len() > 2 && f[2].parse() == Ok(uid)).then(|| f[0].to_owned())
        });
    }
    // SAFETY: getpwuid_r into a buffer of ours.
    unsafe {
        let mut pw: libc::passwd = std::mem::zeroed();
        let mut out: *mut libc::passwd = std::ptr::null_mut();
        let mut buf = vec![0 as libc::c_char; 4096];
        (libc::getpwuid_r(uid, &mut pw, buf.as_mut_ptr(), buf.len(), &mut out) == 0 && !out.is_null()).then(|| std::ffi::CStr::from_ptr(pw.pw_name).to_string_lossy().into_owned())
    }
}

/// A new listening socket for the login screen's app_server, which its
/// session inherits: root's alone, so only this daemon can connect.
fn greeter_listener() -> Option<UnixListener> {
    let path = Path::new(remote::GREETER_SOCKET);
    let _ = std::fs::remove_file(path);
    // (Made private before it can be connected to: bound under a mask
    // that leaves nobody else any access.)
    // SAFETY: umask has no failure; set back at once.
    let mask = unsafe { libc::umask(0o177) };
    let bound = UnixListener::bind(path);
    unsafe { libc::umask(mask) };
    bound.map_err(|e| eprintln!("olo-login: {}: {e} (Remote Desktop can't reach the login screen)", path.display())).ok()
}

/// The socket the greeter's user's (it alone may connect).
fn give_to_greeter(path: &Path) {
    let Ok(name) = std::ffi::CString::new(GREETER_USER) else { return };
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()) else { return };
    // SAFETY: getpwnam's entry read at once; chown and chmod on our path.
    unsafe {
        let pw = libc::getpwnam(name.as_ptr());
        if !pw.is_null() {
            libc::chown(c.as_ptr(), (*pw).pw_uid, (*pw).pw_gid);
        }
        libc::chmod(c.as_ptr(), 0o600);
    }
}

impl Daemon {
    fn id(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    fn tell(&mut self, e: &Event) {
        if let Some((_, s)) = &mut self.greeter {
            let line = serde_json::to_string(e).unwrap_or_default();
            if writeln!(s, "{line}").and_then(|_| s.flush()).is_err() {
                self.greeter = None;
            }
        }
    }

    /// A worker started: `--worker` with its way (or the greeter's
    /// session) and user, its output read on a thread; `keep`, a
    /// descriptor it inherits (the login screen's listening socket).
    fn spawn(&mut self, role: Role, user: &str, keep: Option<RawFd>) -> Option<u64> {
        let way = match role {
            Role::GreeterSession => "greeter",
            Role::Login(Way::Password) => "password",
        };
        // (Upgraded since it started: the program in its place now.)
        let exe = std::env::current_exe().ok()?;
        let exe = exe.to_str().and_then(|s| s.strip_suffix(" (deleted)")).map(PathBuf::from).unwrap_or(exe);
        let mut cmd = Command::new(exe);
        cmd.args(["--worker", way, user, "--vt", &self.config.vt.to_string()]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit());
        if let Some(dir) = &self.config.test {
            cmd.arg("--test").arg(dir);
        }
        if let Some(fd) = keep {
            use std::os::unix::process::CommandExt as _;
            // SAFETY: only fcntl, async-signal-safe, between fork and exec.
            unsafe {
                cmd.pre_exec(move || {
                    if libc::fcntl(fd, libc::F_SETFD, 0) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                eprintln!("olo-login: a worker couldn't start: {e}");
                return None;
            }
        };
        let id = self.id();
        let (input, output) = (child.stdin.take()?, child.stdout.take()?);
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                if let Ok(m) = serde_json::from_str(&line)
                    && tx.send(Msg::Worker(id, m)).is_err()
                {
                    return;
                }
            }
            let _ = tx.send(Msg::WorkerGone(id));
        });
        self.workers.insert(id, Worker { role, child, input, answered: false, authenticated: false, started: false });
        Some(id)
    }

    fn send(&mut self, id: u64, m: &ToWorker) {
        if let Some(w) = self.workers.get_mut(&id) {
            let _ = writeln!(w.input, "{}", serde_json::to_string(m).unwrap_or_default()).and_then(|_| w.input.flush());
        }
    }

    /// The workers of the login under way stopped (another chosen, given
    /// up, or one of them won: `but`).
    fn stop_logins(&mut self, but: Option<u64>) {
        let ids: Vec<u64> = self.workers.iter().filter(|(id, w)| matches!(w.role, Role::Login(_)) && Some(**id) != but && !w.started).map(|(id, _)| *id).collect();
        for id in ids {
            if let Some(mut w) = self.workers.remove(&id) {
                // SAFETY: our child.
                unsafe { libc::kill(w.child.id() as i32, libc::SIGTERM) };
                let _ = w.child.wait();
            }
        }
    }

    /// The greeter's session (not in a test: the test runs the greeter),
    /// on the seat's terminal, unless a person's session is on it.
    fn greeter_session(&mut self) {
        if self.config.test.is_some() || self.workers.values().any(|w| w.role == Role::GreeterSession || w.started) {
            return;
        }
        if self.splash == Splash::Showing {
            // Plymouth lets go of the screen first; it quits once the login
            // screen shows (or gives the console back if it doesn't).
            crate::plymouth::Splash::system().deactivate();
            self.splash = Splash::LetGo;
            let tx = self.tx.clone();
            std::thread::spawn(move || {
                std::thread::sleep(SPLASH_WAITS);
                let _ = tx.send(Msg::SplashLate);
            });
        }
        crate::vt::activate(self.config.vt);
        // Its app_server takes Remote Desktop's devices on a socket of
        // this session's own, made now; the session has the only copy.
        let listener = greeter_listener();
        let Some(id) = self.spawn(Role::GreeterSession, GREETER_USER, listener.as_ref().map(|l| l.as_raw_fd())) else {
            self.splash_gone(false);
            return;
        };
        let session = self.config.programs.join("olo-session");
        let socket = olo_greet::socket_path();
        let mut env = vec![
            ("OLO_LOGIN_SOCKET".into(), socket.display().to_string()),
            ("XDG_SESSION_DESKTOP".into(), "olo-greeter".into()),
            ("XDG_CURRENT_DESKTOP".into(), "Olo".into()),
            ("PATH".into(), format!("{}:/usr/local/bin:/usr/bin:/bin", self.config.programs.display())),
        ];
        if let Some(l) = &listener {
            env.push((remote::LISTEN_FD_ENV.into(), l.as_raw_fd().to_string()));
        }
        drop(listener);
        // (Its PAM lets it in without a question.)
        self.pending_greeter = Some((id, vec![session.display().to_string(), "--tty-udev".into(), "--greeter".into()], env));
    }

    /// Plymouth quit, its last picture left for the login screen
    /// (`keep`), else the console given back.
    fn splash_gone(&mut self, keep: bool) {
        if self.splash != Splash::Gone {
            crate::plymouth::Splash::system().quit(keep);
            self.splash = Splash::Gone;
        }
    }

    fn root(&self) -> PathBuf {
        self.config.test.as_ref().map_or_else(|| PathBuf::from("/"), |d| d.join("root"))
    }

    fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Remote(mut stream) => {
                // (Anyone may connect: whoever isn't the enrolled person's
                // service is turned away at once, before a thread is spent
                // on them.)
                if self.enrolled_caller(&stream).is_none() {
                    let _ = stream.write_all(&remote::line(&FromLogin::Refused { why: Refusal::NotEnrolled }));
                    return;
                }
                if self.callers.len() >= MOST_CALLERS {
                    let _ = stream.write_all(&remote::line(&FromLogin::Refused { why: Refusal::Busy }));
                    return;
                }
                let id = self.id();
                let Ok(reader) = stream.try_clone() else { return };
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let mut lines = BufReader::new(reader.take(remote::MOST_LINE as u64 * 4));
                    let mut line = String::new();
                    while lines.read_line(&mut line).is_ok_and(|n| n > 0) {
                        if let Ok(asked) = serde_json::from_str(&line)
                            && tx.send(Msg::RemoteAsked(id, asked)).is_err()
                        {
                            return;
                        }
                        line.clear();
                    }
                    let _ = tx.send(Msg::RemoteGone(id));
                });
                self.callers.insert(id, stream);
            }
            Msg::RemoteAsked(id, asked) => self.remote_asked(id, asked),
            Msg::RemoteGone(id) => {
                self.callers.remove(&id);
                if self.remote.as_ref().is_some_and(|r| r.id == id) {
                    self.remote_gone();
                }
            }
            Msg::Greeter(stream) => {
                self.greeter_seen = true;
                self.failed_greeters = 0;
                let id = self.id();
                let Ok(reader) = stream.try_clone() else { return };
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    for line in BufReader::new(reader).lines().map_while(Result::ok) {
                        if let Ok(r) = serde_json::from_str(&line)
                            && tx.send(Msg::Asked(id, r)).is_err()
                        {
                            return;
                        }
                    }
                    let _ = tx.send(Msg::GreeterGone(id));
                });
                self.greeter = Some((id, stream));
                // The login screen is up: the boot splash makes way.
                self.splash_gone(true);
                // (A greeter come back while a device is at the login
                // screen shows it.)
                if let Some(r) = &self.remote {
                    let device = Some(r.device.clone());
                    self.tell(&Event::Remote { device });
                }
            }
            Msg::GreeterGone(id) => {
                if self.greeter.as_ref().is_some_and(|(g, _)| *g == id) {
                    self.greeter = None;
                }
            }
            Msg::Asked(id, request) => {
                if self.greeter.as_ref().is_none_or(|(g, _)| *g != id) {
                    return;
                }
                self.asked(request);
            }
            Msg::Worker(id, m) => self.heard(id, m),
            Msg::WorkerGone(id) => self.gone(id),
            Msg::SplashLate => {
                if self.splash == Splash::LetGo {
                    eprintln!("olo-login: the login screen didn't show; the console is back");
                    self.splash_gone(false);
                }
            }
        }
    }

    fn asked(&mut self, request: Request) {
        match request {
            Request::Users => {
                let users = self.users();
                self.tell(&Event::Users { users });
            }
            Request::Sessions => {
                let sessions = olo_greet::sessions::all(&self.root());
                self.tell(&Event::Sessions { sessions });
            }
            Request::Begin { user } => {
                // Invariant 13 (#152): while a device is at the login
                // screen, only the enrolled person signs in.
                if let Some(r) = self.remote.as_ref().filter(|r| r.user != user) {
                    let reason = format!("Only {} can sign in while a device is connected.", r.user);
                    self.tell(&Event::Error { reason });
                    return;
                }
                self.stop_logins(None);
                self.user = Some(user.clone());
                // The password, typed: it's what opens the person's keyring
                // (pam_olo_keyring), so a login by face or fingerprint left
                // it locked (Ben, 2026-11-15: "just make the login require
                // typing the password -- simple"). The face and the
                // fingerprint unlock the lock screen, once logged in.
                self.spawn(Role::Login(Way::Password), &user, None);
            }
            Request::Answer { text } => {
                let id = self.workers.iter().find(|(_, w)| w.role == Role::Login(Way::Password)).map(|(id, _)| *id);
                if let Some(id) = id {
                    if let Some(w) = self.workers.get_mut(&id) {
                        w.answered = text.is_some();
                    }
                    self.send(id, &ToWorker::Answer { text });
                }
            }
            Request::Cancel => {
                self.stop_logins(None);
                self.user = None;
            }
            Request::Start { session } => {
                let Some(winner) = self.workers.iter().find(|(_, w)| w.authenticated && matches!(w.role, Role::Login(_))).map(|(id, _)| *id) else {
                    self.tell(&Event::Error { reason: "nobody is logged in yet".into() });
                    return;
                };
                let Some(s) = olo_greet::sessions::all(&self.root()).into_iter().find(|s| s.id == session) else {
                    self.tell(&Event::Error { reason: format!("there's no session called {session}") });
                    return;
                };
                let mut env = vec![("XDG_SESSION_DESKTOP".into(), s.id.clone()), ("DESKTOP_SESSION".into(), s.id.clone()), ("XDG_CURRENT_DESKTOP".into(), s.desktop_names.join(":"))];
                // Signed in over Remote Desktop: the service carries the
                // device into the session, which starts held for it.
                if let Some(r) = self.remote.take() {
                    let mut stream = r.stream;
                    let _ = stream.write_all(&remote::line(&FromLogin::SignedIn));
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                    env.push((remote::HELD_ENV.into(), "1".into()));
                }
                self.tell(&Event::Started);
                let greeter_on = self.workers.values().any(|w| w.role == Role::GreeterSession);
                if greeter_on {
                    // (Started once the greeter's session has gone, which
                    // it does as the greeter quits.)
                    self.pending = Some((winner, s.command, env));
                } else {
                    self.send(winner, &ToWorker::Start { command: s.command, env });
                }
            }
            Request::Power { action } => {
                if self.config.test.is_some() {
                    eprintln!("olo-login (test): would {action:?}");
                    return;
                }
                let r = match action {
                    olo_greet::Power::Restart => olo_system::power::reboot(),
                    olo_greet::Power::PowerOff => olo_system::power::power_off(),
                    olo_greet::Power::Suspend => olo_system::power::suspend(),
                };
                if let Err(e) = r {
                    self.tell(&Event::Error { reason: e.to_string() });
                }
            }
        }
    }

    fn heard(&mut self, id: u64, m: FromWorker) {
        let Some(role) = self.workers.get(&id).map(|w| w.role) else { return };
        match (role, m) {
            // The greeter's session: in without a question, then started.
            (Role::GreeterSession, FromWorker::Authenticated) => {
                if let Some((gid, command, env)) = self.pending_greeter.take().filter(|(g, ..)| *g == id) {
                    self.send(gid, &ToWorker::Start { command, env });
                }
            }
            (Role::GreeterSession, FromWorker::Failed { reason }) => eprintln!("olo-login: the greeter's session: {reason}"),
            (Role::GreeterSession, _) => {}
            (Role::Login(way), FromWorker::Prompt { kind, text }) => {
                // (Words from a way the person hasn't set up stay quiet.)
                if way == Way::Password || kind == PromptKind::Info {
                    self.tell(&Event::Prompt { by: way, kind, text });
                }
            }
            (Role::Login(way), FromWorker::Failed { reason }) => {
                // (Once in, the greeter has gone: said here.)
                if let Some(w) = self.workers.get(&id)
                    && (w.authenticated || w.started)
                {
                    eprintln!("olo-login: {reason}");
                }
                // A wrong password from a device at the login screen
                // counts toward its limit: the service is told, and told
                // nothing else.
                if self.workers.get(&id).is_some_and(|w| w.answered && !w.authenticated)
                    && let Some(r) = &mut self.remote
                    && r.stream.write_all(&remote::line(&FromLogin::WrongPassword)).is_err()
                {
                    self.remote_gone();
                }
                if let Some(w) = self.workers.get_mut(&id) {
                    w.answered = false;
                }
                self.tell(&Event::Failed { by: way, reason });
            }
            (Role::Login(way), FromWorker::Authenticated) => {
                if self.workers.values().any(|w| w.authenticated) {
                    return;
                }
                if let Some(w) = self.workers.get_mut(&id) {
                    w.authenticated = true;
                }
                self.stop_logins(Some(id));
                self.tell(&Event::Authenticated { by: way });
            }
            (Role::Login(_), FromWorker::Started { pid }) => {
                if let Some(w) = self.workers.get_mut(&id) {
                    w.started = true;
                }
                if let Some(dir) = &self.config.test {
                    let _ = std::fs::write(dir.join("started"), format!("{pid}\n"));
                }
            }
            (Role::Login(_), FromWorker::Ended) => {}
        }
    }

    /// Who may log in: everyone, or the enrolled person alone while a
    /// device is at the login screen.
    fn users(&self) -> Vec<olo_greet::User> {
        let users = olo_greet::users::all(&self.root());
        match &self.remote {
            Some(r) => users.into_iter().filter(|u| u.name == r.user).collect(),
            None => users,
        }
    }

    /// Remote Desktop's service asks for the login screen for a device.
    /// Invariant 12 (#152): only the enrolled person's own service gets
    /// it, by the peer's user, and in their unit.
    fn remote_asked(&mut self, id: u64, asked: ToLogin) {
        let Some(mut stream) = self.callers.remove(&id) else { return };
        let ToLogin::LoginScreen { device } = asked;
        let refused = |stream: &mut UnixStream, why: Refusal| {
            eprintln!("olo-login: Remote Desktop's service refused the login screen: {why:?}");
            let _ = stream.write_all(&remote::line(&FromLogin::Refused { why }));
        };
        // (Asked again: the enrolment may have changed since it connected.)
        let Some(user) = self.enrolled_caller(&stream) else {
            return refused(&mut stream, Refusal::NotEnrolled);
        };
        if self.workers.values().any(|w| w.started) {
            return refused(&mut stream, Refusal::SomeoneSignedIn);
        }
        if self.remote.is_some() {
            return refused(&mut stream, Refusal::Busy);
        }
        let path = match &self.config.test {
            Some(dir) => dir.join("remote-greeter.sock"),
            None => PathBuf::from(remote::GREETER_SOCKET),
        };
        let up = self.config.test.is_some() || self.workers.values().any(|w| w.role == Role::GreeterSession);
        let Some(login_screen) = up.then(|| UnixStream::connect(&path).ok()).flatten() else {
            return refused(&mut stream, Refusal::NoLoginScreen);
        };
        // The connection, and nothing else, to the service.
        if let Err(e) = remote::send_with_fd(stream.as_fd(), &remote::line(&FromLogin::Attached), login_screen.as_fd()) {
            eprintln!("olo-login: Remote Desktop's service can't be given the login screen: {e}");
            return;
        }
        drop(login_screen);
        eprintln!("olo-login: a device connected over Remote Desktop is at the login screen");
        // Any login under way stops, the enrolled person's too: a password
        // typed at the computer before the device came must not let the
        // device in. The login screen offers the enrolled person alone,
        // from the start.
        self.stop_logins(None);
        self.user = None;
        self.remote = Some(Attached { id, stream, device: device.clone(), user });
        self.tell(&Event::Remote { device: Some(device) });
        let users = self.users();
        self.tell(&Event::Users { users });
    }

    /// The enrolled person, if `stream`'s peer is their Remote Desktop
    /// service: their user (by name: a test's own `root/etc/passwd`),
    /// and, on the computer itself, their `olo-remote-desktop.service`.
    fn enrolled_caller(&self, stream: &UnixStream) -> Option<String> {
        let test_root = self.config.test.as_ref().map(|_| self.root());
        let enrolled = remote::enrolled(&self.root(), test_root.is_none())?;
        let (uid, pid) = peer(stream)?;
        let in_unit = test_root.is_some() || olo_system::systemd::user_unit_of(pid).as_deref() == Some("olo-remote-desktop.service");
        (name_of(uid, test_root.as_deref()).as_ref() == Some(&enrolled) && in_unit).then_some(enrolled)
    }

    /// The device left the login screen (or it went): everyone may log in
    /// again.
    fn remote_gone(&mut self) {
        let Some(r) = self.remote.take() else { return };
        let _ = r.stream.shutdown(std::net::Shutdown::Both);
        eprintln!("olo-login: the device connected over Remote Desktop left the login screen");
        self.tell(&Event::Remote { device: None });
        let users = self.users();
        self.tell(&Event::Users { users });
    }

    fn gone(&mut self, id: u64) {
        let Some(mut w) = self.workers.remove(&id) else { return };
        let _ = w.child.wait();
        match w.role {
            Role::GreeterSession => {
                // (A device at the login screen goes with it.)
                if self.remote.is_some() {
                    self.remote_gone();
                }
                // The greeter quit for a session to start: it starts now.
                if let Some((winner, command, env)) = self.pending.take() {
                    self.send(winner, &ToWorker::Start { command, env });
                } else {
                    // It ended (it crashed, or was ended): again, the boot
                    // splash gone so its console shows why if this fails too;
                    // but never showing, time after time, the seat goes to
                    // a login screen that can (`hand_over`).
                    self.splash_gone(false);
                    if !std::mem::take(&mut self.greeter_seen) {
                        self.failed_greeters += 1;
                    }
                    if self.failed_greeters >= GREETER_TRIES && self.config.test.is_none() {
                        hand_over(self.failed_greeters);
                    }
                    self.greeter_session();
                }
            }
            Role::Login(_) if w.started => {
                // Logged out: the greeter again.
                self.user = None;
                if let Some(dir) = &self.config.test {
                    let _ = std::fs::write(dir.join("ended"), "");
                }
                self.greeter_session();
            }
            Role::Login(_) => {}
        }
    }
}

/// The greeter's user's uid.
fn greeter_uid() -> Option<u32> {
    let name = std::ffi::CString::new(GREETER_USER).ok()?;
    // SAFETY: getpwnam's static entry, read at once.
    unsafe {
        let pw = libc::getpwnam(name.as_ptr());
        (!pw.is_null()).then(|| (*pw).pw_uid)
    }
}

/// Olo's login screen can't show here (its session ended `tries` times
/// in a row before its greeter ever came: no GPU Olo can render on, a
/// broken install), so nobody would get in: olo-login steps aside for
/// this boot, saying why (`HANDED_OVER_NOTE`, which Olo Doctor reads),
/// and its unit's `OnFailure=` has systemd give the seat to the
/// computer's other login screen (GDM, else SDDM). Not started from here:
/// to SELinux olo-login is a display manager (`xdm_t`), which may neither
/// start those units nor look at their files, so on a stock Fedora 45 it
/// found none and the screen stayed on the console. The next boot tries
/// Olo's again. Never returns.
fn hand_over(tries: u32) -> ! {
    let why = format!("Olo's login screen didn't show {tries} times in a row; the login screen was handed to another for this boot.");
    eprintln!("olo-login: {why}");
    let _ = std::fs::create_dir_all("/run/olo-login");
    let _ = std::fs::write(HANDED_OVER_NOTE, format!("{why}\n"));
    std::process::exit(HANDED_OVER)
}
