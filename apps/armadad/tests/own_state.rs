//! A daemon on a state folder of its own (a test's, the live suite's) changes nothing of the
//! account's outside it. What an older build left in `~/.ssh` is cleared by the account's own
//! daemon alone, on its default state folder.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const INCLUDE: &str = "Include ~/.ssh/olo-armada-keys.conf\n\nHost build\n  User sam\n";

/// A HOME with what an older build left in `~/.ssh`, and a daemon started in it on `state`
/// until its socket is there: what is left in `~/.ssh` after.
fn ssh_after_a_start(home: &Path, state: &Path) -> (bool, String) {
    let ssh = home.join(".ssh");
    std::fs::create_dir_all(&ssh).unwrap();
    std::fs::write(ssh.join("olo-armada-keys.conf"), "Host *\n  IdentityAgent x\n").unwrap();
    std::fs::write(ssh.join("config"), INCLUDE).unwrap();
    let sock = state.join("armadad.sock");
    let runtime = home.join("rt");
    std::fs::create_dir_all(&runtime).unwrap();
    let mut daemon = Command::new(env!("CARGO_BIN_EXE_olo-armadad"))
        .arg("daemon")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("USER", "olo-test")
        .env("OLO_ARMADA_STATE_DIR", state)
        .env("OLO_ARMADA_SOCK", &sock)
        .env("XDG_STATE_HOME", home.join("xdg"))
        .env("XDG_RUNTIME_DIR", &runtime)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let end = Instant::now() + Duration::from_secs(30);
    while !sock.exists() {
        assert!(Instant::now() < end, "its socket never came");
        assert!(daemon.try_wait().unwrap().is_none(), "it ended as it started");
        std::thread::sleep(Duration::from_millis(50));
    }
    // (Its clean-up is done before it listens.)
    let _ = daemon.kill();
    let _ = daemon.wait();
    (ssh.join("olo-armada-keys.conf").exists(), std::fs::read_to_string(ssh.join("config")).unwrap())
}

#[test]
fn a_daemon_on_a_state_of_its_own_leaves_the_accounts_ssh_alone() {
    let dir = PathBuf::from("/var/tmp").join(format!("olo-own-state-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);

    let home = dir.join("scratch");
    assert_eq!(ssh_after_a_start(&home, &dir.join("scratch-state")), (true, INCLUDE.to_owned()), "a scratch daemon changed ~/.ssh");

    // (The account's own: the same, on its default state folder.)
    let home = dir.join("own");
    let (kept, config) = ssh_after_a_start(&home, &home.join(".local/state/olo-armada"));
    assert!(!kept, "the account's own daemon left an older build's keys file");
    assert_eq!(config, "Host build\n  User sam\n");

    let _ = std::fs::remove_dir_all(&dir);
}
