//! CNSA 2.0 QUIC bridge (`olo-factoryd quic-bridge`) launched over SSH by
//! remote `olo-factory` clients (Linux Wayland, macOS ARM64, or Olo Desktop).
//!
//! Flow:
//! 1. Client connects via SSH (authenticated by `op://` SSH key or per-user key).
//! 2. Client starts `olo-factoryd quic-bridge --user HANDLE --email EMAIL [--key-fp FP]`.
//! 3. `quic-bridge` binds an ephemeral UDP port with an ephemeral FIPS 204 ML-DSA-87
//!    certificate & CNSA 2.0 `olo_pqc::tls::strict_server_config`, prints a single
//!    JSON handshake line `{ "port", "cert_sha384", "token", "auth_level" }` to stdout.
//! 4. Client dials UDP QUIC directly, sends the ephemeral token, and multiplexes
//!    RPC streams + a live `ServerPush` stream directly into the persistent
//!    local `olo-factoryd` daemon (auto-starting it in-process if needed).

use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use olo_factory_proto::{AuthLevel, QUIC_ALPN, RpcEnvelope, RpcReply, UserIdentity, new_id};
use tokio::io::{AsyncBufReadExt, BufReader};

use crate::server::{unix_rpc, unix_subscribe_push};

/// Run the CNSA 2.0 QUIC bridge over stdout handshake -> UDP QUIC -> local `olo-factoryd`.
///
/// Defaults to loopback (`127.0.0.1:0`) so hosts that forbid public-interface listeners
/// stay compliant out of the box; pass `--bind 0.0.0.0:0` or `OLO_FACTORY_QUIC_BIND`
/// when direct WAN UDP dialing is explicitly desired.
pub fn run_quic_bridge(sock_path: PathBuf, user_handle: String, user_email: String, display_name: String, key_fingerprint: Option<String>, bind_addr_opt: Option<String>) -> Result<(), String> {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().worker_threads(4).build().map_err(|e| e.to_string())?;

    rt.block_on(async move {
        let cert = olo_pqc::tls::generate_mldsa87_self_signed("olo-factoryd").map_err(|e| format!("ML-DSA-87 cert error: {e}"))?;
        let sha384_hex = cert.sha384_hex.clone();
        let server_cfg = build_quic_server_config(&cert)?;

        let bind_str = bind_addr_opt.or_else(|| std::env::var("OLO_FACTORY_QUIC_BIND").ok().filter(|s| !s.trim().is_empty())).unwrap_or_else(|| format!("{}:0", Ipv4Addr::LOCALHOST));
        let bind_addr: SocketAddr = bind_str.parse().map_err(|e| format!("invalid QUIC bind address `{bind_str}`: {e}"))?;
        let endpoint = quinn::Endpoint::server(server_cfg, bind_addr).map_err(|e| format!("bind QUIC UDP socket on {bind_addr}: {e}"))?;
        let local_addr = endpoint.local_addr().map_err(|e| e.to_string())?;
        let port = local_addr.port();
        let token = format!("{}{}", new_id().replace('-', ""), new_id().replace('-', ""));

        // Determine verified vs claimed attribution based on SSH key fingerprint (set by sshd authorized_keys env).
        let env_fp = std::env::var("OLO_FACTORY_KEY_FP").ok().filter(|s| !s.is_empty());
        let auth_level = match key_fingerprint.or(env_fp) {
            Some(fp) => AuthLevel::VerifiedKey { fingerprint: fp },
            None => AuthLevel::ClaimedHandle { handle: user_handle.clone(), email: user_email.clone() },
        };
        let identity = UserIdentity { handle: user_handle, email: user_email, display_name, auth_level: auth_level.clone() };

        // Print 1-line JSON bootstrap to SSH stdout so the desktop client can connect over QUIC.
        let ready = serde_json::json!({
            "ready": true,
            "bind": local_addr.ip().to_string(),
            "port": port,
            "cert_sha384": sha384_hex,
            "token": token,
            "auth_level": auth_level,
        });
        println!("{ready}");

        // Wait up to 30 seconds for the first client connection, then serve until disconnected.
        let incoming = tokio::time::timeout(Duration::from_secs(30), endpoint.accept())
            .await
            .map_err(|_| "timed out waiting for QUIC client connection".to_owned())?
            .ok_or_else(|| "QUIC endpoint closed".to_owned())?;
        let conn = incoming.await.map_err(|e| format!("QUIC handshake failed: {e}"))?;

        loop {
            let Ok((mut send, recv)) = conn.accept_bi().await else {
                break;
            };
            let expected_tok = token.clone();
            let sock = sock_path.clone();
            let ident = identity.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(recv);
                let mut header = String::new();
                if reader.read_line(&mut header).await.unwrap_or(0) == 0 {
                    return;
                }
                let h = header.trim();
                if let Some(rest) = h.strip_prefix("AUTH ") {
                    let mut parts = rest.split_whitespace();
                    let tok = parts.next().unwrap_or("");
                    let mode = parts.next().unwrap_or("RPC");
                    if tok != expected_tok {
                        let _ = send.write_all(b"{\"ok\":false,\"error\":\"unauthorized\"}\n").await;
                        let _ = send.finish();
                        return;
                    }
                    if mode == "PUSH" {
                        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(128);
                        std::thread::spawn(move || {
                            if let Ok(iter) = unix_subscribe_push(&sock) {
                                for push in iter {
                                    if let Ok(j) = serde_json::to_string(&push)
                                        && tx.try_send(j).is_err()
                                    {
                                        // Drop slow push client rather than growing memory unboundedly.
                                        break;
                                    }
                                }
                            }
                        });
                        while let Some(j) = rx.recv().await {
                            if send.write_all(format!("{j}\n").as_bytes()).await.is_err() {
                                break;
                            }
                        }
                        let _ = send.finish();
                        return;
                    }
                } else {
                    let _ = send.finish();
                    return;
                }

                let mut line = String::new();
                while reader.read_line(&mut line).await.unwrap_or(0) > 0 {
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        let reply = match serde_json::from_str::<RpcEnvelope>(trimmed) {
                            Ok(mut env) => {
                                // Stamp daemon-verified user identity onto every RPC!
                                env.caller.user = Some(ident.clone());
                                let s = sock.clone();
                                tokio::task::spawn_blocking(move || unix_rpc(&s, &env)).await.unwrap_or_else(|e| Err(e.to_string())).unwrap_or_else(|e| RpcReply::err(0, "daemon_unreachable", e))
                            }
                            Err(e) => RpcReply::err(0, "invalid_json", e.to_string()),
                        };
                        if let Ok(out) = serde_json::to_string(&reply)
                            && send.write_all(format!("{out}\n").as_bytes()).await.is_err()
                        {
                            break;
                        }
                    }
                    line.clear();
                }
                let _ = send.finish();
            });
        }
        Ok(())
    })
}

fn build_quic_server_config(cert: &olo_pqc::tls::MlDsa87Cert) -> Result<quinn::ServerConfig, String> {
    let mut tls_cfg = rustls::ServerConfig::builder_with_provider(Arc::new(olo_pqc::tls::strict_provider()))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| format!("TLS13 config error: {e}"))?
        .with_no_client_auth()
        .with_single_cert(vec![cert.cert.clone()], rustls::pki_types::PrivateKeyDer::Pkcs8(cert.key.clone_key()))
        .map_err(|e| format!("ML-DSA-87 cert config error: {e}"))?;
    tls_cfg.alpn_protocols = vec![QUIC_ALPN.to_vec()];
    let quic_crypto = quinn::crypto::rustls::QuicServerConfig::with_initial(Arc::new(tls_cfg), olo_pqc::tls::quic_initial_suite()).map_err(|e| format!("QUIC crypto error: {e}"))?;
    let mut server_cfg = quinn::ServerConfig::with_crypto(Arc::new(quic_crypto));
    let mut transport = quinn::TransportConfig::default();
    transport.max_idle_timeout(Some(Duration::from_secs(60).try_into().unwrap()));
    transport.keep_alive_interval(Some(Duration::from_secs(15)));
    server_cfg.transport_config(Arc::new(transport));
    Ok(server_cfg)
}
