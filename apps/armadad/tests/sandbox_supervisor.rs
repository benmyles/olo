//! An agent's sandbox, as the daemon starts it (bwrap, with this build's `sandbox-init` as
//! its supervisor), asked to run a program on a connection the daemon hands it: how a
//! person views one of the agent's screens. The program runs inside the sandbox (the
//! daemon's state hidden from it), its input and output are that connection, and it is
//! asked again after, on the same channel. A command whose end matters (a screen stopped,
//! deleted) says how it ended on that connection, and keeps nothing else waiting.

use std::collections::BTreeMap;
use std::io::{BufRead as _, BufReader, Write as _};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use olo_armada_core::endpoints::Supervisor;
use olo_armada_proto::PathAcl;
use olo_armada_pty::sandbox::Sandbox;
use olo_armada_pty::{PtyManager, PtySpawnConfig};

#[test]
fn a_program_runs_in_the_agents_sandbox_on_the_connection_the_daemon_hands_it() {
    if !["/usr/bin/bwrap", "/bin/bwrap"].iter().any(|p| std::path::Path::new(p).exists()) {
        eprintln!("not tried: this machine has no bwrap");
        return;
    }
    let dir = PathBuf::from(format!("/var/tmp/olo-armadad-supervisor-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for sub in ["home/.ssh", "home/.local/state/daemon", "run/olo-armada/r/a1", "run/olo-armada/e/a1", "ssh"] {
        std::fs::create_dir_all(dir.join(sub)).unwrap();
    }
    let sandbox = Sandbox {
        home: dir.join("home"),
        runtime_root: dir.join("run"),
        state: dir.join("home/.local/state/daemon"),
        endpoints: Some(dir.join("run/olo-armada/e/a1")),
        runtime: Some(dir.join("run/olo-armada/r/a1")),
        ssh: Some(dir.join("ssh")),
        init: Some(PathBuf::from(env!("CARGO_BIN_EXE_olo-armadad"))),
        ..Default::default()
    };
    let key = sandbox.state.join("vault.key");
    std::fs::write(&key, "secret").unwrap();
    let (daemon, theirs) = UnixStream::pair().unwrap();
    let cfg = PtySpawnConfig {
        argv: vec!["/bin/sh".into(), "-c".into(), "sleep 60".into()],
        cwd: PathBuf::from("/var/tmp"),
        cols: 80,
        rows: 24,
        env: BTreeMap::new(),
        env_strip: Vec::new(),
        allow_sudo: false,
        allow_token_pool: false,
        path_acl: PathAcl::default(),
        sandbox: Some(sandbox),
        supervise: Some(Arc::new(OwnedFd::from(theirs))),
        run: 0,
        personal: false,
    };
    let agent = PtyManager::new().spawn("t1".into(), "a1".into(), &cfg, None).expect("the sandbox starts");
    let supervisor = Supervisor::new(daemon).unwrap();

    let (ours, given) = UnixStream::pair().unwrap();
    let script = format!("read line; [ -e {} ] && seen=sees || seen=hidden; echo \"got $line, the daemon's state $seen\"", key.display());
    let attached = supervisor.attach(&["/bin/sh".into(), "-c".into(), script], &[], &given, false);
    drop(given);
    ours.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let said = attached.map(|()| {
        (&ours).write_all(b"hello\n").unwrap();
        let mut line = String::new();
        let _ = BufReader::new(&ours).read_line(&mut line);
        line
    });
    // (The channel serves on after it: a second ask is answered.)
    let again = supervisor.run(&["/bin/echo".into(), "again".into()], &[], None, Duration::from_secs(10)).map(|a| a.stdout);

    // Run to its end: how it ended comes on the connection (its exit, what it said on its
    // errors), which a stream's relay lost (a refused Stop read as done); and while it runs
    // the supervisor answers the daemon's other asks.
    let (ours_once, given) = UnixStream::pair().unwrap();
    let refusing = "sleep 4; echo some; echo refused >&2; exit 3".to_owned();
    let once = supervisor.attach(&["/bin/sh".into(), "-c".into(), refusing], &[], &given, true);
    drop(given);
    let asked = std::time::Instant::now();
    let meanwhile = supervisor.run(&["/bin/echo".into(), "meanwhile".into()], &[], None, Duration::from_secs(10)).map(|a| a.stdout);
    let waited = asked.elapsed();
    ours_once.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let mut ended = String::new();
    let _ = BufReader::new(&ours_once).read_line(&mut ended);
    let ended: Option<olo_armada_pty::SuperviseAnswer> = serde_json::from_str(&ended).ok();

    agent.terminate(Duration::from_millis(300));
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(said.as_deref().map(str::trim), Ok("got hello, the daemon's state hidden"));
    assert_eq!(again.as_deref().map(str::trim), Ok("again"));
    assert!(once.is_ok(), "the command wasn't started: {once:?}");
    let ended = ended.expect("how the command ended didn't come on its connection");
    assert_eq!((ended.code, ended.stdout.trim(), ended.stderr.trim()), (3, "some", "refused"));
    assert_eq!(meanwhile.as_deref().map(str::trim), Ok("meanwhile"));
    assert!(waited < Duration::from_secs(3), "the supervisor kept the daemon waiting {waited:?} while a command ran to its end");
}
