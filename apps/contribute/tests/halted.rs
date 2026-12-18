//! An agent halted with Ctrl+C leaves a shell in its tab.

use std::{
    fs::File,
    io::{Read as _, Write as _},
    os::{fd::FromRawFd as _, unix::fs::PermissionsExt as _, unix::process::CommandExt as _},
};

/// The fault it catches: the tab closing, or going dead, as the agent in
/// it is halted; and an agent Terminal takes for an idle shell, whose tab
/// it closes without asking.
#[test]
fn a_halted_agent_leaves_a_shell() {
    let dir = tempfile::tempdir().unwrap();
    let shell = dir.path().join("shell");
    std::fs::write(&shell, "#!/bin/sh\necho shell-in-$(basename \"$PWD\")\n").unwrap();
    std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
    let folder = dir.path().join("worktree");
    std::fs::create_dir(&folder).unwrap();
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_olo-contribute"));
    // (The sleep is a hang guard: Ctrl+C ends it.)
    command.args(["--run-agent", "/bin/sh", "-c", "echo ready; exec sleep 75"]).env("SHELL", &shell).current_dir(&folder);

    let mut fd = 0;
    // SAFETY: the child only execs; its command was made before the fork.
    let pid = unsafe { libc::forkpty(&mut fd, std::ptr::null_mut(), std::ptr::null(), std::ptr::null()) };
    assert!(pid >= 0);
    if pid == 0 {
        let _ = command.exec();
        // SAFETY: nothing else is to run in this copy of the test.
        unsafe { libc::_exit(127) };
    }
    // SAFETY: the terminal's own end, which nothing else closes.
    let mut terminal = unsafe { File::from_raw_fd(fd) };
    let mut said = Vec::new();
    let mut byte = [0];
    while !String::from_utf8_lossy(&said).contains("ready") && terminal.read(&mut byte).is_ok_and(|n| n == 1) {
        said.push(byte[0]);
    }
    // SAFETY: `fd` is open while `terminal` is.
    assert_ne!(unsafe { libc::tcgetpgrp(fd) }, pid, "the agent is a program in the tab, not the tab's own shell");
    terminal.write_all(&[3]).unwrap();
    // (A terminal whose last program has gone answers with an error.)
    while terminal.read(&mut byte).is_ok_and(|n| n == 1) {
        said.push(byte[0]);
    }
    // SAFETY: our own child.
    unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) };
    let said = String::from_utf8_lossy(&said);
    assert!(said.contains("shell-in-worktree"), "{said}");
}
