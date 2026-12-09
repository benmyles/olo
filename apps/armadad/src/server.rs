//! Local Unix-socket JSON-lines server & client for `olo-armadad` + `oa` CLI,
//! plus `SIGURG` hot-upgrade FD handoff handling.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use olo_armada_core::ArmadaEngine;
use olo_armada_proto::{CallerContext, ENV_SOCK, Principal, RpcEnvelope, RpcReply, SOCKET_NAME, ServerPush};
use olo_armada_pty::pty::write_handoff_file;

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
    // (No HOME: a path nothing is at. The daemon refuses to start without one, saying so,
    // and a client finds no daemon there.)
    let home = std::env::var("HOME").ok().filter(|h| h.starts_with('/')).unwrap_or_else(|| "/nonexistent".into());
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

/// The socket `oa` asks: [`default_socket_path`], save in a process of an agent's
/// (`OLO_ARMADA_AGENT` or `OLO_ARMADA_TREE` set) that has lost its own socket from its
/// environment (`OLO_ARMADA_SOCK`): the people's is never asked in its place (the daemon
/// would refuse it, in words; this says it first). A state folder named (a scratch
/// daemon's) is asked as named.
pub fn client_socket_path() -> Result<PathBuf, String> {
    let set = |k: &str| std::env::var_os(k).is_some_and(|v| !v.is_empty());
    if !set(ENV_SOCK) && !set("OLO_ARMADA_STATE_DIR") && (set(olo_armada_proto::ENV_AGENT) || set(olo_armada_proto::ENV_TREE)) {
        let who = [olo_armada_proto::ENV_TREE, olo_armada_proto::ENV_AGENT].iter().filter_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty())).collect::<Vec<_>>().join("/");
        return Err(format!(
            "this is a process of agent `{who}`’s, and its own socket isn’t in its environment ({ENV_SOCK}): `oa` doesn’t ask the daemon’s own socket, the people’s, in its place. Give it {ENV_SOCK} again (it is in the agent’s terminal’s environment)"
        ));
    }
    Ok(default_socket_path())
}

/// Why `oa` couldn't reach the daemon at `sock_path` (`e`), in words. In an agent's process
/// asking on its own socket (`OLO_ARMADA_SOCK`), what it means for the agent: its socket
/// gone (its run's folder removed) or not answered, it can't reach the daemon till it is
/// started again, and a person is to be told; never another socket to try (the daemon
/// answers an agent only on its own, and the people's would refuse it).
pub fn connect_failed(sock_path: &Path, e: &std::io::Error) -> String {
    let set = |k: &str| std::env::var_os(k).is_some_and(|v| !v.is_empty());
    let own = std::env::var_os(ENV_SOCK).is_some_and(|s| Path::new(&s) == sock_path);
    if own && (set(olo_armada_proto::ENV_AGENT) || set(olo_armada_proto::ENV_TREE)) {
        let what = match e.kind() {
            std::io::ErrorKind::NotFound => "is gone: its run's sockets were removed",
            std::io::ErrorKind::ConnectionRefused => "doesn't answer: nothing listens on it now (the daemon stopped, or its sockets were replaced)",
            _ => "can't be reached",
        };
        return format!(
            "this agent's own socket to the daemon ({}) {what} ({e}). Until it is started again it can't reach the daemon: no `oa` (messages, slots, the board, files) and no SSH agent. Tell a person, in your answer, that it must be started again. Don't look for another socket: the daemon answers an agent on its own alone",
            sock_path.display()
        );
    }
    format!("cannot connect to `olo-armadad` at {}: {e}", sock_path.display())
}

/// Send one RPC request over the local Unix socket and read its reply.
pub fn unix_rpc(sock_path: &Path, env: &RpcEnvelope) -> Result<RpcReply, String> {
    unix_rpc_at(sock_path, env, olo_armada_proto::WIRE_LEVEL)
}

/// [`unix_rpc`] for a reader of wire `level`: a bridge's for its client, as the client said it.
/// Its answer waited for as long as the request may take (`oa wait`'s time).
pub fn unix_rpc_at(sock_path: &Path, env: &RpcEnvelope, level: u32) -> Result<RpcReply, String> {
    unix_rpc_within(sock_path, env, level, env.request.answered_within())
}

/// [`unix_rpc_at`], its reply waited for as long as `wait` (a slot asked for, which the
/// daemon may take an hour to give).
pub fn unix_rpc_within(sock_path: &Path, env: &RpcEnvelope, level: u32, wait: Duration) -> Result<RpcReply, String> {
    let mut stream = UnixStream::connect(sock_path).map_err(|e| connect_failed(sock_path, &e))?;
    let _ = stream.set_read_timeout(Some(wait));
    let line = env.line_at(level).map_err(|e| e.to_string())?;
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
    // (Its home holds its state and the account's temporary folder: a daemon without one
    // stops, saying so, rather than keep either where another account reaches.)
    let home = std::env::var_os("HOME").map(PathBuf::from).filter(|h| h.is_absolute()).ok_or_else(|| "HOME isn’t set (or isn’t a path from /): olo-armadad keeps its state and the account’s temporary folder (~/tmp) in the account’s home, so it needs HOME".to_owned())?;
    let user = std::env::var("USER").unwrap_or_else(|_| olo_armada_proto::DEFAULT_HOST_USER.into());
    // (Said with the folder's name: "io error: Permission denied" in a journal names nothing to mend.)
    std::fs::create_dir_all(&state_dir).map_err(|e| format!("cannot create its state folder {}: {e}", state_dir.display()))?;
    // (No other process of the account's, an agent's among them, reads this process's memory
    // or its descriptors (`ptrace`, `/proc/PID/mem` and `fd`): the vault's secrets are in it.)
    // SAFETY: a plain prctl of this process.
    unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) };

    // (Another daemon of this account's running: nothing here is touched, its agents'
    // folders and what a build handed it least of all. A build updating in place finds no
    // listener: its own closed as it executed.)
    if UnixStream::connect(&sock_path).is_ok() {
        return Err(format!("olo-armadad is already listening at {}", sock_path.display()));
    }
    // What the build before handed over (an update in place), and what it said in this
    // process's environment, read and taken out of it before any thread runs (the engine
    // starts some): the folder its agents' sockets are in believed only where its plan is
    // this start's. (Believed first, a folder named by a service's environment at a cold
    // start had its folders taken for runs, and those not running removed.)
    let token = crate::handoff::given_token();
    let handed_root = std::env::var_os(olo_armada_core::screens::AGENTS_ROOT_ENV).filter(|v| !v.is_empty()).map(PathBuf::from);
    // SAFETY: at the daemon's start, before any thread reads the environment.
    unsafe { std::env::remove_var(olo_armada_core::screens::AGENTS_ROOT_ENV) };
    // (The account's temporary folder, `~/tmp` (or the one a test's daemon is given): this
    // process's own, and so that of everything it starts that doesn't have one of its own.)
    let temp = olo_armada_core::temp::AccountTemp::for_daemon(&home, &state_dir);
    for (k, v) in temp.account_env() {
        // SAFETY: at the daemon's start, before any thread reads the environment.
        unsafe { std::env::set_var(k, v) };
    }
    if let Some(why) = temp.refused() {
        tracing::warn!(folder = %temp.root().display(), "the account's temporary folder isn't used: {why}");
    }
    let handoff_path = state_dir.join("handoff.json");
    let (terminals, terminals_file, handed_over) = crate::handoff::take_terminals(&handoff_path);
    let taken = crate::handoff::take(&state_dir, terminals, terminals_file, token);
    // (The account's own daemon asks the account's Token Pool; one with its state elsewhere
    // (a test's, a lint's, a live run's) asks none, unless one is named for it: its agents
    // and requests never reached the account's pool through it.)
    let pool = olo_armada_core::pool::PoolAt::for_daemon(&home, &state_dir);
    tracing::info!(?pool, "the Token Pool it asks");
    let engine = ArmadaEngine::open(state_dir.clone(), sock_path.clone(), home.clone(), user, handed_root.as_deref().filter(|_| taken.ours), temp, pool)
        .map_err(|e| format!("cannot open its state in {}: {e}", state_dir.display()))?;
    // (Every run starts under this program as its init, which ends all of it with it and is
    // how the daemon knows whose a process is: a daemon that can't name its own program
    // starts none, saying why, rather than runs nothing ends that count as a person's.)
    let exe = std::env::current_exe().map(installed_path).map_err(|e| format!("cannot find its own program, which every agent's run starts under: {e}"))?;
    engine.set_agent_init(exe);
    engine.jobs.keep_by_retention();

    // (Its socket may be anywhere: another account is kept out by its mode and the uid
    // asked on it, and an agent's process by whose it is (`Whose`). Where it was had to be
    // a folder every agent's sandbox hid, while there were sandboxes.)

    if !taken.terminals.is_empty() {
        // SAFETY: entries came from our previous process right before exec.
        let adopted = unsafe { engine.adopt_handoff(&taken.terminals) };
        tracing::info!(adopted, "adopted inherited PTYs after SIGURG hot-upgrade");
    }
    let mut adopted = Vec::new();
    for h in &taken.endpoints {
        // SAFETY: the descriptors were this process's before its exec, named by the plan
        // only the build it executed is given.
        let ep = unsafe { engine.endpoints.adopt(&engine, h) };
        if let Some(ep) = ep {
            adopted.push(ep);
        } else {
            // (Its terminal ended with them: running on, it looked alive with sockets no one
            // answered, and its keys asked nobody.)
            if let Some(sess) = engine.ptys.get(&h.tree_id, &h.handle).filter(|s| olo_armada_pty::pty::same_run(s.run, h.spawn)) {
                engine.ptys.remove_this(&h.tree_id, &h.handle, &sess.pty_id);
                sess.terminate(Duration::from_millis(500));
            }
            tracing::warn!(agent = %h.handle, "an agent's sockets couldn't be taken up: it was ended, to be started again");
        }
    }
    // (Each looked at as it is now: a run whose sockets' folder went while no daemon
    // watched (a login's runtime folder, with its last login) is made again where it can
    // be, and else cut off, its people told once; the daemon runs on either way.)
    engine.sockets_changed(&adopted);
    // (Run folders of agents that ended with a daemon that didn't hand them over.)
    let stale = engine.endpoints.remove_stale();
    if stale > 0 {
        tracing::info!(stale, "removed the run folders of agents that ended with the daemon before");
    }
    // (What a build from before started: ended, once; and whenever one handed over, put
    // back for a while, its jobs as well as its terminals.)
    crate::handoff::sweep_legacy(&engine, handed_over, !taken.ours && handed_over);
    // (The account's own daemon's to do: its own state folder, the default. A daemon on a
    // state of its own, a test's or the live suite's, leaves the account's `~/.ssh` as it
    // is: the live suite's read-only HOME found one trying, 2026-12-08.)
    if state_dir == home.join(".local/state/olo-armada") {
        crate::handoff::remove_old_keys_link(&home);
    }
    // Reconcile any persisted agents whose terminal did not survive a crash/restart.
    engine.reconcile_after_adopt();
    // (Files left half written as the daemon before ended, and what is older than its tree
    // keeps: on a thread of its own, holding nothing up.)
    {
        let engine = engine.clone();
        let _ = std::thread::Builder::new().name("files-sweep".into()).spawn(move || olo_armada_core::engine::files::sweep_at_start(&engine));
    }
    // (What is old in the temporary folder: looked for now, on a thread of its own, and
    // again as agents end, at most once an hour.)
    engine.clean_temp_if_due();

    if let Some(parent) = sock_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
    }
    if sock_path.exists() {
        // (Nothing listens on it: asked above.)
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
    // (What the daemon before this one left, its jobs and what was held as it went, taken up
    // now that this one answers: a holder's 30 s to ask again counted from here, not from a
    // start that may be slow.)
    engine.jobs.take_up();
    // (The pins' sources: each runs when its time comes.)
    engine.take_up_sources();
    // (An older database's history read for Activity, once after an update: begun now that
    // the daemon answers, a step at a time.)
    engine.start_activity_read();

    loop {
        engine.ptys.serve_spawns();
        if RELOAD_REQUESTED.swap(false, Ordering::SeqCst) {
            let status = engine.handle(RpcEnvelope { id: 0, caller: CallerContext::operator(), request: olo_armada_proto::Request::DaemonStatus });
            let held = match status.data {
                Some(olo_armada_proto::ResponseData::DaemonStatus(st)) => st.upgrade_hold_until.is_some_and(|until| until > olo_armada_proto::now_ms()),
                _ => false,
            };
            if held {
                tracing::warn!("SIGURG ignored: daemon upgrade hold is active");
            } else if let Ok(exe) = std::env::current_exe().map(installed_path) {
                let entries = engine.ptys.prepare_all_handoffs(&state_dir);
                // (The terminals file first: the plan names it.)
                let token = write_handoff_file(&handoff_path, &entries).and_then(|()| crate::handoff::write(&state_dir, &engine, &handoff_path));
                if let Ok(token) = token {
                    // (The people's keys channels are opened again to the next build.)
                    engine.keys.close_all();
                    // (Pins' changes counted and not yet written, written now: nothing of
                    // them is held across.)
                    engine.write_counted_pin_changes();
                    // (The socket stays where it is: the build that takes over finds nobody
                    // answering on it and binds its own, and if there is no taking over, this
                    // daemon is still the one answering. Removed first, as it was, a failed
                    // exec left a daemon nobody could reach.)
                    let args: Vec<String> = std::env::args().skip(1).collect();
                    // (And the folder this one chose for its agents' sockets: chosen again, an
                    // account's linger turned on since moved it, and the next build took up
                    // none of them.)
                    let mut next = std::process::Command::new(&exe);
                    next.args(args).env(crate::handoff::token_env(), token);
                    if let Ok(root) = engine.endpoints.root() {
                        next.env(olo_armada_core::screens::AGENTS_ROOT_ENV, root);
                    }
                    let err = std::os::unix::process::CommandExt::exec(&mut next);
                    tracing::error!("could not re-execute {} for the upgrade: {err}; carrying on as the build that was running", exe.display());
                }
                // (Not handed over after all: the terminals and sockets are this one's again,
                // and neither file is left for a start to come.)
                let _ = std::fs::remove_file(&handoff_path);
                crate::handoff::undo(&state_dir, &engine);
                engine.ptys.resume_after_handoff(&entries);
            }
        }
    }
}

/// A connection to the daemon's own socket, the people's: each request a person's, a push
/// stream or their app's keys channel opened on it instead. The account's alone; and an
/// agent's process is refused, in words (a person's terminal is a person's): an agent's
/// `oa` uses its own socket, and one that lost it (a script that cleared its environment)
/// would otherwise act as a person without a word. A check against mistakes, not a wall.
fn handle_unix_client(engine: Arc<ArmadaEngine>, stream: UnixStream) {
    let Some(pid) = olo_armada_core::endpoints::peer_of_mine(&stream) else { return };
    let whose = engine.whose(pid);
    if !whose.is_a_persons() {
        let why = match whose {
            olo_armada_core::endpoints::Whose::Gone => format!("this is the daemon’s own socket, the people’s, and the process that asked ({pid}) is nobody’s: gone, of a run that has ended, or where the daemon can’t see it (another PID namespace)"),
            _ => format!(
                "this is the daemon’s own socket, the people’s, and {} ({pid}) is {}, an agent’s: an agent’s `oa` uses the agent’s own socket (`$OLO_ARMADA_SOCK`), which this process’s environment has lost",
                olo_armada_pty::tree::name_of(pid),
                whose.said()
            ),
        };
        tracing::warn!("refused: {why}");
        olo_armada_core::endpoints::serve_refused(stream, &why);
        return;
    }
    olo_armada_core::endpoints::serve_rpc(&engine, stream, Principal::Operator, true);
}

/// Helper to subscribe to push events from a running local `olo-armadad`.
pub fn unix_subscribe_push(sock_path: &Path) -> Result<impl Iterator<Item = ServerPush>, String> {
    let mut stream = UnixStream::connect(sock_path).map_err(|e| connect_failed(sock_path, &e))?;
    stream.write_all(b"SUBSCRIBE_PUSH\n").map_err(|e| e.to_string())?;
    stream.flush().map_err(|e| e.to_string())?;
    let reader = BufReader::new(stream);
    Ok(reader.lines().filter_map(|l| l.ok().and_then(|s| serde_json::from_str::<ServerPush>(&s).ok())))
}
