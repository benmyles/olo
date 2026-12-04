//! SSH stdio bridge (`olo-factoryd stdio-bridge`) used as an automatic
//! firewall-friendly fallback when direct UDP QUIC cannot reach the host
//! (e.g. hosts behind TCP-22-only cloud security groups or loopback-only
//! `quic-bridge` policies).
//!
//! Runs over an already-authenticated SSH exec channel with two modes:
//! - `--mode rpc`: reads newline-delimited `RpcEnvelope` JSON from stdin,
//!   stamps the SSH-authenticated `UserIdentity`, forwards to the local
//!   `olo-factoryd` Unix socket, and writes newline-delimited `RpcReply` JSON
//!   to stdout.
//! - `--mode push`: subscribes to the local daemon's live `ServerPush` stream
//!   and writes newline-delimited `ServerPush` JSON to stdout until EOF.

use std::io::{self, BufRead, Write};
use std::path::PathBuf;

use olo_factory_proto::{AuthLevel, RpcEnvelope, RpcReply, UserIdentity};

use crate::server::{unix_rpc, unix_subscribe_push};

pub fn run_stdio_bridge(sock_path: PathBuf, mode: &str, user_handle: String, user_email: String, display_name: String, key_fingerprint: Option<String>) -> Result<(), String> {
    let env_fp = std::env::var("OLO_FACTORY_KEY_FP").ok().filter(|s| !s.is_empty());
    let auth_level = match key_fingerprint.or(env_fp) {
        Some(fp) => AuthLevel::VerifiedKey { fingerprint: fp },
        None => AuthLevel::ClaimedHandle { handle: user_handle.clone(), email: user_email.clone() },
    };
    let identity = UserIdentity { handle: user_handle, email: user_email, display_name, auth_level };

    match mode {
        "push" => {
            let stdout = io::stdout();
            let mut out = stdout.lock();
            let iter = unix_subscribe_push(&sock_path)?;
            for push in iter {
                if let Ok(line) = serde_json::to_string(&push)
                    && (writeln!(out, "{line}").is_err() || out.flush().is_err())
                {
                    break;
                }
            }
            Ok(())
        }
        "rpc" => {
            let stdin = io::stdin();
            let stdout = io::stdout();
            let mut out = stdout.lock();
            for line_res in stdin.lock().lines() {
                let Ok(line) = line_res else { break };
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let reply = match serde_json::from_str::<RpcEnvelope>(trimmed) {
                    Ok(mut env) => {
                        env.caller.user = Some(identity.clone());
                        unix_rpc(&sock_path, &env).unwrap_or_else(|e| RpcReply::err(env.id, "daemon_unreachable", e))
                    }
                    Err(e) => RpcReply::err(0, "invalid_json", e.to_string()),
                };
                if let Ok(resp) = serde_json::to_string(&reply)
                    && (writeln!(out, "{resp}").is_err() || out.flush().is_err())
                {
                    break;
                }
            }
            Ok(())
        }
        other => Err(format!("unknown stdio-bridge mode `{other}` (expected `rpc` or `push`)")),
    }
}
