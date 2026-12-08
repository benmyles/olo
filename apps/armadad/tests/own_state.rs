//! A daemon on a state folder of its own (a test's, the live suite's) changes nothing of the
//! account's outside it. What an older build left in `~/.ssh` is cleared by the account's own
//! daemon alone, on its default state folder. And what a host keeps in the state folder is
//! kept through a start and an update in place: the `~/.ssh` an older build gave each agent,
//! named by `oa status`, its private keys by their files' names alone.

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

/// An agent's own `~/.ssh` from a build before ARMADA-HOST-15 (an agent pruned before, whose
/// pasted files a start sweeps away) is there after a start and after an update in place,
/// byte for byte; `oa status` names it, and the private keys in it by their files' names,
/// never what is in them.
#[test]
fn an_agents_old_ssh_folder_is_kept_and_named() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = PathBuf::from("/var/tmp").join(format!("olo-old-ssh-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (home, state) = (dir.join("home"), dir.join("state"));
    let agent = state.join("agents/a0123456789");
    let ssh = agent.join("ssh");
    const KEY: &str = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAAnot-a-real-key\n-----END OPENSSH PRIVATE KEY-----\n";
    let kept: [(&str, &str, u32); 4] = [("config", "Host build\n  User sam\n", 0o644), ("id_agent", KEY, 0o600), ("known_hosts", "build ssh-ed25519 AAAA\n", 0o644), ("work/deploy_key", KEY, 0o600)];
    std::fs::create_dir_all(ssh.join("work")).unwrap();
    for (name, text, mode) in kept {
        std::fs::write(ssh.join(name), text).unwrap();
        std::fs::set_permissions(ssh.join(name), std::fs::Permissions::from_mode(mode)).unwrap();
    }
    // (Pasted files of the same agent, pruned before: swept away at a start, which says the
    // sweep has run.)
    std::fs::create_dir_all(agent.join("files")).unwrap();
    std::fs::write(agent.join("files/note.txt"), "pasted").unwrap();
    let runtime = home.join("rt");
    std::fs::create_dir_all(&runtime).unwrap();
    let sock = state.join("armadad.sock");
    let with_env = |cmd: &mut Command| {
        cmd.env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &home)
            .env("USER", "olo-test")
            .env("OLO_ARMADA_STATE_DIR", &state)
            .env("OLO_ARMADA_SOCK", &sock)
            .env("XDG_RUNTIME_DIR", &runtime);
    };
    let mut start = Command::new(env!("CARGO_BIN_EXE_olo-armadad"));
    start.arg("daemon").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    with_env(&mut start);
    let mut daemon = start.spawn().unwrap();
    let status = || {
        let mut oa = Command::new(env!("CARGO_BIN_EXE_olo-armadad"));
        oa.arg("status");
        with_env(&mut oa);
        oa.output().ok().filter(|out| out.status.success()).map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
    };
    let answered = |daemon: &mut std::process::Child| {
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(said) = status() {
                return said;
            }
            assert!(Instant::now() < end, "the daemon never answered");
            assert!(daemon.try_wait().unwrap().is_none(), "the daemon ended");
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    let said = answered(&mut daemon);
    let end = Instant::now() + Duration::from_secs(30);
    while agent.join("files").exists() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
    let swept = !agent.join("files").exists();
    // (Updated in place, as a release does: the same.)
    // SAFETY: a signal to the daemon this test started.
    unsafe { libc::kill(daemon.id() as i32, libc::SIGURG) };
    std::thread::sleep(Duration::from_millis(500));
    let said_after = answered(&mut daemon);
    let _ = daemon.kill();
    let _ = daemon.wait();
    let left: Vec<_> = kept.iter().map(|(name, _, _)| (std::fs::read_to_string(ssh.join(name)).ok(), std::fs::metadata(ssh.join(name)).ok().map(|m| m.permissions().mode() & 0o777))).collect();
    let _ = std::fs::remove_dir_all(&dir);

    assert!(swept, "the start's sweep never ran");
    for (n, (name, text, mode)) in kept.iter().enumerate() {
        assert_eq!(left[n], (Some((*text).to_owned()), Some(*mode)), "{name} wasn't kept as it was");
    }
    for said in [said, said_after] {
        assert!(
            said.contains("1 agent had an ~/.ssh of its own") && said.contains(&ssh.display().to_string()) && said.contains("private keys: id_agent, work/deploy_key"),
            "oa status didn't name the old folder and its keys:\n{said}"
        );
        assert!(!said.contains("not-a-real-key") && !said.contains("User sam"), "oa status said what is in the folder:\n{said}");
    }
}
