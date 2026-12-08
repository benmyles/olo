//! Who may use which of the daemon's sockets, now that no sandbox keeps a process from
//! reaching one: a real daemon on a state of its own, real runs, and `oa` in them. The
//! daemon's own socket, the people's, refuses a process of an agent's in words (one that
//! cleared its environment, one in a session of its own), and answers a person's terminal and
//! a plain shell of the account. A run's own socket answers only that agent's processes, its
//! jobs' among them, and so does its SSH agent: another agent's is refused. All still so after
//! the daemon hands itself to its next build.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use olo_armada_proto::{AgentManifest, AuthLevel, CallerContext, CliKind, Request, RpcEnvelope, RpcReply, UserIdentity};

struct Daemon {
    child: Child,
    dir: PathBuf,
    home: PathBuf,
    sock: PathBuf,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Daemon {
    /// A daemon whose state is where the account's would be in `HOME` (so that an `oa` that
    /// lost its socket finds the people's there), with `bin/oa` on its agents' PATH; its state
    /// folder made open to all before it starts where `open_state`.
    fn start(name: &str, open_state: bool) -> Daemon {
        use std::os::unix::fs::PermissionsExt as _;
        use std::os::unix::fs::DirBuilderExt as _;
        let dir = PathBuf::from(format!("/var/tmp/olo-armadad-whose-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let home = dir.join("home");
        let state = home.join(".local/state/olo-armada");
        let runtime = dir.join("rt");
        for d in [&state, &runtime, &dir.join("bin")] {
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(d).unwrap();
        }
        if open_state {
            std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_olo-armadad"), dir.join("bin/oa")).unwrap();
        let sock = state.join("armadad.sock");
        let child = Command::new(env!("CARGO_BIN_EXE_olo-armadad"))
            .arg("daemon")
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &home)
            .env("USER", "olo-test")
            .env("OLO_ARMADA_STATE_DIR", &state)
            .env("OLO_ARMADA_SOCK", &sock)
            .env("XDG_RUNTIME_DIR", &runtime)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut daemon = Daemon { child, dir, home, sock };
        daemon.answers();
        daemon
    }

    /// Waits till it answers on its socket.
    fn answers(&mut self) {
        let by = Instant::now() + Duration::from_secs(30);
        while self.ask(Request::DaemonStatus).is_none_or(|r| !r.ok) {
            assert!(Instant::now() < by, "the daemon never answered");
            assert!(self.child.try_wait().unwrap().is_none(), "the daemon ended");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// `request` asked on the people's socket, as `oa` asks it.
    fn ask(&self, request: Request) -> Option<RpcReply> {
        let user = UserIdentity { handle: "olo-test".into(), email: String::new(), display_name: "olo-test".into(), auth_level: AuthLevel::LocalPeer { uid: unsafe { libc::getuid() } } };
        olo_armadad::server::unix_rpc(&self.sock, &RpcEnvelope { id: 1, caller: CallerContext { user: Some(user), ..Default::default() }, request }).ok()
    }

    /// A command agent `handle` of tree `t`, running `script`, started (a person's terminal,
    /// `terminal`, as the app opens one).
    fn run(&self, handle: &str, script: &str, terminal: bool) {
        let mut m = AgentManifest::minimal("t", handle, CliKind::Command, self.dir.to_str().unwrap());
        m.flags = vec!["/bin/sh".into(), "-c".into(), script.into()];
        m.env.insert("PATH".into(), format!("{}:/usr/bin:/bin", self.dir.join("bin").display()));
        if terminal {
            m.role = Some(olo_armada_proto::TERMINAL_ROLE.into());
        }
        let made = self.ask(Request::AgentUpsert { manifest: m, start_now: true }).expect("the daemon answers");
        assert!(made.ok, "{handle} didn't start: {:?}", made.error);
    }

    /// What a run wrote to `name` in the test's folder, once it has.
    fn said(&self, name: &str) -> String {
        let file = self.dir.join(name);
        let by = Instant::now() + Duration::from_secs(30);
        loop {
            if let Ok(text) = std::fs::read_to_string(&file)
                && text.contains("exit=")
            {
                return text;
            }
            assert!(Instant::now() < by, "{name} was never written");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// `oa ARGS` as a run's script asks it, what it said and its exit put in `DIR/NAME`.
fn oa_into(dir: &Path, name: &str, args: &str) -> String {
    format!("oa {args} > {d}/{name} 2>&1; echo \"exit=$?\" >> {d}/{name}", d = dir.display())
}

#[test]
fn each_socket_answers_only_its_own() {
    let mut daemon = Daemon::start("sockets", false);
    let d = daemon.dir.clone();
    let cleared = |name: &str| format!("env -i HOME=\"$HOME\" PATH=\"$PATH\" sh -c '{}'", oa_into(&d, name, "list"));
    // Agent b says where its own sockets are, and waits.
    daemon.run("b", &format!("echo \"$SSH_AUTH_SOCK\" > {d}/b.keys; echo \"$OLO_ARMADA_SOCK\" > {d}/b.sock; sleep 600", d = d.display()), false);
    // Agent a, a round each time it is told to go: the people's socket asked with its
    // environment cleared, and from a session of its own; b's socket, and its own; and its
    // own from a job of its.
    let round = |r: u32| {
        [
            format!("while [ ! -e {d}/go-{r} ]; do sleep 0.1; done", d = d.display()),
            cleared(&format!("a-cleared-{r}")),
            format!("setsid -f sh -c {}", shell_quoted(&cleared(&format!("a-setsid-{r}")))),
            format!("OLO_ARMADA_SOCK=$(cat {d}/b.sock) {}", oa_into(&d, &format!("a-on-b-{r}"), "whoami"), d = d.display()),
            oa_into(&d, &format!("a-own-{r}"), "whoami"),
            // (And b's SSH agent, a person's terminal's, and its own.)
            format!("SSH_AUTH_SOCK=$(cat {d}/b.keys) ssh-add -l > {d}/a-keys-on-b-{r} 2>&1; echo \"exit=$?\" >> {d}/a-keys-on-b-{r}", d = d.display()),
            format!("SSH_AUTH_SOCK=$(cat {d}/term.keys) ssh-add -l > {d}/a-keys-on-term-{r} 2>&1; echo \"exit=$?\" >> {d}/a-keys-on-term-{r}", d = d.display()),
            format!("ssh-add -l > {d}/a-keys-own-{r} 2>&1; echo \"exit=$?\" >> {d}/a-keys-own-{r}", d = d.display()),
            // (A job is given none of its agent's sockets: its own is named to it here.)
            format!("oa job run t check-{r} -- env OLO_ARMADA_SOCK=\"$OLO_ARMADA_SOCK\" sh -c {} > /dev/null", shell_quoted(&oa_into(&d, &format!("a-job-{r}"), "whoami"))),
        ]
        .join("; ")
    };
    daemon.run("a", &format!("while [ ! -e {d}/b.sock ] || [ ! -e {d}/term.keys ]; do sleep 0.1; done; {}; {}; sleep 600", round(1), round(2), d = d.display()), false);
    // A person's terminal, a round each time too: the people's socket, its environment
    // cleared; and its own SSH agent (no desktop is there to ask: it lists none).
    let term_round = |r: u32| {
        format!(
            "while [ ! -e {d}/go-{r} ]; do sleep 0.1; done; {}; ssh-add -l > {d}/term-keys-own-{r} 2>&1; echo \"exit=$?\" >> {d}/term-keys-own-{r}",
            cleared(&format!("term-{r}")),
            d = d.display()
        )
    };
    daemon.run("term", &format!("echo \"$SSH_AUTH_SOCK\" > {d}/term.keys; {}; {}; sleep 600", term_round(1), term_round(2), d = d.display()), true);

    let check = |daemon: &Daemon, r: u32| {
        std::fs::write(daemon.dir.join(format!("go-{r}")), "").unwrap();
        let refused_people = "the people’s";
        for name in [format!("a-cleared-{r}"), format!("a-setsid-{r}")] {
            let said = daemon.said(&name);
            assert!(said.contains(refused_people) && said.contains("`t/a`’s") && !said.contains("exit=0"), "round {r}: an agent's process asked the people's socket ({name}):\n{said}");
        }
        let said = daemon.said(&format!("a-on-b-{r}"));
        assert!(said.contains("`t/b`’s own socket") && said.contains("`t/a`’s") && !said.contains("exit=0"), "round {r}: agent a used b's socket:\n{said}");
        let said = daemon.said(&format!("a-own-{r}"));
        assert!(said.contains("exit=0"), "round {r}: agent a's own socket refused it:\n{said}");
        // (An SSH agent can't say why: ssh says it refused, and the daemon's log says why.)
        let said = daemon.said(&format!("a-keys-on-b-{r}"));
        assert!(said.contains("refused"), "round {r}: agent a used b's SSH agent:\n{said}");
        let said = daemon.said(&format!("a-keys-own-{r}"));
        assert!(!said.contains("refused") && said.contains("no identities"), "round {r}: agent a's own SSH agent refused it:\n{said}");
        let said = daemon.said(&format!("a-keys-on-term-{r}"));
        assert!(said.contains("refused"), "round {r}: agent a used a person's terminal's SSH agent:\n{said}");
        let said = daemon.said(&format!("term-keys-own-{r}"));
        assert!(!said.contains("refused") && said.contains("no identities"), "round {r}: a person's terminal's own SSH agent refused it:\n{said}");
        let said = daemon.said(&format!("a-job-{r}"));
        assert!(said.contains("exit=0"), "round {r}: a job of a's was refused on a's socket:\n{said}");
        let said = daemon.said(&format!("term-{r}"));
        assert!(said.contains("exit=0"), "round {r}: a person's terminal was refused the people's socket:\n{said}");
        // (And a plain shell of the account's: this test's own.)
        let out = Command::new(daemon.dir.join("bin/oa")).arg("list").env_clear().env("HOME", &daemon.home).env("PATH", "/usr/bin:/bin").output().unwrap();
        assert!(out.status.success(), "round {r}: a shell of the account's was refused: {}", String::from_utf8_lossy(&out.stderr));
    };
    check(&daemon, 1);
    // Handed to its next build (as an update in place does), the same.
    // SAFETY: a signal to the daemon this test started.
    unsafe { libc::kill(daemon.child.id() as i32, libc::SIGURG) };
    std::thread::sleep(Duration::from_millis(500));
    daemon.answers();
    check(&daemon, 2);
}

/// Choosing the conversation an agent resumes, reading the first words of each, and importing
/// one are a person's alone (ARMADA-HOST-20): asked by an agent on its own socket, the tree's
/// lead (a harness's agent: a plain program leads no tree) as much as any other, each is
/// refused.
#[test]
fn an_agent_is_refused_a_persons_conversation_verbs() {
    use std::os::unix::fs::PermissionsExt as _;
    let daemon = Daemon::start("verbs", false);
    let d = daemon.dir.clone();
    let verbs = |who: &str| {
        [
            format!("PATH={}:$PATH", d.join("bin").display()),
            oa_into(&d, &format!("{who}-use"), "session use t b --fresh"),
            oa_into(&d, &format!("{who}-list"), "session list t b"),
            oa_into(&d, &format!("{who}-import"), &format!("session import t b --cli claude --from-home {h} --id 0a0a0a0a-0000-4000-8000-000000000001 --cwd {h}", h = daemon.home.display())),
        ]
        .join("; ")
    };
    // (The lead's Claude Code: a fake where the daemon looks for it, asking the verbs.)
    let fake = daemon.home.join(".local/bin/claude");
    std::fs::create_dir_all(fake.parent().unwrap()).unwrap();
    std::fs::write(&fake, format!("#!/bin/sh\n{}; exec sleep 600\n", verbs("lead"))).unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut lead = AgentManifest::minimal("t", "lead", CliKind::Claude, d.to_str().unwrap());
    lead.role = Some("lead".into());
    lead.policy.allow_token_pool = false;
    let made = daemon.ask(Request::AgentUpsert { manifest: lead, start_now: true }).expect("the daemon answers");
    assert!(made.ok, "the lead didn't start: {:?}", made.error);
    daemon.run("b", &format!("{}; sleep 600", verbs("b")), false);
    for who in ["lead", "b"] {
        for verb in ["use", "list", "import"] {
            let said = daemon.said(&format!("{who}-{verb}"));
            assert!(said.contains("is an agent, and this is a person’s to do") && !said.contains("exit=0"), "{who}'s `oa session {verb}` wasn't refused:\n{said}");
        }
    }
    // (It is the tree's lead: made the tree, and a harness's.)
    let Some(olo_armada_proto::ResponseData::TreeManifest(tree)) = daemon.ask(Request::TreeGet { tree_id: "t".into() }).and_then(|r| r.data) else { panic!("no tree") };
    assert_eq!(tree.owner_role_handle.as_deref(), Some("lead"), "the lead isn't the tree's");
}

/// Another account is kept out by the folders' modes, as before there was no sandbox: the
/// state folder (the people's socket is in it), the socket, and every folder from a run's own
/// sockets up to the folder of all agents' are the account's alone, a state folder made open
/// before the daemon's start included. (The daemon also refuses a peer of another account's;
/// no second account is there to try it as.)
#[test]
fn another_account_is_kept_out_by_the_folders_modes() {
    use std::os::unix::fs::PermissionsExt as _;
    let daemon = Daemon::start("modes", true);
    let d = daemon.dir.clone();
    daemon.run("a", &format!("echo \"$OLO_ARMADA_SOCK\" > {d}/a.sock; sleep 600", d = d.display()), false);
    let file = d.join("a.sock");
    let by = Instant::now() + Duration::from_secs(30);
    while std::fs::read_to_string(&file).map_or(true, |t| t.trim().is_empty()) {
        assert!(Instant::now() < by, "the run never said its socket");
        std::thread::sleep(Duration::from_millis(50));
    }
    let run_sock = PathBuf::from(std::fs::read_to_string(&file).unwrap().trim());
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let state = daemon.sock.parent().unwrap().to_path_buf();
    assert_eq!((mode(&state), mode(&daemon.sock)), (0o700, 0o600), "the state folder or the people's socket is open to another account");
    assert_eq!(mode(&state.join("armada.db")) & 0o077, 0, "the database is open to another account");
    // (`ROOT/e/NAME/d.sock`: NAME, e and ROOT.)
    for folder in run_sock.ancestors().skip(1).take(3) {
        assert_eq!(mode(folder) & 0o077, 0, "{} is open to another account", folder.display());
    }
    assert_eq!(mode(&run_sock) & 0o077, 0, "a run's socket is open to another account");
}

/// `text` as one word for `sh`.
fn shell_quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// `oa` in a process of an agent's whose own socket is gone from its environment says so,
/// and asks no socket: not the people's, which it found before, nor any. With a state folder
/// named (a scratch daemon's), it asks that one's.
#[test]
fn an_agents_oa_that_lost_its_socket_asks_none() {
    use std::os::unix::fs::DirBuilderExt as _;
    let dir = PathBuf::from(format!("/var/tmp/olo-armadad-whose-{}-oa", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (home, named) = (dir.join("home"), dir.join("named"));
    let people = home.join(".local/state/olo-armada");
    for d in [&people, &named, &dir.join("bin")] {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(d).unwrap();
    }
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_olo-armadad"), dir.join("bin/oa")).unwrap();
    let listening = |at: &Path| {
        let l = std::os::unix::net::UnixListener::bind(at.join("armadad.sock")).unwrap();
        l.set_nonblocking(true).unwrap();
        l
    };
    let (theirs, scratch) = (listening(&people), listening(&named));
    let oa = |state: Option<&Path>| {
        let mut cmd = Command::new(dir.join("bin/oa"));
        cmd.arg("list").env_clear().env("HOME", &home).env("PATH", "/usr/bin:/bin").env("OLO_ARMADA_AGENT", "a").env("OLO_ARMADA_TREE", "t");
        if let Some(state) = state {
            cmd.env("OLO_ARMADA_STATE_DIR", state);
        }
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap()
    };
    let lost = oa(None).wait_with_output().unwrap();
    let asked_people = theirs.accept().is_ok();
    // (Named: it asks, and waits for an answer, which never comes: ended once asked.)
    let mut named_oa = oa(Some(&named));
    let by = Instant::now() + Duration::from_secs(10);
    let asked_named = loop {
        if scratch.accept().is_ok() {
            break true;
        }
        if Instant::now() > by {
            break false;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let _ = named_oa.kill();
    let _ = named_oa.wait();
    let _ = std::fs::remove_dir_all(&dir);
    let said = String::from_utf8_lossy(&lost.stderr);
    assert_eq!(lost.status.code(), Some(2), "{said}");
    assert!(said.contains("agent `t/a`") && said.contains("OLO_ARMADA_SOCK"), "it didn't say why: {said}");
    assert!(!asked_people, "an agent's oa that lost its socket asked the people's");
    assert!(asked_named, "an oa given a state folder didn't ask its socket");
}
