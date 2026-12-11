use std::fs;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::process::Command;

use olo_armada_elevation_wire::{ACCOUNT, wire};

use olo_armada_host_identity::{INSTALL_BIN_PATH as ARMADA, SERVICE_NAME};
const SUDO: &str = "/usr/bin/sudo";

#[derive(Debug, PartialEq, Eq)]
struct Stat {
    parent: i32,
    start: u64,
}

pub struct Run {
    pub pid: i32,
    pub start: u64,
    pub spawn: u64,
    pub life: OwnedFd,
    pub daemon: OwnedFd,
    parent: i32,
}

impl Run {
    pub fn identify(pid: i32, start: u64, spawn: u64) -> io::Result<Self> {
        let life = pidfd(pid)?;
        let observer = stat(pid)?;
        let parent = daemon_pid()?;
        let daemon = pidfd(parent)?;
        if observer.parent != parent || observer.start != start || user_id(pid)? != account_uid()? || !same_exe(pid, ARMADA)? || !is_init(pid)? || !alive(&life)? {
            return Err(io::Error::other("the selected run has ended or is not an Armada run"));
        }
        Ok(Self { pid, start, spawn, life, daemon, parent })
    }

    pub fn is_live(&self) -> io::Result<bool> {
        Ok(alive(&self.daemon)? && alive(&self.life)? && stat(self.pid)?.parent == self.parent)
    }

    pub fn permits(&self, stream: &OwnedFd) -> io::Result<bool> {
        let peer = wire::peer(stream)?;
        let life = peer_life(stream)?;
        if !same_exe(peer.pid, SUDO)? || !alive(&life)? {
            return Ok(false);
        }
        let mut pid = peer.pid;
        let mut life = life;
        let mut seen = Vec::new();
        for _ in 0..128 {
            if pid == self.pid {
                if stat(pid)?.start != self.start || !alive(&self.life)? {
                    return Ok(false);
                }
                // Check again once we have the whole chain. A PID that exited or a
                // process that moved out of the chain while we read it is no proof.
                for (child, record, handle) in seen {
                    if !alive(&handle)? || stat(child)? != record {
                        return Ok(false);
                    }
                }
                return alive(&self.life);
            }
            let record = stat(pid)?;
            if record.parent <= 1 || record.parent == pid || !alive(&life)? {
                return Ok(false);
            }
            let parent = record.parent;
            seen.push((pid, record, life));
            pid = parent;
            life = pidfd(pid)?;
        }
        Ok(false)
    }
}

pub fn account_uid() -> io::Result<u32> {
    // The supported dedicated account is local. Never resolve it with a
    // caller-supplied NSS name or regard a second passwd entry as equivalent.
    let passwd = fs::read_to_string("/etc/passwd")?;
    let mut records = passwd.lines().filter_map(|line| line.strip_prefix(ACCOUNT).and_then(|rest| rest.strip_prefix(':')));
    let uid = records.next().and_then(|line| line.split(':').nth(1)).and_then(|value| value.parse::<u32>().ok());
    match uid {
        Some(uid) if uid != 0 && records.next().is_none() => Ok(uid),
        _ => Err(io::Error::other("the dedicated Olo Agent Armada account is missing or invalid")),
    }
}

pub fn daemon_peer(stream: &OwnedFd, peer: libc::ucred) -> io::Result<bool> {
    let life = peer_life(stream)?;
    Ok(peer.uid == account_uid()? && same_exe(peer.pid, ARMADA)? && peer.pid == daemon_pid()? && alive(&life)?)
}

fn daemon_pid() -> io::Result<i32> {
    let output = Command::new("/usr/bin/systemctl").args(["show", "--property=MainPID", "--value", SERVICE_NAME]).env_clear().output()?;
    if !output.status.success() {
        return Err(io::Error::other("cannot confirm the Armada system service"));
    }
    let pid = String::from_utf8_lossy(&output.stdout).trim().parse::<i32>().ok();
    pid.filter(|pid| *pid > 1).ok_or_else(|| io::Error::other("the Armada system service is down"))
}

fn user_id(pid: i32) -> io::Result<u32> {
    let status = fs::read_to_string(format!("/proc/{pid}/status"))?;
    status.lines().find_map(|line| line.strip_prefix("Uid:")).and_then(|values| values.split_whitespace().next()).and_then(|uid| uid.parse().ok()).ok_or_else(invalid_proc)
}

fn is_init(pid: i32) -> io::Result<bool> {
    Ok(fs::read(format!("/proc/{pid}/cmdline"))?.split(|byte| *byte == 0).nth(1) == Some(b"agent-init"))
}

fn same_exe(pid: i32, expected: &str) -> io::Result<bool> {
    let expected = fs::metadata(expected)?;
    let actual = fs::metadata(format!("/proc/{pid}/exe"))?;
    Ok(expected.uid() == 0 && expected.mode() & 0o022 == 0 && (expected.dev(), expected.ino()) == (actual.dev(), actual.ino()))
}

fn stat(pid: i32) -> io::Result<Stat> {
    let report = fs::read(format!("/proc/{pid}/stat"))?;
    // comm may contain spaces, parentheses or bytes that are not UTF-8.
    let end = report.iter().rposition(|byte| *byte == b')').ok_or_else(invalid_proc)?;
    let fields = std::str::from_utf8(&report[end + 1..]).map_err(|_| invalid_proc())?;
    let mut fields = fields.split_ascii_whitespace();
    let parent = fields.nth(1).and_then(|v| v.parse().ok()).ok_or_else(invalid_proc)?;
    let start = fields.nth(17).and_then(|v| v.parse().ok()).ok_or_else(invalid_proc)?;
    Ok(Stat { parent, start })
}

fn invalid_proc() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "cannot read the kernel process identity")
}

fn pidfd(pid: i32) -> io::Result<OwnedFd> {
    if pid <= 1 {
        return Err(invalid_proc());
    }
    wire::fd(unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) } as i32)
}

fn peer_life(stream: &OwnedFd) -> io::Result<OwnedFd> {
    let mut raw = -1i32;
    let mut length = std::mem::size_of_val(&raw) as libc::socklen_t;
    wire::result(unsafe { libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERPIDFD, (&raw mut raw).cast(), &mut length) })?;
    wire::fd(raw)
}

pub fn alive(handle: &OwnedFd) -> io::Result<bool> {
    let mut poll = libc::pollfd { fd: handle.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    Ok(wire::result(unsafe { libc::poll(&mut poll, 1, 0) })? == 0)
}
