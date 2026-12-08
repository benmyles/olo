//! A counted slot (`oa slot exec NAME -- CMD`) is given back whatever becomes of the `oa`
//! that asked for it: one killed while it holds the slot, and one killed while it waits in
//! the queue (as an `oa` that gave up waiting was, every time one waited over 130 s), leave
//! the slot to the next. Before, both kept it for good, and this host's `build` slot was
//! held by processes long gone (2026-12-08).

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use olo_armada_proto::{AuthLevel, CallerContext, Request, ResponseData, RpcEnvelope, SlotInfo, UserIdentity};

struct Daemon {
    child: Child,
    dir: PathBuf,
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
    fn start() -> Daemon {
        use std::os::unix::fs::DirBuilderExt as _;
        let dir = PathBuf::from(format!("/var/tmp/olo-armadad-slots-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for d in ["home", "state", "rt", "bin"] {
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir.join(d)).unwrap();
        }
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_olo-armadad"), dir.join("bin/oa")).unwrap();
        let sock = dir.join("state/armadad.sock");
        let child = Command::new(env!("CARGO_BIN_EXE_olo-armadad"))
            .arg("daemon")
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", dir.join("home"))
            .env("USER", "olo-test")
            .env("OLO_ARMADA_STATE_DIR", dir.join("state"))
            .env("OLO_ARMADA_SOCK", &sock)
            .env("XDG_RUNTIME_DIR", dir.join("rt"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let daemon = Daemon { child, dir, sock };
        let by = Instant::now() + Duration::from_secs(30);
        while daemon.slot().is_none() {
            assert!(Instant::now() < by, "the daemon never answered");
            std::thread::sleep(Duration::from_millis(50));
        }
        daemon
    }

    /// The `build` slot as the daemon tells it.
    fn slot(&self) -> Option<SlotInfo> {
        let user = UserIdentity { handle: "olo-test".into(), email: String::new(), display_name: "olo-test".into(), auth_level: AuthLevel::LocalPeer { uid: unsafe { libc::getuid() } } };
        let reply = olo_armadad::server::unix_rpc(&self.sock, &RpcEnvelope { id: 1, caller: CallerContext { user: Some(user), ..Default::default() }, request: Request::SlotList }).ok()?;
        match reply.data? {
            ResponseData::Slots(slots) => slots.into_iter().find(|s| s.name == "build"),
            _ => None,
        }
    }

    /// `oa ARGS…` as a person runs it, in a process group of its own.
    fn oa(&self, args: &[&str]) -> Command {
        use std::os::unix::process::CommandExt as _;
        let mut cmd = Command::new(self.dir.join("bin/oa"));
        cmd.args(args)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.dir.join("home"))
            .env("OLO_ARMADA_STATE_DIR", self.dir.join("state"))
            .env("OLO_ARMADA_SOCK", &self.sock)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        cmd
    }

    /// Waits till the `build` slot says what `said` looks for.
    fn until(&self, what: &str, said: impl Fn(&SlotInfo) -> bool) {
        let by = Instant::now() + Duration::from_secs(20);
        loop {
            let slot = self.slot();
            if slot.as_ref().is_some_and(&said) {
                return;
            }
            assert!(Instant::now() < by, "{what}: never so; the slot: {slot:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// `child` and all of its process group killed outright: nothing it could give back.
fn kill_outright(child: &mut Child) {
    // SAFETY: a process group of the test's own making.
    unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
    let _ = child.wait();
}

#[test]
fn a_slot_is_free_again_when_its_holder_or_one_waiting_is_killed() {
    let d = Daemon::start();
    assert!(d.oa(&["slot", "set", "build", "1"]).status().unwrap().success());
    let mut holder = d.oa(&["slot", "exec", "build", "--", "sleep", "600"]).spawn().unwrap();
    let held = format!("cli:{}", holder.id());
    d.until("the slot held", |s| s.held_by == [held.clone()]);
    let mut waiting = d.oa(&["slot", "exec", "build", "--", "true"]).spawn().unwrap();
    let queued = format!("cli:{}", waiting.id());
    d.until("the next waiting", |s| s.queued == [queued.clone()]);

    kill_outright(&mut waiting);
    kill_outright(&mut holder);
    let started = Instant::now();
    let next = d.oa(&["slot", "exec", "build", "--timeout", "20", "--", "true"]).status().unwrap();
    assert!(next.success(), "the next `oa slot exec` didn't get the slot (after {:?}): {:?}", started.elapsed(), d.slot());
    assert!(started.elapsed() < Duration::from_secs(10), "it waited {:?} for a slot nobody held", started.elapsed());
    d.until("nothing held or waiting", |s| s.held_by.is_empty() && s.queued.is_empty());
}
