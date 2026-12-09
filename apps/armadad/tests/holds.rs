//! Slots, locks and jobs as an agent or a person uses them: the real `oa` against a daemon on
//! a state folder of its own. A place held round a command is given back however its holder
//! ends, places are had all at once and in the order asked, a hold outlives the daemon's
//! update and waits for a daemon at no cost, and `oa job wait` says how a job ended in its
//! exit code.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use olo_armada_proto::{LockInfo, ResponseData, RpcReply, ServerPush, SlotInfo};

#[path = "../src/test_dir.rs"]
mod test_dir;

/// A daemon on a folder of its own, ended and its folder removed as the test ends (its
/// folder's, after the daemon is ended: fields drop after `drop`).
struct Daemon {
    dir: test_dir::TestDir,
    child: Child,
}

impl Daemon {
    fn start(name: &str) -> Self {
        let dir = test_dir::TestDir::new(&format!("holds-{name}"));
        for sub in ["home", "state", "work"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        std::os::unix::fs::DirBuilderExt::mode(std::fs::DirBuilder::new().recursive(true), 0o700).create(dir.join("rt")).unwrap();
        let log = std::fs::File::create(dir.join("daemon.log")).unwrap();
        // (Its socket where `env` says, in a folder of its own: `daemon` takes it from
        // `--sock`, not from the environment.)
        let child = Command::new(env!("CARGO_BIN_EXE_olo-armadad"))
            .arg("daemon")
            .arg("--sock")
            .arg(dir.join("state/sock/armadad.sock"))
            .env_clear()
            .envs(env(&dir))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .unwrap();
        let daemon = Self { dir, child };
        until(30, "the daemon's socket", || daemon.sock().exists() && std::os::unix::net::UnixStream::connect(daemon.sock()).is_ok());
        daemon.project("t");
        daemon
    }

    /// Project `name`, in the work folder, made as a person makes one: every job, and every
    /// slot of a project's own, is a project's.
    fn project(&self, name: &str) {
        let (code, out, err) = self.run(&["project", "create", name, "--folder", self.work().to_str().unwrap()]);
        assert_eq!(code, 0, "project {name}: {out}{err}");
    }

    /// Its socket, in a folder of its own (as the account's is, in its runtime folder).
    fn sock(&self) -> PathBuf {
        self.dir.join("state/sock/armadad.sock")
    }

    /// What the daemon pushes to a person's app, as it comes.
    fn pushes(&self) -> std::sync::mpsc::Receiver<ServerPush> {
        use std::io::{BufRead as _, Write as _};
        let mut conn = std::os::unix::net::UnixStream::connect(self.sock()).unwrap();
        conn.write_all(b"SUBSCRIBE_PUSH\n").unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(conn).lines().map_while(Result::ok) {
                if let Ok(push) = serde_json::from_str::<ServerPush>(&line)
                    && tx.send(push).is_err()
                {
                    return;
                }
            }
        });
        rx
    }

    fn work(&self) -> PathBuf {
        self.dir.join("work")
    }

    /// `oa ARGS…`, as a person in this daemon's account runs it, in the work folder.
    fn oa(&self, args: &[&str]) -> Command {
        let mut oa = Command::new(env!("CARGO_BIN_EXE_oa"));
        oa.args(args).env_clear().envs(env(&self.dir)).current_dir(self.work()).stdin(Stdio::null());
        oa
    }

    /// `oa ARGS…` run to its end: its exit code, its output and its errors.
    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let out = self.oa(args).output().unwrap();
        (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
    }

    /// `oa ARGS…` started, its errors to a file of the work folder's, `NAME.err`.
    fn spawn(&self, name: &str, args: &[&str]) -> Child {
        let err = std::fs::File::create(self.work().join(format!("{name}.err"))).unwrap();
        self.oa(args).stdout(Stdio::null()).stderr(err).spawn().unwrap()
    }

    fn said(&self, name: &str) -> String {
        std::fs::read_to_string(self.work().join(format!("{name}.err"))).unwrap_or_default()
    }

    fn slot(&self, name: &str) -> SlotInfo {
        let (_, out, _) = self.run(&["slot", "list", "--json"]);
        let reply: RpcReply = serde_json::from_str(&out).unwrap();
        let Some(ResponseData::Slots(slots)) = reply.data else { panic!("no slots: {out}") };
        slots.into_iter().find(|s| s.name == name).unwrap_or_else(|| panic!("no slot {name}: {out}"))
    }

    fn locks(&self) -> Vec<LockInfo> {
        let (_, out, _) = self.run(&["lock", "list", "--json"]);
        let reply: RpcReply = serde_json::from_str(&out).unwrap();
        let Some(ResponseData::Locks(locks)) = reply.data else { panic!("no locks: {out}") };
        locks
    }

    /// A job asked for: its id.
    fn job(&self, args: &[&str]) -> String {
        let (code, out, err) = self.run(&[&["job", "run"], args].concat());
        assert_eq!(code, 0, "{args:?}: {out}{err}");
        out.split_whitespace().nth(1).unwrap().to_owned()
    }

    fn lines(&self, file: &str) -> Vec<String> {
        std::fs::read_to_string(self.work().join(file)).unwrap_or_default().lines().map(str::to_owned).collect()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn env(dir: &Path) -> Vec<(&'static str, PathBuf)> {
    vec![
        ("PATH", PathBuf::from(std::env::var_os("PATH").unwrap_or_default())),
        ("HOME", dir.join("home")),
        ("USER", "olo-test".into()),
        ("OLO_ARMADA_STATE_DIR", dir.join("state")),
        ("OLO_ARMADA_SOCK", dir.join("state/sock/armadad.sock")),
        ("XDG_STATE_HOME", dir.join("home/xdg")),
        ("XDG_RUNTIME_DIR", dir.join("rt")),
    ]
}

/// Waits (at most `secs`) for `done`.
fn until(secs: u64, what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(secs);
    while !done() {
        assert!(Instant::now() < end, "{what}: not within {secs} s");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn kill(child: &mut Child, signal: i32) {
    // SAFETY: a signal to a child of ours, not yet waited for.
    unsafe { libc::kill(child.id() as i32, signal) };
    let _ = child.wait();
}

/// Processor time process `pid` has used, all its threads', in clock ticks (`/proc/PID/stat`'s
/// utime and stime).
fn cpu_ticks(pid: u32) -> u64 {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let fields: Vec<&str> = stat.rsplit_once(')').unwrap().1.split_whitespace().collect();
    fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap()
}

/// The children of process `pid`.
fn children(pid: u32) -> Vec<u32> {
    std::fs::read_to_string(format!("/proc/{pid}/task/{pid}/children")).unwrap_or_default().split_whitespace().filter_map(|p| p.parse().ok()).collect()
}

/// An `oa slot exec` killed as it holds gives its place back at once, and its command is
/// ended with it; one killed as it waits never takes a place. (Before: a holder killed, by
/// a timeout's SIGKILL, kept its place till the daemon started again, and every agent asking
/// waited for nobody.)
#[test]
fn a_holder_killed_gives_its_place_back_at_once() {
    let d = Daemon::start("killed");
    assert_eq!(d.run(&["slot", "set", "build", "1"]).0, 0);
    let pushes = d.pushes();
    let mut a = d.spawn("a", &["slot", "exec", "build", "--", "sleep", "60"]);
    until(10, "a holding", || d.slot("build").held_by.len() == 1);
    // (A hold writes no event: the app's Slots table is told by a push of its own.)
    assert!(std::iter::from_fn(|| pushes.recv_timeout(Duration::from_secs(5)).ok()).any(|p| matches!(p, ServerPush::SlotsChanged)), "no SlotsChanged as a took its place");
    let mut b = d.spawn("b", &["slot", "exec", "build", "--", "touch", "b-ran"]);
    until(10, "b waiting", || d.slot("build").queued.len() == 1);
    let c = d.spawn("c", &["slot", "exec", "build", "--", "touch", "c-ran"]);
    until(10, "c waiting", || d.slot("build").queued.len() == 2);
    assert!(d.said("b").contains("waiting for slot `build`"), "b said: {}", d.said("b"));

    kill(&mut b, libc::SIGKILL);
    until(5, "b off the queue", || d.slot("build").queued.len() == 1);
    let sleeper = children(a.id());
    assert_eq!(sleeper.len(), 1, "a's command");
    kill(&mut a, libc::SIGKILL);
    until(5, "c running once a was killed", || d.work().join("c-ran").exists());
    let mut c = c;
    assert_eq!(c.wait().unwrap().code(), Some(0));
    assert!(!d.work().join("b-ran").exists(), "b ran, killed as it waited");
    until(5, "a's command ended with it", || !Path::new(&format!("/proc/{}", sleeper[0])).exists());
    let slot = d.slot("build");
    assert!(slot.held_by.is_empty() && slot.queued.is_empty(), "{slot:?}");
}

/// Several places are had all at once or not at all, in the order asked: one asking for
/// four at the head waits for four, and one asking for one behind it waits behind it,
/// two places free or not. More places than a slot has is refused at once.
#[test]
fn places_are_had_all_at_once_in_the_order_asked() {
    let d = Daemon::start("places");
    assert_eq!(d.run(&["slot", "set", "build", "4"]).0, 0);
    let (code, _, err) = d.run(&["slot", "exec", "build", "--places", "5", "--", "true"]);
    assert_eq!(code, 1);
    assert!(err.contains("4 places: 5 can never be had at once"), "{err}");

    let mut a = d.spawn("a", &["slot", "exec", "build", "--places", "2", "--", "sleep", "60"]);
    until(10, "a holding two", || d.slot("build").held_by.len() == 2);
    let b = d.spawn("b", &["slot", "exec", "build", "--places", "4", "--", "sh", "-c", "echo b >> order"]);
    until(10, "b waiting for four", || d.slot("build").queued.len() == 4);
    let c = d.spawn("c", &["slot", "exec", "build", "--", "sh", "-c", "echo c >> order"]);
    until(10, "c waiting behind b", || d.slot("build").queued.len() == 5);
    std::thread::sleep(Duration::from_millis(500));
    assert!(d.lines("order").is_empty(), "ran with b at the head: {:?}", d.lines("order"));

    kill(&mut a, libc::SIGTERM);
    for mut waiter in [b, c] {
        assert_eq!(waiter.wait().unwrap().code(), Some(0));
    }
    assert_eq!(d.lines("order"), ["b", "c"]);
}

/// One waiting for more places than its slot is made to have is refused as it waits, in the
/// words it would have been refused in at once, and taken off the queue: the one behind it
/// goes in. (Before: it waited at the head for good, and everyone behind it with it.)
#[test]
fn a_waiter_its_slot_is_made_too_small_for_is_refused_and_lets_the_next_in() {
    let d = Daemon::start("smaller");
    assert_eq!(d.run(&["slot", "set", "build", "4"]).0, 0);
    let mut a = d.spawn("a", &["slot", "exec", "build", "--", "sleep", "60"]);
    until(10, "a holding", || d.slot("build").held_by.len() == 1);
    let mut b = d.spawn("b", &["slot", "exec", "build", "--places", "4", "--", "touch", "b-ran"]);
    until(10, "b waiting for four", || d.slot("build").queued.len() == 4);
    let mut c = d.spawn("c", &["slot", "exec", "build", "--", "touch", "c-ran"]);
    until(10, "c waiting behind b", || d.slot("build").queued.len() == 5);
    assert_eq!(d.run(&["slot", "set", "build", "3"]).0, 0);
    assert_eq!(b.wait().unwrap().code(), Some(1), "b: {}", d.said("b"));
    assert!(d.said("b").contains("slot `build` has 3 places: 4 can never be had at once (made smaller while it waited)"), "b: {}", d.said("b"));
    assert_eq!(c.wait().unwrap().code(), Some(0), "c: {}", d.said("c"));
    assert!(d.work().join("c-ran").exists() && !d.work().join("b-ran").exists());
    kill(&mut a, libc::SIGTERM);
}

/// A signal a process sends `oa` (`kill -INT`, a script's `timeout -s INT`) reaches the
/// command it holds for, which ends as it says. (Before: SIGINT and SIGQUIT were ignored
/// whoever sent them, so a script couldn't stop the command but by SIGTERM.)
#[test]
fn a_signal_a_process_sends_oa_reaches_its_command() {
    let d = Daemon::start("signal");
    let mut a = d.spawn("a", &["slot", "exec", "build", "--", "sh", "-c", "trap 'echo int > got; exit 3' INT; sleep 30 & wait"]);
    until(10, "its command's sleep", || children(a.id()).first().is_some_and(|sh| !children(*sh).is_empty()));
    // SAFETY: a signal to a child of ours, not yet waited for.
    unsafe { libc::kill(a.id() as i32, libc::SIGINT) };
    assert_eq!(a.wait().unwrap().code(), Some(3), "a: {}", d.said("a"));
    assert_eq!(d.lines("got"), ["int"]);
}

/// A holder whose daemon is gone, its socket's folder with it (nothing to watch for a new
/// one), waits by the clock: no processor time meanwhile, said once, the command going on.
/// (Before: with no watch it asked again at once, for ever, a core spent on it.)
#[test]
fn a_holder_whose_daemon_is_gone_waits_for_one_at_no_cost() {
    let mut d = Daemon::start("gone");
    let mut a = d.spawn("a", &["slot", "exec", "build", "--", "sleep", "30"]);
    until(10, "a holding", || d.slot("build").held_by.len() == 1);
    kill(&mut d.child, libc::SIGKILL);
    std::fs::remove_dir_all(d.sock().parent().unwrap()).unwrap();
    until(10, "a told its connection closed", || d.said("a").contains("its connection to the daemon closed"));
    std::thread::sleep(Duration::from_millis(500));
    let before = cpu_ticks(a.id());
    std::thread::sleep(Duration::from_secs(2));
    let spent = cpu_ticks(a.id()) - before;
    assert!(spent <= 1, "a spent {spent} ticks of processor time waiting for a daemon in 2 s: {}", d.said("a"));
    assert_eq!(children(a.id()).len(), 1, "its command ended: {}", d.said("a"));
    assert_eq!(d.said("a").matches("its connection to the daemon closed").count(), 1, "{}", d.said("a"));
    kill(&mut a, libc::SIGTERM);
}

/// A lock held round a command in the foreground keeps a job that needs it out, and lets it
/// in once its holder ends, killed or not.
#[test]
fn a_lock_held_in_the_foreground_keeps_a_job_out_till_its_holder_ends() {
    let d = Daemon::start("lock");
    let mut holder = d.spawn("holder", &["lock", "exec", "landing", "--", "sleep", "60"]);
    until(10, "the lock held", || d.locks().iter().any(|l| l.name == "landing" && l.held_by.is_some()));
    let job = d.job(&["t", "land", "--lock", "landing", "--", "touch", "landed"]);
    until(10, "the job waiting for it", || d.locks().iter().any(|l| l.name == "landing" && l.queued == [job.clone()]));
    std::thread::sleep(Duration::from_millis(300));
    assert!(!d.work().join("landed").exists(), "the job ran while the lock was held");
    kill(&mut holder, libc::SIGKILL);
    let (code, out, err) = d.run(&["job", "wait", &job, "--timeout", "10"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(d.work().join("landed").exists());
}

/// `oa job wait` exits with how the job ended: its own code, 128 and the signal that ended
/// it, 125 cancelled, 124 still running when the time was up; a job that can't start is
/// refused as it is asked for, in words. (Before: 0 for all of them.)
#[test]
fn job_wait_exits_with_how_the_job_ended() {
    let d = Daemon::start("wait");
    let cases: [(&[&str], i32, &str); 3] = [(&["true"], 0, "succeeded"), (&["sh", "-c", "exit 3"], 3, "failed (exit 3)"), (&["sh", "-c", "kill -TERM $$"], 143, "signal 15 (SIGTERM")];
    let mut ended = Vec::new();
    for (cmd, want, words) in cases {
        let id = d.job(&[&["t", "j", "--"], cmd].concat());
        let (code, out, err) = d.run(&["job", "wait", &id, "--timeout", "20"]);
        assert_eq!(code, want, "{cmd:?}: {out}{err}");
        assert!(out.contains(words), "{cmd:?}: {out}");
        ended.push(id);
    }
    // (A cancel of one that has ended says how it ended, and changes nothing.)
    let (code, out, err) = d.run(&["job", "cancel", &ended[0]]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("already ended: succeeded (exit 0)"), "{out}");
    assert!(d.run(&["job", "wait", &ended[0]]).1.contains("succeeded"));
    // (`oa job list --json` is the daemon's whole answer, as every `--json` is, its jobs
    // the ones chosen (`--last`): a script reads it so, never a bare list.)
    let (code, out, _) = d.run(&["job", "list", "t", "--last", "2", "--json"]);
    assert_eq!(code, 0, "{out}");
    let reply: RpcReply = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}"));
    assert!(reply.ok && matches!(&reply.data, Some(ResponseData::Jobs(jobs)) if jobs.len() == 2), "{out}");
    // (A flag `oa` doesn't take, or a word too many, refused and named: never left unread.)
    let (code, _, err) = d.run(&["slot", "exec", "build", "--timout", "5", "--", "true"]);
    assert_eq!(code, 2);
    assert!(err.contains("doesn't take --timout"), "{err}");
    let (code, _, err) = d.run(&["job", "show", &ended[0], "extra"]);
    assert_eq!(code, 2);
    assert!(err.contains("`extra` is one too many"), "{err}");

    let id = d.job(&["t", "long", "--", "sleep", "30"]);
    let (code, out, _) = d.run(&["job", "wait", &id, "--timeout", "1"]);
    assert_eq!(code, 124, "{out}");
    assert!(out.contains("still running after 1 s"), "{out}");
    assert_eq!(d.run(&["job", "cancel", &id]).0, 0);
    let (code, out, _) = d.run(&["job", "wait", &id, "--timeout", "20"]);
    assert_eq!(code, 125, "{out}");
    assert!(out.contains("was cancelled by @olo-test"), "{out}");

    let (code, out, err) = d.run(&["job", "run", "t", "nowhere", "--cwd", "/nonexistent", "--", "true"]);
    assert_eq!(code, 1, "{out}");
    assert!(err.contains("its folder `/nonexistent` isn't there"), "{err}");
    let (code, _, err) = d.run(&["job", "run", "t", "noprog", "--", "no-such-program-here"]);
    assert_eq!(code, 1);
    assert!(err.contains("`no-such-program-here` isn't on the daemon's PATH"), "{err}");
}

/// A job's log is read whole, its last lines, or followed as it is written until the job
/// ends, whose code `oa job log --follow` then exits with: one waiting its turn too, followed
/// from before its log is made. (Before: followed while it waited, `oa` ended at once, "still
/// running", 124.)
#[test]
fn a_jobs_log_is_followed_till_it_ends() {
    let d = Daemon::start("log");
    assert_eq!(d.run(&["slot", "set", "build", "1"]).0, 0);
    let mut holder = d.spawn("holder", &["slot", "exec", "build", "--", "sleep", "3"]);
    until(10, "the holder holding", || d.slot("build").held_by.len() == 1);
    let id = d.job(&["t", "talk", "--slot", "build", "--", "sh", "-c", "echo one; sleep 1; printf 'two\\033[1m!\\033(B\\033[0m\\n'; exit 4"]);
    let (code, out, err) = d.run(&["job", "log", &id, "--follow"]);
    assert_eq!(code, 4, "{out}{err}");
    assert_eq!(out, "one\ntwo!\n");
    assert!(holder.wait().unwrap().success(), "{}", d.said("holder"));
    let (code, out, _) = d.run(&["job", "log", &id, "--tail", "1"]);
    assert_eq!(code, 0);
    assert_eq!(out, "two!\n");
}

/// A tree's own slot rations its jobs alone: two of its jobs run one after the other while
/// another tree's runs beside them, all within the host's slot.
#[test]
fn a_trees_own_slot_rations_its_own_jobs_alone() {
    let d = Daemon::start("tree");
    d.project("web");
    d.project("api");
    assert_eq!(d.run(&["slot", "set", "build", "4"]).0, 0);
    let (code, out, err) = d.run(&["slot", "set", "build", "1", "--tree", "web"]);
    assert_eq!(code, 0, "{out}{err}");
    let first = d.job(&["web", "a", "--slot", "build", "--", "sh", "-c", "sleep 1; echo a >> order"]);
    until(10, "web's first holding", || d.slot("web/build").held_by == [first.clone()]);
    let second = d.job(&["web", "b", "--slot", "build", "--", "sh", "-c", "echo b >> order"]);
    let other = d.job(&["api", "c", "--slot", "build", "--", "sh", "-c", "echo c >> order"]);
    for id in [&first, &second, &other] {
        assert_eq!(d.run(&["job", "wait", id, "--timeout", "20"]).0, 0);
    }
    assert_eq!(d.lines("order"), ["c", "a", "b"]);
    let (code, _, err) = d.run(&["job", "run", "api", "x", "--slot", "biuld", "--", "true"]);
    assert_eq!(code, 1);
    assert!(err.contains("there is no slot `biuld` here"), "{err}");
}

/// A daemon updated in place while a command holds a slot and a job runs: the command goes
/// on, its `oa` has its place again, said, and one waiting asks again, said, and runs only
/// after it; the job's own exit code is waited for. (Before: the place forgotten as the
/// daemon went, the waiter let in beside it or ended, "the daemon closed the connection",
/// and the job's end not known.)
#[test]
fn a_hold_and_a_job_outlive_the_daemons_update() {
    let d = Daemon::start("update");
    assert_eq!(d.run(&["slot", "set", "build", "1"]).0, 0);
    let mut a = d.spawn("a", &["slot", "exec", "build", "--", "sh", "-c", "sleep 4; echo a >> order"]);
    until(10, "a holding", || d.slot("build").held_by.len() == 1);
    let b = d.spawn("b", &["slot", "exec", "build", "--", "sh", "-c", "echo b >> order"]);
    until(10, "b waiting", || d.slot("build").queued.len() == 1);
    let job = d.job(&["t", "seven", "--", "sh", "-c", "sleep 3; exit 7"]);

    // SAFETY: a signal to the daemon we started: its update in place.
    unsafe { libc::kill(d.child.id() as i32, libc::SIGURG) };
    until(20, "a holding again", || d.said("a").contains("held again"));
    assert!(d.said("a").contains("is asked for again"), "{}", d.said("a"));

    assert_eq!(a.wait().unwrap().code(), Some(0), "a: {}", d.said("a"));
    let mut b = b;
    assert_eq!(b.wait().unwrap().code(), Some(0), "b: {}", d.said("b"));
    assert!(d.said("b").contains("closed while it waited for slot `build`"), "b: {}", d.said("b"));
    assert_eq!(d.lines("order"), ["a", "b"]);
    let (code, out, err) = d.run(&["job", "wait", &job, "--timeout", "20"]);
    assert_eq!(code, 7, "{out}{err}");

    let mut log = String::new();
    let _ = std::fs::File::open(d.dir.join("daemon.log")).and_then(|mut f| f.read_to_string(&mut log));
    assert!(!log.contains("panicked"), "{log}");
}
