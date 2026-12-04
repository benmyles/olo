//! Local Unix-socket JSON-lines server & client for `olo-factoryd` + `of` CLI,
//! plus `SIGURG` hot-upgrade FD handoff handling.

use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use olo_factory_core::FactoryEngine;
use olo_factory_proto::{ENV_SOCK, RpcEnvelope, RpcReply, SOCKET_NAME, ServerPush};
use olo_factory_pty::pty::{take_handoff_file, write_handoff_file};

static RELOAD_REQUESTED: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_sigurg(_sig: libc::c_int) {
    RELOAD_REQUESTED.store(true, Ordering::SeqCst);
}

/// Default state directory for `olo-factoryd` under `$HOME/.local/state/olo-factory`.
pub fn default_state_dir() -> PathBuf {
    if let Ok(d) = std::env::var("OLO_FACTORY_STATE_DIR")
        && !d.is_empty()
    {
        return PathBuf::from(d);
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(home).join(".local/state/olo-factory")
}

/// Default Unix socket path (`$OLO_FACTORY_SOCK` or `$STATE_DIR/factoryd.sock`).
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
    let mut stream = UnixStream::connect(sock_path).map_err(|e| format!("cannot connect to `olo-factoryd` at {}: {e}", sock_path.display()))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(130)));
    let line = serde_json::to_string(env).map_err(|e| e.to_string())?;
    stream.write_all(format!("{line}\n").as_bytes()).map_err(|e| e.to_string())?;
    stream.flush().map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(stream);
    let mut reply_line = String::new();
    reader.read_line(&mut reply_line).map_err(|e| e.to_string())?;
    serde_json::from_str(&reply_line).map_err(|e| format!("invalid reply from daemon: {e}"))
}

/// Run the persistent `olo-factoryd` Unix socket server with `SIGURG` hot-upgrade handoff.
pub fn run_daemon(state_dir: PathBuf, sock_path: PathBuf) -> Result<(), String> {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/home/olo-agent-factory".into()));
    let user = std::env::var("USER").unwrap_or_else(|_| olo_factory_proto::DEFAULT_HOST_USER.into());
    let engine = FactoryEngine::open(state_dir.clone(), sock_path.clone(), home, user).map_err(|e| e.to_string())?;

    // Adopt any inherited PTYs from a `SIGURG` hot-upgrade!
    let handoff_path = state_dir.join("handoff.json");
    if let Ok(entries) = take_handoff_file(&handoff_path)
        && !entries.is_empty()
    {
        // SAFETY: entries came from our previous process right before exec.
        let adopted = unsafe { engine.ptys.adopt_all(&entries, None) };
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
            return Err(format!("olo-factoryd is already listening at {}", sock_path.display()));
        }
        let _ = std::fs::remove_file(&sock_path);
    }

    let listener = UnixListener::bind(&sock_path).map_err(|e| format!("bind {}: {e}", sock_path.display()))?;
    let _ = std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600));
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;

    // Arm SIGURG for zero-drop hot-upgrade FD handoff.
    unsafe {
        libc::signal(libc::SIGURG, handle_sigurg as *const () as libc::sighandler_t);
    }

    tracing::info!(socket = %sock_path.display(), state = %state_dir.display(), "olo-factoryd listening");

    loop {
        if RELOAD_REQUESTED.swap(false, Ordering::SeqCst) {
            let status = engine.handle(RpcEnvelope { id: 0, caller: Default::default(), request: olo_factory_proto::Request::DaemonStatus });
            let held = match status.data {
                Some(olo_factory_proto::ResponseData::DaemonStatus(st)) => st.upgrade_hold_until.is_some_and(|until| until > olo_factory_proto::now_ms()),
                _ => false,
            };
            if held {
                tracing::warn!("SIGURG ignored: daemon upgrade hold is active");
            } else if let Ok(exe) = std::env::current_exe() {
                let entries = engine.ptys.prepare_all_handoffs();
                if write_handoff_file(&handoff_path, &entries).is_ok() {
                    let _ = std::fs::remove_file(&sock_path);
                    let args: Vec<String> = std::env::args().skip(1).collect();
                    let err = std::os::unix::process::CommandExt::exec(std::process::Command::new(exe).args(args));
                    tracing::error!("hot-upgrade exec failed: {err}");
                }
            }
        }

        match listener.accept() {
            Ok((stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let eng = engine.clone();
                std::thread::Builder::new().name("factoryd-conn".into()).spawn(move || handle_unix_client(eng, stream)).ok();
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => {
                tracing::warn!("accept error: {e}");
                std::thread::sleep(Duration::from_millis(50));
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

fn handle_unix_client(engine: Arc<FactoryEngine>, mut stream: UnixStream) {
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
                    if let olo_factory_proto::Request::Hello { ref user, .. } = env.request {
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

/// Helper to subscribe to push events from a running local `olo-factoryd`.
pub fn unix_subscribe_push(sock_path: &Path) -> Result<impl Iterator<Item = ServerPush>, String> {
    let mut stream = UnixStream::connect(sock_path).map_err(|e| e.to_string())?;
    stream.write_all(b"SUBSCRIBE_PUSH\n").map_err(|e| e.to_string())?;
    stream.flush().map_err(|e| e.to_string())?;
    let reader = BufReader::new(stream);
    Ok(reader.lines().filter_map(|l| l.ok().and_then(|s| serde_json::from_str::<ServerPush>(&s).ok())))
}
