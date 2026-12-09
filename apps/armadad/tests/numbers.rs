//! A cursor or a count given to `oa` that is no whole number is refused before anything is
//! asked of the daemon (ARMADA-HOST-4 B4): read with `.parse().ok()`, a word was taken for
//! none, and `oa watch --since x` was answered from the tree's first event. Every verb that
//! takes a number (the jobs', slots' and Activity's had words of their own), given a word, a
//! negative or the flag twice: exit 2, one set of words naming the flag and what was given,
//! and no connection to its socket. A command's own words after `--` are its own: never
//! read for `oa`'s numbers, and asked of the daemon as they are.

use std::io::BufRead as _;
use std::os::unix::net::UnixListener;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[path = "../src/test_dir.rs"]
mod test_dir;

#[test]
fn a_number_oa_cant_read_is_refused_in_words_and_never_asked() {
    use std::os::unix::fs::DirBuilderExt as _;
    let dir = test_dir::TestDir::new("numbers");
    for d in ["home", "state", "rt"] {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir.join(d)).unwrap();
    }
    // (A socket where `oa` looks for its daemon, which notes whoever connects.)
    let sock = dir.join("d.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    listener.set_nonblocking(true).unwrap();

    let cases: &[(&[&str], &str)] = &[
        (&["watch", "t", "--since", "x"], "--since takes a whole number, not `x`"),
        (&["watch", "t", "--since", "-5"], "--since takes a whole number, not `-5`"),
        (&["watch", "t", "--since", "5", "--since", "7"], "--since takes a whole number, given once, not `5` and `7`"),
        (&["watch", "t", "--since"], "--since takes a whole number, and none is given"),
        (&["watch", "t", "--timeout", "soon"], "--timeout takes a whole number, not `soon`"),
        (&["watch", "t", "--limit", "all"], "--limit takes a whole number, not `all`"),
        (&["watch", "t", "--ack", "last"], "--ack takes a whole number, not `last`"),
        (&["tree", "up", "t", "--stagger-ms", "1s"], "--stagger-ms takes a whole number, not `1s`"),
        (&["tree", "restore", "t", "--stagger-ms", "-1"], "--stagger-ms takes a whole number, not `-1`"),
        (&["tree", "drain", "t", "--timeout", "2m"], "--timeout takes a whole number, not `2m`"),
        (&["daemon", "hold", "--until", "tomorrow"], "--until takes a whole number, not `tomorrow`"),
        (&["read", "t", "a", "--lines", "many"], "--lines takes a whole number, not `many`"),
        (&["approve", "t", "a", "ap1", "yes"], "CHOICE takes a whole number, not `yes`"),
        (&["activity", "t", "--before", "x"], "--before takes a whole number, not `x`"),
        (&["activity", "t", "--limit", "-1"], "--limit takes a whole number, not `-1`"),
        (&["job", "wait", "j1", "--timeout", "-30"], "--timeout takes a whole number, not `-30`"),
        (&["job", "log", "j1", "--tail", "end"], "--tail takes a whole number, not `end`"),
        (&["job", "list", "t", "--last", "5", "--last", "9"], "--last takes a whole number, given once, not `5` and `9`"),
        (&["screen", "start", "s", "--width", "wide"], "--width takes a whole number, not `wide`"),
        (&["screen", "start", "s", "--height", "800", "--height", "600"], "--height takes a whole number, given once, not `800` and `600`"),
        (&["slot", "exec", "build", "--timeout", "1h", "--", "true"], "--timeout takes a whole number, not `1h`"),
        (&["slot", "exec", "build", "--places", "-2", "--", "true"], "--places takes a whole number, not `-2`"),
        (&["lock", "exec", "db", "--timeout", "x", "--", "true"], "--timeout takes a whole number, not `x`"),
    ];
    let oa = |args: &[&str]| {
        let mut oa = Command::new(env!("CARGO_BIN_EXE_oa"));
        oa.args(args)
            .env("HOME", dir.join("home"))
            .env("OLO_ARMADA_STATE_DIR", dir.join("state"))
            .env("OLO_ARMADA_SOCK", &sock)
            .env("XDG_RUNTIME_DIR", dir.join("rt"));
        for k in ["OLO_ARMADA_AGENT", "OLO_ARMADA_TREE", "OLO_ARMADA_SESSION", "XDG_STATE_HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME"] {
            oa.env_remove(k);
        }
        oa
    };
    for (args, words) in cases {
        let out = oa(args).output().unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "oa {}: exit {:?}, said {said:?}", args.join(" "), out.status.code());
        assert!(said.contains(words), "oa {}: said {said:?}, not {words:?}", args.join(" "));
        assert!(
            matches!(listener.accept(), Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock),
            "oa {}: it connected to the daemon's socket, refused as it was",
            args.join(" ")
        );
    }

    // (A screen's command, its own `--width` too: asked of the daemon as it is, the screen's
    // numbers read before `--` alone. Before, the command's `--width 600` was the screen's.)
    let asked_for: &[(&[&str], u64, &[&str])] = &[
        (&["screen", "start", "s", "--", "prog", "--width", "wide"], 1280, &["prog", "--width", "wide"]),
        (&["screen", "start", "s", "--width", "800", "--", "prog", "--width", "600"], 800, &["prog", "--width", "600"]),
        (&["screen", "start", "s", "--", "prog", "--width"], 1280, &["prog", "--width"]),
    ];
    for (args, width, command) in asked_for {
        let mut child = oa(args).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
        let until = Instant::now() + Duration::from_secs(30);
        let conn = loop {
            match listener.accept() {
                Ok((conn, _)) => break conn,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < until && child.try_wait().unwrap().is_none() => std::thread::sleep(Duration::from_millis(20)),
                Err(e) => {
                    let _ = child.kill();
                    let said = child.wait_with_output().map(|o| String::from_utf8_lossy(&o.stderr).into_owned()).unwrap_or_default();
                    panic!("oa {}: never asked the daemon ({e}), said {said:?}", args.join(" "));
                }
            }
        };
        conn.set_nonblocking(false).unwrap();
        conn.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        let mut line = String::new();
        std::io::BufReader::new(&conn).read_line(&mut line).unwrap();
        drop(conn);
        let _ = child.wait();
        let asked: serde_json::Value = serde_json::from_str(&line).unwrap_or_else(|e| panic!("oa {}: asked {line:?}: {e}", args.join(" ")));
        fn screen(v: &serde_json::Value) -> Option<&serde_json::Value> {
            match v {
                serde_json::Value::Object(o) if o.contains_key("initial_command") => Some(v),
                serde_json::Value::Object(o) => o.values().find_map(screen),
                _ => None,
            }
        }
        let made = screen(&asked).unwrap_or_else(|| panic!("oa {}: asked no screen: {asked}", args.join(" ")));
        assert_eq!((&made["width"], &made["initial_command"]), (&serde_json::json!(width), &serde_json::json!(command)), "oa {}: asked {asked}", args.join(" "));
    }
}
