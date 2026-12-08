//! `olo-armadad hook claude`, as Claude Code runs it at each of the hooks the daemon gives it:
//! a hook can never hang or fail a tool call. Whatever is wrong with the daemon (not there,
//! there and silent), it ends within its own deadline, prints nothing and exits 0, so Claude
//! Code goes on as it would without hooks. A permission's answer, which the daemon holds for
//! Auto Approve's countdown, is waited for: every other hook's, briefly.

use std::io::Write as _;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const PERMISSION: &str = r#"{"hook_event_name":"PermissionRequest","session_id":"x","tool_name":"Bash","tool_input":{"command":"cargo test"}}"#;

/// Runs the hook as Claude Code would for `report`, on socket `sock`: its exit code, what it
/// printed, and how long it took.
fn run_hook(sock: &std::path::Path, report: &str) -> (i32, String, Duration) {
    let began = Instant::now();
    let mut child =
        Command::new(env!("CARGO_BIN_EXE_olo-armadad")).args(["hook", "claude"]).env("OLO_ARMADA_SOCK", sock).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(report.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned(), began.elapsed())
}

/// Claude Code's own limit for the daemon's hooks (`hooks.rs`'s `CLAUDE_HOOK_TIMEOUT_SECS`):
/// whatever happens, a hook ends well within it, on a machine as busy as it gets.
const CLAUDES_LIMIT: Duration = Duration::from_secs(5);

/// A daemon on `sock` that answers `answer` to the first request, `after` it is asked; what
/// it was asked.
fn answers(sock: &std::path::Path, answer: &'static str, after: Duration) -> std::thread::JoinHandle<String> {
    let listener = UnixListener::bind(sock).unwrap();
    std::thread::spawn(move || {
        let (conn, _) = listener.accept().unwrap();
        let mut asked = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(&conn), &mut asked).unwrap();
        std::thread::sleep(after);
        let reply = serde_json::json!({ "id": 1, "ok": true, "error": null, "error_code": null, "data": { "kind": "hook_answer", "data": { "stdout": answer } } });
        (&conn).write_all(format!("{reply}\n").as_bytes()).unwrap();
        asked
    })
}

#[test]
fn a_hook_ends_in_time_says_nothing_and_lets_the_call_go_on_whatever_the_daemon_does() {
    let dir = PathBuf::from("/var/tmp").join(format!("olo-hook-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    // No daemon at all (stopped, or mid hand-over).
    let (code, printed, took) = run_hook(&dir.join("none.sock"), PERMISSION);
    assert_eq!((code, printed.as_str()), (0, ""));
    assert!(took < CLAUDES_LIMIT, "{took:?} with no daemon to ask");

    // A daemon that takes the connection and never answers a report that isn't a
    // permission's (whose answer is held, and waited for).
    let sock = dir.join("mute.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let held = std::thread::spawn(move || {
        listener.accept().map(|(conn, _)| {
            std::thread::sleep(Duration::from_secs(8));
            conn
        })
    });
    let (code, printed, took) = run_hook(&sock, r#"{"hook_event_name":"Stop","session_id":"x"}"#);
    assert_eq!((code, printed.as_str()), (0, ""));
    assert!(took < CLAUDES_LIMIT, "{took:?}: the hook waited past Claude Code's own limit");
    drop(held);

    // A daemon that answers (Auto Approve's allow): the hook prints exactly its answer.
    let allow = r#"{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}}"#;
    let sock = dir.join("answers.sock");
    let answered = answers(&sock, allow, Duration::ZERO);
    let (code, printed, took) = run_hook(&sock, PERMISSION);
    let asked = answered.join().unwrap();
    assert!(asked.contains("\"agent_hook\"") && asked.contains("cargo test"), "{asked}");
    assert_eq!((code, printed.as_str()), (0, format!("{allow}\n").as_str()));
    assert!(took < CLAUDES_LIMIT, "{took:?}");

    // One that holds a permission's answer for Auto Approve's countdown, past the moment
    // any other report is waited for: the answer is waited for, and printed.
    let sock = dir.join("holds.sock");
    let answered = answers(&sock, allow, Duration::from_secs(3));
    let (code, printed, took) = run_hook(&sock, PERMISSION);
    answered.join().unwrap();
    assert_eq!((code, printed.as_str()), (0, format!("{allow}\n").as_str()), "a held answer was given up on after {took:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `oa hook claude-wait`, as Claude Code runs it (async, `asyncRewake`): what the daemon
/// answers it with is said the way Claude Code wakes the model (on stderr, exit 2); an
/// answer of nothing says nothing (exit 0). A daemon gone mid-wait (an update hands its
/// sockets to its next build) is asked again on the same socket, and that one's answer
/// is the waiter's.
#[test]
fn the_waiting_hook_wakes_with_what_it_is_given_and_outlasts_its_daemon_going() {
    use std::io::BufRead as _;
    let dir = PathBuf::from("/var/tmp").join(format!("olo-hook-wait-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let sock = dir.join("d.sock");
    let start = || Command::new(env!("CARGO_BIN_EXE_olo-armadad")).args(["hook", "claude-wait"]).env("OLO_ARMADA_SOCK", &sock).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let asked = |conn: &std::os::unix::net::UnixStream| {
        let mut line = String::new();
        std::io::BufReader::new(conn).read_line(&mut line).unwrap();
        assert!(line.contains("\"agent_hook_wait\""), "{line}");
    };
    let answer = |conn: &std::os::unix::net::UnixStream, stdout: Option<&str>| {
        let reply = serde_json::json!({ "id": 1, "ok": true, "error": null, "error_code": null, "data": { "kind": "hook_answer", "data": { "stdout": stdout } } });
        (&*conn).write_all(format!("{reply}\n").as_bytes()).unwrap();
    };

    let listener = UnixListener::bind(&sock).unwrap();
    let waiter = start();
    let (gone, _) = listener.accept().unwrap();
    asked(&gone);
    // (Its daemon goes, and the next takes its socket.)
    drop(gone);
    drop(listener);
    std::fs::remove_file(&sock).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let listener = UnixListener::bind(&sock).unwrap();
    let (conn, _) = listener.accept().unwrap();
    asked(&conn);
    let words = "[Message from sam, a person, through Olo Agent Armada; id 1]\nhello";
    answer(&conn, Some(words));
    let out = waiter.wait_with_output().unwrap();
    assert_eq!((out.status.code(), String::from_utf8_lossy(&out.stderr).as_ref(), out.stdout.as_slice()), (Some(2), format!("{words}\n").as_str(), &b""[..]));

    let waiter = start();
    let (conn, _) = listener.accept().unwrap();
    asked(&conn);
    answer(&conn, None);
    let out = waiter.wait_with_output().unwrap();
    assert_eq!((out.status.code(), out.stderr.as_slice(), out.stdout.as_slice()), (Some(0), &b""[..], &b""[..]));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The waiting hook ends as soon as Claude Code that ran it has gone, and costs nothing
/// until then: it waits on its socket and on its parent, with no timer. (It woke every
/// 30 s to look, and outlived its Claude Code by as long, still holding the daemon's wait:
/// the lead's review of D, 2026-12-08.)
#[test]
fn the_waiting_hook_ends_as_its_claude_code_goes() {
    let dir = PathBuf::from("/var/tmp").join(format!("olo-hook-wait-gone-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let sock = dir.join("d.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    // (Its Claude Code: a shell that starts it, says its pid, and waits to be ended.)
    let mut claude = Command::new("/bin/sh")
        .args(["-c", r#""$0" hook claude-wait </dev/null & echo $!; exec sleep 60"#, env!("CARGO_BIN_EXE_olo-armadad")])
        .env("OLO_ARMADA_SOCK", &sock)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut pid = String::new();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(claude.stdout.take().unwrap()), &mut pid).unwrap();
    let waiter = format!("/proc/{}/stat", pid.trim());
    let (_conn, _) = listener.accept().unwrap();
    // (At rest, it wakes for nothing.)
    let switches = || std::fs::read_to_string(format!("/proc/{}/status", pid.trim())).unwrap().lines().find_map(|l| l.strip_prefix("voluntary_ctxt_switches:").map(|n| n.trim().parse::<u64>().unwrap())).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let before = switches();
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(switches(), before, "it woke at rest");
    claude.kill().unwrap();
    let _ = claude.wait();
    let ended = Instant::now();
    // (Ended, or a zombie its new parent hasn't reaped yet.)
    while std::fs::read_to_string(&waiter).is_ok_and(|stat| !stat.rsplit_once(") ").is_some_and(|(_, rest)| rest.starts_with('Z'))) {
        assert!(ended.elapsed() < Duration::from_secs(5), "it outlived its Claude Code");
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = std::fs::remove_dir_all(&dir);
}
