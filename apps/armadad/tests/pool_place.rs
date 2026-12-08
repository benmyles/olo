//! Whose Token Pool a daemon asks. The account's own daemon (its state in the account's
//! default folder, however that is written) asks the account's pool. A daemon whose state
//! folder is elsewhere (a test's, a lint's, a live run's) asks none: not at its start, not
//! for a status, not at an agent's start, and every pool request is answered in words. An
//! agent it starts that the pool is allowed for starts all the same, given none of the
//! pool's settings the daemon has, and its start says so.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use olo_armada_proto::{AgentManifest, AuthLevel, CallerContext, CliKind, EventKind, Request, ResponseData, RpcEnvelope, RpcReply, UserIdentity};

/// A folder of the test's own, gone with it.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A Token Pool's control socket where the account's would be: each connection counted,
/// each line asked kept, a status and a view answered (it serves Claude Code).
struct Pool {
    connected: Arc<AtomicUsize>,
    asked: Arc<Mutex<Vec<String>>>,
}

impl Pool {
    fn at(path: &Path) -> Pool {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let listener = UnixListener::bind(path).unwrap();
        let (connected, asked) = (Arc::new(AtomicUsize::new(0)), Arc::new(Mutex::new(Vec::new())));
        let (count, keep) = (connected.clone(), asked.clone());
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                count.fetch_add(1, Ordering::SeqCst);
                let mut line = String::new();
                let _ = BufReader::new(&stream).read_line(&mut line);
                let answer = if line.contains("\"view\"") {
                    r#"{"off":false,"clients":[["claude",true],["codex",false]],"proxy_port":0}"#
                } else if line.contains("\"status\"") {
                    r#"{"off":false,"accounts":[]}"#
                } else {
                    r#"{"error":"not asked of this pool"}"#
                };
                keep.lock().unwrap().push(line.trim().to_owned());
                let _ = stream.write_all(format!("{answer}\n").as_bytes());
            }
        });
        Pool { connected, asked }
    }
}

struct Daemon {
    child: Child,
    sock: PathBuf,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Daemon {
    /// A daemon of home `home` whose state folder is `state` as written (its socket in it),
    /// with the pool's settings in its own environment.
    fn start(home: &Path, state: &str, runtime: &Path) -> Daemon {
        use std::os::unix::fs::DirBuilderExt as _;
        let sock = Path::new(state).join("armadad.sock");
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(runtime).unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_olo-armadad"))
            .arg("daemon")
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", home)
            .env("USER", "olo-test")
            .env("OLO_ARMADA_STATE_DIR", state)
            .env("OLO_ARMADA_SOCK", &sock)
            .env("XDG_RUNTIME_DIR", runtime)
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9/")
            .env("HTTPS_PROXY", "http://127.0.0.1:9")
            .env("OLO_POOL_URL", "http://127.0.0.1:9/")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let daemon = Daemon { child, sock };
        let by = Instant::now() + Duration::from_secs(30);
        while daemon.ask(Request::DaemonStatus).is_none_or(|r| !r.ok) {
            assert!(Instant::now() < by, "the daemon never answered");
            std::thread::sleep(Duration::from_millis(50));
        }
        daemon
    }

    /// `request` asked on the people's socket, as `oa` asks it.
    fn ask(&self, request: Request) -> Option<RpcReply> {
        let user = UserIdentity { handle: "olo-test".into(), email: String::new(), display_name: "olo-test".into(), auth_level: AuthLevel::LocalPeer { uid: unsafe { libc::getuid() } } };
        olo_armadad::server::unix_rpc(&self.sock, &RpcEnvelope { id: 1, caller: CallerContext { user: Some(user), ..Default::default() }, request }).ok()
    }

    /// Whether Claude Code's requests go through the pool, as the Providers tab is told.
    fn claude_pooled(&self) -> bool {
        let Some(ResponseData::Providers(list)) = self.ask(Request::ProviderList).and_then(|r| r.data) else { panic!("no providers") };
        list.iter().find(|p| p.cli == CliKind::Claude).expect("Claude Code is listed").use_token_pool
    }
}

#[test]
fn only_the_accounts_own_daemon_asks_the_accounts_pool() {
    use std::os::unix::fs::PermissionsExt as _;
    let scratch = Scratch(PathBuf::from(format!("/var/tmp/olo-armadad-pool-place-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&scratch.0);
    let d = scratch.0.clone();
    let home = d.join("home");
    let pool = Pool::at(&home.join(".local/state/olo/pool-host.sock"));
    // (Claude Code where the daemon finds it: a stand-in saying what it was given.)
    let claude = home.join(".local/bin/claude");
    std::fs::create_dir_all(claude.parent().unwrap()).unwrap();
    let given = d.join("claude.env");
    std::fs::write(&claude, format!("#!/bin/sh\nenv > {0}.part; echo end >> {0}.part; mv {0}.part {0}\nexec sleep 600\n", given.display())).unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();

    // A daemon of a state folder of its own: nothing asked of the pool's socket, at its start,
    // for a status, the pool's requests, the providers, or an agent's start.
    let elsewhere = Daemon::start(&home, d.join("state").to_str().unwrap(), &d.join("rt"));
    let status = elsewhere.ask(Request::PoolStatus).expect("the daemon answers");
    assert!(!status.ok && status.error_code.as_deref() == Some("pool_error"), "a pool status from a daemon with none: {status:?}");
    assert!(status.error.as_deref().is_some_and(|e| e.contains("isn’t the account’s own")), "{:?}", status.error);
    for request in [
        Request::PoolAccountSetEnabled { account_id: "a1".into(), enabled: false },
        Request::PoolAccountRemove { account_id: "a1".into() },
        Request::ProviderSetPoolEnabled { cli: CliKind::Claude, enabled: false },
    ] {
        let said = elsewhere.ask(request).expect("the daemon answers");
        assert_eq!((said.ok, said.error_code.as_deref()), (false, Some("pool_error")), "{said:?}");
    }
    assert!(!elsewhere.claude_pooled(), "Claude Code is told it goes through a pool this daemon hasn't");
    // (In a project: every agent is in one.)
    let project = elsewhere.ask(Request::ProjectCreate { name: "t".into(), root_cwd: d.to_string_lossy().into_owned(), make_folder: false }).expect("the daemon answers");
    assert!(project.ok, "{:?}", project.error);
    let b = AgentManifest::minimal("t", "b", CliKind::Claude, d.to_str().unwrap());
    assert!(b.policy.allow_token_pool, "the pool isn't allowed by default");
    let made = elsewhere.ask(Request::AgentUpsert { manifest: b, start_now: true }).expect("the daemon answers");
    assert!(made.ok, "an agent the pool is allowed for was refused: {:?}", made.error);
    let by = Instant::now() + Duration::from_secs(30);
    let env = loop {
        if let Ok(env) = std::fs::read_to_string(&given) {
            break env;
        }
        assert!(Instant::now() < by, "the agent never started");
        std::thread::sleep(Duration::from_millis(50));
    };
    for setting in ["ANTHROPIC_BASE_URL=", "HTTPS_PROXY=", "OLO_POOL_URL="] {
        assert!(!env.lines().any(|l| l.starts_with(setting)), "the agent was given the daemon's {setting}…");
    }
    let watched = elsewhere.ask(Request::Watch { tree_id: "t".into(), since: Some(0), role_cursor: None, kinds: vec![EventKind::AgentStarted], timeout_secs: 0, limit: 50, ack_seq: None, auto_ack: false, handles: Vec::new(), full: false });
    let Some(ResponseData::Events { events, .. }) = watched.and_then(|r| r.data) else { panic!("no events") };
    assert!(events.iter().any(|e| e.summary.contains("no Token Pool for this daemon")), "its start doesn't say it has no pool: {:?}", events.iter().map(|e| &e.summary).collect::<Vec<_>>());
    assert_eq!((pool.connected.load(Ordering::SeqCst), pool.asked.lock().unwrap().clone()), (0, Vec::<String>::new()), "a daemon not the account's asked the account's pool");
    drop(elsewhere);

    // The account's own daemon, its state folder written by a link to the default one and a
    // trailing slash: the account's pool is its own.
    let accounts = home.join(".local/state/olo-armada");
    std::fs::create_dir_all(&accounts).unwrap();
    std::os::unix::fs::symlink(&accounts, d.join("link")).unwrap();
    let own = Daemon::start(&home, &format!("{}/", d.join("link").display()), &d.join("rt-own"));
    let status = own.ask(Request::PoolStatus).expect("the daemon answers");
    assert!(status.ok, "the account's own daemon didn't ask its pool: {status:?}");
    assert!(own.claude_pooled(), "the account's pool serves Claude Code, and its daemon says it doesn't");
    let asked = pool.asked.lock().unwrap().clone();
    assert!(asked.iter().any(|l| l.contains("\"status\"")) && asked.iter().any(|l| l.contains("\"view\"")), "{asked:?}");
}
