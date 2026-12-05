//! Local Unix-socket JSON-lines server & client for `olo-armadad` + `oa` CLI,
//! plus `SIGURG` hot-upgrade FD handoff handling.

use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use olo_armada_core::ArmadaEngine;
use olo_armada_proto::{ENV_SOCK, RpcEnvelope, RpcReply, SOCKET_NAME, ServerPush};
use olo_armada_pty::pty::{take_handoff_file, write_handoff_file};

static RELOAD_REQUESTED: AtomicBool = AtomicBool::new(false);

/// The pipe the signal's handler writes to, to wake the thread that tells the main one.
static RELOAD_PIPE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

extern "C" fn handle_sigurg(_sig: libc::c_int) {
    RELOAD_REQUESTED.store(true, Ordering::SeqCst);
    let fd = RELOAD_PIPE.load(Ordering::SeqCst);
    if fd >= 0 {
        // SAFETY: write(2) is async-signal-safe; the pipe's end is never closed while the
        // daemon runs, and it doesn't block (a full pipe has a waking pending already). The
        // interrupted code's errno is put back.
        unsafe {
            let errno = *libc::__errno_location();
            libc::write(fd, b"r".as_ptr().cast(), 1);
            *libc::__errno_location() = errno;
        }
    }
}

/// The self-pipe a reload's signal wakes the daemon through: its reading end.
fn reload_pipe() -> Result<std::fs::File, String> {
    use std::os::fd::FromRawFd as _;
    let mut ends = [0 as libc::c_int; 2];
    // SAFETY: pipe2 fills the two descriptors; each is owned from here (the reading end by
    // the file returned, the writing end by the handler for as long as the daemon runs).
    unsafe {
        if libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC) != 0 {
            return Err(format!("pipe: {}", std::io::Error::last_os_error()));
        }
        let flags = libc::fcntl(ends[1], libc::F_GETFL);
        libc::fcntl(ends[1], libc::F_SETFL, flags | libc::O_NONBLOCK);
        RELOAD_PIPE.store(ends[1], Ordering::SeqCst);
        Ok(std::fs::File::from_raw_fd(ends[0]))
    }
}

/// Default state directory for `olo-armadad` under `$HOME/.local/state/olo-armada`.
pub fn default_state_dir() -> PathBuf {
    if let Ok(d) = std::env::var("OLO_ARMADA_STATE_DIR")
        && !d.is_empty()
    {
        return PathBuf::from(d);
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(home).join(".local/state/olo-armada")
}

/// Default Unix socket path (`$OLO_ARMADA_SOCK` or `$STATE_DIR/armadad.sock`).
pub fn default_socket_path() -> PathBuf {
    if let Ok(s) = std::env::var(ENV_SOCK)
        && !s.is_empty()
    {
        return PathBuf::from(s);
    }
    default_state_dir().join(SOCKET_NAME)
}

/// Send one RPC request over the local Unix socket and read its reply.
pub fn unix_rpc(sock_path: &Path, env: &RpcEnvelope) -> Result<RpcReply, String> {
    let mut stream = UnixStream::connect(sock_path).map_err(|e| format!("cannot connect to `olo-armadad` at {}: {e}", sock_path.display()))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(130)));
    let line = serde_json::to_string(env).map_err(|e| e.to_string())?;
    stream.write_all(format!("{line}\n").as_bytes()).map_err(|e| e.to_string())?;
    stream.flush().map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(stream);
    let mut reply_line = String::new();
    reader.read_line(&mut reply_line).map_err(|e| e.to_string())?;
    serde_json::from_str(&reply_line).map_err(|e| format!("invalid reply from daemon: {e}"))
}

/// Where this executable is installed, for re-executing the build that replaced it: once the
/// file a process runs from is renamed over, the kernel calls it "… (deleted)", and executing
/// that name fails, so an upgraded daemon never took its new build up.
fn installed_path(exe: PathBuf) -> PathBuf {
    match exe.to_str().and_then(|s| s.strip_suffix(" (deleted)")) {
        Some(path) => PathBuf::from(path),
        None => exe,
    }
}

/// Run the persistent `olo-armadad` Unix socket server with `SIGURG` hot-upgrade handoff.
pub fn run_daemon(state_dir: PathBuf, sock_path: PathBuf) -> Result<(), String> {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/home/olo-agent-armada".into()));
    let user = std::env::var("USER").unwrap_or_else(|_| olo_armada_proto::DEFAULT_HOST_USER.into());
    // (Said with the folder's name: "io error: Permission denied" in a journal names nothing to mend.)
    std::fs::create_dir_all(&state_dir).map_err(|e| format!("cannot create its state folder {}: {e}", state_dir.display()))?;
    let engine = ArmadaEngine::open(state_dir.clone(), sock_path.clone(), home, user).map_err(|e| format!("cannot open its state in {}: {e}", state_dir.display()))?;

    // Adopt any inherited PTYs from a `SIGURG` hot-upgrade!
    let handoff_path = state_dir.join("handoff.json");
    if let Ok(entries) = take_handoff_file(&handoff_path)
        && !entries.is_empty()
    {
        // SAFETY: entries came from our previous process right before exec.
        let adopted = unsafe { engine.adopt_handoff(&entries) };
        tracing::info!(adopted, "adopted inherited PTYs after SIGURG hot-upgrade");
    }
    // Reconcile any persisted agents whose terminal did not survive a crash/restart.
    engine.reconcile_after_adopt();

    if let Some(parent) = sock_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
    }
    if sock_path.exists() {
        // Only remove stale socket if nothing is listening.
        if UnixStream::connect(&sock_path).is_ok() {
            return Err(format!("olo-armadad is already listening at {}", sock_path.display()));
        }
        let _ = std::fs::remove_file(&sock_path);
    }

    let listener = UnixListener::bind(&sock_path).map_err(|e| format!("bind {}: {e}", sock_path.display()))?;
    let _ = std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600));

    // This thread, the daemon's first, forks every agent's process and is the one that
    // re-executes for an update (`PtyManager::fork_on_this_thread` has why: forked by the
    // thread serving a client, an agent was killed as that client left). It sleeps until
    // there is one to start or a reload is asked for: nothing here polls.
    engine.ptys.fork_on_this_thread();

    // Arm SIGURG for zero-drop hot-upgrade FD handoff: its handler writes to a pipe, and
    // the thread reading it wakes this one.
    let mut reloads = reload_pipe()?;
    let waking = engine.clone();
    std::thread::Builder::new()
        .name("armadad-reload".into())
        .spawn(move || {
            use std::io::Read as _;
            let mut asked = [0u8; 16];
            loop {
                match reloads.read(&mut asked) {
                    Ok(0) => break,
                    Ok(_) => waking.ptys.wake_forker(),
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
        })
        .map_err(|e| format!("cannot start a thread: {e}"))?;
    unsafe {
        libc::signal(libc::SIGURG, handle_sigurg as *const () as libc::sighandler_t);
    }

    let accepting = engine.clone();
    std::thread::Builder::new()
        .name("armadad-accept".into())
        .spawn(move || {
            loop {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let eng = accepting.clone();
                        std::thread::Builder::new().name("armadad-conn".into()).spawn(move || handle_unix_client(eng, stream)).ok();
                    }
                    Err(e) => {
                        tracing::warn!("accept error: {e}");
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
            }
        })
        .map_err(|e| format!("cannot start a thread: {e}"))?;

    tracing::info!(socket = %sock_path.display(), state = %state_dir.display(), "olo-armadad listening");

    loop {
        engine.ptys.serve_spawns();
        if RELOAD_REQUESTED.swap(false, Ordering::SeqCst) {
            let status = engine.handle(RpcEnvelope { id: 0, caller: Default::default(), request: olo_armada_proto::Request::DaemonStatus });
            let held = match status.data {
                Some(olo_armada_proto::ResponseData::DaemonStatus(st)) => st.upgrade_hold_until.is_some_and(|until| until > olo_armada_proto::now_ms()),
                _ => false,
            };
            if held {
                tracing::warn!("SIGURG ignored: daemon upgrade hold is active");
            } else if let Ok(exe) = std::env::current_exe().map(installed_path) {
                let entries = engine.ptys.prepare_all_handoffs(&state_dir);
                if write_handoff_file(&handoff_path, &entries).is_ok() {
                    // (The socket stays where it is: the build that takes over finds nobody
                    // answering on it and binds its own, and if there is no taking over, this
                    // daemon is still the one answering. Removed first, as it was, a failed
                    // exec left a daemon nobody could reach.)
                    let args: Vec<String> = std::env::args().skip(1).collect();
                    let err = std::os::unix::process::CommandExt::exec(std::process::Command::new(&exe).args(args));
                    tracing::error!("could not re-execute {} for the upgrade: {err}; carrying on as the build that was running", exe.display());
                    let _ = std::fs::remove_file(&handoff_path);
                }
                // (Not handed over after all: the terminals are read here again.)
                engine.ptys.resume_after_handoff(&entries);
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn read_peer_cred(stream: &UnixStream) -> Option<(u32, u32)> {
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: getsockopt(SO_PEERCRED) populates `cred` from kernel credentials for UnixStream.
    let rc = unsafe { libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, &mut cred as *mut libc::ucred as *mut libc::c_void, &mut len) };
    if rc == 0 && cred.pid > 0 { Some((cred.pid as u32, cred.uid)) } else { None }
}

#[cfg(not(target_os = "linux"))]
fn read_peer_cred(_stream: &UnixStream) -> Option<(u32, u32)> {
    None
}

fn handle_unix_client(engine: Arc<ArmadaEngine>, mut stream: UnixStream) {
    let peer_cred = read_peer_cred(&stream);
    let reader_stream = match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    };
    let mut reader = BufReader::new(reader_stream);
    let mut line = String::new();
    let mut authed_user: Option<String> = None;

    while reader.read_line(&mut line).unwrap_or(0) > 0 {
        let trimmed = line.trim();
        if trimmed == "SUBSCRIBE_PUSH" {
            let rx = engine.subscribe_push();
            while let Ok(push) = rx.recv() {
                if let Ok(json) = serde_json::to_string(&push) {
                    if stream.write_all(format!("{json}\n").as_bytes()).is_err() {
                        break;
                    }
                    let _ = stream.flush();
                }
            }
            break;
        }
        if !trimmed.is_empty() {
            let reply = match serde_json::from_str::<RpcEnvelope>(trimmed) {
                Ok(mut env) => {
                    // Always overwrite caller peer_pid / peer_uid from kernel SO_PEERCRED (never trust client JSON!).
                    if let Some((pid, uid)) = peer_cred {
                        env.caller.peer_pid = Some(pid);
                        env.caller.peer_uid = Some(uid);
                        env.caller.verified_from_socket = true;
                    }
                    if let olo_armada_proto::Request::Hello { ref user, .. } = env.request {
                        authed_user = Some(user.handle.clone());
                    }
                    engine.handle(env)
                }
                Err(e) => RpcReply::err(0, "invalid_json", format!("malformed RPC envelope: {e}")),
            };
            if let Ok(json) = serde_json::to_string(&reply) {
                if stream.write_all(format!("{json}\n").as_bytes()).is_err() {
                    break;
                }
                let _ = stream.flush();
            }
        }
        line.clear();
    }
    if let Some(u) = authed_user {
        engine.disconnect_user(&u);
    }
}

/// Helper to subscribe to push events from a running local `olo-armadad`.
pub fn unix_subscribe_push(sock_path: &Path) -> Result<impl Iterator<Item = ServerPush>, String> {
    let mut stream = UnixStream::connect(sock_path).map_err(|e| e.to_string())?;
    stream.write_all(b"SUBSCRIBE_PUSH\n").map_err(|e| e.to_string())?;
    stream.flush().map_err(|e| e.to_string())?;
    let reader = BufReader::new(stream);
    Ok(reader.lines().filter_map(|l| l.ok().and_then(|s| serde_json::from_str::<ServerPush>(&s).ok())))
}
