//! The pool's clients running now, for the Clients window and `olo-pool
//! --clients`: each Claude Code and Codex process (its folder, when it
//! started, and where its connections go: through the pool's proxy, or
//! straight to a provider), and Codex's daemon, in which Codex's windows
//! run their conversations (its version, whether it started before the
//! pool's settings, its connections and its conversations). Read from
//! /proc, and the daemon over its control socket, so off the UI thread.

use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    time::SystemTime,
};

use olo_pal_core::{
    process::{Pid, ProcessInspector, ProcessInspectorTrait},
    telemetry::{SocketProto, SystemTelemetry, SystemTelemetryTrait},
};
use serde::{Deserialize, Serialize};

use crate::{
    codex_daemon::{self, Thread},
    model::Provider,
    peer::Program,
};

/// Where a process's connections go.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Connections {
    /// To the pool's proxy.
    pub pool: usize,
    /// Straight to a server elsewhere, over HTTPS.
    pub direct: usize,
}

impl Connections {
    /// "through the pool", "straight to OpenAI", "straight to Google", "both: …", "none open".
    pub fn describe(&self, provider: Provider) -> String {
        let company = match provider {
            Provider::Claude => "Anthropic",
            Provider::Codex => "OpenAI",
            Provider::Antigravity => "Google",
        };
        match (self.pool, self.direct) {
            (0, 0) => "no connection open".into(),
            (_, 0) => "through the pool".into(),
            (0, _) => format!("straight to {company}"),
            (p, d) => format!("{p} through the pool, {d} straight out"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Process {
    pub pid: u32,
    /// Seconds since the epoch.
    pub started: i64,
    pub cwd: Option<PathBuf>,
    pub connections: Connections,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Daemon {
    pub pid: i32,
    pub started: i64,
    /// Codex's version ("0.166.0"), from where its program is kept.
    pub version: Option<String>,
    /// It started before Codex's settings for the pool last changed, so
    /// runs on the ones before (`codex_daemon::stale`).
    pub stale: bool,
    pub connections: Connections,
    /// Its conversations (Err: it didn't say).
    pub threads: Result<Vec<Thread>, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Running {
    pub claude: Vec<Process>,
    /// Codex's windows (and `codex exec`s).
    pub codex: Vec<Process>,
    pub daemon: Option<Daemon>,
}

fn secs(t: SystemTime) -> i64 {
    t.duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Established TCP connections by socket inode: remote endpoint.
fn established() -> HashMap<u64, SocketAddr> {
    let mut out = HashMap::new();
    let Ok(sockets) = SystemTelemetry::open_sockets() else { return out };
    for sock in sockets {
        if matches!(sock.proto, SocketProto::Tcp4 | SocketProto::Tcp6) && sock.state == "ESTABLISHED" {
            out.insert(sock.socket_id, sock.remote);
        }
    }
    out
}

/// Whether `ip` is loopback (127.x, ::1, or 127.x mapped into IPv6).
fn loopback(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback()),
    }
}

/// Where `pid`'s connections go, with the pool's proxy on `proxy_port`.
fn connections(pid: u32, table: &HashMap<u64, SocketAddr>, proxy_port: u16) -> Connections {
    let mut c = Connections::default();
    let Ok(fds) = ProcessInspector::open_files(Pid(pid)) else { return c };
    for fd in fds {
        let Some(inode) = fd.socket_id else { continue };
        let Some(remote) = table.get(&inode) else { continue };
        if loopback(remote.ip()) {
            if remote.port() == proxy_port {
                c.pool += 1;
            }
        } else if remote.port() == 443 {
            c.direct += 1;
        }
    }
    c
}

/// What's running now, with the pool's proxy on `proxy_port`.
pub fn scan(proxy_port: u16) -> Running {
    let table = established();
    let uid = ProcessInspector::current_uid();
    let daemon = codex_daemon::running();
    let mut out = Running::default();
    let Ok(pids) = ProcessInspector::list_pids() else { return out };
    for p in pids {
        if !ProcessInspector::summary(p).is_ok_and(|s| s.uid == uid) {
            continue;
        }
        let Ok(exe) = ProcessInspector::executable(p) else { continue };
        let args: Vec<String> = ProcessInspector::command_line(p)
            .map(|argv| argv.into_iter().filter(|a| !a.is_empty()).map(|a| a.to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        let pid = p.as_raw();
        let program = Program { pid, exe: exe.path, args };
        let provider = Provider::SERVED.into_iter().find(|&p| program.is_client(p));
        // Codex's daemon and its keeper are Codex's, not windows.
        if provider.is_none() || program.args.iter().any(|a| a == "app-server") {
            continue;
        }
        let Some(started) = codex_daemon::started(pid as i32) else { continue };
        let process = Process { pid, started: secs(started), cwd: ProcessInspector::working_dir(p).ok(), connections: connections(pid, &table, proxy_port) };
        match provider {
            Some(Provider::Claude) => out.claude.push(process),
            Some(Provider::Codex) => out.codex.push(process),
            _ => {}
        }
    }
    out.claude.sort_by_key(|p| p.started);
    out.codex.sort_by_key(|p| p.started);
    out.daemon = daemon.map(|d| Daemon {
        pid: d.pid,
        started: secs(d.started),
        version: codex_daemon::version(d.pid),
        stale: codex_daemon::stale(&d),
        connections: connections(d.pid as u32, &table, proxy_port),
        threads: codex_daemon::threads().map_err(|e| e.to_string()),
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_where_connections_go() {
        assert!(
            loopback("127.0.0.1".parse().unwrap())
                && loopback("::1".parse().unwrap())
                && loopback("::ffff:127.0.0.1".parse().unwrap())
        );
        assert!(
            !loopback("172.64.155.209".parse().unwrap())
                && !loopback("::ffff:172.64.155.209".parse().unwrap())
        );
        // This process's own connection to a stand-in for the proxy.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let _client = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let _server = listener.accept().unwrap();
        let c = connections(std::process::id(), &established(), port);
        assert_eq!(c, Connections { pool: 1, direct: 0 });
        assert_eq!(c.describe(Provider::Codex), "through the pool");
        assert_eq!(Connections { pool: 0, direct: 2 }.describe(Provider::Codex), "straight to OpenAI");
        assert_eq!(Connections { pool: 0, direct: 1 }.describe(Provider::Antigravity), "straight to Google");
        assert_eq!(Connections::default().describe(Provider::Claude), "no connection open");
    }
}
