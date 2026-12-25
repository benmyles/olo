//! Which program is on the other end of a loopback connection, read from
//! /proc: the socket's inode from `/proc/net/tcp`, then the process
//! holding it. The proxy (`intercept`) opens a provider's host only for
//! the pool's own clients, Claude Code and Codex; anything else that
//! inherited their proxy setting (a script Claude Code runs, which needn't
//! trust the pool's certificate) goes straight through, as without the
//! pool.

use olo_pal_core::{
    process::{Pid, ProcessInspector, ProcessInspectorTrait},
    telemetry::{SocketProto, SystemTelemetry, SystemTelemetryTrait},
};
use olo_sync::Mutex;
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
};

use crate::model::Provider;

/// A program: its process, executable and arguments.
#[derive(Debug, Clone)]
pub struct Program {
    pub pid: u32,
    pub exe: PathBuf,
    pub args: Vec<String>,
}

impl Program {
    /// Whether it is `provider`'s own client: Claude Code (its own build,
    /// kept in `…/claude/versions/`, or the npm package) or Codex (its
    /// binary, which the npm package also runs).
    pub fn is_client(&self, provider: Provider) -> bool {
        let name = |p: &str| Path::new(p).file_name().and_then(|n| n.to_str()).unwrap_or("").to_owned();
        let exe = self.exe.to_string_lossy();
        let (exe_name, arg0) = (name(&exe), self.args.first().map(|a| name(a)).unwrap_or_default());
        match provider {
            Provider::Claude => exe.contains("/claude/versions/") || exe_name == "claude" || arg0 == "claude" || self.args.iter().any(|a| a.contains("@anthropic-ai/claude-code")),
            Provider::Codex => exe_name == "codex" || arg0 == "codex",
            Provider::Antigravity => exe_name == "agy" || arg0 == "agy",
        }
    }
}

/// The program that made the connection from `peer` to `local` (both
/// loopback), if this user's and /proc says.
pub fn program(peer: SocketAddr, local: SocketAddr) -> Option<Program> {
    let inode = socket_inode(peer, local).filter(|&inode| inode != 0)?;
    let pid = holder(inode)?;
    let exe = ProcessInspector::executable(Pid(pid)).ok()?.path;
    // The npm client needs its arguments for identification. An
    // unreadable command line is a lookup miss, as is an exiting
    // process whose arguments have already gone.
    let cmd = ProcessInspector::command_line(Pid(pid)).ok()?;
    if cmd.is_empty() {
        return None;
    }
    let args = cmd.into_iter().filter(|a| !a.is_empty()).map(|a| a.to_string_lossy().into_owned()).collect();
    Some(Program { pid, exe, args })
}

/// The inode of the client's end of the connection.
fn socket_inode(peer: SocketAddr, local: SocketAddr) -> Option<u64> {
    let (SocketAddr::V4(_), SocketAddr::V4(_)) = (peer, local) else { return None };
    let sockets = SystemTelemetry::open_sockets().ok()?;
    sockets.into_iter().find_map(|s| (s.proto == SocketProto::Tcp4 && s.local == peer && s.remote == local).then_some(s.socket_id))
}

/// The processes found lately (most recent first): a client makes its
/// connections over and over, so they're looked at first.
static RECENT: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// The process holding socket `inode` among this user's.
fn holder(inode: u64) -> Option<u32> {
    let holds = |pid: u32| ProcessInspector::open_files(Pid(pid)).is_ok_and(|fds| fds.iter().any(|fd| fd.socket_id == Some(inode)));
    let recent = RECENT.lock().unwrap().clone();
    let found = recent.iter().copied().find(|&p| holds(p)).or_else(|| {
        let uid = ProcessInspector::current_uid();
        ProcessInspector::list_pids()
            .ok()?
            .into_iter()
            .filter(|&p| ProcessInspector::summary(p).is_ok_and(|s| s.uid == uid))
            .map(Pid::as_raw)
            .find(|&p| !recent.contains(&p) && holds(p))
    })?;
    let mut recent = RECENT.lock().unwrap();
    recent.retain(|&p| p != found);
    recent.insert(0, found);
    recent.truncate(8);
    Some(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn program(exe: &str, args: &[&str]) -> Program {
        Program { pid: 1, exe: exe.into(), args: args.iter().map(|a| (*a).to_owned()).collect() }
    }

    #[test]
    fn knows_the_clients() {
        let claude = program("/home/u/.local/share/claude/versions/2.1.314", &["claude", "-p", "hi"]);
        assert!(claude.is_client(Provider::Claude) && !claude.is_client(Provider::Codex));
        assert!(program("/usr/bin/node", &["node", "/usr/lib/node_modules/@anthropic-ai/claude-code/cli.js"]).is_client(Provider::Claude));
        let codex = program("/home/u/.codex/packages/standalone/releases/0.166.0-aarch64-unknown-linux-musl/bin/codex", &["codex", "exec"]);
        assert!(codex.is_client(Provider::Codex) && !codex.is_client(Provider::Claude) && !codex.is_client(Provider::Antigravity));
        let agy = program("/home/u/.local/bin/agy", &["agy", "-p", "hi"]);
        assert!(agy.is_client(Provider::Antigravity) && !agy.is_client(Provider::Claude) && !agy.is_client(Provider::Codex));
        // What they run is not them.
        for other in [
            program("/usr/bin/python3.14", &["python3", "call_claude.py"]),
            program("/usr/bin/curl", &["curl", "https://api.anthropic.com/v1/messages"]),
            program("/usr/bin/node", &["node", "script.js"]),
        ] {
            assert!(!other.is_client(Provider::Claude) && !other.is_client(Provider::Codex) && !other.is_client(Provider::Antigravity), "{other:?}");
        }
    }

    #[test]
    fn finds_who_connected() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, peer) = listener.accept().unwrap();
        let found = super::program(peer, server.local_addr().unwrap()).expect("found");
        assert_eq!(found.pid, std::process::id());
        assert_eq!(found.exe, std::env::current_exe().unwrap());
        drop(client);
        assert!(super::program(peer, server.local_addr().unwrap()).is_none(), "the client closed before lookup");
    }
}
