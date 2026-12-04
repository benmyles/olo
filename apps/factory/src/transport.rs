//! Client transport for `Olo Agent Factory`:
//! - Connects to a local `olo-factoryd` Unix socket (`address == "local"`), OR
//! - Connects to a remote host via native Rust SSH (`russh`, authenticating with
//!   an in-memory `op://` SSH key fetched through `op` CLI so Olo Passwords on
//!   Olo AND 1Password on Linux/macOS both work seamlessly!), launches
//!   `olo-factoryd quic-bridge --user HANDLE --email EMAIL`, verifies the
//!   ephemeral ML-DSA-87 SHA-384 pin, and opens a CNSA 2.0 QUIC session over UDP!

use std::io::{BufRead, BufReader, Write};
use std::net::ToSocketAddrs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use olo_factory_proto::{AuthLevel, CallerContext, ENV_SOCK, PROTOCOL_VERSION, QUIC_ALPN, Request, ResponseData, RpcEnvelope, RpcReply, SOCKET_NAME, ServerPush, UserIdentity, op_cli};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};

use crate::config::{HostEntry, LocalUserConfig};

/// Live connection handle usable from the client's worker thread.
pub enum FactoryConn {
    #[cfg(unix)]
    LocalUnix {
        sock_path: PathBuf,
        user: UserIdentity,
        next_id: AtomicU64,
    },
    RemoteQuic {
        rt: tokio::runtime::Runtime,
        conn: quinn::Connection,
        token: String,
        user: UserIdentity,
        next_id: AtomicU64,
    },
}

/// Parse `user@host[:port]` into `(user, host, port)`.
pub fn parse_ssh_address(addr: &str) -> (String, String, u16) {
    let trimmed = addr.trim();
    let (user, host_port) = match trimmed.split_once('@') {
        Some((u, hp)) => (u.to_owned(), hp),
        None => (olo_factory_proto::DEFAULT_HOST_USER.to_owned(), trimmed),
    };
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) if p.parse::<u16>().is_ok() => (h.to_owned(), p.parse().unwrap_or(22)),
        _ => (host_port.to_owned(), 22),
    };
    (user, host, port)
}

impl FactoryConn {
    /// Connect to either `"local"` Unix socket or a remote SSH -> CNSA 2.0 QUIC host.
    pub fn connect(host: &HostEntry, local_user: &LocalUserConfig) -> Result<(Self, ResponseData), String> {
        if host.address.trim().eq_ignore_ascii_case("local") {
            #[cfg(unix)]
            {
                let sock_path = host.socket_path.as_ref().map(PathBuf::from).or_else(|| std::env::var(ENV_SOCK).ok().filter(|s| !s.is_empty()).map(PathBuf::from)).unwrap_or_else(|| {
                    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
                    PathBuf::from(home).join(".local/state/olo-factory").join(SOCKET_NAME)
                });
                let user =
                    UserIdentity { handle: local_user.handle.clone(), email: local_user.email.clone(), display_name: local_user.display_name.clone(), auth_level: AuthLevel::LocalPeer { uid: 0 } };
                let conn = Self::LocalUnix { sock_path, user: user.clone(), next_id: AtomicU64::new(1) };
                let hello = conn.call(Request::Hello { protocol_version: PROTOCOL_VERSION, client_name: "olo-factory".into(), user })?;
                return Ok((conn, hello));
            }
            #[cfg(not(unix))]
            return Err("local unix socket not supported on this OS".into());
        }

        // Remote SSH -> CNSA 2.0 QUIC bootstrap.
        let (ssh_user, ssh_host, ssh_port) = parse_ssh_address(&host.address);
        let private_key_pem = match host.ssh_key_op_ref.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(op_ref) => op_cli::read_ssh_private_key(op_ref).map_err(|e| format!("op:// key lookup failed: {e}"))?,
            None => return Err("provide an `op://VAULT/ITEM` SSH key reference for remote hosts".into()),
        };

        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().worker_threads(2).build().map_err(|e| e.to_string())?;

        let (quic_conn, token, user) = rt.block_on(async { connect_ssh_then_quic(&ssh_user, &ssh_host, ssh_port, &private_key_pem, local_user).await })?;

        let conn = Self::RemoteQuic { rt, conn: quic_conn, token, user: user.clone(), next_id: AtomicU64::new(1) };
        let hello = conn.call(Request::Hello { protocol_version: PROTOCOL_VERSION, client_name: "olo-factory".into(), user })?;
        Ok((conn, hello))
    }

    /// Execute one synchronous RPC call against the connected `olo-factoryd`.
    pub fn call(&self, request: Request) -> Result<ResponseData, String> {
        match self {
            #[cfg(unix)]
            Self::LocalUnix { sock_path, user, next_id } => {
                use std::os::unix::net::UnixStream;
                let id = next_id.fetch_add(1, Ordering::Relaxed);
                let env = RpcEnvelope { id, caller: CallerContext { user: Some(user.clone()), ..Default::default() }, request };
                let mut stream = UnixStream::connect(sock_path).map_err(|e| format!("cannot connect to {}: {e}", sock_path.display()))?;
                let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
                let line = serde_json::to_string(&env).map_err(|e| e.to_string())?;
                stream.write_all(format!("{line}\n").as_bytes()).map_err(|e| e.to_string())?;
                stream.flush().map_err(|e| e.to_string())?;
                let mut reader = BufReader::new(stream);
                let mut resp_line = String::new();
                reader.read_line(&mut resp_line).map_err(|e| e.to_string())?;
                let reply: RpcReply = serde_json::from_str(&resp_line).map_err(|e| e.to_string())?;
                if !reply.ok {
                    return Err(reply.error.unwrap_or_else(|| "daemon returned error".into()));
                }
                Ok(reply.data.unwrap_or(ResponseData::Ok))
            }
            Self::RemoteQuic { rt, conn, token, user, next_id } => {
                let id = next_id.fetch_add(1, Ordering::Relaxed);
                let env = RpcEnvelope { id, caller: CallerContext { user: Some(user.clone()), ..Default::default() }, request };
                rt.block_on(async {
                    use tokio::io::{AsyncBufReadExt as _, BufReader as TokioBufReader};
                    let (mut send, recv) = conn.open_bi().await.map_err(|e| format!("QUIC open_bi: {e}"))?;
                    let body = serde_json::to_string(&env).map_err(|e| e.to_string())?;
                    send.write_all(format!("AUTH {token} RPC\n{body}\n").as_bytes()).await.map_err(|e| format!("QUIC write: {e}"))?;
                    let _ = send.finish();
                    let mut reader = TokioBufReader::new(recv);
                    let mut line = String::new();
                    reader.read_line(&mut line).await.map_err(|e| format!("QUIC read: {e}"))?;
                    let reply: RpcReply = serde_json::from_str(&line).map_err(|e| format!("decode reply: {e}"))?;
                    if !reply.ok {
                        return Err(reply.error.unwrap_or_else(|| "daemon error".into()));
                    }
                    Ok(reply.data.unwrap_or(ResponseData::Ok))
                })
            }
        }
    }

    /// Start streaming [`ServerPush`] messages to `on_push` on a background thread.
    pub fn spawn_push_listener(&self, on_push: impl Fn(ServerPush) + Send + 'static) {
        match self {
            #[cfg(unix)]
            Self::LocalUnix { sock_path, .. } => {
                let sock = sock_path.clone();
                let _ = std::thread::Builder::new().name("factory-unix-push".into()).spawn(move || {
                    use std::os::unix::net::UnixStream;
                    let Ok(mut stream) = UnixStream::connect(&sock) else { return };
                    if stream.write_all(b"SUBSCRIBE_PUSH\n").is_err() {
                        return;
                    }
                    let reader = BufReader::new(stream);
                    for line in reader.lines().map_while(Result::ok) {
                        if let Ok(push) = serde_json::from_str::<ServerPush>(&line) {
                            on_push(push);
                        }
                    }
                });
            }
            Self::RemoteQuic { conn, token, .. } => {
                let conn = conn.clone();
                let token = token.clone();
                let _ = std::thread::Builder::new().name("factory-quic-push".into()).spawn(move || {
                    let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
                    rt.block_on(async move {
                        use tokio::io::{AsyncBufReadExt as _, BufReader as TokioBufReader};
                        let Ok((mut send, recv)) = conn.open_bi().await else { return };
                        if send.write_all(format!("AUTH {token} PUSH\n").as_bytes()).await.is_err() {
                            return;
                        }
                        let mut reader = TokioBufReader::new(recv);
                        let mut line = String::new();
                        while reader.read_line(&mut line).await.unwrap_or(0) > 0 {
                            if let Ok(push) = serde_json::from_str::<ServerPush>(line.trim()) {
                                on_push(push);
                            }
                            line.clear();
                        }
                    });
                });
            }
        }
    }
}

struct SshClientHandler;

impl russh::client::Handler for SshClientHandler {
    type Error = russh::Error;

    async fn check_server_key(&mut self, _key: &russh::keys::PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        Ok(true)
    }
}

async fn connect_ssh_then_quic(ssh_user: &str, ssh_host: &str, ssh_port: u16, private_key_pem: &str, local_user: &LocalUserConfig) -> Result<(quinn::Connection, String, UserIdentity), String> {
    let key = russh::keys::decode_secret_key(private_key_pem, None).map_err(|e| format!("invalid SSH private key from op://: {e}"))?;
    let ssh_cfg = russh::client::Config { inactivity_timeout: Some(Duration::from_secs(60)), ..Default::default() };
    let mut handle = russh::client::connect(Arc::new(ssh_cfg), (ssh_host, ssh_port), SshClientHandler).await.map_err(|e| format!("SSH connect {ssh_host}:{ssh_port}: {e}"))?;

    let key_with_alg = russh::keys::PrivateKeyWithHashAlg::new(Arc::new(key), handle.best_supported_rsa_hash().await.ok().flatten().flatten());
    let auth = handle.authenticate_publickey(ssh_user, key_with_alg).await.map_err(|e| format!("SSH public-key auth failed for {ssh_user}@{ssh_host}: {e}"))?;
    if !auth.success() {
        return Err(format!("SSH server rejected key for {ssh_user}@{ssh_host}"));
    }

    // Launch `olo-factoryd quic-bridge` over an SSH exec channel and read the 1-line JSON handshake.
    let mut channel = handle.channel_open_session().await.map_err(|e| format!("SSH open channel: {e}"))?;
    let cmd = format!(
        "~/.local/bin/olo-factoryd quic-bridge --user '{}' --email '{}' --name '{}' || olo-factoryd quic-bridge --user '{}' --email '{}' --name '{}'",
        sh_escape(&local_user.handle),
        sh_escape(&local_user.email),
        sh_escape(&local_user.display_name),
        sh_escape(&local_user.handle),
        sh_escape(&local_user.email),
        sh_escape(&local_user.display_name),
    );
    channel.exec(true, cmd).await.map_err(|e| format!("SSH exec quic-bridge: {e}"))?;

    let mut stdout_buf = String::new();
    let mut stderr_buf = String::new();
    let ready: serde_json::Value = loop {
        match tokio::time::timeout(Duration::from_secs(15), channel.wait()).await {
            Ok(Some(russh::ChannelMsg::Data { data })) => {
                stdout_buf.push_str(&String::from_utf8_lossy(&data));
                if let Some(nl) = stdout_buf.find('\n') {
                    let line = stdout_buf[..nl].trim();
                    break serde_json::from_str(line).map_err(|e| format!("invalid quic-bridge handshake `{line}`: {e}"))?;
                }
            }
            Ok(Some(russh::ChannelMsg::ExtendedData { data, .. })) => {
                stderr_buf.push_str(&String::from_utf8_lossy(&data));
            }
            Ok(None) => return Err(format!("olo-factoryd quic-bridge closed early: {stderr_buf}")),
            Err(_) => return Err("timed out waiting for olo-factoryd quic-bridge handshake".into()),
            _ => {}
        }
    };

    let port = ready["port"].as_u64().ok_or("missing port in quic-bridge handshake")? as u16;
    let bound_ip = ready["bind"].as_str().unwrap_or("");
    let cert_sha384 = ready["cert_sha384"].as_str().ok_or("missing cert_sha384")?.to_owned();
    let token = ready["token"].as_str().ok_or("missing token")?.to_owned();
    let auth_level: AuthLevel = serde_json::from_value(ready["auth_level"].clone()).unwrap_or(AuthLevel::ClaimedHandle { handle: local_user.handle.clone(), email: local_user.email.clone() });

    let is_local_ssh = matches!(ssh_host, "localhost" | "127.0.0.1" | "::1");
    if (bound_ip == "127.0.0.1" || bound_ip == "::1") && !is_local_ssh {
        return Err(format!("remote `olo-factoryd quic-bridge` bound loopback {bound_ip} only; set OLO_FACTORY_QUIC_BIND=<tailscale-or-host-ip>:0 on {ssh_host}"));
    }

    // Pin ephemeral ML-DSA-87 cert by SHA-384 digest over CNSA 2.0 QUIC!
    let mut tls_cfg = rustls::ClientConfig::builder_with_provider(Arc::new(olo_pqc::tls::strict_provider()))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| format!("TLS13 client config: {e}"))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Sha384PinVerifier { expected_hex: cert_sha384 }))
        .with_no_client_auth();
    tls_cfg.alpn_protocols = vec![QUIC_ALPN.to_vec()];

    let quic_crypto = quinn::crypto::rustls::QuicClientConfig::with_initial(Arc::new(tls_cfg), olo_pqc::tls::quic_initial_suite()).map_err(|e| format!("QUIC client crypto: {e}"))?;
    let mut client_cfg = quinn::ClientConfig::new(Arc::new(quic_crypto));
    let mut transport = quinn::TransportConfig::default();
    transport.keep_alive_interval(Some(Duration::from_secs(15)));
    client_cfg.transport_config(Arc::new(transport));

    let addr = (ssh_host, port).to_socket_addrs().map_err(|e| format!("resolve {ssh_host}:{port}: {e}"))?.next().ok_or_else(|| format!("no IP address for {ssh_host}"))?;
    let bind_addr: std::net::SocketAddr = if addr.is_ipv6() { "[::]:0".parse().unwrap() } else { "0.0.0.0:0".parse().unwrap() };
    let mut endpoint = quinn::Endpoint::client(bind_addr).map_err(|e| format!("QUIC client bind: {e}"))?;
    endpoint.set_default_client_config(client_cfg);
    let quic_conn = endpoint.connect(addr, "olo-factoryd").map_err(|e| format!("QUIC connect: {e}"))?.await.map_err(|e| format!("QUIC handshake: {e}"))?;

    // Keep SSH handle alive in background for the duration of the bridge.
    tokio::spawn(async move {
        let _keep = (handle, channel);
        futures_util_keep().await;
    });

    let user = UserIdentity { handle: local_user.handle.clone(), email: local_user.email.clone(), display_name: local_user.display_name.clone(), auth_level };
    Ok((quic_conn, token, user))
}

async fn futures_util_keep() {
    tokio::time::sleep(Duration::from_secs(86400 * 365)).await;
}

fn sh_escape(s: &str) -> String {
    s.replace('\'', "'\\''")
}

#[derive(Debug)]
struct Sha384PinVerifier {
    expected_hex: String,
}

impl ServerCertVerifier for Sha384PinVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let actual = olo_pqc::tls::sha384_hex(end_entity.as_ref());
        if actual == self.expected_hex {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General(format!("ML-DSA-87 cert SHA-384 pin mismatch: expected {}, got {actual}", self.expected_hex)))
        }
    }

    fn verify_tls12_signature(&self, _: &[u8], _: &CertificateDer<'_>, _: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("TLS 1.2 disabled in CNSA 2.0 QUIC".into()))
    }

    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &olo_pqc::tls::strict_provider().signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        olo_pqc::tls::strict_provider().signature_verification_algorithms.supported_schemes()
    }
}
