//! `oa prune` with no terminal (an agent's shell, a script) and at one, on a stand-in for the
//! daemon that answers as a new one or one from before the list does: what goes is printed
//! before anything is pruned, a prune the list says is refused is never asked, an older
//! daemon, which can't say what goes, prunes only with `--yes`, `--json` never asks, and what
//! the list prints holds no terminal's escapes.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::os::unix::net::UnixListener;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use olo_armada_proto::{PruneList, PrunePart, Request, ResponseData, RpcEnvelope, RpcReply};

/// How the stand-in answers the list's ask.
#[derive(Clone, Copy)]
enum Daemon {
    New,
    Refusing,
    Older,
    /// A new one whose list holds a working folder and a job's name with a terminal's escapes
    /// and line ends in them, as a path or a name may.
    Escaped,
}

#[path = "../src/test_dir.rs"]
mod test_dir;

/// The stand-in on a socket in `dir`, answering as `daemon` does: the requests it was asked,
/// by name, as they came.
fn stand_in(dir: &Path, daemon: Daemon) -> (PathBuf, Arc<Mutex<Vec<String>>>) {
    let sock = dir.join("d.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&asked);
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { return };
            let mut line = String::new();
            if BufReader::new(&conn).read_line(&mut line).is_err() {
                continue;
            }
            let env: RpcEnvelope = serde_json::from_str(&line).unwrap();
            let reply = match (env.request, daemon) {
                (Request::AgentPruneWhat { .. }, Daemon::Older) => {
                    kept.lock().unwrap().push("what".to_owned());
                    RpcReply::err(0, "invalid_json", "malformed RPC envelope: unknown variant `agent_prune_what`, expected one of `daemon_status`")
                }
                (Request::AgentPruneWhat { .. }, _) => {
                    kept.lock().unwrap().push("what".to_owned());
                    let refused = match daemon {
                        Daemon::Refusing => Some("one of its jobs hasn’t ended: build (j-1, running)".to_owned()),
                        Daemon::Escaped => Some("one of its jobs hasn’t ended: \u{1b}[2J\u{1b}[31mbuild\u{1b}[0m (j-1, running)".to_owned()),
                        _ => None,
                    };
                    let work = if matches!(daemon, Daemon::Escaped) { "/src/\u{1b}]0;owned\u{7}site\nnext" } else { "/src/site" };
                    let part = |what: &str, path: Option<&str>, bytes: Option<u64>, within: bool| PrunePart {
                        what: what.into(),
                        path: path.map(str::to_owned),
                        bytes,
                        at_least: false,
                        within,
                    };
                    RpcReply::ok(
                        env.id,
                        ResponseData::PruneWhat(PruneList {
                            goes: vec![
                                part("its record", None, None, false),
                                part("its folder of the daemon’s", Some("/state/agents/0193"), Some(2_400_000), false),
                                part("its screens’ state (xdg-state)", Some("/state/agents/0193/xdg-state"), Some(2_000_000), true),
                            ],
                            stays: vec![format!("its working folder, {work}, and all in it")],
                            refused,
                            agent_id: Some("0193".into()),
                        }),
                    )
                }
                (Request::AgentPrune { tree_id, handle, agent_id }, _) => {
                    // (With the id the list named, where it named one.)
                    kept.lock().unwrap().push(format!("prune {tree_id}/{handle}{}", agent_id.map(|id| format!(" as {id}")).unwrap_or_default()));
                    RpcReply::ok(env.id, ResponseData::Ok)
                }
                (other, _) => panic!("the stand-in was asked {other:?}"),
            };
            let _ = conn.write_all(format!("{}\n", serde_json::to_string(&reply).unwrap()).as_bytes());
        }
    });
    (sock, asked)
}

/// `oa prune ARGS…` on `sock`.
fn command(dir: &Path, sock: &Path, args: &[&str]) -> Command {
    let mut oa = Command::new(env!("CARGO_BIN_EXE_olo-armadad"));
    oa.arg0("oa")
        .arg("prune")
        .args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("USER", "olo-test")
        .env("OLO_ARMADA_STATE_DIR", dir.join("state"))
        .env("OLO_ARMADA_SOCK", sock);
    oa
}

/// `oa prune ARGS…` with no terminal, on `sock`: its code, its output and its errors.
fn oa(dir: &Path, sock: &Path, args: &[&str]) -> (i32, String, String) {
    let out = command(dir, sock, args).stdin(Stdio::null()).output().unwrap();
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
}

/// `oa prune ARGS…` at a terminal (its input, output and errors one pty's), answered
/// nothing: its code (-2 where it was still waiting 10 s on, a question unanswered, and was
/// ended) and all the terminal showed.
fn oa_at_terminal(dir: &Path, sock: &Path, args: &[&str]) -> (i32, String) {
    use std::os::fd::{FromRawFd as _, OwnedFd};
    let (mut master, mut slave) = (0, 0);
    // SAFETY: two descriptors for the kernel to fill; no name, no settings, no size.
    assert_eq!(unsafe { libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null(), std::ptr::null()) }, 0);
    // SAFETY: the descriptors openpty just made, ours alone.
    let (master, slave) = unsafe { (std::fs::File::from(OwnedFd::from_raw_fd(master)), OwnedFd::from_raw_fd(slave)) };
    let mut child = command(dir, sock, args)
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave.try_clone().unwrap()))
        .stderr(Stdio::from(slave))
        .spawn()
        .unwrap();
    // (Read till the terminal's last other end is closed: the read then fails, what it read kept.)
    let shown = std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = (&master).read_to_end(&mut out);
        out
    });
    let end = Instant::now() + Duration::from_secs(10);
    let code = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status.code().unwrap_or(-1);
        }
        if Instant::now() > end {
            let _ = child.kill();
            let _ = child.wait();
            break -2;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    (code, String::from_utf8_lossy(&shown.join().unwrap()).replace("\r\n", "\n"))
}

#[test]
fn what_goes_is_said_before_a_prune_and_an_older_daemon_prunes_only_with_yes() {
    for (daemon, name) in [(Daemon::New, "new"), (Daemon::Refusing, "refusing"), (Daemon::Older, "older")] {
        let dir = test_dir::TestDir::new(&format!("prune-{name}"));
        let (sock, asked) = stand_in(&dir, daemon);
        let (code, out, err) = oa(&dir, &sock, &["site", "w"]);
        match daemon {
            Daemon::Escaped => unreachable!(),
            Daemon::New => {
                assert_eq!(code, 0, "{out}{err}");
                assert_eq!(
                    out,
                    "Pruning site/w removes, for good:\n  its record\n  its folder of the daemon’s, 2.4\u{a0}MB: /state/agents/0193\n    its screens’ state (xdg-state), 2.0\u{a0}MB\nIt leaves:\n  its working folder, /src/site, and all in it\nPruned site/w.\n"
                );
                // (The agent its list named, so one made since in its name isn't pruned.)
                assert_eq!(*asked.lock().unwrap(), ["what", "prune site/w as 0193"]);
            }
            Daemon::Refusing => {
                assert_eq!(code, 1);
                assert!(err.contains("not pruned: one of its jobs hasn’t ended: build (j-1, running)"), "{err}");
                assert_eq!(*asked.lock().unwrap(), ["what"], "a prune the list refused was asked");
            }
            Daemon::Older => {
                assert_eq!(code, 1, "{out}{err}");
                assert!(err.contains("older than this `oa prune`") && err.contains("only `oa prune site w --yes` prunes"), "{err}");
                assert_eq!(*asked.lock().unwrap(), ["what"], "an older daemon was asked to prune without --yes");
                let (code, out, err) = oa(&dir, &sock, &["site", "w", "--yes"]);
                assert_eq!(code, 0, "{out}{err}");
                assert_eq!(*asked.lock().unwrap(), ["what", "what", "prune site/w"]);
            }
        }
    }
}

/// With `--json` nothing is asked, at a terminal or not: the list alone, and no prune, without
/// `--yes`; with it, pruned. (Before: at a terminal a person was asked to remove it all with
/// nothing shown, the list being for the JSON's reader; a script would have waited.)
#[test]
fn with_json_nothing_is_asked_and_only_yes_prunes() {
    let dir = test_dir::TestDir::new("prune-json");
    let (sock, asked) = stand_in(&dir, Daemon::New);
    let (code, out, err) = oa(&dir, &sock, &["site", "w", "--json"]);
    assert_eq!(code, 1, "{out}{err}");
    let said: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(said["list"]["goes"].is_array() && said["pruned"].is_null(), "{said}");
    assert!(err.contains("only `oa prune site w --json --yes` prunes"), "{err}");
    let (code, shown) = oa_at_terminal(&dir, &sock, &["site", "w", "--json"]);
    assert_eq!(code, 1, "at a terminal: {shown}");
    assert!(!shown.contains("[y/N]") && shown.contains("\"pruned\": null"), "at a terminal: {shown}");
    assert_eq!(*asked.lock().unwrap(), ["what", "what"], "pruned without --yes");
    let (code, out, err) = oa(&dir, &sock, &["site", "w", "--json", "--yes"]);
    assert_eq!(code, 0, "{out}{err}");
    let said: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(said["pruned"]["ok"], true, "{said}");
    assert_eq!(*asked.lock().unwrap(), ["what", "what", "what", "prune site/w as 0193"]);
}

/// What the list prints is plain: a working folder's path and a job's name with a terminal's
/// escapes and line ends in them are printed with neither, each on its line. (Before: printed
/// as they came, they could clear the screen, retitle it, or put a line of their own above
/// the question.)
#[test]
fn what_the_list_prints_holds_no_terminals_escapes() {
    let dir = test_dir::TestDir::new("prune-plain");
    let (sock, _asked) = stand_in(&dir, Daemon::Escaped);
    let (code, out, err) = oa(&dir, &sock, &["site", "w"]);
    assert_eq!(code, 1, "{out}{err}");
    let shown = format!("{out}{err}");
    assert!(!shown.contains(['\u{1b}', '\u{7}']) && !shown.contains("owned"), "{shown:?}");
    assert!(out.contains("  its working folder, /src/site next, and all in it\n"), "{out:?}");
    assert!(err.contains("not pruned: one of its jobs hasn’t ended: build (j-1, running)\n"), "{err:?}");
}
