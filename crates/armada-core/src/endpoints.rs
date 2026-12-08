//! Each running agent's own sockets: the daemon's for it (`d.sock`), whose every request
//! is that agent's (the daemon knows who asks by which socket it came in on, never by
//! anything in the request), and its SSH agent (`k.sock`). They are in a folder named for
//! that run of the agent (`ROOT/e/ID`, the root as [`crate::screens::agents_root`] chooses
//! it), beside a runtime folder of its own (`ROOT/r/ID`, its `XDG_RUNTIME_DIR`). With no
//! sandbox, any process of the account can reach any of them, and the daemon's own socket,
//! the people's: each answers only its own ([`Whose`]), a check against mistakes.
//!
//! With them, the channel to the run's supervisor ([`Supervisor`]), a process of the run's
//! init: what the daemon runs for the agent (its screens) runs there, in its run.

use std::collections::HashMap;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::os::fd::{AsRawFd, FromRawFd as _, OwnedFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use olo_armada_proto::{CallerContext, Principal, RpcEnvelope, RpcReply};
use olo_armada_pty::{SuperviseAnswer, SuperviseAsk};

use crate::engine::ArmadaEngine;

/// The longest request line a socket of the daemon's reads (a manifest with its brief).
pub const MAX_REQUEST_LINE: usize = 4 * 1024 * 1024;
/// The most connections an agent's socket keeps open at once.
const MAX_CONNECTIONS: usize = 64;

/// A line of at most `max` bytes from `reader`, without its newline; None at its end, or
/// for one too long (the connection is then dropped: nothing is read past the limit).
pub fn read_line_bounded(reader: &mut impl std::io::BufRead, max: usize) -> Option<Vec<u8>> {
    let mut line = Vec::new();
    let n = reader.take(max as u64 + 1).read_until(b'\n', &mut line).ok()?;
    if n == 0 || n > max {
        return None;
    }
    if line.last() == Some(&b'\n') {
        line.pop();
    }
    Some(line)
}

/// Whether `dir` is a folder fit to keep sockets in: a real folder (not a link), the
/// account's, that nobody else can enter.
pub fn private_dir(dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    // SAFETY: geteuid has no preconditions.
    let me = unsafe { libc::geteuid() };
    std::fs::symlink_metadata(dir).is_ok_and(|m| m.file_type().is_dir() && m.uid() == me && m.mode() & 0o077 == 0)
}

/// `dir` made (or found) as a private folder: [`private_dir`], or an error saying why not.
pub fn make_private_dir(dir: &Path) -> Result<(), String> {
    use std::os::unix::fs::DirBuilderExt as _;
    if std::fs::symlink_metadata(dir).is_err() {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    if !private_dir(dir) {
        return Err(format!("{} isn't a folder of this account's that only it can enter", dir.display()));
    }
    Ok(())
}

/// The channel to a run's supervisor, the daemon's end: one request at a time.
pub struct Supervisor {
    stream: Mutex<Option<(UnixStream, BufReader<UnixStream>)>>,
    next: AtomicU64,
    /// Handed to the daemon's next build: no exchange is begun on it (one begun after its
    /// copy was made left its answer for the next build, which took it for its own first).
    frozen: AtomicBool,
}

impl Supervisor {
    /// The daemon's end of a run's supervisor channel (the other is the run's init's
    /// [`olo_armada_pty::init::SUPERVISE_FD`]).
    pub fn new(stream: UnixStream) -> Option<Self> {
        let reader = BufReader::new(stream.try_clone().ok()?);
        Some(Self { stream: Mutex::new(Some((stream, reader))), next: AtomicU64::new(1), frozen: AtomicBool::new(false) })
    }

    /// Runs `argv` in the run, with `env` added and `stdin` given; what it answered.
    pub fn run(&self, argv: &[String], env: &[(String, String)], stdin: Option<&str>, timeout: Duration) -> Result<SuperviseAnswer, String> {
        let ask = SuperviseAsk { id: 0, argv: argv.to_vec(), env: env.to_vec(), stdin: stdin.map(ToOwned::to_owned), timeout_ms: timeout.as_millis() as u64, attach: false, once: false };
        self.ask(ask, None, timeout + Duration::from_secs(5))
    }

    /// Starts `argv` in the run on the connection `io` (its input and output), where
    /// it runs till that connection ends; or, `once`, runs it to its end (two minutes at
    /// most) and writes how it went on `io` as one [`SuperviseAnswer`] line.
    pub fn attach(&self, argv: &[String], env: &[(String, String)], io: &impl AsRawFd, once: bool) -> Result<(), String> {
        let ask = SuperviseAsk { id: 0, argv: argv.to_vec(), env: env.to_vec(), stdin: None, timeout_ms: if once { 120_000 } else { 0 }, attach: true, once };
        let said = self.ask(ask, Some(io.as_raw_fd()), Duration::from_secs(10))?;
        if said.code == 0 { Ok(()) } else { Err(said.stderr) }
    }

    /// A copy of the channel's descriptor while it is open (for a hand-over), under the
    /// lock its exchanges take: none once it has been closed.
    fn copy(&self) -> Option<OwnedFd> {
        let guard = self.stream.lock().unwrap_or_else(|e| e.into_inner());
        let copy = guard.as_ref().and_then(|(stream, _)| stream.try_clone().ok()).map(OwnedFd::from);
        // (From now on it is the next build's: see `frozen`.)
        self.frozen.store(copy.is_some(), Ordering::SeqCst);
        copy
    }

    fn ask(&self, mut ask: SuperviseAsk, pass: Option<RawFd>, timeout: Duration) -> Result<SuperviseAnswer, String> {
        let mut guard = self.stream.lock().unwrap_or_else(|e| e.into_inner());
        if self.frozen.load(Ordering::SeqCst) {
            return Err("the daemon is being updated: ask again in a moment".into());
        }
        let Some((stream, reader)) = guard.as_mut() else { return Err("the agent's run has ended".into()) };
        ask.id = self.next.fetch_add(1, Ordering::Relaxed);
        let mut line = serde_json::to_vec(&ask).map_err(|e| e.to_string())?;
        line.push(b'\n');
        // (Asked and answered by one time, the writing too: a supervisor that read nothing,
        // or answered a byte at a time, held its lock, and with it the daemon's reload and
        // the run's end, for good.)
        let deadline = Instant::now() + timeout;
        let _ = stream.set_write_timeout(Some(timeout));
        let sent = match pass {
            Some(fd) => send_with_fd(stream, &line, fd),
            None => stream.write_all(&line),
        };
        let answer = sent.ok().and_then(|_| read_line_by(reader, 16 * 1024 * 1024, deadline)).and_then(|l| serde_json::from_slice::<SuperviseAnswer>(&l).ok());
        match answer {
            Some(answer) if answer.id == ask.id => Ok(answer),
            _ => {
                // (Out of step or gone: never used again.)
                *guard = None;
                Err("the helper in the agent's run didn't answer".into())
            }
        }
    }
}

/// A line of at most `max` bytes from `reader`, its newline left off, read by `deadline`:
/// none past it, at its end, or longer.
fn read_line_by(reader: &mut BufReader<UnixStream>, max: usize, deadline: Instant) -> Option<Vec<u8>> {
    use std::io::BufRead as _;
    let mut line = Vec::new();
    loop {
        let left = deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero())?;
        reader.get_ref().set_read_timeout(Some(left)).ok()?;
        let buf = match reader.fill_buf() {
            Ok(buf) => buf,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        };
        if buf.is_empty() {
            return None;
        }
        if let Some(end) = buf.iter().position(|b| *b == b'\n') {
            line.extend_from_slice(&buf[..end]);
            reader.consume(end + 1);
            return (line.len() <= max).then_some(line);
        }
        let n = buf.len();
        line.extend_from_slice(buf);
        reader.consume(n);
        if line.len() > max {
            return None;
        }
    }
}

/// `bytes` written to `stream`, the descriptor `fd` passed with their first.
fn send_with_fd(stream: &mut UnixStream, bytes: &[u8], fd: RawFd) -> std::io::Result<()> {
    let mut control = [0u64; 4];
    let mut iov = libc::iovec { iov_base: bytes.as_ptr() as *mut libc::c_void, iov_len: bytes.len() };
    // SAFETY: a zeroed msghdr is a valid empty one; the control message is built by the
    // kernel's own macros in a buffer of ours big enough for one descriptor.
    let sent = unsafe {
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = libc::CMSG_SPACE(std::mem::size_of::<libc::c_int>() as u32) as _;
        let c = libc::CMSG_FIRSTHDR(&msg);
        (*c).cmsg_level = libc::SOL_SOCKET;
        (*c).cmsg_type = libc::SCM_RIGHTS;
        (*c).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<libc::c_int>() as u32) as _;
        (libc::CMSG_DATA(c) as *mut libc::c_int).write_unaligned(fd);
        libc::sendmsg(stream.as_raw_fd(), &msg, libc::MSG_NOSIGNAL)
    };
    if sent < 0 {
        return Err(std::io::Error::last_os_error());
    }
    stream.write_all(&bytes[sent as usize..])
}

/// One run of one agent's sockets.
pub struct Endpoint {
    pub tree_id: String,
    pub handle: String,
    pub agent_id: String,
    /// Which run of the agent: a request on an older run's socket is nobody's.
    pub spawn: u64,
    /// The sockets' folder (`d.sock`, `k.sock`) and the agent's runtime folder.
    pub dir: PathBuf,
    pub run: PathBuf,
    daemon: UnixListener,
    keys: UnixListener,
    closed: AtomicBool,
    /// Each open connection (a copy, to cut it when the run ends), by a number of its own,
    /// taken out as its worker ends: kept till then, a closed one is no different from an
    /// open one (`peer_addr` holds), and every call an agent made kept a descriptor.
    connections: Mutex<HashMap<u64, UnixStream>>,
    next_connection: AtomicU64,
    open: AtomicUsize,
    pub supervisor: Option<Supervisor>,
    /// The run's end of the supervisor's channel, until the run is started with it.
    supervised: Mutex<Option<Arc<OwnedFd>>>,
    /// A copy of the daemon's end of the supervisor's channel, made from the live channel
    /// as a hand-over is readied and kept till it is made or undone. (A bare number of it
    /// was kept from the start: after a failed exchange closed the channel, the hand-over
    /// gave the next build whatever had come to have that number.)
    handed: Mutex<Option<OwnedFd>>,
    /// Claude Code's waiting hook of this run, held: one at a time, ended with it
    /// ([`crate::engine::deliver`]).
    pub waiter: Mutex<Option<crate::engine::deliver::Waiter>>,
}

impl Endpoint {
    /// The run's end of the supervisor's channel, for the run being started (the daemon
    /// keeps no copy: when the run ends, its end of the channel says so).
    pub fn take_supervised(&self) -> Option<Arc<OwnedFd>> {
        self.supervised.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    pub fn daemon_socket(&self) -> PathBuf {
        self.dir.join("d.sock")
    }

    pub fn keys_socket(&self) -> PathBuf {
        self.dir.join("k.sock")
    }

    /// The principal a request on this run's daemon socket is.
    pub fn principal(&self) -> Principal {
        Principal::Agent { agent_id: self.agent_id.clone(), spawn: self.spawn }
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Ends this run's sockets: no more connections taken, the ones open cut, the folders
    /// removed, the supervisor's channel closed.
    pub fn close(&self) {
        // (Marked closed under the registry's lock: a connection is registered under it only
        // while open, so none taken as it closed is missed by the cut below.)
        let mut connections = self.connections.lock().unwrap_or_else(|e| e.into_inner());
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        // SAFETY: shutting down listening sockets we own wakes their accept().
        unsafe {
            libc::shutdown(self.daemon.as_raw_fd(), libc::SHUT_RDWR);
            libc::shutdown(self.keys.as_raw_fd(), libc::SHUT_RDWR);
        }
        for (_, conn) in connections.drain() {
            let _ = conn.shutdown(std::net::Shutdown::Both);
        }
        drop(connections);
        if let Some(waiter) = self.waiter.lock().unwrap_or_else(|e| e.into_inner()).take() {
            waiter.end();
        }
        if let Some(sup) = &self.supervisor {
            *sup.stream.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        let _ = std::fs::remove_dir_all(&self.dir);
        let _ = std::fs::remove_dir_all(&self.run);
    }

    /// What the daemon's next build needs to take these sockets up as they are (the agent's
    /// programs know them by their paths): the listening descriptors and
    /// the supervisor's, kept open across the exec.
    pub fn handoff(&self) -> EndpointHandoff {
        let supervisor_fd = {
            let mut handed = self.handed.lock().unwrap_or_else(|e| e.into_inner());
            if handed.is_none() {
                *handed = self.supervisor.as_ref().and_then(Supervisor::copy);
            }
            handed.as_ref().map_or(-1, AsRawFd::as_raw_fd)
        };
        for fd in [self.daemon.as_raw_fd(), self.keys.as_raw_fd(), supervisor_fd] {
            if fd >= 0 {
                olo_armada_pty::set_cloexec(fd, false);
            }
        }
        EndpointHandoff {
            tree_id: self.tree_id.clone(),
            handle: self.handle.clone(),
            agent_id: self.agent_id.clone(),
            spawn: self.spawn,
            dir: self.dir.clone(),
            run: self.run.clone(),
            daemon_fd: self.daemon.as_raw_fd(),
            keys_fd: self.keys.as_raw_fd(),
            supervisor_fd,
        }
    }

    /// The hand-over didn't happen: this daemon's alone again.
    pub fn handoff_undone(&self) {
        for fd in [self.daemon.as_raw_fd(), self.keys.as_raw_fd()] {
            olo_armada_pty::set_cloexec(fd, true);
        }
        // (The copy goes: it was made close-on-exec, and is closed.)
        self.handed.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(sup) = &self.supervisor {
            sup.frozen.store(false, Ordering::SeqCst);
        }
    }
}

/// An agent's sockets as handed to the daemon's next build.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct EndpointHandoff {
    pub tree_id: String,
    pub handle: String,
    pub agent_id: String,
    pub spawn: u64,
    pub dir: PathBuf,
    pub run: PathBuf,
    pub daemon_fd: RawFd,
    pub keys_fd: RawFd,
    pub supervisor_fd: RawFd,
}

/// Every running agent's sockets.
pub struct Endpoints {
    /// [`crate::screens::agents_root`]: an error where that isn't fit for sockets (and no
    /// agent is started).
    root: Result<PathBuf, String>,
    map: Mutex<HashMap<(String, String), Arc<Endpoint>>>,
    /// Those handed to the daemon's next build, kept till its exec or the hand-over's undoing:
    /// one retired meanwhile closed the descriptors the plan names, for the next build to take
    /// up whatever came to have their numbers.
    handing: Mutex<Vec<Arc<Endpoint>>>,
    spawns: AtomicU64,
    /// The watch on every run's `olo-screens` ([`watch_screens`]), begun with the first.
    watch: std::sync::OnceLock<Option<RawFd>>,
}

/// What a run's screens are kept in, in its runtime folder (`olo-screen`'s own name).
const SCREENS_DIR: &str = "olo-screens";

/// One inotify for every agent's `olo-screens` (where its screens say they run, as each
/// starts and ends: an agent may start one itself), and a thread that, once a change
/// there has settled (300 ms with nothing more, or 2 s of changes), has the people told
/// of every screen again: at most once a second, and nothing at rest.
fn watch_screens(engine: Weak<ArmadaEngine>) -> Option<RawFd> {
    // SAFETY: inotify_init1 has no preconditions.
    let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
    if fd < 0 {
        return None;
    }
    let spawned = std::thread::Builder::new().name("agent-screens-watch".into()).spawn(move || {
        let mut buf = [0u8; 4096];
        let mut told: Option<std::time::Instant> = None;
        let read = |buf: &mut [u8]| -> isize {
            // SAFETY: reads into a buffer of ours from the inotify descriptor, which lives as long as the daemon.
            unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) }
        };
        loop {
            if read(&mut buf) <= 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return;
            }
            let began = std::time::Instant::now();
            loop {
                let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
                // SAFETY: one pollfd of ours.
                let ready = unsafe { libc::poll(&mut pfd, 1, 300) };
                if ready <= 0 || began.elapsed() > Duration::from_secs(2) {
                    break;
                }
                read(&mut buf);
            }
            if let Some(at) = told
                && at.elapsed() < Duration::from_secs(1)
            {
                std::thread::sleep(Duration::from_secs(1) - at.elapsed());
            }
            let Some(engine) = engine.upgrade() else { return };
            engine.screens_changed();
            told = Some(std::time::Instant::now());
        }
    });
    if spawned.is_err() {
        // SAFETY: our descriptor, given to no one.
        unsafe { libc::close(fd) };
        return None;
    }
    Some(fd)
}

/// A short random name for a run's folders (a socket's path has room for 107 bytes).
fn run_name() -> String {
    let mut raw = [0u8; 8];
    let _ = getrandom::fill(&mut raw);
    raw.iter().map(|b| format!("{b:02x}")).collect()
}

impl Endpoints {
    /// Every agent's sockets and runtime folder in `root` ([`crate::screens::agents_root`]),
    /// in a folder only this account can enter.
    pub fn new(root: &Path) -> Self {
        let root = if root.parent().is_some_and(private_dir) {
            make_private_dir(root).and_then(|_| make_private_dir(&root.join("e"))).and_then(|_| make_private_dir(&root.join("r"))).map(|_| root.to_path_buf())
        } else {
            Err(format!("the folder {} is in isn't this account's alone, so no agent's sockets are made there", root.display()))
        };
        Self { root, map: Mutex::new(HashMap::new()), handing: Mutex::new(Vec::new()), spawns: AtomicU64::new(olo_armada_proto::now_ms() as u64), watch: std::sync::OnceLock::new() }
    }

    /// What the daemon's next build is to take up of every agent's sockets ([`Endpoint::handoff`]),
    /// those endpoints kept till [`Self::handoff_undone`] or the exec.
    pub fn handoff(&self) -> Vec<EndpointHandoff> {
        let all = self.all();
        let plan = all.iter().map(|ep| ep.handoff()).collect();
        *self.handing.lock().unwrap_or_else(|e| e.into_inner()) = all;
        plan
    }

    /// The hand-over didn't happen: every agent's sockets are this daemon's alone again.
    pub fn handoff_undone(&self) {
        for ep in std::mem::take(&mut *self.handing.lock().unwrap_or_else(|e| e.into_inner())).iter().chain(self.all().iter()) {
            ep.handoff_undone();
        }
    }

    pub fn root(&self) -> Result<&Path, String> {
        self.root.as_deref().map_err(Clone::clone)
    }

    pub fn get(&self, tree_id: &str, handle: &str) -> Option<Arc<Endpoint>> {
        self.map.lock().unwrap_or_else(|e| e.into_inner()).get(&(tree_id.to_owned(), handle.to_owned())).cloned()
    }

    pub fn all(&self) -> Vec<Arc<Endpoint>> {
        self.map.lock().unwrap_or_else(|e| e.into_inner()).values().cloned().collect()
    }

    /// The endpoint of the run `principal` names, if it is still the agent's current one.
    pub fn of_principal(&self, agent_id: &str, spawn: u64) -> Option<Arc<Endpoint>> {
        self.map.lock().unwrap_or_else(|e| e.into_inner()).values().find(|e| e.agent_id == agent_id && e.spawn == spawn && !e.is_closed()).cloned()
    }

    /// The run folder `run`'s screens watched (the folder made, private, if it isn't there).
    /// (Never through a link the agent put there: `IN_DONT_FOLLOW`.)
    fn watch_run(&self, engine: &Arc<ArmadaEngine>, run: &Path) {
        use std::os::unix::ffi::OsStrExt as _;
        let Some(fd) = *self.watch.get_or_init(|| watch_screens(Arc::downgrade(engine))) else { return };
        let dir = run.join(SCREENS_DIR);
        if make_private_dir(&dir).is_err() {
            return;
        }
        let Ok(path) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else { return };
        let mask = libc::IN_CREATE | libc::IN_DELETE | libc::IN_MOVED_TO | libc::IN_MOVED_FROM | libc::IN_CLOSE_WRITE | libc::IN_ONLYDIR | libc::IN_DONT_FOLLOW;
        // SAFETY: a NUL-terminated path and our inotify descriptor. (The watch ends by
        // itself when the run's folder is removed.)
        unsafe { libc::inotify_add_watch(fd, path.as_ptr(), mask) };
    }

    /// The running agent whose run folder is called `run`.
    pub fn of_run(&self, run: &str) -> Option<Arc<Endpoint>> {
        self.map.lock().unwrap_or_else(|e| e.into_inner()).values().find(|e| !e.is_closed() && e.run.file_name().and_then(|n| n.to_str()) == Some(run)).cloned()
    }

    /// Run folders (and their sockets) no agent of this daemon's has: left by a daemon
    /// that ended without handing them over, whose agents ended with it. Removed; how many.
    /// (Called once the daemon knows it is the only one, and has taken up what was handed
    /// over.)
    pub fn remove_stale(&self) -> usize {
        let Ok(root) = self.root() else { return 0 };
        let live: std::collections::HashSet<std::ffi::OsString> = self.all().iter().filter_map(|e| e.run.file_name().map(ToOwned::to_owned)).collect();
        let mut removed = 0;
        for side in ["e", "r"] {
            let Ok(dir) = std::fs::read_dir(root.join(side)) else { continue };
            for entry in dir.flatten() {
                // (`remove_dir_all` follows no link an agent left in its folder.)
                if !live.contains(&entry.file_name()) && entry.file_type().is_ok_and(|t| t.is_dir()) && std::fs::remove_dir_all(entry.path()).is_ok() {
                    removed += 1;
                }
            }
        }
        removed
    }

    /// Ends `tree_id`/`handle`'s sockets, if it has any.
    pub fn retire(&self, tree_id: &str, handle: &str) {
        if let Some(old) = self.map.lock().unwrap_or_else(|e| e.into_inner()).remove(&(tree_id.to_owned(), handle.to_owned())) {
            old.close();
        }
    }

    /// [`Self::retire`] of run `spawn` only: not one started since in its place (a run's end,
    /// seen late, ended the next run's sockets).
    pub fn retire_run(&self, tree_id: &str, handle: &str, spawn: u64) {
        let mut map = self.map.lock().unwrap_or_else(|e| e.into_inner());
        let key = (tree_id.to_owned(), handle.to_owned());
        if map.get(&key).is_some_and(|ep| ep.spawn == spawn || spawn == 0)
            && let Some(old) = map.remove(&key)
        {
            drop(map);
            old.close();
        }
    }

    /// New sockets for a new run of agent `agent_id` (`tree_id`/`handle`), its last run's
    /// ended first; served for `engine`.
    pub fn open(&self, engine: &Arc<ArmadaEngine>, tree_id: &str, handle: &str, agent_id: &str, supervised: bool) -> Result<Arc<Endpoint>, String> {
        self.retire(tree_id, handle);
        let root = self.root()?;
        let name = run_name();
        let dir = root.join("e").join(&name);
        let run = root.join("r").join(&name);
        make_private_dir(&dir)?;
        make_private_dir(&run)?;
        let bind = |file: &str| -> Result<UnixListener, String> {
            use std::os::unix::fs::PermissionsExt as _;
            let path = dir.join(file);
            let listener = UnixListener::bind(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).map_err(|e| e.to_string())?;
            Ok(listener)
        };
        let daemon = bind("d.sock")?;
        let keys = bind("k.sock")?;
        let (supervisor, supervised) = if supervised {
            let (mine, theirs) = UnixStream::pair().map_err(|e| e.to_string())?;
            (Supervisor::new(mine), Some(Arc::new(OwnedFd::from(theirs))))
        } else {
            (None, None)
        };
        let ep = Arc::new(Endpoint {
            tree_id: tree_id.to_owned(),
            handle: handle.to_owned(),
            agent_id: agent_id.to_owned(),
            spawn: self.spawns.fetch_add(1, Ordering::SeqCst) + 1,
            dir,
            run,
            daemon,
            keys,
            closed: AtomicBool::new(false),
            connections: Mutex::new(HashMap::new()),
            next_connection: AtomicU64::new(0),
            open: AtomicUsize::new(0),
            supervisor,
            supervised: Mutex::new(supervised),
            handed: Mutex::new(None),
            waiter: Mutex::new(None),
        });
        // (One made at once by another start, between this one's retiring and now, is ended
        // too: put out of the map open, its sockets were still served, its run unknown.)
        let displaced = self.map.lock().unwrap_or_else(|e| e.into_inner()).insert((tree_id.to_owned(), handle.to_owned()), ep.clone());
        if let Some(displaced) = displaced {
            displaced.close();
        }
        if ep.supervisor.is_some() {
            self.watch_run(engine, &ep.run);
        }
        serve(Arc::downgrade(engine), ep.clone());
        Ok(ep)
    }

    /// Sockets the daemon's last build handed over, taken up as they were.
    ///
    /// # Safety
    /// The descriptors must be that build's, inherited across its exec.
    pub unsafe fn adopt(&self, engine: &Arc<ArmadaEngine>, h: &EndpointHandoff) -> Option<Arc<Endpoint>> {
        let fd_is = |fd: RawFd, kind: libc::c_int| -> bool {
            let mut ty: libc::c_int = 0;
            let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
            // SAFETY: SO_TYPE of a descriptor; fails for one that isn't a socket.
            fd >= 0 && unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_TYPE, (&mut ty as *mut libc::c_int).cast(), &mut len) } == 0 && ty == kind
        };
        let fits = self.root().is_ok_and(|root| h.dir.starts_with(root.join("e")) && h.run.starts_with(root.join("r")));
        if !fits || !fd_is(h.daemon_fd, libc::SOCK_STREAM) || !fd_is(h.keys_fd, libc::SOCK_STREAM) {
            // (Its sockets closed: kept open, no one answered on them, and the descriptors
            // were nobody's to close.)
            for fd in [h.daemon_fd, h.keys_fd, h.supervisor_fd] {
                if fd > 2 && fd_is(fd, libc::SOCK_STREAM) {
                    // SAFETY: the caller's word: a handed-over descriptor, ours, owned by nothing.
                    unsafe { libc::close(fd) };
                }
            }
            return None;
        }
        for fd in [h.daemon_fd, h.keys_fd, h.supervisor_fd] {
            if fd >= 0 {
                olo_armada_pty::set_cloexec(fd, true);
            }
        }
        // SAFETY: the caller's word: these are the handed-over descriptors, owned from here.
        let (daemon, keys) = unsafe { (UnixListener::from_raw_fd(h.daemon_fd), UnixListener::from_raw_fd(h.keys_fd)) };
        let supervisor = if fd_is(h.supervisor_fd, libc::SOCK_STREAM) { Supervisor::new(unsafe { UnixStream::from_raw_fd(h.supervisor_fd) }) } else { None };
        self.spawns.fetch_max(h.spawn, Ordering::SeqCst);
        let ep = Arc::new(Endpoint {
            tree_id: h.tree_id.clone(),
            handle: h.handle.clone(),
            agent_id: h.agent_id.clone(),
            spawn: h.spawn,
            dir: h.dir.clone(),
            run: h.run.clone(),
            daemon,
            keys,
            closed: AtomicBool::new(false),
            connections: Mutex::new(HashMap::new()),
            next_connection: AtomicU64::new(0),
            open: AtomicUsize::new(0),
            supervisor,
            supervised: Mutex::new(None),
            handed: Mutex::new(None),
            waiter: Mutex::new(None),
        });
        self.map.lock().unwrap_or_else(|e| e.into_inner()).insert((h.tree_id.clone(), h.handle.clone()), ep.clone());
        if ep.supervisor.is_some() {
            self.watch_run(engine, &ep.run);
        }
        serve(Arc::downgrade(engine), ep.clone());
        Some(ep)
    }
}

/// The process at the other end of `stream` (the one that connected), where it is this
/// account's: the account's alone may use the daemon's sockets (their folders are the
/// account's alone; this says so again). None: another account's, or not known.
pub fn peer_of_mine(stream: &UnixStream) -> Option<i32> {
    let mut cred = libc::ucred { pid: 0, uid: u32::MAX, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: SO_PEERCRED into a ucred of ours; geteuid has no preconditions.
    let mine = unsafe { libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&mut cred as *mut libc::ucred).cast(), &mut len) == 0 && cred.uid == libc::geteuid() };
    mine.then_some(cred.pid)
}

/// The process at the other end of `stream`, as it connected (`SO_PEERPIDFD`, Linux 6.5),
/// as a pidfd: it reads as ready once that process has ended. None where the kernel can't say.
pub fn peer_pidfd(stream: &UnixStream) -> Option<olo_armada_proto::Asker> {
    const SO_PEERPIDFD: libc::c_int = 77;
    let mut fd: libc::c_int = -1;
    let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: SO_PEERPIDFD into an int of ours; the descriptor it makes is ours to close.
    let r = unsafe { libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, SO_PEERPIDFD, (&raw mut fd).cast(), &mut len) };
    // SAFETY: a descriptor the kernel just made for us, owned by nothing else.
    (r == 0 && fd >= 0).then(|| olo_armada_proto::Asker(Arc::new(unsafe { OwnedFd::from_raw_fd(fd) })))
}

/// The process at the other end of `stream` and its user, as the kernel says them for its
/// connection (`SO_PEERCRED`): its pid in the daemon's own pid namespace. Every kernel says
/// it; a pid can be taken again once its process has ended, where a pidfd ([`peer_pidfd`])
/// can't.
pub fn peer_cred(stream: &UnixStream) -> Option<(u32, u32)> {
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: SO_PEERCRED into a ucred of ours, its length given.
    let r = unsafe { libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&raw mut cred).cast(), &mut len) };
    (r == 0 && cred.pid > 0).then_some((cred.pid as u32, cred.uid))
}

/// Whose a process asking on one of the daemon's sockets is: what the daemon started that
/// it is below ([`olo_armada_pty::tree::below`]). A run's init is its child subreaper, so
/// nothing a run starts leaves it, a program that forks twice and calls `setsid` included;
/// an agent's job is likewise. A check against mistakes (a script with its environment
/// cleared, an `oa` that lost its socket), not a wall: any process of the account's can
/// reach what another can, by `ptrace` or the daemon's state folder. And where a run's init
/// is killed (`kill -9`; a script's `pkill olo-armadad`, the name the daemon and every init
/// answer to), what the run started goes to a subreaper that is no run's, and is taken for a
/// person's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Whose {
    /// Below run `run` (its sockets' `spawn`) of agent `tree_id`/`handle`; `personal`: a
    /// person's terminal.
    Run { tree_id: String, handle: String, run: u64, personal: bool },
    /// Below a job the daemon runs for agent `tree_id`/`handle`.
    Job { tree_id: String, handle: String },
    /// Below nothing the daemon started for an agent: a person's own (a shell of the
    /// account's, the app's helper).
    Other,
    /// Gone before it was known (a script that asked and ended), or below a run or a job the
    /// daemon has let go of: nobody's, refused on every socket.
    Gone,
}

impl Whose {
    /// Whether it is run `spawn` of agent `tree_id`/`handle`, or a job of that agent's.
    pub fn is_of(&self, tree_id: &str, handle: &str, spawn: u64) -> bool {
        match self {
            Whose::Run { tree_id: t, handle: h, run, .. } => t == tree_id && h == handle && olo_armada_pty::pty::same_run(*run, spawn),
            Whose::Job { tree_id: t, handle: h } => t == tree_id && h == handle,
            Whose::Other | Whose::Gone => false,
        }
    }

    /// Whether it may ask as a person, on the daemon's own socket: a person's own, or a
    /// person's terminal's. An agent's isn't, nor one gone.
    pub fn is_a_persons(&self) -> bool {
        matches!(self, Whose::Other | Whose::Run { personal: true, .. })
    }

    /// Whose, in words: "`olo/builder-3`’s", "a job’s of `olo/builder-3`", "a person’s
    /// terminal’s (`olo/term`)", "no agent’s".
    pub fn said(&self) -> String {
        match self {
            Whose::Run { tree_id, handle, personal: false, .. } => format!("`{tree_id}/{handle}`’s"),
            Whose::Run { tree_id, handle, personal: true, .. } => format!("a person’s terminal’s (`{tree_id}/{handle}`)"),
            Whose::Job { tree_id, handle } => format!("a job’s of `{tree_id}/{handle}`"),
            Whose::Other => "no agent’s".into(),
            Whose::Gone => "nobody’s: gone, of a run that has ended, or where the daemon can’t see it (another PID namespace)".into(),
        }
    }
}

/// A connection the daemon won't serve, answered with `why` in place of each thing asked:
/// an RPC with its error (`not_yours`), a file's stream with its refusal, a screen's
/// command with `ERR`; anything else ends it.
pub fn serve_refused(stream: UnixStream, why: &str) {
    let Ok(read) = stream.try_clone() else { return };
    let mut reader = BufReader::new(read);
    let mut out = stream;
    while let Some(line) = read_line_bounded(&mut reader, MAX_REQUEST_LINE) {
        let text = String::from_utf8_lossy(&line);
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        let said = if trimmed.starts_with(olo_armada_proto::files::FILES_HEADER) {
            serde_json::to_string(&olo_armada_proto::files::FileAnswer::refused("not_yours", why)).ok()
        } else if trimmed.starts_with(SCREEN_HEADER) {
            Some(format!("ERR {why}"))
        } else {
            serde_json::from_str::<RpcEnvelope>(trimmed).ok().and_then(|env| serde_json::to_string(&RpcReply::err(env.id, "not_yours", why)).ok())
        };
        let Some(said) = said else { return };
        if out.write_all(format!("{said}\n").as_bytes()).is_err() {
            return;
        }
    }
}

/// An SSH agent's connection the daemon won't serve: every request answered
/// `SSH_AGENT_FAILURE` (ssh says "agent refused operation"), till it ends.
fn refuse_keys(mut stream: UnixStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(60)));
    loop {
        let mut len = [0u8; 4];
        if stream.read_exact(&mut len).is_err() {
            return;
        }
        let len = u32::from_be_bytes(len) as u64;
        if len > 256 * 1024 || std::io::copy(&mut (&stream).take(len), &mut std::io::sink()).ok() != Some(len) {
            return;
        }
        if stream.write_all(&[0, 0, 0, 1, 5]).is_err() {
            return;
        }
    }
}

/// Takes connections on both of `ep`'s sockets till it is closed.
fn serve(engine: Weak<ArmadaEngine>, ep: Arc<Endpoint>) {
    for keys in [false, true] {
        let (engine, ep) = (engine.clone(), ep.clone());
        let _ = std::thread::Builder::new().name(if keys { "agent-keys" } else { "agent-rpc" }.into()).spawn(move || {
            let listener = if keys { &ep.keys } else { &ep.daemon };
            loop {
                let stream = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(_) if ep.is_closed() => return,
                    Err(e) => {
                        tracing::warn!(agent = %ep.handle, "an agent's socket: {e}");
                        std::thread::sleep(Duration::from_millis(100));
                        continue;
                    }
                };
                if ep.is_closed() {
                    return;
                }
                let Some(pid) = peer_of_mine(&stream) else { continue };
                if ep.open.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
                    continue;
                }
                let Ok(clone) = stream.try_clone() else { continue };
                let id = ep.next_connection.fetch_add(1, Ordering::SeqCst);
                {
                    let mut connections = ep.connections.lock().unwrap_or_else(|e| e.into_inner());
                    // (Closed meanwhile: its cut has passed, and would miss this one.)
                    if ep.is_closed() {
                        return;
                    }
                    connections.insert(id, clone);
                }
                ep.open.fetch_add(1, Ordering::SeqCst);
                // (Its copy and its count let go as its worker ends, or isn't started.)
                let done = {
                    let ep = ep.clone();
                    move || {
                        ep.connections.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                        ep.open.fetch_sub(1, Ordering::SeqCst);
                    }
                };
                let (engine, ep2, done2) = (engine.clone(), ep.clone(), done.clone());
                let started = std::thread::Builder::new().name("agent-conn".into()).spawn(move || {
                    if let Some(engine) = engine.upgrade() {
                        // (A run's sockets are its own: a process of another run's, or of none,
                        // is refused, in words that say whose each is.)
                        let whose = engine.whose(pid);
                        if !whose.is_of(&ep2.tree_id, &ep2.handle, ep2.spawn) {
                            let what = if keys { "SSH agent" } else { "socket" };
                            let why = format!(
                                "this is `{}/{}`’s own {what}, and it answers only that agent’s processes: {} ({pid}) is {}. An agent’s `oa` uses its own (`$OLO_ARMADA_SOCK`), its `ssh` its own (`$SSH_AUTH_SOCK`)",
                                ep2.tree_id,
                                ep2.handle,
                                olo_armada_pty::tree::name_of(pid),
                                whose.said()
                            );
                            tracing::warn!(agent = %ep2.handle, "refused: {why}");
                            if keys {
                                refuse_keys(stream);
                            } else {
                                serve_refused(stream, &why);
                            }
                        } else if keys {
                            crate::agent_keys::serve(&engine, stream, &ep2);
                        } else {
                            serve_rpc(&engine, stream, ep2.principal(), false);
                        }
                    }
                    done2();
                });
                if started.is_err() {
                    done();
                }
            }
        });
    }
}

/// What a connection to the daemon's own socket says first to have a command of Olo's
/// helper run on an agent's screens, in its run, on that connection:
/// `SCREEN RUN HELPER-ID ["stream","NAME"]`. Answered `OK` (the helper's own bytes follow)
/// or `ERR why`.
pub const SCREEN_HEADER: &str = "SCREEN";

/// The same for a command run to its end ([`SCREEN_HEADER`]'s words after it): after `OK`,
/// how it went, one [`olo_armada_pty::SuperviseAnswer`] line (its exit, what it said on
/// its output and on its errors), as a command run on the host itself tells them.
pub const SCREEN_ONCE_HEADER: &str = "SCREEN-ONCE";

/// Serves one connection of JSON-lines requests, each `principal`'s whatever it says;
/// `people`: the daemon's own socket, where a push stream or a keys channel may be opened
/// instead.
pub fn serve_rpc(engine: &Arc<ArmadaEngine>, stream: UnixStream, principal: Principal, people: bool) {
    let Ok(read) = stream.try_clone() else { return };
    let mut reader = BufReader::new(read);
    let mut out = stream;
    // (The person this connection said hello as, and when: theirs to take away as it closes,
    // however it closes, and not a later connection's of theirs.)
    let mut hello = Hello { engine, held: None };
    while let Some(line) = read_line_bounded(&mut reader, MAX_REQUEST_LINE) {
        let text = String::from_utf8_lossy(&line);
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        // (A connection turned to a stream, a screen or a keys channel is no one's presence
        // from then: what it said hello as goes as it turns, not when the stream ends, which
        // for a push stream is at the first push after its peer has gone. Only as it turns:
        // at a line that only began like one, its RPCs went on with its person gone.)
        if people && trimmed == "SUBSCRIBE_PUSH" {
            hello.release();
            let rx = engine.subscribe_push();
            while let Ok(push) = rx.recv() {
                let Ok(json) = serde_json::to_string(&push) else { continue };
                if out.write_all(format!("{json}\n").as_bytes()).is_err() {
                    break;
                }
            }
            break;
        }
        // (A person watching an agent's screen: the helper's command run in its run, on
        // this connection. Asked once, with nothing sent after it until it is answered.)
        let once = trimmed.strip_prefix(SCREEN_ONCE_HEADER).and_then(|rest| rest.strip_prefix(' '));
        if let Some(asked) = once.or_else(|| trimmed.strip_prefix(SCREEN_HEADER).and_then(|rest| rest.strip_prefix(' '))) {
            hello.release();
            if people && reader.buffer().is_empty() {
                engine.screen_relay(asked, out, once.is_some());
            }
            return;
        }
        // (A file's bytes, one way or the other: `files`.)
        if let Some(header) = trimmed.strip_prefix(olo_armada_proto::files::FILES_HEADER).and_then(|rest| rest.strip_prefix(' ')) {
            hello.release();
            crate::engine::files::serve(engine, header, reader, out, &principal, people);
            return;
        }
        if let Some(writer) = trimmed.strip_prefix(olo_armada_proto::keys::KEYS_HEADER).and_then(|rest| rest.strip_prefix(' ')) {
            hello.release();
            if people && olo_armada_proto::keys::writer_ok(writer) {
                engine.keys.serve(writer, out, reader);
            }
            return;
        }
        // (What its sender reads: a build from before levels is sent nothing it would fail on.)
        let wire = olo_armada_proto::wire_of(trimmed);
        let reply = match serde_json::from_str::<RpcEnvelope>(trimmed) {
            Ok(mut env) => {
                // (The process asking for a slot, known by its pidfd: its place given back
                // once it has ended, whether it was waiting or holding. And the process a
                // hook's report came from: whose it is, its harness's own or another
                // program's in its run, `follow`. And one waiting, whose wait ends with it,
                // taking nothing.)
                // (Its pid and user too, which every kernel says: a hook's sender where the
                // kernel gives no pidfd, before Linux 6.5.)
                let asker = matches!(env.request, olo_armada_proto::Request::SlotAcquire { .. } | olo_armada_proto::Request::AgentHook { .. } | olo_armada_proto::Request::Wait { .. }).then(|| peer_pidfd(&out)).flatten();
                let cred = peer_cred(&out);
                env.caller = CallerContext {
                    principal: principal.clone(),
                    hello_before: hello.held.clone(),
                    wire: Some(wire),
                    asker,
                    peer_pid: cred.map(|c| c.0),
                    peer_uid: cred.map(|c| c.1),
                    verified_from_socket: cred.is_some(),
                    ..env.caller
                };
                let said = match env.request {
                    olo_armada_proto::Request::Hello { ref user, .. } => Some(user.handle.clone()),
                    _ => None,
                };
                let reply = engine.handle(env);
                // (A hello refused, an agent's, took the person of that name off the list.)
                if let (Some(handle), Some(olo_armada_proto::ResponseData::Hello { presence, .. })) = (said, reply.data.as_ref().filter(|_| reply.ok))
                    && let Some(at) = presence.iter().find(|p| p.handle == handle).map(|p| p.connected_at)
                {
                    hello.took(handle, at);
                }
                reply.for_wire(wire)
            }
            Err(e) => RpcReply::err(0, "invalid_json", format!("malformed RPC envelope: {e}")),
        };
        let Ok(json) = serde_json::to_string(&reply) else {
            engine.request_answered(false);
            continue;
        };
        let written = out.write_all(format!("{json}\n").as_bytes()).is_ok();
        // (What a hook's answer handed over is given once it is written, and put back where
        // it wasn't: a hook past its time has gone, its words never read.)
        engine.request_answered(written);
        if !written {
            break;
        }
    }
}

/// The hello a connection has said, released as it closes, whichever way it ends.
struct Hello<'a> {
    engine: &'a ArmadaEngine,
    held: Option<(String, i64)>,
}

impl Hello<'_> {
    /// A hello as `handle` taken at `at`: a connection is one person's presence, the hello it
    /// said before released by this one as it was taken, as it listed who is here
    /// ([`CallerContext::hello_before`]). (Each kept, a connection saying hello again and
    /// again, or as one person after another, kept a stamp for each. Released here again,
    /// it could take another connection's: one that said hello as that person in the same
    /// millisecond, given the stamp the first had let go.)
    fn took(&mut self, handle: String, at: i64) {
        self.held = Some((handle, at));
    }

    fn release(&mut self) {
        if let Some((user, since)) = self.held.take() {
            self.engine.disconnect_user(&user, since);
        }
    }
}

impl Drop for Hello<'_> {
    fn drop(&mut self) {
        self.release();
    }
}
