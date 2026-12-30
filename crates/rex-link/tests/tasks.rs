//! The task board of a Rex session (`olo task`), tried as agents and the
//! Olo desktop use it: a Rex server of the test's own with two sessions,
//! the helper as built, and commands typed into real panes, since the
//! service decides whose board a command is for by the pane its process
//! runs in.

use std::io::{BufRead as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const HELPER: &str = env!("CARGO_BIN_EXE_olo-rex-link");
const REX: &str = "/usr/bin/rex";
const STAND_IN: &str = include_str!("stand-in.sh");
const OLO: &str = include_str!("../../../apps/rex/src/bridge_olo.sh");

/// What a wait for an event ends at: never how long anything may take.
const HANG: Duration = Duration::from_secs(75);

/// A tab of one pane.
#[derive(Clone)]
struct Pane {
    session: String,
    window: String,
    block: String,
}

struct Rig {
    dir: PathBuf,
    sock: PathBuf,
    server: Child,
    /// A tab in each of the two sessions.
    one: Pane,
    two: Pane,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let pid = self.ping()["pid"].as_i64();
        let _ = self.helper().args(["agent", "retire"]).output();
        let _ = self.server.kill();
        let _ = self.server.wait();
        // (Gone before its folder is, or its last write would make the folder anew.)
        let until = Instant::now() + Duration::from_secs(5);
        while pid.is_some_and(|pid| Path::new(&format!("/proc/{pid}/stat")).exists()) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(15));
        }
        if std::env::var_os("OLO_AGENTS_TEST_KEEP").is_none() {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

/// A command begun in a pane: its output and status, in files.
struct Ran(PathBuf);

impl Rig {
    fn start(tag: &str) -> Option<Self> {
        if !Path::new(REX).is_file() {
            eprintln!("not tried: {REX} isn't installed");
            return None;
        }
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = PathBuf::from(format!("/var/tmp/olo-tasks-test-{}-{}-{tag}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&dir);
        for sub in ["home", "run", "st", "agents", "bin", "stage", "work"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        let sock = dir.join("rex.sock");
        let server = Self::serve(&dir, &sock);
        let nowhere = Pane { session: String::new(), window: String::new(), block: String::new() };
        let mut rig = Self { dir, sock, server, one: nowhere.clone(), two: nowhere };
        let session = |label: &str| rig.rex("session.create", json!({ "label": label }))["session_id"].as_str().expect("a session").to_owned();
        let (one, two) = (session("one"), session("two"));
        (rig.one, rig.two) = (rig.tab(&one, "first tab"), rig.tab(&two, "other tab"));
        Some(rig)
    }

    /// The server, which brings back its sessions when it is started again.
    fn serve(dir: &Path, sock: &Path) -> Child {
        let _ = std::fs::remove_file(sock);
        let at = format!("unix://{}", sock.display());
        let mut server = Command::new(REX);
        server.args(["-S", &at, "server", "run", "--listen", &at, "--restore=true", "--state-dir"]).arg(dir.join("st")).current_dir(dir.join("work")).stdout(Stdio::null()).stderr(Stdio::null());
        Self::scratch_env(dir, sock, &mut server);
        let server = server.spawn().expect("the scratch Rex server");
        let until = Instant::now() + HANG;
        while !sock.exists() {
            assert!(Instant::now() < until, "the scratch Rex server didn't begin to listen");
            std::thread::sleep(Duration::from_millis(20));
        }
        server
    }

    /// Nothing of the computer the test runs on, nor of the agent that may run it.
    fn scratch_env(dir: &Path, sock: &Path, cmd: &mut Command) {
        cmd.env("HOME", dir.join("home"))
            .env("SHELL", "/bin/sh")
            .env("XDG_RUNTIME_DIR", dir.join("run"))
            .env("XDG_STATE_HOME", dir.join("st"))
            .env("XDG_CONFIG_HOME", dir.join("st"))
            .env("REX_SERVER_SOCKET", sock)
            .env("OLO_REX_AGENTS_DIR", dir.join("agents"))
            .env_remove("REX_SESSION")
            .env_remove("REX_BLOCK")
            .env_remove("SSH_AUTH_SOCK");
        for (name, _) in std::env::vars_os() {
            if name.to_str().is_some_and(|n| n.starts_with("CLAUDE") || n.starts_with("CODEX") || n == "AI_AGENT") {
                cmd.env_remove(name);
            }
        }
    }

    fn rex_cmd(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(REX);
        cmd.args(["-S", &format!("unix://{}", self.sock.display())]).args(args);
        Self::scratch_env(&self.dir, &self.sock, &mut cmd);
        cmd
    }

    fn rex(&self, method: &str, payload: Value) -> Value {
        let until = Instant::now() + HANG;
        loop {
            let out = self.rex_cmd(&["api", "call", method, &payload.to_string()]).output().expect("rex api call");
            if out.status.success() {
                return serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
            }
            let said = String::from_utf8_lossy(&out.stderr).into_owned();
            assert!(said.contains("no Rex server is running") && Instant::now() < until, "rex api call {method}: {said}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn tab(&self, session: &str, label: &str) -> Pane {
        let made = self.rex(
            "session.new_window",
            json!({ "session_id": session, "window_label": label, "layout": { "block": { "flavor": "com.superlogical.terminal.shell", "options": { "size": { "columns": 110, "rows": 40 } } } } }),
        );
        Pane { session: session.to_owned(), window: made["window_id"].as_str().expect("a window").to_owned(), block: made["block_ids"][0].as_str().expect("a block").to_owned() }
    }

    /// The helper, run by the test itself: in no pane.
    fn helper(&self) -> Command {
        let mut cmd = Command::new(HELPER);
        cmd.current_dir(self.dir.join("work"));
        Self::scratch_env(&self.dir, &self.sock, &mut cmd);
        cmd
    }

    /// Begins a command in a pane, as its shell would run it, with `env` before it.
    fn begin(&self, pane: &Pane, env: &[(&str, &str)], line: &[&str]) -> Ran {
        static N: AtomicUsize = AtomicUsize::new(0);
        let at = self.dir.join("stage").join(format!("cmd{}", N.fetch_add(1, Ordering::Relaxed)));
        let quoted = |s: &str| format!("'{}'", s.replace('\'', r"'\''"));
        let file = |what: &str| format!("{}.{what}", at.display());
        let mut script = String::new();
        for (name, value) in env {
            script.push_str(&format!("export {name}={}\n", quoted(value)));
        }
        let line = line.iter().map(|a| quoted(a)).collect::<Vec<_>>().join(" ");
        script.push_str(&format!("{line} > {} 2> {} < /dev/null\necho $? > {}\nmv {} {}\n", file("out"), file("err"), file("tmp"), file("tmp"), file("code")));
        std::fs::write(file("sh"), script).unwrap();
        self.rex("com.superlogical.terminal.write", json!({ "session_id": pane.session, "block_id": pane.block, "args": { "data": format!("sh {} &\r", file("sh")) } }));
        Ran(at)
    }

    fn over(&self, ran: &Ran) -> bool {
        Path::new(&format!("{}.code", ran.0.display())).exists()
    }

    /// A command's status, output and errors, once it has ended.
    fn end(&self, ran: &Ran) -> (i32, String, String) {
        self.wait("a command in a pane to end", || self.over(ran));
        let read = |what: &str| std::fs::read_to_string(format!("{}.{what}", ran.0.display())).unwrap_or_default();
        (read("code").trim().parse().unwrap(), read("out"), read("err"))
    }

    /// `olo task ARGS` in a pane.
    fn task(&self, pane: &Pane, args: &[&str]) -> (i32, String, String) {
        self.end(&self.begin_task(pane, args))
    }

    fn begin_task(&self, pane: &Pane, args: &[&str]) -> Ran {
        self.begin(pane, &[], &[&[HELPER, "agent", "task"], args].concat())
    }

    /// `olo task ARGS` that must be done: what it printed.
    fn done(&self, pane: &Pane, args: &[&str]) -> String {
        let (code, out, err) = self.task(pane, args);
        assert_eq!(code, 0, "olo task {args:?}: {out}{err}\n{}", self.said());
        out
    }

    fn board(&self, pane: &Pane) -> Value {
        serde_json::from_str(&self.done(pane, &["list", "--json"])).unwrap()
    }

    /// A change of the person's, as the desktop sends it.
    fn person(&self, session: &str, change: Value) -> Value {
        self.desktop(json!({ "proto": 1, "op": "board", "obj": { "session_id": session, "change": change } }))
    }

    fn desktop(&self, request: Value) -> Value {
        let mut cmd = self.helper().args(["agent", "request"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        cmd.stdin.take().unwrap().write_all(request.to_string().as_bytes()).unwrap();
        serde_json::from_slice(&cmd.wait_with_output().unwrap().stdout).expect("an answer")
    }

    fn ping(&self) -> Value {
        self.helper().args(["agent", "ping"]).output().ok().and_then(|out| serde_json::from_slice(&out.stdout).ok()).unwrap_or(Value::Null)
    }

    /// The service's own folder, once it is there.
    fn kept(&self) -> PathBuf {
        std::fs::read_dir(self.dir.join("agents")).unwrap().flatten().map(|d| d.path()).find(|p| p.is_dir()).expect("the service's folder")
    }

    /// Ends the service with no word of warning.
    fn kill_service(&self) {
        let pid = self.ping()["pid"].as_i64().expect("a service") as i32;
        // SAFETY: the test's own service, named by its own answer.
        assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
        self.wait("the service to be gone", || std::fs::read_to_string(format!("/proc/{pid}/stat")).map_or(true, |s| s.contains(") Z ")));
    }

    fn said(&self) -> String {
        std::fs::read_dir(self.dir.join("agents")).into_iter().flatten().flatten().map(|d| std::fs::read_to_string(d.path().join("service.log")).unwrap_or_default()).collect()
    }

    fn wait(&self, what: &str, mut is: impl FnMut() -> bool) {
        let until = Instant::now() + HANG;
        while !is() {
            assert!(Instant::now() < until, "waited for {what}\n{}", self.said());
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn follow(&self, pane: Option<&Pane>, more: &[&str]) -> Followed {
        let mut cmd = self.helper();
        cmd.args(["agent", "follow"]).args(more).stdin(Stdio::piped()).stdout(Stdio::piped());
        if let Some(pane) = pane {
            cmd.env("REX_BLOCK", &pane.block);
        }
        let mut child = cmd.spawn().unwrap();
        let out = std::io::BufReader::new(child.stdout.take().unwrap());
        let (tx, lines) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in out.lines().map_while(Result::ok) {
                let Ok(line) = serde_json::from_str::<Value>(&line) else { continue };
                if tx.send(line).is_err() {
                    return;
                }
            }
        });
        Followed { child, lines }
    }

    /// A stand-in agent started under `pane`, listening.
    fn stand_in(&self, pane: &Pane, cli: &str, name: &str, more: &[&str]) -> Value {
        let file = self.dir.join("bin").join(cli);
        std::fs::write(&file, STAND_IN).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        self.fifo(name);
        let (stage, path, named) = (format!("STAND_IN_DIR={}", self.dir.join("stage").display()), format!("PATH={}:/usr/bin:/bin", self.dir.join("bin").display()), format!("STAND_IN_NAME={name}"));
        let out = self
            .helper()
            .env("REX_BLOCK", &pane.block)
            .args(["agent", "start", cli, "--model", "stand-in", "--effort", "none", "--name", name, "--json", "--env", &stage, "--env", &named, "--env", &path])
            .args(more)
            .output()
            .unwrap();
        assert!(out.status.success(), "start {name}: {}\n{}", String::from_utf8_lossy(&out.stderr), self.said());
        self.wait("the stand-in to listen", || self.dir.join(format!("stage/{name}.ready")).exists());
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn fifo(&self, name: &str) {
        assert!(Command::new("mkfifo").arg(self.dir.join(format!("stage/{name}.fifo"))).status().unwrap().success());
    }

    /// An agent typed into `pane`'s shell: a program named as Claude Code's
    /// is, which has a shell of its own run `line` and goes on after it.
    fn typed_agent(&self, pane: &Pane, name: &str, line: &str) -> TypedAgent {
        let file = self.dir.join("bin/claude");
        std::fs::write(&file, "#!/bin/sh\nsh -c \"$1\"\necho $? > \"$2.status\"\nread x < \"$2.fifo\"\n").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        self.fifo(name);
        let at = self.dir.join("stage").join(name);
        let ran = self.begin(pane, &[], &[&file.display().to_string(), line, &at.display().to_string()]);
        let status = at.with_extension("status");
        self.wait("the agent's command to end", || std::fs::read_to_string(&status).is_ok_and(|s| s.ends_with('\n')));
        assert_eq!(std::fs::read_to_string(&status).unwrap(), "0\n", "{line}");
        TypedAgent { ran, fifo: at.with_extension("fifo") }
    }

    fn end_agent(&self, agent: TypedAgent) {
        std::fs::write(&agent.fifo, "go\n").unwrap();
        self.end(&agent.ran);
    }

    /// Has a stand-in run a command in its own tab, as an agent runs one.
    fn stand_in_runs(&self, name: &str, line: &str) -> String {
        let ran = self.dir.join(format!("stage/{name}.ran"));
        let _ = std::fs::remove_file(&ran);
        std::fs::OpenOptions::new().write(true).open(self.dir.join(format!("stage/{name}.fifo"))).unwrap().write_all(format!("run {line}; echo status=$?\n").as_bytes()).unwrap();
        self.wait("the stand-in's command to end", || ran.exists());
        std::fs::read_to_string(self.dir.join(format!("stage/{name}.out"))).unwrap()
    }
}

struct TypedAgent {
    ran: Ran,
    fifo: PathBuf,
}

/// What `agent follow` is told.
struct Followed {
    child: Child,
    lines: std::sync::mpsc::Receiver<Value>,
}

impl Followed {
    fn next(&self) -> Value {
        self.lines.recv_timeout(HANG).expect("a line")
    }

    /// The next line of boards, passing over the agents' own.
    fn board(&self) -> Value {
        loop {
            let line = self.next();
            if line["t"].as_str().is_some_and(|t| t.starts_with("board")) {
                return line;
            }
        }
    }
}

impl Drop for Followed {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

const FEATURE: &[&str] = &["add", "Task board", "--step", "Brainstorm", "--sign-off-step", "Review spec", "--step", "Development", "--supervise-step", "Deploy"];

// ---- Whose board ----

#[ignore = "live: olo task, a real server and helper processes"]
#[test]
fn two_sessions_keep_apart() {
    let Some(rig) = Rig::start("apart") else { return };
    assert_eq!(rig.done(&rig.one, &["list"]), "No tasks in this session.\n");
    assert_eq!(rig.done(&rig.one, FEATURE), "1\n1.1\n1.2\n1.3\n1.4\n");
    rig.done(&rig.one, &["start", "1.1"]);
    assert_eq!(rig.done(&rig.two, &["list"]), "No tasks in this session.\n");
    assert_eq!(rig.task(&rig.two, &["done", "1.1"]).0, 1);
    // (Another tab of the session has the same board, and is told who is on what.)
    let beside = rig.tab(&rig.one.session, "beside");
    assert_eq!(
        rig.done(&beside, &["list"]),
        "1    in progress   Task board  (0/4)\n1.1  in progress   Brainstorm  first tab\n1.2  to do         Review spec  [sign-off]\n1.3  to do         Development\n1.4  to do         Deploy  [supervise]\n"
    );
    let (code, _, err) = rig.task(&beside, &["start", "1.1"]);
    assert!(code == 1 && err.contains("first tab"), "{code}: {err}");
    assert_eq!(rig.done(&beside, &["next"]), "1.2  to do         Review spec  [sign-off]\n");
    let (code, _, err) = rig.task(&beside, &["done", "1.1"]);
    assert!(code == 1 && err.contains("claimed by first tab") && err.contains("--take"), "{code}: {err}");
    assert_eq!(rig.done(&beside, &["done", "1.1", "--take"]), "1.1  done          Brainstorm\n");
    // (What is wrong with a command is said before anything is asked, and does nothing.)
    for wrong in [&["add"][..], &["add", "two", "words"], &["done", "first"], &["mark", "1.3", "red"], &["add", "x", "--sign-off", "--supervise"], &["frob"], &[]] {
        assert_eq!(rig.task(&beside, wrong).0, 2, "{wrong:?}");
    }
    assert_eq!(rig.board(&beside)["tasks"].as_array().unwrap().len(), 1);
    // (A shell in no pane has no board.)
    let out = rig.helper().args(["agent", "task", "list"]).output().unwrap();
    assert!(out.status.code() == Some(1) && String::from_utf8_lossy(&out.stderr).contains("Run this in a Rex pane"), "{out:?}");
}

#[ignore = "live: olo task, a real server and helper processes"]
#[test]
fn a_pane_named_by_mistake_is_refused() {
    let Some(rig) = Rig::start("mistaken") else { return };
    rig.done(&rig.two, &["add", "Theirs"]);
    for args in [&["add", "Mine"][..], &["done", "1"], &["list"]] {
        let (code, out, err) = rig.end(&rig.begin(&rig.one, &[("REX_BLOCK", &rig.two.block)], &[&[HELPER, "agent", "task"], args].concat()));
        assert!(code == 1 && out.is_empty() && err.contains("can't be placed"), "{args:?}: {code} {out} {err}");
    }
    assert_eq!(rig.done(&rig.two, &["list"]), "1  to do         Theirs\n");
    assert_eq!(rig.done(&rig.one, &["list"]), "No tasks in this session.\n");
    // (In the host's only session there is no other to mistake it for: a shell kept by tmux, say.)
    assert!(rig.rex_cmd(&["kill", &rig.one.session]).output().unwrap().status.success());
    rig.wait("the session to be gone", || rig.helper().env("REX_BLOCK", &rig.two.block).args(["agent", "task", "list"]).output().unwrap().status.success());
}

#[ignore = "live: olo task, a real server and helper processes"]
#[test]
fn a_codex_childs_command_finds_its_session() {
    const THREAD: &str = "0199f0aa-1111-7222-8333-444455556666";
    let Some(rig) = Rig::start("codex") else { return };
    rig.stand_in(&rig.two, "codex", "worker", &["--resume", THREAD]);
    // (Codex runs every window's commands in one server of its own: outside any pane, with the first window's `REX_BLOCK`.)
    let run = |args: &[&str]| rig.helper().env("CODEX_THREAD_ID", THREAD).env("REX_BLOCK", &rig.one.block).args(["agent", "task"]).args(args).output().unwrap();
    let added = run(&["add", "From Codex"]);
    assert!(added.status.success(), "{added:?}\n{}", rig.said());
    assert!(run(&["start", "1"]).status.success());
    assert_eq!(rig.done(&rig.two, &["list"]), "1  in progress   From Codex  worker\n");
    assert_eq!(rig.done(&rig.one, &["list"]), "No tasks in this session.\n");
    // (What an agent's own commands do is its tab's, whatever pane they name.)
    let said = rig.stand_in_runs("worker", &format!("REX_BLOCK={} {HELPER} agent task done 1", rig.one.block));
    assert!(said.contains("status=0"), "{said}");
}

/// Codex's server is a process of the window that came first, so that
/// window's pane is above the commands of every other session's Codex.
#[ignore = "live: olo task, a real server and helper processes"]
#[test]
fn codexs_server_under_another_sessions_pane_changes_nothing_there() {
    const THREAD: &str = "0199f0aa-1111-7222-8333-444455556666";
    let Some(rig) = Rig::start("codex-server") else { return };
    rig.stand_in(&rig.two, "codex", "worker", &["--resume", THREAD]);
    rig.done(&rig.one, &["add", "Of session one"]);
    let server = rig.dir.join("server/codex");
    std::fs::create_dir_all(server.parent().unwrap()).unwrap();
    std::fs::write(&server, format!("#!/bin/sh\n{HELPER} agent task add 'From session two'\n:\n")).unwrap();
    std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).unwrap();
    let run = |thread: &str| rig.end(&rig.begin(&rig.one, &[("CODEX_THREAD_ID", thread)], &[&server.display().to_string(), "app-server", "--listen", "unix://"]));
    run(THREAD);
    // (A Codex the service doesn't know can't be placed: refused.)
    run("0199f0aa-0000-7222-8333-444455556666");
    assert_eq!(rig.done(&rig.one, &["list"]), "1  to do         Of session one\n");
    assert_eq!(rig.done(&rig.two, &["list"]), "1  to do         From session two\n");
}

/// A lead ticks and tidies for the agents it started, and nobody else does.
#[ignore = "live: olo task, a real server and helper processes"]
#[test]
fn a_lead_changes_its_childs_steps() {
    let Some(rig) = Rig::start("lead") else { return };
    rig.done(&rig.one, FEATURE);
    let beside = rig.tab(&rig.one.session, "beside");
    rig.stand_in(&rig.one, "claude", "worker", &[]);
    let child = |args: &str| rig.stand_in_runs("worker", &format!("{HELPER} agent task {args}"));
    assert!(child("start 1.1").contains("status=0"));
    assert!(child("start 1.3").contains("status=0"));
    rig.done(&rig.one, &["start", "1.4"]);
    for args in [&["done", "1.1"][..], &["edit", "1.1", "Mine now"], &["remove", "1.1"]] {
        let (code, _, err) = rig.task(&beside, args);
        assert!(code == 1 && err.contains("claimed by worker"), "{args:?}: {code}: {err}");
    }
    rig.done(&rig.one, &["edit", "1.1", "Brainstorm, all of it"]);
    rig.done(&rig.one, &["done", "1.1"]);
    // (Not the other way about: the child leaves the lead's alone.)
    let said = child("done 1.4");
    assert!(said.contains("status=1") && said.contains("claimed by first tab"), "{said}");
    // (Nor does the lead take up what its child is on without saying so.)
    assert_eq!(rig.task(&rig.one, &["start", "1.3"]).0, 1);
    rig.done(&rig.one, &["done", "1.3"]);
}

#[ignore = "live: olo task, a real server and helper processes"]
#[test]
fn a_minder_reads_and_changes_nothing() {
    let Some(rig) = Rig::start("minder") else { return };
    rig.done(&rig.one, &["add", "Watched"]);
    rig.fifo("m");
    rig.stand_in(&rig.one, "claude", "worker", &["--minder", "claude:stand-in-big:max", "--rules-text", "Approve nothing.", "--minder-env", "STAND_IN_NAME=m"]);
    rig.wait("the minder to listen", || rig.dir.join("stage/m.ready").exists());
    let env = format!("env REX_SERVER_SOCKET={} OLO_REX_AGENTS_DIR={} HOME={}", rig.sock.display(), rig.dir.join("agents").display(), rig.dir.join("home").display());
    let listed = rig.stand_in_runs("m", &format!("{env} {HELPER} agent task list"));
    assert!(listed.contains("Watched") && listed.contains("status=0"), "{listed}");
    let done = rig.stand_in_runs("m", &format!("{env} {HELPER} agent task done 1"));
    assert!(!done.contains("status=0"), "{done}");
    assert_eq!(rig.done(&rig.one, &["list"]), "1  to do         Watched\n");
}

// ---- Keeping it ----

#[ignore = "live: olo task, a real server and helper processes"]
#[test]
fn two_tabs_start_one_step_at_once() {
    let Some(rig) = Rig::start("at-once") else { return };
    rig.done(&rig.one, &["add", "Only one of us"]);
    let beside = rig.tab(&rig.one.session, "beside");
    // (Each stands at a gate of its own; with both there, both are opened.)
    let both = [(&rig.one, "gate1"), (&beside, "gate2")].map(|(pane, gate)| {
        rig.fifo(gate);
        let gate = rig.dir.join(format!("stage/{gate}.fifo"));
        let ran = rig.begin(pane, &[], &["sh", "-c", &format!("read x < {}; exec {HELPER} agent task start 1", gate.display())]);
        (ran, std::fs::OpenOptions::new().write(true).open(&gate).unwrap())
    });
    let both = both.map(|(ran, mut gate)| {
        gate.write_all(b"go\n").unwrap();
        ran
    });
    let ended = both.map(|ran| rig.end(&ran));
    assert_eq!(ended.iter().filter(|(code, ..)| *code == 0).count(), 1, "{ended:?}");
    let has = if ended[0].0 == 0 { &rig.one } else { &beside };
    assert_eq!(rig.board(&rig.one)["tasks"][0]["claim"]["window_id"], json!(has.window));
}

#[ignore = "live: olo task, a real server and helper processes"]
#[test]
fn a_removed_step_is_said() {
    let Some(rig) = Rig::start("removed") else { return };
    rig.done(&rig.one, FEATURE);
    rig.done(&rig.one, &["start", "1.3"]);
    assert_eq!(rig.person(&rig.one.session, json!({ "do": "remove", "id": "1.3" }))["ok"], json!(true));
    let (code, _, err) = rig.task(&rig.one, &["done", "1.3"]);
    assert_eq!((code, err.as_str()), (1, "olo task: There is no step 1.3 on this board; it may have been removed.\n"));
}

#[ignore = "live: olo task, a real server and helper processes"]
#[test]
fn a_change_is_there_after_the_service_is_killed() {
    let Some(rig) = Rig::start("killed") else { return };
    rig.done(&rig.one, FEATURE);
    rig.kill_service();
    assert_eq!(rig.board(&rig.one)["tasks"][0]["steps"].as_array().unwrap().len(), 4);
}

#[ignore = "live: olo task, a real server and helper processes"]
#[test]
fn a_change_that_cant_be_saved_isnt_made() {
    let Some(rig) = Rig::start("unsaved") else { return };
    rig.done(&rig.one, &["add", "Kept"]);
    let follow = rig.follow(None, &["--tasks"]);
    assert_eq!(follow.board()["boards"][0]["tasks"][0]["title"], "Kept");
    let file = rig.kept().join("tasks.json");
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    let (code, _, err) = rig.task(&rig.one, &["add", "Lost"]);
    assert!(code == 1 && err.contains("couldn't be saved"), "{code}: {err}");
    std::fs::remove_dir(&file).unwrap();
    assert_eq!(rig.done(&rig.one, &["list"]), "1  to do         Kept\n");
    // (Nor was it told to anyone: the next thing told is the next change made.)
    rig.done(&rig.one, &["add", "After"]);
    let told = follow.board();
    assert_eq!(told["board"]["tasks"].as_array().unwrap().iter().map(|t| t["title"].clone()).collect::<Vec<_>>(), ["Kept", "After"], "{told}");
}

#[ignore = "live: olo task, a real server and helper processes"]
#[test]
fn an_unreadable_file_is_set_aside() {
    let Some(rig) = Rig::start("unread") else { return };
    rig.done(&rig.one, &["add", "Before"]);
    let file = rig.kept().join("tasks.json");
    let aside = || -> Vec<String> {
        let mut all: Vec<String> = std::fs::read_dir(rig.kept())
            .unwrap()
            .flatten()
            .filter(|f| f.file_name().to_string_lossy().starts_with("tasks.json.unread-"))
            .map(|f| std::fs::read_to_string(f.path()).unwrap())
            .collect();
        all.sort();
        all
    };
    // (Nonsense; and a later Olo's format, which may hold what this build would lose.)
    let later = json!({ "format": 2, "boards": "somewhere else" }).to_string();
    let mut kept = Vec::new();
    for text in ["{\"format\": 1, \"boa", &later] {
        rig.kill_service();
        std::fs::write(&file, text).unwrap();
        assert_eq!(rig.done(&rig.one, &["list"]), "No tasks in this session.\n");
        rig.done(&rig.one, &["add", "Again"]);
        kept.push(text.to_owned());
        kept.sort();
        assert_eq!(aside(), kept);
    }
}

#[ignore = "live: olo task, a real server and helper processes"]
#[test]
fn the_olo_script_passes_task_on() {
    let Some(rig) = Rig::start("script") else { return };
    let olo = rig.dir.join("bin/olo");
    std::fs::write(&olo, OLO).unwrap();
    let olo = olo.display().to_string();
    assert_eq!(rig.end(&rig.begin(&rig.one, &[("OLO_REX_LINK", HELPER)], &["sh", &olo, "task", "add", "It's $HOME"])).1, "1\n");
    assert_eq!(rig.end(&rig.begin(&rig.one, &[("OLO_REX_LINK", HELPER)], &["sh", &olo, "task", "list"])).1, "1  to do         It's $HOME\n");
    // (A helper from before it knew tasks.)
    let old = rig.dir.join("bin/old-link");
    std::fs::write(&old, "#!/bin/sh\necho 'olo agent: unknown command `task`' >&2\nexit 2\n").unwrap();
    std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (code, _, err) = rig.end(&rig.begin(&rig.one, &[("OLO_REX_LINK", &old.display().to_string())], &["sh", &olo, "task", "list"]));
    assert!(code == 69 && err.contains("this host's Olo helper has no tasks yet"), "{code}: {err}");
}

// ---- The person's answer ----

#[ignore = "live: olo task, a real server and helper processes"]
#[test]
fn an_answer_ends_the_wait() {
    let Some(rig) = Rig::start("answer") else { return };
    rig.done(&rig.one, FEATURE);
    let (code, _, err) = rig.task(&rig.one, &["wait", "1.2"]);
    assert!(code == 1 && err.contains("olo task ask 1.2"), "{code}: {err}");
    rig.done(&rig.one, &["start", "1.2"]);
    assert_eq!(rig.done(&rig.one, &["ask", "1.2", "--note", "Read docs/spec.md"]), "1.2  needs person  Review spec  [sign-off]  first tab\n");
    assert_eq!(rig.task(&rig.one, &["wait", "1.2", "--timeout", "0"]).0, 124);
    let follow = rig.follow(None, &["--tasks"]);
    follow.board();

    // Sent back: its note, the step in progress, its claim kept.
    let waits = rig.begin_task(&rig.one, &["wait", "1.2"]);
    let session = rig.one.session.clone();
    assert_eq!(rig.person(&session, json!({ "do": "send_back", "id": "1.2", "note": "Say what a restart does.\nAnd a crash." }))["ok"], json!(true));
    let (code, out, _) = rig.end(&waits);
    assert_eq!((code, out.as_str()), (4, "Say what a restart does.\nAnd a crash.\n"));
    let step = rig.board(&rig.one)["tasks"][0]["steps"][1].clone();
    assert_eq!((&step["state"], &step["review"], &step["claim"]["window_id"]), (&json!("doing"), &json!("sent_back"), &json!(rig.one.window)), "{step}");
    assert!(rig.done(&rig.one, &["list"]).contains("1.2  sent back     Review spec  [sign-off]  first tab\n     Say what a restart does.\n     And a crash.\n"));

    // Asked again and approved. The first answer stands, and the wait hears that one.
    rig.done(&rig.one, &["ask", "1.2"]);
    let waits = rig.begin_task(&rig.one, &["wait", "1.2"]);
    assert_eq!(rig.person(&session, json!({ "do": "approve", "id": "1.2" }))["ok"], json!(true));
    let second = rig.person(&session, json!({ "do": "send_back", "id": "1.2", "note": "No" }));
    assert_eq!((&second["ok"], &second["data"]["refused"]), (&json!(false), &json!("This step has already been answered.")), "{second}");
    assert_eq!(rig.end(&waits).0, 0);
    assert_eq!(rig.task(&rig.one, &["wait", "1.2"]).0, 0, "answered before it was waited for");
    // (Sent back, asked, approved: the refused answer was told to nobody.)
    let told: Vec<Value> = (0..3).map(|_| follow.board()["board"]["tasks"][0]["steps"][1]["review"].clone()).collect();
    assert_eq!(told, ["sent_back", "asked", "approved"]);
}

#[ignore = "live: olo task, a real server and helper processes"]
#[test]
fn a_wait_ends_when_its_step_goes() {
    let Some(rig) = Rig::start("gone") else { return };
    rig.done(&rig.one, FEATURE);
    for (change, next) in [(json!({ "do": "mark", "id": "1.2", "mark": "none" }), true), (json!({ "do": "remove", "id": "1.2" }), false)] {
        rig.done(&rig.one, &["ask", "1.2"]);
        let waits = rig.begin_task(&rig.one, &["wait", "1.2"]);
        assert_eq!(rig.person(&rig.one.session, change)["ok"], json!(true));
        assert_eq!(rig.end(&waits).0, 5);
        if next {
            rig.done(&rig.one, &["mark", "1.2", "sign-off"]);
        }
    }
    // (Waited for only now: as gone as it was.)
    let (code, _, err) = rig.task(&rig.one, &["wait", "1.2"]);
    assert!(code == 5 && err.contains("may have been removed"), "{code}: {err}");
}

#[ignore = "live: olo task, a real server and helper processes"]
#[test]
fn a_wait_lives_through_a_handover() {
    let Some(rig) = Rig::start("handover") else { return };
    rig.done(&rig.one, &["add", "Deploy?", "--sign-off"]);
    rig.done(&rig.one, &["ask", "1"]);
    let before = rig.ping();
    let waits = rig.begin_task(&rig.one, &["wait", "1"]);
    rig.wait("the wait to reach the service", || rig.ping()["waits"].as_u64() == Some(1));
    assert!(rig.helper().args(["agent", "retire"]).status().unwrap().success());
    rig.wait("the wait to ask the next service", || rig.ping()["waits"].as_u64() == Some(1));
    assert_ne!(rig.ping()["pid"], before["pid"]);
    assert!(!rig.over(&waits));
    assert_eq!(rig.person(&rig.one.session, json!({ "do": "approve", "id": "1" }))["ok"], json!(true));
    assert_eq!(rig.end(&waits).0, 0);
}

#[ignore = "live: olo task, a real server and helper processes"]
#[test]
fn a_wait_and_a_follower_ask_nothing_at_rest() {
    let Some(rig) = Rig::start("rest") else { return };
    rig.done(&rig.one, &["add", "Deploy?", "--sign-off"]);
    rig.done(&rig.one, &["ask", "1"]);
    rig.done(&rig.two, &["add", "Elsewhere"]);
    let follow = rig.follow(None, &["--tasks"]);
    assert_eq!(follow.board()["t"], "boards");
    let waits = rig.begin_task(&rig.one, &["wait", "1"]);
    rig.wait("the wait to reach the service", || rig.ping()["waits"].as_u64() == Some(1));
    let before = rig.ping();
    for n in 0..10 {
        assert_eq!(rig.person(&rig.two.session, json!({ "do": "edit", "id": "1", "title": format!("Elsewhere {n}") }))["ok"], json!(true));
    }
    for n in 0..10 {
        assert_eq!(follow.board()["board"]["tasks"][0]["title"], json!(format!("Elsewhere {n}")));
    }
    let after = rig.ping();
    let rose = |what: &str| after[what].as_u64().unwrap() - before[what].as_u64().unwrap();
    // (The ten edits, and the second asking itself.)
    assert_eq!((rose("requests"), rose("boards_told"), rose("waits")), (11, 10, 0));
    assert!(!rig.over(&waits));
}

// ---- How long it lasts, and who is told ----

#[ignore = "live: olo task, a real server and helper processes"]
#[test]
fn a_board_lives_through_a_restart_of_rex() {
    let Some(mut rig) = Rig::start("restart") else { return };
    rig.done(&rig.one, FEATURE);
    let session = rig.one.session.clone();
    for how in ["told to stop", "killed"] {
        rig.done(&rig.one, &["start", "1.1"]);
        if how == "killed" {
            rig.server.kill().unwrap();
        } else {
            assert!(rig.rex_cmd(&["server", "stop"]).status().unwrap().success());
        }
        rig.server.wait().unwrap();
        rig.wait("the service to end with its server", || rig.ping().is_null());
        rig.server = Rig::serve(&rig.dir, &rig.sock);
        let follow = rig.follow(None, &["--tasks"]);
        let told = follow.board();
        assert_eq!((&told["boards"][0]["session_id"], told["boards"][0]["tasks"][0]["steps"].as_array().unwrap().len()), (&json!(session), 4), "{how}: {told}");
        assert_eq!(told["boards"][0]["unlisted_since_ms"], Value::Null, "{how}: {told}");
        assert_eq!(rig.person(&session, json!({ "do": "edit", "id": "1", "title": how }))["ok"], json!(true), "{how}");
        // (Its tab is back with a shell of its own, and nobody at work in it.)
        rig.wait("the step to be free", || rig.board(&rig.one)["tasks"][0]["steps"][0]["state"] == "todo");
    }
}

#[ignore = "live: olo task, a real server and helper processes"]
#[test]
fn a_closed_sessions_board_is_gone() {
    let Some(rig) = Rig::start("closed") else { return };
    rig.done(&rig.one, &["add", "Deploy?", "--sign-off"]);
    rig.done(&rig.one, &["ask", "1"]);
    let follow = rig.follow(None, &["--tasks"]);
    follow.board();
    assert!(rig.rex_cmd(&["kill", &rig.one.session]).output().unwrap().status.success());
    assert_eq!(follow.board(), json!({ "t": "board_gone", "session_id": rig.one.session }));
    assert!(!std::fs::read_to_string(rig.kept().join("tasks.json")).unwrap().contains(&rig.one.session));
    let refused = rig.person(&rig.one.session, json!({ "do": "add", "title": "Too late" }));
    assert_eq!(refused["ok"], json!(false), "{refused}");
}

#[ignore = "live: olo task, a real server and helper processes"]
#[test]
fn a_board_nobody_lists_goes_after_its_time() {
    let Some(rig) = Rig::start("unlisted") else { return };
    rig.done(&rig.one, &["add", "Left behind"]);
    rig.done(&rig.two, &["add", "Still here"]);
    rig.kill_service();
    assert!(rig.rex_cmd(&["kill", &rig.one.session]).output().unwrap().status.success());
    // (A day by default: marked, and kept.)
    let told = rig.follow(None, &["--tasks"]).board();
    let of = |told: &Value, session: &str| told["boards"].as_array().unwrap().iter().find(|b| b["session_id"] == session).cloned();
    assert!(of(&told, &rig.one.session).expect("kept")["unlisted_since_ms"].as_u64().is_some(), "{told}");
    assert_eq!(of(&told, &rig.two.session).expect("kept")["unlisted_since_ms"], Value::Null, "{told}");
    rig.kill_service();
    let out = rig.helper().env("OLO_REX_AGENTS_BOARD_KEPT_MS", "0").env("REX_BLOCK", &rig.two.block).args(["agent", "list"]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let told = rig.follow(None, &["--tasks"]).board();
    assert!(of(&told, &rig.one.session).is_none() && of(&told, &rig.two.session).is_some(), "{told}");
}

#[ignore = "live: olo task, a real server and helper processes"]
#[test]
fn a_closed_tab_lets_go_of_its_step() {
    let Some(rig) = Rig::start("let-go") else { return };
    rig.done(&rig.one, FEATURE);
    let [heard, unheard] = ["heard", "unheard"].map(|label| rig.tab(&rig.one.session, label));
    rig.done(&heard, &["start", "1.1"]);
    rig.done(&unheard, &["start", "1.3"]);
    let follow = rig.follow(None, &["--tasks"]);
    follow.board();
    rig.rex("session.close_window", json!({ "session_id": heard.session, "window_id": heard.window }));
    let steps = follow.board()["board"]["tasks"][0]["steps"].clone();
    assert_eq!((&steps[0]["state"], &steps[0]["claim"], &steps[2]["state"]), (&json!("todo"), &Value::Null, &json!("doing")), "{steps}");
    // (One that closes while no service runs is let go of by the next.)
    rig.kill_service();
    rig.rex("session.close_window", json!({ "session_id": unheard.session, "window_id": unheard.window }));
    assert_eq!(rig.board(&rig.one)["tasks"][0]["steps"][2]["state"], json!("todo"));
}

/// The agent in a tab ends and leaves its shell there: its step is free,
/// and not before.
#[ignore = "live: olo task, a real server and helper processes"]
#[test]
fn a_step_is_free_once_its_agent_has_gone() {
    let Some(rig) = Rig::start("ended") else { return };
    rig.done(&rig.one, FEATURE);
    let beside = rig.tab(&rig.one.session, "beside");
    let agent = rig.typed_agent(&rig.one, "typed", &format!("{HELPER} agent task start 1.1"));
    rig.stand_in(&rig.one, "claude", "worker", &[]);
    assert!(rig.stand_in_runs("worker", &format!("{HELPER} agent task start 1.3")).contains("status=0"));
    // (Typed by the person: the shell's, which goes on.)
    rig.done(&beside, &["start", "1.4"]);
    let states = |rig: &Rig| rig.board(&beside)["tasks"][0]["steps"].as_array().unwrap().iter().map(|s| s["state"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
    assert_eq!(states(&rig), ["doing", "todo", "doing", "doing"]);
    // (Nor does another service taking over drop a claim.)
    let before = rig.ping();
    assert!(rig.helper().args(["agent", "retire"]).status().unwrap().success());
    rig.wait("the next service", || rig.ping()["pid"] != before["pid"]);
    assert_eq!(states(&rig), ["doing", "todo", "doing", "doing"]);

    rig.end_agent(agent);
    assert_eq!(rig.done(&beside, &["next"]), "1.1  to do         Brainstorm\n");
    std::fs::OpenOptions::new().write(true).open(rig.dir.join("stage/worker.fifo")).unwrap().write_all(b"exit 0\n").unwrap();
    rig.wait("the child's step to be free", || states(&rig) == ["todo", "todo", "todo", "doing"]);
}

/// Whoever looks at a board sees an agent's end by itself: nobody reads or
/// changes the board here, before or after another service has taken over.
#[ignore = "live: olo task, a real server and helper processes"]
#[test]
fn a_follower_is_told_when_a_claims_agent_ends() {
    let Some(rig) = Rig::start("seen") else { return };
    let started = |follow: &Followed| std::iter::repeat_with(|| follow.board()).find(|told| told["board"]["tasks"][0]["steps"][0]["state"] == "doing").unwrap();
    // (What the service holds open for the ends it waits for.)
    let waits = || {
        let open = std::fs::read_dir(format!("/proc/{}/fd", rig.ping()["pid"])).unwrap().flatten();
        open.filter(|fd| std::fs::read_link(fd.path()).is_ok_and(|to| to.to_string_lossy().contains("pidfd"))).count()
    };
    let follow = rig.follow(None, &["--tabs", "--tasks"]);
    rig.done(&rig.one, FEATURE);
    let agent = rig.typed_agent(&rig.one, "first", &format!("{HELPER} agent task start 1.1"));
    let was = started(&follow)["board"]["revision"].as_u64().unwrap();
    rig.end_agent(agent);
    let told = follow.board();
    assert_eq!((&told["board"]["tasks"][0]["steps"][0]["state"], told["board"]["revision"].as_u64()), (&json!("todo"), Some(was + 1)), "{told}");

    let agent = rig.typed_agent(&rig.one, "second", &format!("{HELPER} agent task start 1.1"));
    started(&follow);
    let before = rig.ping();
    assert!(rig.helper().args(["agent", "retire"]).status().unwrap().success());
    rig.wait("the next service", || rig.ping()["pid"] != before["pid"]);
    let follow = rig.follow(None, &["--tabs", "--tasks"]);
    assert_eq!(follow.board()["boards"][0]["tasks"][0]["steps"][0]["state"], "doing");
    rig.end_agent(agent);
    let told = follow.board();
    assert_eq!(told["board"]["tasks"][0]["steps"][0]["state"], "todo", "{told}");

    // (With the claim, the wait goes.)
    let idle = waits();
    let agent = rig.typed_agent(&rig.one, "third", &format!("{HELPER} agent task start 1.1"));
    rig.wait("a wait for it", || waits() == idle + 1);
    rig.person(&rig.one.session, json!({ "do": "done", "id": "1.1" }));
    rig.wait("the wait to be let go", || waits() == idle);
    rig.end_agent(agent);
}

/// What a claim is held by is told by more than a number, and a claim that
/// doesn't say is left alone.
#[ignore = "live: olo task, a real server and helper processes"]
#[test]
fn a_number_used_again_holds_no_claim() {
    let Some(rig) = Rig::start("reused") else { return };
    rig.done(&rig.one, FEATURE);
    let after = |change: &dyn Fn(&mut Value)| {
        rig.done(&rig.one, &["start", "1.1", "--take"]);
        rig.kill_service();
        let file = rig.kept().join("tasks.json");
        let mut kept: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        change(&mut kept["boards"][0]["tasks"][0]["steps"][0]["claim"]);
        std::fs::write(&file, kept.to_string()).unwrap();
        rig.board(&rig.one)["tasks"][0]["steps"][0]["state"].clone()
    };
    assert_eq!(after(&|_| {}), "doing");
    assert_eq!(after(&|claim| claim["holder"]["began"] = 1.into()), "todo", "another process has its number now");
    assert_eq!(after(&|claim| claim["holder"]["boot"] = "an-earlier-boot".into()), "todo");
    // (One the service couldn't tell the holder of.)
    assert_eq!(after(&|claim| drop(claim.as_object_mut().unwrap().remove("holder").expect("a holder"))), "doing");
}

#[ignore = "live: olo task, a real server and helper processes"]
#[test]
fn a_follower_is_told_boards_when_it_asks() {
    let Some(rig) = Rig::start("told") else { return };
    let follow = rig.follow(None, &["--tabs", "--tasks"]);
    // (First, and though there are none: that is how a desktop knows the service has boards.)
    assert_eq!(follow.next(), json!({ "t": "boards", "boards": [] }));
    assert_eq!(follow.next()["t"], "snapshot");
    let plain = rig.follow(None, &["--tabs"]);
    let inside = rig.follow(Some(&rig.one), &["--tasks"]);
    assert_eq!((plain.next()["t"].clone(), inside.next()["t"].clone()), (json!("snapshot"), json!("snapshot")));
    rig.done(&rig.one, &["add", "Told"]);
    let told = follow.board();
    assert_eq!((&told["t"], &told["board"]["session_id"], &told["board"]["revision"]), (&json!("board"), &json!(rig.one.session), &json!(1)), "{told}");
    // (A child started now is the next thing the other two hear of.)
    rig.stand_in(&rig.one, "agy", "later", &[]);
    for other in [&plain, &inside] {
        assert_eq!(other.next()["agent"]["name"], "later");
    }
}

#[ignore = "live: olo task, a real server and helper processes"]
#[test]
fn the_persons_changes_come_from_no_pane() {
    let Some(rig) = Rig::start("person") else { return };
    rig.done(&rig.one, &["add", "Deploy?", "--sign-off"]);
    // (From a pane, or a child's: refused, so no command of an agent's is taken for the person by accident.)
    let approve = json!({ "session_id": rig.one.session, "change": { "do": "approve", "id": "1" } });
    let refused = rig.desktop(json!({ "proto": 1, "op": "board", "block": rig.one.block, "obj": approve }));
    assert_eq!(refused["ok"], json!(false), "{refused}");
    let (code, _, err) = rig.task(&rig.one, &["done", "1"]);
    assert!(code == 1 && err.contains("the person's to tick"), "{err}");
    let unknown = rig.person("no-such-session", json!({ "do": "add", "title": "Nowhere" }));
    assert_eq!(unknown["ok"], json!(false), "{unknown}");
    let added = rig.person(&rig.one.session, json!({ "do": "add", "title": "By hand", "after": "1" }));
    assert_eq!((&added["data"]["made"], &added["data"]["board"]["tasks"][1]["title"]), (&json!(["2"]), &json!("By hand")), "{added}");
    // (What they wrote is an agent's to do, not to rename or delete, after the service was started anew too.)
    rig.kill_service();
    for args in [&["edit", "2", "Something else", "--take"][..], &["remove", "2", "--take"]] {
        let (code, _, err) = rig.task(&rig.one, args);
        assert!(code == 1 && err.contains("written by the person"), "{args:?}: {code}: {err}");
    }
    rig.done(&rig.one, &["start", "2"]);
    rig.done(&rig.one, &["done", "2"]);
}
