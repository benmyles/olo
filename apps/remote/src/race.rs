//! Connects over ssh by several connections at once, and keeps the one that
//! carries most.
//!
//! Far networks spread connections over parallel lines by their ports, and
//! one of those lines may lose every tenth packet: its connections carry
//! 15 KB a second where the others carry 3 MB, for as long as they last, and
//! a ping shows nothing of it. (Measured to a host 220 ms away, 2026-12-20:
//! 18 of 40 connections.) Which line a connection gets is chance, so here it
//! gets several chances.

use std::{
    io::{Read as _, Write as _},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use anyhow::Context as _;
use olo_interface::remote::Connection as Won;

/// How many connections start at once, and how often as many again, when
/// none has carried its load in `LATE`.
const AT_ONCE: usize = 5;
const WAVES: usize = 3;
const LATE: Duration = Duration::from_secs(5);
/// What each carries to show what it can: from there, and to there. (It also
/// brings TCP up to speed, before the first picture.)
const DOWN: usize = 256 << 10;
const UP: usize = 32 << 10;

/// Runs `command` on `host`, by the connection that did best. `gone`: nobody
/// wants it any more.
pub fn connect(host: &str, command: &str, gone: &AtomicBool) -> anyhow::Result<Won> {
    by("ssh", host, command, gone)
}

fn by(program: &str, host: &str, command: &str, gone: &AtomicBool) -> anyhow::Result<Won> {
    // (It loads the line both ways, and goes on when it's told it has won.)
    let tried = format!("head -c {DOWN} /dev/urandom & head -c {UP} >/dev/null; wait; echo; read -r won && {command}");
    let (tell, told) = mpsc::channel();
    let mut tries: Vec<Option<Child>> = Vec::new();
    let mut lost = 0;
    let mut waves = 0;
    let mut next = Instant::now();
    let won = loop {
        if waves < WAVES && Instant::now() >= next {
            waves += 1;
            next = Instant::now() + LATE;
            for _ in 0..AT_ONCE {
                tries.push(Some(try_one(program, host, &tried, tries.len(), tell.clone())?));
            }
        }
        match told.recv_timeout(Duration::from_millis(250)) {
            Ok((n, Some((to, from, said)))) => {
                let child = tries[n].take().context("a connection came twice")?;
                break Some((Won { child, to, from }, said));
            }
            Ok((_, None)) => lost += 1,
            Err(_) => {}
        }
        // (All refused: ssh has something to ask the person, or to say.)
        if lost == tries.len() || gone.load(Ordering::Relaxed) {
            break None;
        }
    };
    for mut child in tries.into_iter().flatten() {
        let _ = child.kill();
        let _ = child.wait();
    }
    anyhow::ensure!(!gone.load(Ordering::Relaxed), "given up");
    let Some((mut won, said)) = won else { return one(program, host, command) };
    won.to.write_all(b"\n")?;
    // (What ssh and the program say goes where this one's does.)
    std::thread::spawn(move || {
        let mut said = said;
        let _ = std::io::copy(&mut said, &mut std::io::stderr());
    });
    Ok(won)
}

type Tried = (usize, Option<(ChildStdin, ChildStdout, std::process::ChildStderr)>);

fn try_one(program: &str, host: &str, tried: &str, n: usize, tell: mpsc::Sender<Tried>) -> anyhow::Result<Child> {
    let mut child = ssh(program, host, tried, &["-o", "BatchMode=yes", "-o", "ControlMaster=no", "-o", "ControlPath=none"]).stderr(Stdio::piped()).spawn().context("couldn't start ssh")?;
    let mut to = child.stdin.take().context("no way to it")?;
    let mut from = child.stdout.take().context("no way from it")?;
    let said = child.stderr.take().context("nothing said by it")?;
    std::thread::spawn(move || {
        let mut load = || -> std::io::Result<()> {
            to.write_all(&[0; UP])?;
            to.flush()?;
            from.read_exact(&mut vec![0; DOWN + 1])
        };
        let did = load().is_ok();
        let _ = tell.send((n, did.then_some((to, from, said))));
    });
    Ok(child)
}

fn one(program: &str, host: &str, command: &str) -> anyhow::Result<Won> {
    let mut child = ssh(program, host, command, &[]).spawn().context("couldn't start ssh")?;
    let (to, from) = (child.stdin.take().context("no way to it")?, child.stdout.take().context("no way from it")?);
    Ok(Won { child, to, from })
}

pub fn ssh(program: &str, host: &str, command: &str, with: &[&str]) -> Command {
    let mut ssh = Command::new(program);
    // (A connection that has gone is given up in 15 s, not hours.)
    ssh.args(["-T", "-o", "ServerAliveInterval=5", "-o", "ServerAliveCountMax=3", "-o", "ConnectTimeout=15"]).args(with);
    ssh.args(["--", host]).arg(format!("exec sh -c {}", crate::quoted(command)));
    ssh.stdin(Stdio::piped()).stdout(Stdio::piped());
    ssh
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    fn ssh_that(name: &str, does: &str) -> std::path::PathBuf {
        let folder = std::env::temp_dir().join(format!("olo-race-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let at = folder.join("ssh");
        std::fs::write(&at, format!("#!/bin/sh\ncd {}\nfor last; do :; done\n{does}", folder.display())).unwrap();
        std::fs::set_permissions(&at, std::fs::Permissions::from_mode(0o755)).unwrap();
        at
    }

    /// Runs `cat` there: what is written to it comes back, and nothing else.
    fn goes_there_and_back(ssh: &std::path::Path) {
        let Won { mut child, mut to, mut from } = by(ssh.to_str().unwrap(), "host", "exec cat", &AtomicBool::new(false)).unwrap();
        to.write_all(b"hello").unwrap();
        drop(to);
        let mut back = String::new();
        from.read_to_string(&mut back).unwrap();
        assert_eq!(back, "hello");
        assert!(child.wait().unwrap().success());
        std::fs::remove_dir_all(ssh.parent().unwrap()).unwrap();
    }

    /// Four connections that carry nothing don't hold up the fifth, and
    /// nothing of the trial is taken for what the program says.
    #[test]
    fn a_connection_that_carries_is_found_among_those_that_do_not() {
        goes_there_and_back(&ssh_that("stuck", "for n in 1 2 3 4; do mkdir $n 2>/dev/null && exec cat >/dev/null; done\nexec sh -c \"$last\"\n"));
    }

    /// Where ssh must ask for a password, the one connection that may ask
    /// is made.
    #[test]
    fn a_host_that_asks_for_a_password_still_works() {
        goes_there_and_back(&ssh_that("asks", "case \"$*\" in *BatchMode=yes*) exit 255;; esac\nexec sh -c \"$last\"\n"));
    }
}
