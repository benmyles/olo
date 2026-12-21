//! `olo-remote HOST --follow` against another computer that is a folder
//! here: `ssh` is a script that runs what it's given with that folder as
//! its home, so what is run there (setting it up, `olo-outside --follow`)
//! is the real thing, and `olo-outside` there is a script that says what
//! each test has it say.

use std::{
    io::{BufRead as _, BufReader, Write as _},
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc,
    time::Duration,
};

use olo_protocol::far::Described;
use olo_system::far::{Ask, Line, Say};

/// Only ends a broken test.
const HANG: Duration = Duration::from_secs(75);
const HOST: &str = "me@there";

/// `olo-outside` there: says its build, then what `said` holds, then waits
/// for its end.
const OUTSIDE: &str = r#"#!/bin/sh
[ "$1" = --follow ] || exit 2
printf '{"Hello":{"build":"%s"}}\n' "$(cat "$HOME/olo-host/BUILD")"
[ -f "$HOME/said" ] && cat "$HOME/said"
exec cat >/dev/null
"#;

struct Computers {
    root: PathBuf,
}

impl Computers {
    fn new(name: &str) -> Computers {
        let root = PathBuf::from(format!("/var/tmp/olo-following-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["bin", "here", "there", "package/olo-host"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let ssh = root.join("bin/ssh");
        std::fs::write(&ssh, "#!/bin/sh\nfor last; do :; done\nexport HOME=\"$THERE\"\nexec sh -c \"$last\"\n").unwrap();
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
        Computers { root }
    }

    fn there(&self) -> PathBuf {
        self.root.join("there")
    }

    /// This computer's package of Olo's programs, of `build`.
    fn package(&self, build: &str) {
        let dir = self.root.join("package/olo-host");
        std::fs::write(dir.join("olo-outside"), OUTSIDE).unwrap();
        std::fs::set_permissions(dir.join("olo-outside"), std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(dir.join("BUILD"), build).unwrap();
        let made = Command::new("tar").args(["-czf", "olo-host.tar.gz", "olo-host"]).current_dir(self.root.join("package")).status().unwrap();
        assert!(made.success());
        std::fs::write(self.root.join("package/olo-host.build"), format!("{build}\n")).unwrap();
    }

    /// Olo's programs there, of `build`, as if set up before.
    fn set_up_there(&self, build: &str) {
        let dir = self.there().join("olo-host");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("olo-outside"), OUTSIDE).unwrap();
        std::fs::set_permissions(dir.join("olo-outside"), std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(dir.join("BUILD"), build).unwrap();
    }

    /// `olo-remote` here, with that computer reached by the `ssh` above.
    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_olo-remote"));
        command
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", self.root.join("bin").display()))
            .env("HOME", self.root.join("here"))
            .env("THERE", self.there())
            .env("OLO_HOST_PACKAGE", self.root.join("package/olo-host.tar.gz"));
        command
    }

    fn follow(&self) -> Follower {
        let mut child = self
            .command()
            .args([HOST, "--follow"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let (tx, says) = mpsc::channel();
        let out = child.stdout.take().unwrap();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if let Ok(say) = serde_json::from_str::<Say>(&line) {
                    let _ = tx.send(say);
                }
            }
        });
        Follower { to: child.stdin.take(), child, says }
    }

    /// What this computer keeps on disk of that one.
    fn described(&self) -> Described {
        let file = self.root.join("here/.cache/olo/computers").join(format!("{HOST}.json"));
        serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap()
    }
}

impl Drop for Computers {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

struct Follower {
    child: Child,
    to: Option<ChildStdin>,
    says: mpsc::Receiver<Say>,
}

impl Follower {
    /// The first line of the connection that `want` takes.
    fn until<T>(&self, mut want: impl FnMut(&Line) -> Option<T>) -> T {
        loop {
            if let Say::Line(line) = self.says.recv_timeout(HANG).expect("the follower said nothing more")
                && let Some(t) = want(&line)
            {
                return t;
            }
        }
    }

    /// Why giving it Olo's programs failed, when it says.
    fn failure(&self) -> String {
        loop {
            if let Say::SetUpFailed(why) = self.says.recv_timeout(HANG).expect("the follower said nothing more") {
                return why;
            }
        }
    }

    fn ask(&mut self, what: &Ask) {
        let to = self.to.as_mut().unwrap();
        writeln!(to, "{}", serde_json::to_string(what).unwrap()).unwrap();
    }
}

impl Drop for Follower {
    fn drop(&mut self) {
        // (Its input's end ends it.)
        self.to = None;
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn olo_host(there: &Path) -> String {
    std::fs::read_to_string(there.join("olo-host/BUILD")).unwrap_or_default()
}

/// A computer with none of Olo's programs is set up when asked, and one
/// with another build is updated: each then connects, with this computer's
/// build in `~/olo-host` and nothing else left there.
#[test]
fn a_computer_is_set_up_and_updated() {
    let computers = Computers::new("set-up");
    computers.package("new");
    let there = computers.there();

    let mut follower = computers.follow();
    follower.until(|line| matches!(line, Line::NotSetUp { package: true }).then_some(()));
    follower.ask(&Ask::SetUp);
    let of = follower.until(|line| if let Line::SettingUp { sent, of } = line { (sent == of).then_some(*of) } else { None });
    assert!(of > 0);
    follower.until(|line| matches!(line, Line::Up).then_some(()));
    assert_eq!(olo_host(&there), "new");
    drop(follower);

    computers.set_up_there("old");
    let mut follower = computers.follow();
    follower.until(|line| matches!(line, Line::OtherBuild { package: true }).then_some(()));
    follower.ask(&Ask::SetUp);
    follower.until(|line| matches!(line, Line::Up).then_some(()));
    assert_eq!(olo_host(&there), "new");
    drop(follower);

    // (And from a command line.)
    computers.set_up_there("old");
    let set_up = computers.command().args([HOST, "--set-up"]).output().unwrap();
    assert!(set_up.status.success(), "{}", String::from_utf8_lossy(&set_up.stderr));
    assert_eq!(olo_host(&there), "new");

    let mut left: Vec<_> = std::fs::read_dir(&there).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    left.sort();
    assert_eq!(left, ["olo-host"]);
}

/// What another computer says of itself is taken no further than it should
/// go: no icon that names a file here, no file name that isn't one in its
/// desktop folder, no more of them than are shown, and no line longer than
/// any it should say, which ends the connection.
/// A copy that fails leaves what was there as it was, and says why: the
/// set-up alert shows it and offers Try Again.
#[test]
fn a_failed_update_says_why_and_keeps_what_was_there() {
    let computers = Computers::new("fails");
    computers.package("new");
    std::fs::write(computers.root.join("package/olo-host.tar.gz"), b"not a package").unwrap();
    computers.set_up_there("old");

    let mut follower = computers.follow();
    follower.until(|line| matches!(line, Line::OtherBuild { package: true }).then_some(()));
    follower.ask(&Ask::SetUp);
    assert_eq!(follower.failure(), "The package couldn't be unpacked there.");
    follower.until(|line| matches!(line, Line::OtherBuild { package: true }).then_some(()));
    assert_eq!(olo_host(&computers.there()), "old");
}

#[test]
fn what_a_computer_says_is_held_to_what_it_has() {
    let computers = Computers::new("held");
    computers.package("b1");
    computers.set_up_there("b1");
    let apps = serde_json::json!({"Apps": [
        {"id": "a", "name": "Notes\u{7}", "icon": "/home/me/.ssh/id_ed25519", "categories": [], "command": ["notes"]},
        {"id": "b", "name": "Nothing to run", "icon": "", "categories": [], "command": []},
    ]});
    let mut files: Vec<_> = ["plan.txt", "../up", "a/b", ".", ""].iter().map(|n| serde_json::json!({"name": n, "dir": false, "size": 1, "mode": 420, "modified": null})).collect();
    files.extend((0..600).map(|i| serde_json::json!({"name": format!("f{i:03}"), "dir": false, "size": 1, "mode": 420, "modified": null})));
    let desktop = serde_json::json!({"Desktop": {"home": "/home/me", "files": files}});
    let said = format!("{apps}\n{desktop}\n{}\n{}\n", "a".repeat(9 << 20), serde_json::json!({"Apps": []}));
    std::fs::write(computers.there().join("said"), said).unwrap();

    let follower = computers.follow();
    follower.until(|line| matches!(line, Line::Up).then_some(()));
    follower.until(|line| matches!(line, Line::Lost(_)).then_some(()));
    let described = computers.described();
    assert_eq!(described.apps.len(), 1, "the app after the long line was taken");
    assert_eq!((described.apps[0].name.as_str(), described.apps[0].icon.as_str()), ("Notes", ""));
    assert_eq!(described.home, "/home/me");
    assert_eq!(described.desktop.len(), 500);
    assert_eq!(described.desktop[0].name, "plan.txt");
    assert!(described.desktop.iter().all(|f| f.name == "plan.txt" || f.name.starts_with('f')));
}
