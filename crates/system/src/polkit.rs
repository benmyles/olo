//! A polkit authentication agent: the part of the desktop that asks for
//! a password when a program wants to do something privileged (set the
//! clock, reboot while others are logged in, …).
//!
//! [`Agent::register`] exports `org.freedesktop.PolicyKit1.AuthenticationAgent`
//! on the system bus and registers it with polkitd for a login session (or,
//! for tests, a single process). polkitd then calls `BeginAuthentication`;
//! the app is handed a [`Request`] and answers it with [`Request::finish`].
//! Proving who the user is goes through polkit's helper
//! (`polkit-agent-helper-1`, [`Helper`]): only it may tell polkitd that a
//! cookie was authenticated, so every agent runs it and relays its PAM
//! conversation (prompts, fingerprint messages) to the user. Olo runs
//! the distribution's setuid-root helper when installed, or connects
//! to polkit's helper socket.

use std::{
    cell::Cell,
    collections::HashMap,
    future::Future,
    io,
    os::{
        fd::AsRawFd,
        unix::{fs::MetadataExt, net::UnixStream},
    },
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::Arc,
};

use async_io::Async;
use futures_lite::{
    StreamExt, future,
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
};
use zbus::blocking::Connection;
use zeroize::Zeroizing;
use zvariant::{OwnedValue, Value};

use crate::{Result, bus};

const AUTHORITY: &str = "org.freedesktop.PolicyKit1";
const AUTHORITY_PATH: &str = "/org/freedesktop/PolicyKit1/Authority";
const AUTHORITY_IFACE: &str = "org.freedesktop.PolicyKit1.Authority";
const AGENT_PATH: &str = "/com/olodesktop/PolicyKit1/AuthenticationAgent";

/// Who the agent answers for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Subject {
    /// A logind session (the desktop's own).
    Session(String),
    /// One process (tests, like `pkttyagent --process`).
    Process { pid: u32, start_time: u64 },
}

impl Subject {
    /// `pid` as a polkit subject (its start time from /proc).
    pub fn process(pid: u32) -> Option<Subject> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // Field 22, counting after the parenthesised command name.
        let start_time = stat.rsplit_once(')')?.1.split_whitespace().nth(19)?.parse().ok()?;
        Some(Subject::Process { pid, start_time })
    }

    fn to_dbus(&self) -> (&'static str, HashMap<&'static str, Value<'_>>) {
        match self {
            Subject::Session(id) => ("unix-session", HashMap::from([("session-id", Value::from(id.as_str()))])),
            Subject::Process { pid, start_time } => ("unix-process", HashMap::from([("pid", Value::from(*pid)), ("start-time", Value::from(*start_time))])),
        }
    }
}

/// Someone who may authenticate a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Identity {
    User { uid: u32, name: String },
    Group { gid: u32, members: Vec<String> },
}

/// What polkitd asks the agent.
pub enum Event {
    Begin(Request),
    /// polkitd gave up on the request with this cookie (the program went
    /// away): close its window.
    Cancel(String),
}

/// One request for authentication. Dropping it unanswered cancels it.
pub struct Request {
    pub action_id: String,
    /// What the program wants to do, for the user ("Authentication is
    /// required to set the system time.").
    pub message: String,
    pub icon_name: String,
    pub details: Vec<(String, String)>,
    pub cookie: String,
    /// Users who may authenticate: the user's own name first when allowed.
    pub users: Vec<String>,
    reply: Option<async_channel::Sender<bool>>,
}

impl Request {
    /// Answer polkitd: `true` once the helper reported success (polkitd
    /// then has the result from the helper itself), `false` to cancel.
    pub fn finish(mut self, authenticated: bool) {
        if let Some(r) = self.reply.take() {
            let _ = r.try_send(authenticated);
        }
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        if let Some(r) = self.reply.take() {
            let _ = r.try_send(false);
        }
    }
}

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.freedesktop.PolicyKit1.Error")]
enum AgentError {
    #[zbus(error)]
    ZBus(zbus::Error),
    Cancelled(String),
}

type Handler = Arc<dyn Fn(Event) + Send + Sync>;

struct AgentObject {
    on: Handler,
}

#[zbus::interface(name = "org.freedesktop.PolicyKit1.AuthenticationAgent")]
impl AgentObject {
    async fn begin_authentication(
        &self,
        action_id: String,
        message: String,
        icon_name: String,
        details: HashMap<String, String>,
        cookie: String,
        identities: Vec<(String, HashMap<String, OwnedValue>)>,
    ) -> std::result::Result<(), AgentError> {
        let (tx, rx) = async_channel::bounded(1);
        let mut details: Vec<(String, String)> = details.into_iter().collect();
        details.sort();
        let users = users(&identities.iter().filter_map(|(kind, d)| identity(kind, d)).collect::<Vec<_>>());
        (self.on)(Event::Begin(Request { action_id, message, icon_name, details, cookie, users, reply: Some(tx) }));
        match rx.recv().await {
            Ok(true) => Ok(()),
            _ => Err(AgentError::Cancelled("Authentication was cancelled".into())),
        }
    }

    async fn cancel_authentication(&self, cookie: String) {
        (self.on)(Event::Cancel(cookie));
    }
}

fn identity(kind: &str, d: &HashMap<String, OwnedValue>) -> Option<Identity> {
    let id = |key: &str| d.get(key).and_then(|v| u32::try_from(v).ok());
    match kind {
        "unix-user" => {
            let uid = id("uid")?;
            Some(Identity::User { uid, name: user_name(uid)? })
        }
        "unix-group" => {
            let gid = id("gid")?;
            Some(Identity::Group { gid, members: group_members(gid) })
        }
        _ => None,
    }
}

/// The users an identity list allows, the current user first if among
/// them (as GNOME and KDE do), then the rest; groups stand for their
/// members.
fn users(identities: &[Identity]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for i in identities {
        match i {
            Identity::User { name, .. } => out.push(name.clone()),
            Identity::Group { members, .. } => out.extend(members.iter().cloned()),
        }
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|n| seen.insert(n.clone()));
    // SAFETY: getuid has no failure modes.
    let me = user_name(unsafe { libc::getuid() });
    if let Some(i) = me.and_then(|me| out.iter().position(|n| *n == me)) {
        let me = out.remove(i);
        out.insert(0, me);
    }
    out
}

fn user_name(uid: u32) -> Option<String> {
    let mut buf = vec![0u8; 4096];
    // SAFETY: getpwuid_r writes into `pw` and `buf`, which we own and size.
    unsafe {
        let mut pw: libc::passwd = std::mem::zeroed();
        let mut out = std::ptr::null_mut();
        if libc::getpwuid_r(uid, &mut pw, buf.as_mut_ptr().cast(), buf.len(), &mut out) != 0 || out.is_null() {
            return None;
        }
        Some(std::ffi::CStr::from_ptr(pw.pw_name).to_string_lossy().into_owned())
    }
}

fn group_members(gid: u32) -> Vec<String> {
    let mut buf = vec![0u8; 16384];
    // SAFETY: getgrgid_r writes into `gr` and `buf`, which we own and size;
    // gr_mem is a NULL-terminated array inside `buf`.
    unsafe {
        let mut gr: libc::group = std::mem::zeroed();
        let mut out = std::ptr::null_mut();
        if libc::getgrgid_r(gid, &mut gr, buf.as_mut_ptr().cast(), buf.len(), &mut out) != 0 || out.is_null() {
            return Vec::new();
        }
        let mut names = Vec::new();
        let mut p = gr.gr_mem;
        while !p.is_null() && !(*p).is_null() {
            names.push(std::ffi::CStr::from_ptr(*p).to_string_lossy().into_owned());
            p = p.add(1);
        }
        names
    }
}

/// A registered agent. Dropping it unregisters.
pub struct Agent {
    conn: Connection,
    subject: Subject,
}

impl Agent {
    /// Export the agent and register it with polkitd for `subject`. `on`
    /// is called from zbus's thread; hand the event to the UI.
    pub fn register(subject: Subject, on: impl Fn(Event) + Send + Sync + 'static) -> Result<Agent> {
        let conn = zbus::blocking::connection::Builder::system()?.serve_at(AGENT_PATH, AgentObject { on: Arc::new(on) })?.build()?;
        let locale = std::env::var("LANG").unwrap_or_else(|_| "C".into());
        bus::call::<_, ()>(&conn, AUTHORITY, AUTHORITY_PATH, AUTHORITY_IFACE, "RegisterAuthenticationAgent", &(subject.to_dbus(), locale, AGENT_PATH))?;
        Ok(Agent { conn, subject })
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        let _ = bus::call::<_, ()>(&self.conn, AUTHORITY, AUTHORITY_PATH, AUTHORITY_IFACE, "UnregisterAuthenticationAgent", &(self.subject.to_dbus(), AGENT_PATH));
    }
}

/// The logind session this process belongs to.
pub fn own_session() -> Result<String> {
    let path: zvariant::OwnedObjectPath = bus::call(bus::system()?, "org.freedesktop.login1", "/org/freedesktop/login1", "org.freedesktop.login1.Manager", "GetSessionByPID", &(std::process::id(),))?;
    bus::property(bus::system()?, "org.freedesktop.login1", path.as_str(), "org.freedesktop.login1.Session", "Id")
}

/// Ask polkitd whether this process may do `action_id`, letting it ask the
/// user (through whichever agent serves us). Changes nothing: for tests.
pub fn check_interactive(action_id: &str) -> Result<bool> {
    let subject = Subject::process(std::process::id()).ok_or_else(|| zbus::Error::Failure("no /proc entry".into()))?;
    let details: HashMap<&str, &str> = HashMap::new();
    let (authorized, _challenge, _details): (bool, bool, HashMap<String, String>) =
        bus::call(bus::system()?, AUTHORITY, AUTHORITY_PATH, AUTHORITY_IFACE, "CheckAuthorization", &(subject.to_dbus(), action_id, details, 1u32, ""))?;
    Ok(authorized)
}

// ---- the helper ----------------------------------------------------------------

/// What the helper says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperEvent {
    /// PAM wants an answer (`echo`: may be shown as typed).
    Prompt {
        text: String,
        echo: bool,
    },
    Info(String),
    Error(String),
    /// Authenticated or rejected after an answer.
    Done(bool),
    /// The helper could not start or stopped before giving a verdict.
    Unavailable,
}

/// One PAM conversation. Dropping this handle stops the worker.
pub struct Helper {
    answers: async_channel::Sender<Zeroizing<String>>,
    cancel: async_channel::Sender<()>,
}

/// The address polkit's own agent library uses.
const HELPER_SOCKET: &str = "/run/polkit/agent-helper.socket";
const HELPER_PROGRAMS: [&str; 3] = ["/usr/lib/polkit-1/polkit-agent-helper-1", "/usr/libexec/polkit-agent-helper-1", "/usr/lib/policykit-1/polkit-agent-helper-1"];

/// Parse one line of the helper's output.
pub fn parse_helper_line(line: &str) -> Option<HelperEvent> {
    let line = line.trim_end_matches(['\n', '\r']);
    let rest = |p: &str| line.strip_prefix(p).map(|r| r.strip_prefix(' ').unwrap_or(r).to_owned());
    if let Some(t) = rest("PAM_PROMPT_ECHO_OFF") {
        Some(HelperEvent::Prompt { text: t, echo: false })
    } else if let Some(t) = rest("PAM_PROMPT_ECHO_ON") {
        Some(HelperEvent::Prompt { text: t, echo: true })
    } else if let Some(t) = rest("PAM_ERROR_MSG") {
        Some(HelperEvent::Error(t))
    } else if let Some(t) = rest("PAM_TEXT_INFO") {
        Some(HelperEvent::Info(t))
    } else if line == "SUCCESS" {
        Some(HelperEvent::Done(true))
    } else if line == "FAILURE" {
        Some(HelperEvent::Done(false))
    } else {
        None
    }
}

impl Helper {
    /// Start one PAM conversation. Setup and I/O run on the worker.
    pub fn start(user: &str, cookie: &str, on: impl Fn(HelperEvent) + Send + 'static) -> io::Result<Self> {
        Self::start_with(user, cookie, on, |user| async move { open_helper(HELPER_PROGRAMS.map(Path::new), Path::new(HELPER_SOCKET), 0, &user).await })
    }

    /// Serve the explicit self-test, which may use a stand-in for PAM.
    pub fn start_self_test(user: &str, cookie: &str, on: impl Fn(HelperEvent) + Send + 'static) -> io::Result<Self> {
        if let Some(path) = std::env::var_os("OLO_POLKIT_HELPER") {
            Self::start_with(user, cookie, on, |user| async move { program_helper(Path::new(&path), &user) })
        } else {
            Self::start(user, cookie, on)
        }
    }

    fn start_with<F: Future<Output = io::Result<Transport>> + 'static>(
        user: &str,
        cookie: &str,
        on: impl Fn(HelperEvent) + Send + 'static,
        open: impl FnOnce(String) -> F + Send + 'static,
    ) -> io::Result<Self> {
        let (answers, incoming) = async_channel::bounded(1);
        let (cancel, cancelled) = async_channel::bounded::<()>(1);
        let user = user.to_owned();
        let cookie = Zeroizing::new(cookie.to_owned());
        std::thread::Builder::new().name("polkit-helper".into()).spawn(move || {
            let result = async_io::block_on(future::or(
                async {
                    let _ = cancelled.recv().await;
                    None
                },
                async {
                    let result = async {
                        let transport = open(user.clone()).await?;
                        transport.converse(&user, &cookie, incoming, &on).await
                    }
                    .await;
                    Some(result)
                },
            ));
            match result {
                Some(Ok(event)) => on(event),
                Some(Err(e)) => {
                    tracing::warn!("polkit helper unavailable: {e}");
                    on(HelperEvent::Unavailable);
                }
                None => {}
            }
        })?;
        Ok(Self { answers, cancel })
    }

    /// Hand an answer to the worker without waiting for the transport.
    pub fn respond(&self, text: Zeroizing<String>) {
        let _ = self.answers.try_send(text);
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        self.cancel.close();
    }
}

struct HelperChild(Child);

impl Drop for HelperChild {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

enum Transport {
    Socket(Async<UnixStream>),
    Program(HelperChild, (Async<ChildStdin>, Async<ChildStdout>)),
}

impl Transport {
    async fn converse(self, user: &str, cookie: &str, answers: async_channel::Receiver<Zeroizing<String>>, on: &impl Fn(HelperEvent)) -> io::Result<HelperEvent> {
        match self {
            Self::Socket(socket) => {
                let socket = HelperSocket(socket);
                let mut input = &socket.0;
                send_line(&mut input, user).await?;
                converse(input, &socket.0, cookie, answers, on).await
            }
            Self::Program(_child, (input, output)) => converse(input, output, cookie, answers, on).await,
        }
    }
}

struct HelperSocket(Async<UnixStream>);

impl Drop for HelperSocket {
    fn drop(&mut self) {
        let _ = self.0.get_ref().shutdown(std::net::Shutdown::Both);
    }
}

async fn open_helper<'a>(programs: impl IntoIterator<Item = &'a Path>, socket: &Path, owner: libc::uid_t, user: &str) -> io::Result<Transport> {
    // Fedora's setuid helper works even when its SELinux policy blocks
    // the helper systemd starts for the socket.
    for path in programs {
        if path.metadata().is_ok_and(|m| m.is_file() && m.uid() == owner && m.mode() & 0o4000 != 0) {
            return program_helper(path, user);
        }
    }
    let stream = Async::<UnixStream>::connect(socket).await?;
    check_peer(stream.get_ref(), owner)?;
    Ok(Transport::Socket(stream))
}

fn check_peer(stream: &UnixStream, expected_uid: libc::uid_t) -> io::Result<()> {
    let mut peer = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut size = size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: the fd stays open here, and both output pointers have the sizes supplied to getsockopt.
    let status = unsafe { libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&mut peer as *mut libc::ucred).cast(), &mut size) };
    if status == -1 {
        return Err(io::Error::last_os_error());
    }
    if size as usize != size_of::<libc::ucred>() || peer.uid != expected_uid {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "unexpected polkit helper peer"));
    }
    Ok(())
}

fn program_helper(path: &Path, user: &str) -> io::Result<Transport> {
    let mut child = HelperChild(Command::new(path).arg(user).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?);
    let input = Async::new(child.0.stdin.take().expect("piped"))?;
    let output = Async::new(child.0.stdout.take().expect("piped"))?;
    Ok(Transport::Program(child, (input, output)))
}

async fn send_line(input: &mut (impl AsyncWrite + Unpin), text: &str) -> io::Result<()> {
    if text.contains(['\n', '\0']) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid polkit helper line"));
    }
    input.write_all(text.as_bytes()).await?;
    input.write_all(b"\n").await?;
    input.flush().await
}

async fn converse(
    mut input: impl AsyncWrite + Unpin,
    output: impl AsyncRead + Unpin,
    cookie: &str,
    answers: async_channel::Receiver<Zeroizing<String>>,
    on: &impl Fn(HelperEvent),
) -> io::Result<HelperEvent> {
    // Send the cookie on the connection so it stays out of the process arguments.
    send_line(&mut input, cookie).await?;
    let answered = Cell::new(false);
    future::or(
        async {
            let mut lines = BufReader::new(output).lines();
            while let Some(line) = lines.next().await {
                match parse_helper_line(&line?) {
                    Some(HelperEvent::Done(false)) if !answered.get() => return Ok(HelperEvent::Unavailable),
                    Some(done @ HelperEvent::Done(_)) => return Ok(done),
                    Some(event) => on(event),
                    None => return Err(io::Error::new(io::ErrorKind::InvalidData, "unrecognized polkit helper message")),
                }
            }
            Err(io::Error::new(io::ErrorKind::UnexpectedEof, "polkit helper closed before a verdict"))
        },
        async {
            while let Ok(answer) = answers.recv().await {
                send_line(&mut input, &answer).await?;
                answered.set(true);
            }
            Err(io::ErrorKind::BrokenPipe.into())
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, Read, Write},
        os::unix::net::UnixListener,
        path::PathBuf,
        sync::mpsc,
        time::Duration,
    };

    const HANG_GUARD: Duration = Duration::from_secs(15);

    fn reached<T>(rx: &mpsc::Receiver<T>, step: &str) -> T {
        rx.recv_timeout(HANG_GUARD).unwrap_or_else(|e| panic!("{step}: {e}"))
    }

    #[test]
    fn helper_lines() {
        assert_eq!(parse_helper_line("PAM_PROMPT_ECHO_OFF Password: \n"), Some(HelperEvent::Prompt { text: "Password: ".into(), echo: false }));
        assert_eq!(parse_helper_line("PAM_TEXT_INFO Place your finger on the reader"), Some(HelperEvent::Info("Place your finger on the reader".into())));
        assert_eq!(parse_helper_line("PAM_ERROR_MSG Failed to match fingerprint"), Some(HelperEvent::Error("Failed to match fingerprint".into())));
        assert_eq!(parse_helper_line("SUCCESS"), Some(HelperEvent::Done(true)));
        assert_eq!(parse_helper_line("FAILURE"), Some(HelperEvent::Done(false)));
        assert_eq!(parse_helper_line("something else"), None);
    }

    #[test]
    fn own_process_subject() {
        let Some(Subject::Process { pid, start_time }) = Subject::process(std::process::id()) else { panic!() };
        assert_eq!(pid, std::process::id());
        assert!(start_time > 0);
    }

    #[test]
    fn user_order() {
        let me = user_name(unsafe { libc::getuid() }).unwrap();
        let ids = [Identity::User { uid: 0, name: "root".into() }, Identity::User { uid: 1, name: me.clone() }];
        assert_eq!(users(&ids)[0], me);
    }

    fn socket_fixture(dir: &tempfile::TempDir) -> (PathBuf, Async<UnixListener>) {
        let path = dir.path().join("helper.sock");
        let listener = Async::<UnixListener>::bind(&path).unwrap();
        (path, listener)
    }

    fn accept(listener: &Async<UnixListener>) -> UnixStream {
        let (stream, _) = async_io::block_on(future::or(listener.accept(), async {
            async_io::Timer::after(HANG_GUARD).await;
            panic!("the fixture waited for a socket connection");
        }))
        .unwrap();
        let stream = stream.into_inner().unwrap();
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
        stream.set_write_timeout(Some(HANG_GUARD)).unwrap();
        stream
    }

    fn start_at(path: &Path, uid: libc::uid_t, on: impl Fn(HelperEvent) + Send + 'static) -> Helper {
        let path = path.to_owned();
        Helper::start_with("sam", "c00kie", on, move |user| async move { open_helper([], &path, uid, &user).await }).unwrap()
    }

    fn script_fixture(dir: &tempfile::TempDir, script_body: &str) -> PathBuf {
        let script = dir.path().join("helper");
        std::fs::write(&script, format!("#!/bin/sh\n{script_body}")).unwrap();
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
        script
    }

    fn start_program(path: &Path, on: impl Fn(HelperEvent) + Send + 'static) -> Helper {
        let path = path.to_owned();
        Helper::start_with("sam", "c00kie", on, move |user| async move { program_helper(&path, &user) }).unwrap()
    }

    #[test]
    fn fake_helper() {
        let dir = tempfile::tempdir().unwrap();
        let script = script_fixture(
            &dir,
            r#"
read cookie
[ "$1" = sam ] && [ "$cookie" = c00kie ] || { echo FAILURE; exit 1; }
echo 'PAM_TEXT_INFO hello'
echo 'PAM_PROMPT_ECHO_OFF Password: '
read pw
[ "$pw" = sesame ] && echo SUCCESS || echo FAILURE
"#,
        );
        for (pw, ok) in [("sesame", true), ("wrong", false)] {
            let (tx, rx) = mpsc::channel();
            let h = start_program(&script, move |e| tx.send(e).unwrap());
            assert_eq!(reached(&rx, "the program relays PAM's note"), HelperEvent::Info("hello".into()));
            assert!(matches!(reached(&rx, "the program asks for the password"), HelperEvent::Prompt { echo: false, .. }));
            h.respond(Zeroizing::new(pw.into()));
            assert_eq!(reached(&rx, "the program reports its verdict"), HelperEvent::Done(ok));
        }
    }

    #[test]
    fn helper_through_polkits_socket() {
        let dir = tempfile::tempdir().unwrap();
        let (path, listener) = socket_fixture(&dir);
        let uid = unsafe { libc::geteuid() };
        let (reports, report) = mpsc::channel();
        let server = std::thread::spawn(move || {
            let mut said = Vec::new();
            for _ in 0..3 {
                let stream = accept(&listener);
                let mut out = stream.try_clone().unwrap();
                let mut lines = io::BufReader::new(stream).lines();
                let user = lines.next().unwrap().unwrap();
                let cookie = lines.next().unwrap().unwrap();
                writeln!(out, "PAM_PROMPT_ECHO_OFF Password: ").unwrap();
                let answer = lines.next().map(|line| line.unwrap());
                if let Some(pw) = &answer {
                    writeln!(out, "{}", if user == "sam" && cookie == "c00kie" && pw == "sesame" { "SUCCESS" } else { "FAILURE" }).unwrap();
                }
                said.push((user, cookie, answer));
            }
            reports.send(said).unwrap();
        });
        for (pw, ok) in [("sesame", true), ("wrong", false)] {
            let (tx, rx) = mpsc::channel();
            let h = start_at(&path, uid, move |e| tx.send(e).unwrap());
            assert!(matches!(reached(&rx, "the socket helper asks for the password"), HelperEvent::Prompt { echo: false, .. }));
            h.respond(Zeroizing::new(pw.into()));
            assert_eq!(reached(&rx, "the socket helper reports its verdict"), HelperEvent::Done(ok));
        }
        let (tx, rx) = mpsc::channel();
        let h = start_at(&path, uid, move |e| tx.send(e).unwrap());
        assert!(matches!(reached(&rx, "the socket helper waits for the cancelled answer"), HelperEvent::Prompt { .. }));
        drop(h);
        let said = reached(&report, "the socket helper sees the connection close");
        server.join().unwrap();
        assert_eq!(said[0], ("sam".into(), "c00kie".into(), Some("sesame".into())));
        assert_eq!(said[2], ("sam".into(), "c00kie".into(), None));
    }

    #[test]
    fn an_unexpected_peer_gets_no_handshake() {
        let dir = tempfile::tempdir().unwrap();
        let (path, listener) = socket_fixture(&dir);
        let other_uid = if unsafe { libc::geteuid() } == 0 { 1 } else { 0 };
        let (tx, rx) = mpsc::channel();
        let _helper = start_at(&path, other_uid, move |e| tx.send(e).unwrap());
        let mut peer = accept(&listener);
        assert_eq!(peer.read(&mut [0]).expect("the peer sees the connection close"), 0);
        assert_eq!(reached(&rx, "the agent reports the unexpected peer"), HelperEvent::Unavailable);
    }

    #[test]
    fn a_setuid_program_is_used_even_when_the_socket_is_listening() {
        let dir = tempfile::tempdir().unwrap();
        let (socket, _listener) = socket_fixture(&dir);
        let script = script_fixture(&dir, "read cookie\necho 'PAM_TEXT_INFO started through the program'\necho SUCCESS\n");
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o4700)).unwrap();
        // Use the fixture's owner in place of root, with both paths present.
        let owner = script.metadata().unwrap().uid();
        let (tx, rx) = mpsc::channel();
        let _helper = Helper::start_with("sam", "c00kie", move |e| tx.send(e).unwrap(), move |user| async move { open_helper([script.as_path()], &socket, owner, &user).await }).unwrap();
        assert_eq!(reached(&rx, "the installed helper starts"), HelperEvent::Info("started through the program".into()));
        assert_eq!(reached(&rx, "the installed helper gives its verdict"), HelperEvent::Done(true));
    }

    #[test]
    fn a_program_without_setuid_cannot_replace_a_missing_socket() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("missing.sock");
        let script = script_fixture(&dir, "echo SUCCESS\n");
        let owner = script.metadata().unwrap().uid();
        let (tx, rx) = mpsc::channel();
        let _helper = Helper::start_with("sam", "c00kie", move |e| tx.send(e).unwrap(), move |user| async move { open_helper([script.as_path()], &socket, owner, &user).await }).unwrap();
        assert_eq!(reached(&rx, "the agent reports that no trusted helper is available"), HelperEvent::Unavailable);
        assert_eq!(rx.recv_timeout(HANG_GUARD), Err(mpsc::RecvTimeoutError::Disconnected));
    }

    #[test]
    fn a_helper_that_stops_without_a_pam_verdict_reports_unavailable() {
        for (body, prompt) in [
            ("read cookie\necho FAILURE\n", false),
            ("read cookie\n", false),
            ("read cookie\necho 'not a PAM message'\n", false),
            ("read cookie\necho 'PAM_PROMPT_ECHO_OFF Password: '\nread pw\n", true),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let script = script_fixture(&dir, body);
            let (tx, rx) = mpsc::channel();
            let h = start_program(&script, move |e| tx.send(e).unwrap());
            if prompt {
                assert!(matches!(reached(&rx, "the helper asks before quitting"), HelperEvent::Prompt { .. }));
                h.respond(Zeroizing::new("test password".into()));
            }
            assert_eq!(reached(&rx, "the agent reports that the helper stopped"), HelperEvent::Unavailable);
            assert_eq!(rx.recv_timeout(HANG_GUARD), Err(mpsc::RecvTimeoutError::Disconnected));
        }
    }

    #[test]
    fn cancel_closes_a_socket_while_an_answer_is_waiting_to_write() {
        let (client, peer) = UnixStream::pair().unwrap();
        let limit: libc::c_int = 4096;
        // SAFETY: both sockets stay open and the pointer refers to a c_int of the supplied size.
        let rc = unsafe { libc::setsockopt(client.as_raw_fd(), libc::SOL_SOCKET, libc::SO_SNDBUF, (&limit as *const libc::c_int).cast(), size_of::<libc::c_int>() as libc::socklen_t) };
        assert_eq!(rc, 0);
        peer.set_read_timeout(Some(HANG_GUARD)).unwrap();
        let mut input = io::BufReader::new(peer);
        let (event, reported) = mpsc::channel();
        let h = Helper::start_with("sam", "c00kie", move |e| event.send(e).unwrap(), move |_| async { Ok(Transport::Socket(Async::new(client)?)) }).unwrap();
        for expected in ["sam\n", "c00kie\n"] {
            let mut line = String::new();
            input.read_line(&mut line).unwrap();
            assert_eq!(line, expected);
        }
        writeln!(input.get_mut(), "PAM_PROMPT_ECHO_OFF Password: ").unwrap();
        assert!(matches!(reached(&reported, "PAM asks before the peer stops reading"), HelperEvent::Prompt { .. }));

        let (sent, returned) = mpsc::channel();
        let answer_len = 128 * 1024;
        std::thread::spawn(move || {
            h.respond(Zeroizing::new("x".repeat(answer_len)));
            sent.send(h).ok().unwrap();
        });
        let h = reached(&returned, "submitting returns while the peer is not reading");
        let mut first = [0];
        input.read_exact(&mut first).expect("the worker starts writing the answer");
        assert_eq!(first, [b'x']);
        drop(h);
        assert_eq!(reported.recv_timeout(HANG_GUARD), Err(mpsc::RecvTimeoutError::Disconnected));
        let mut rest = Vec::new();
        input.read_to_end(&mut rest).expect("the peer sees the connection close");
        assert!(rest.len() + first.len() < answer_len, "the worker sent the entire answer before cancel");
    }

    #[test]
    fn dropping_the_handle_cancels_a_connection_in_progress() {
        struct HeldConnect(mpsc::Sender<()>);

        impl Drop for HeldConnect {
            fn drop(&mut self) {
                let _ = self.0.send(());
            }
        }

        let (pending, entered) = mpsc::channel();
        let (cancelled, stopped) = mpsc::channel();
        let (event, reported) = mpsc::channel();
        let (started, handle) = mpsc::channel();
        std::thread::spawn(move || {
            let helper = Helper::start_with(
                "sam",
                "c00kie",
                move |e| event.send(e).unwrap(),
                move |_| async move {
                    let _held = HeldConnect(cancelled);
                    pending.send(()).unwrap();
                    std::future::pending().await
                },
            )
            .unwrap();
            started.send(helper).ok().unwrap();
        });
        let helper = reached(&handle, "the looper gets the handle while connect is pending");
        reached(&entered, "the helper worker enters connect");
        drop(helper);
        reached(&stopped, "the worker drops the pending connection");
        assert_eq!(reported.recv_timeout(HANG_GUARD), Err(mpsc::RecvTimeoutError::Disconnected));
    }
}
