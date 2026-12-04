//! Client transport & native Rust SSH runner for `Olo Agent Factory`:
//!
//! - Local host (`address == "local"`): connects directly to `olo-factoryd`'s
//!   Unix socket (`~/.local/state/olo-factory/factoryd.sock`).
//! - Remote host: authenticates via native Rust SSH (`russh`) using SSH Agent
//!   (`SSH_AUTH_SOCK`, Olo Passwords' SSH agent, or 1Password agent), an `op://`
//!   in-memory key reference, or a local SSH private key file (`~/.ssh/id_ed25519`),
//!   then launches `olo-factoryd quic-bridge` and opens a post-quantum
//!   **CNSA 2.0 QUIC** session (ML-DSA-87 SHA-384 pinned). If direct UDP is
//!   firewalled or the host enforces loopback-only QUIC, it falls back
//!   automatically to multiplexed SSH channels (`olo-factoryd stdio-bridge`).

use std::io::{BufRead, BufReader, Write};
use std::net::ToSocketAddrs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use olo_factory_proto::{AuthLevel, CallerContext, ENV_SOCK, PROTOCOL_VERSION, QUIC_ALPN, Request, ResponseData, RpcEnvelope, RpcReply, SOCKET_NAME, ServerPush, UserIdentity, op_cli};
use russh::keys::HashAlg;
#[cfg(unix)]
use russh::keys::agent::{AgentIdentity, client::AgentClient};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};

use crate::config::{HostEntry, LocalUserConfig, SshAuth};

/// Information about the SSH key that succeeded during authentication.
#[derive(Clone, Debug)]
pub struct AuthenticatedKeyInfo {
    /// OpenSSH `authorized_keys` public key line (`ssh-ed25519 AAAA...`), when available.
    pub openssh_pubkey: Option<String>,
    /// SHA-256 fingerprint (`SHA256:...`).
    pub fingerprint: String,
}

/// Output captured from a remote SSH command execution.
#[derive(Clone, Debug)]
pub struct ExecOutput {
    pub exit_code: u32,
    pub stdout: String,
    pub stderr: String,
}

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
    RemoteSshStdio {
        rt: tokio::runtime::Runtime,
        ssh: Arc<russh::client::Handle<SshClientHandler>>,
        user: UserIdentity,
        key_fp: Option<String>,
        next_id: AtomicU64,
    },
}

/// Parse `[ssh://][user@]host[:port]` into `(user, host, port)`.
pub fn parse_ssh_address(addr: &str) -> (String, String, u16) {
    let trimmed = addr.trim();
    let without_scheme = trimmed.strip_prefix("ssh://").unwrap_or(trimmed).trim_end_matches('/');
    let (user, host_port) = match without_scheme.split_once('@') {
        Some((u, hp)) if !u.trim().is_empty() => (u.trim().to_owned(), hp.trim()),
        _ => (olo_factory_proto::DEFAULT_HOST_USER.to_owned(), without_scheme),
    };
    if let Some(rest) = host_port.strip_prefix('[')
        && let Some((v6, after)) = rest.split_once(']')
    {
        let port = after.strip_prefix(':').and_then(|p| p.parse::<u16>().ok()).unwrap_or(22);
        return (user, v6.to_owned(), port);
    }
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) if p.parse::<u16>().is_ok() => (h.to_owned(), p.parse().unwrap_or(22)),
        _ => (host_port.to_owned(), 22),
    };
    (user, host, port)
}

/// Derive a clean short display label from an SSH address (e.g. `ben@build.example:22` -> `build`).
pub fn default_host_label(address: &str) -> String {
    let trimmed = address.trim();
    if trimmed.eq_ignore_ascii_case("local") {
        return "This Computer".into();
    }
    let (_, host, _) = parse_ssh_address(trimmed);
    if host.is_empty() {
        return trimmed.to_owned();
    }
    let is_numeric = host.contains(':') || host.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    if is_numeric { host } else { host.split('.').next().unwrap_or(&host).to_owned() }
}

/// Expand leading `~/` against `$HOME`.
pub fn expand_tilde(path: &str) -> PathBuf {
    let trimmed = path.trim();
    if let Some(rest) = trimmed.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(trimmed)
}

/// Candidate SSH agent socket paths in priority order:
/// `SSH_AUTH_SOCK` -> Olo Passwords' SSH agent -> 1Password Linux/macOS agent sockets.
#[cfg(unix)]
pub fn discover_agent_sockets() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if p.exists() && !out.contains(&p) {
            out.push(p);
        }
    };
    if let Ok(env_sock) = std::env::var("SSH_AUTH_SOCK")
        && !env_sock.is_empty()
    {
        push_unique(PathBuf::from(env_sock));
    }
    push_unique(olo_xdg::ssh_agent_socket());
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        let h = PathBuf::from(&home);
        push_unique(h.join(".1password/agent.sock"));
        push_unique(h.join("Library/Group Containers/2BUA8C4S2C.com.1password/t/agent.sock"));
    }
    out
}

/// Default local SSH identity files tried in `SshAuth::Auto` mode.
pub fn default_identity_files() -> Vec<PathBuf> {
    let Ok(home) = std::env::var("HOME") else { return Vec::new() };
    if home.is_empty() {
        return Vec::new();
    }
    let ssh_dir = PathBuf::from(home).join(".ssh");
    ["id_ed25519", "id_ecdsa", "id_rsa"].into_iter().map(|n| ssh_dir.join(n)).filter(|p| p.is_file()).collect()
}

/// Format an `ssh_key::PublicKey` as a single-line OpenSSH `authorized_keys` entry.
fn pubkey_openssh_line(pk: &russh::keys::PublicKey) -> Option<String> {
    pk.to_openssh().ok()
}

impl FactoryConn {
    /// Human label for the active transport (`Local Socket`, `CNSA 2.0 QUIC`, `SSH Tunnel`).
    pub fn transport_label(&self) -> &'static str {
        match self {
            #[cfg(unix)]
            Self::LocalUnix { .. } => "Local Socket",
            Self::RemoteQuic { .. } => "CNSA 2.0 QUIC",
            Self::RemoteSshStdio { .. } => "SSH Tunnel",
        }
    }

    /// Connect to either `"local"` Unix socket or a remote SSH -> CNSA 2.0 QUIC (or SSH fallback) host.
    pub fn connect(host: &HostEntry, local_user: &LocalUserConfig) -> Result<(Self, ResponseData), String> {
        if host.is_local() {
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

        let (ssh_user, ssh_host, ssh_port) = parse_ssh_address(&host.address);
        let auth = host.effective_ssh_auth();

        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().worker_threads(2).build().map_err(|e| e.to_string())?;

        enum Connected {
            Quic { conn: quinn::Connection, token: String, user: UserIdentity },
            SshStdio { ssh: Arc<russh::client::Handle<SshClientHandler>>, user: UserIdentity, key_fp: Option<String> },
        }

        let connected = rt.block_on(async {
            let (handle, key_info) = connect_and_auth_ssh(&ssh_user, &ssh_host, ssh_port, &auth, None).await?;
            let ssh = Arc::new(handle);
            // Try primary CNSA 2.0 QUIC bridge first; if UDP is firewalled or bound loopback-only
            // on a remote host, fall back transparently to SSH-multiplexed `stdio-bridge`.
            match try_bootstrap_quic(ssh.clone(), &ssh_host, local_user, &key_info).await {
                Ok((conn, token, user)) => Ok::<Connected, String>(Connected::Quic { conn, token, user }),
                Err(quic_err) => {
                    tracing::info!("QUIC bootstrap unavailable ({quic_err}); falling back to SSH stdio-bridge");
                    let auth_level = AuthLevel::VerifiedKey { fingerprint: key_info.fingerprint.clone() };
                    let user = UserIdentity { handle: local_user.handle.clone(), email: local_user.email.clone(), display_name: local_user.display_name.clone(), auth_level };
                    Ok(Connected::SshStdio { ssh, user, key_fp: Some(key_info.fingerprint) })
                }
            }
        })?;

        let (conn, user) = match connected {
            Connected::Quic { conn, token, user } => (Self::RemoteQuic { rt, conn, token, user: user.clone(), next_id: AtomicU64::new(1) }, user),
            Connected::SshStdio { ssh, user, key_fp } => (Self::RemoteSshStdio { rt, ssh, user: user.clone(), key_fp, next_id: AtomicU64::new(1) }, user),
        };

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
            Self::RemoteSshStdio { rt, ssh, user, key_fp, next_id } => {
                let id = next_id.fetch_add(1, Ordering::Relaxed);
                let env = RpcEnvelope { id, caller: CallerContext { user: Some(user.clone()), ..Default::default() }, request };
                let body = serde_json::to_string(&env).map_err(|e| e.to_string())?;
                let cmd = stdio_bridge_cmd("rpc", user, key_fp.as_deref());
                let out = rt.block_on(ssh_exec(ssh, &cmd, Some(format!("{body}\n").as_bytes()), Duration::from_secs(35), |_| {}))?;
                let line = out.stdout.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
                if line.is_empty() {
                    let detail = out.stderr.trim();
                    return Err(if detail.is_empty() {
                        "olo-factoryd stdio-bridge returned no reply (is olo-factoryd installed and running on this host?)".into()
                    } else {
                        format!("olo-factoryd stdio-bridge: {detail}")
                    });
                }
                let reply: RpcReply = serde_json::from_str(line).map_err(|e| format!("decode reply `{line}`: {e}"))?;
                if !reply.ok {
                    return Err(reply.error.unwrap_or_else(|| "daemon error".into()));
                }
                Ok(reply.data.unwrap_or(ResponseData::Ok))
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
            Self::RemoteSshStdio { ssh, user, key_fp, .. } => {
                let ssh = ssh.clone();
                let cmd = stdio_bridge_cmd("push", user, key_fp.as_deref());
                let _ = std::thread::Builder::new().name("factory-ssh-push".into()).spawn(move || {
                    let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
                    rt.block_on(async move {
                        let Ok(mut channel) = ssh.channel_open_session().await else { return };
                        if channel.exec(true, cmd).await.is_err() {
                            return;
                        }
                        let mut buf = String::new();
                        while let Some(msg) = channel.wait().await {
                            if let russh::ChannelMsg::Data { data } = msg {
                                buf.push_str(&String::from_utf8_lossy(&data));
                                while let Some(nl) = buf.find('\n') {
                                    let line = buf[..nl].trim().to_owned();
                                    buf.drain(..=nl);
                                    if let Ok(push) = serde_json::from_str::<ServerPush>(&line) {
                                        on_push(push);
                                    }
                                }
                            }
                        }
                    });
                });
            }
        }
    }
}

pub struct SshClientHandler;

impl russh::client::Handler for SshClientHandler {
    type Error = russh::Error;

    async fn check_server_key(&mut self, _key: &russh::keys::PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        Ok(true)
    }
}

/// Connect over native Rust SSH and authenticate using the configured [`SshAuth`].
pub async fn connect_and_auth_ssh(
    ssh_user: &str,
    ssh_host: &str,
    ssh_port: u16,
    auth: &SshAuth,
    key_passphrase: Option<&str>,
) -> Result<(russh::client::Handle<SshClientHandler>, AuthenticatedKeyInfo), String> {
    let ssh_cfg = russh::client::Config { inactivity_timeout: Some(Duration::from_secs(120)), keepalive_interval: Some(Duration::from_secs(20)), ..Default::default() };
    let mut handle = tokio::time::timeout(Duration::from_secs(15), russh::client::connect(Arc::new(ssh_cfg), (ssh_host, ssh_port), SshClientHandler))
        .await
        .map_err(|_| format!("timed out connecting to SSH at {ssh_host}:{ssh_port}"))?
        .map_err(|e| format!("SSH connect {ssh_host}:{ssh_port}: {e}"))?;

    let rsa_hash = handle.best_supported_rsa_hash().await.ok().flatten().flatten();

    match auth {
        SshAuth::OpRef { reference } => {
            let pem = op_cli::read_ssh_private_key(reference).map_err(|e| format!("op:// key lookup failed: {e}"))?;
            let key = russh::keys::decode_secret_key(&pem, key_passphrase).map_err(|e| format!("invalid SSH private key from op://: {e}"))?;
            let pubkey = key.public_key();
            let fp = pubkey.fingerprint(HashAlg::Sha256).to_string();
            let openssh = pubkey_openssh_line(pubkey);
            let hash = if key.algorithm().is_rsa() { rsa_hash } else { None };
            let key_with_alg = russh::keys::PrivateKeyWithHashAlg::new(Arc::new(key), hash);
            let res = handle.authenticate_publickey(ssh_user, key_with_alg).await.map_err(|e| format!("SSH public-key auth failed for {ssh_user}@{ssh_host}: {e}"))?;
            if !res.success() {
                return Err(format!("SSH server rejected op:// key for {ssh_user}@{ssh_host}"));
            }
            Ok((handle, AuthenticatedKeyInfo { openssh_pubkey: openssh, fingerprint: fp }))
        }
        SshAuth::KeyFile { path } => {
            let expanded = expand_tilde(path);
            let info = try_auth_key_file(&mut handle, ssh_user, &expanded, rsa_hash, key_passphrase).await?;
            Ok((handle, info))
        }
        SshAuth::Agent { key_fingerprint } => {
            let info = try_auth_agent(&mut handle, ssh_user, rsa_hash, key_fingerprint.as_deref()).await?;
            Ok((handle, info))
        }
        SshAuth::Auto => {
            let mut reasons = Vec::new();
            match try_auth_agent(&mut handle, ssh_user, rsa_hash, None).await {
                Ok(info) => return Ok((handle, info)),
                Err(e) => reasons.push(format!("SSH agent: {e}")),
            }
            for key_path in default_identity_files() {
                match try_auth_key_file(&mut handle, ssh_user, &key_path, rsa_hash, key_passphrase).await {
                    Ok(info) => return Ok((handle, info)),
                    Err(e) => reasons.push(format!("{}: {e}", key_path.display())),
                }
            }
            Err(format!("SSH key authentication failed for {ssh_user}@{ssh_host} ({})", reasons.join("; ")))
        }
    }
}

async fn try_auth_key_file(
    handle: &mut russh::client::Handle<SshClientHandler>,
    ssh_user: &str,
    path: &Path,
    rsa_hash: Option<HashAlg>,
    passphrase: Option<&str>,
) -> Result<AuthenticatedKeyInfo, String> {
    if !path.is_file() {
        return Err(format!("key file not found at {}", path.display()));
    }
    let key = russh::keys::load_secret_key(path, passphrase).map_err(|e| format!("could not load {}: {e}", path.display()))?;
    let pubkey = key.public_key();
    let fp = pubkey.fingerprint(HashAlg::Sha256).to_string();
    let openssh = pubkey_openssh_line(pubkey);
    let hash = if key.algorithm().is_rsa() { rsa_hash } else { None };
    let key_with_alg = russh::keys::PrivateKeyWithHashAlg::new(Arc::new(key), hash);
    let res = handle.authenticate_publickey(ssh_user, key_with_alg).await.map_err(|e| format!("SSH key auth error: {e}"))?;
    if !res.success() {
        return Err(format!("server rejected key {}", path.display()));
    }
    Ok(AuthenticatedKeyInfo { openssh_pubkey: openssh, fingerprint: fp })
}

#[cfg(unix)]
async fn try_auth_agent(handle: &mut russh::client::Handle<SshClientHandler>, ssh_user: &str, rsa_hash: Option<HashAlg>, only_fp: Option<&str>) -> Result<AuthenticatedKeyInfo, String> {
    let sockets = discover_agent_sockets();
    if sockets.is_empty() {
        return Err("no SSH agent socket found (start Olo Passwords, 1Password SSH agent, or ssh-agent)".into());
    }
    let mut tried = 0usize;
    for sock in sockets {
        let Ok(mut agent) = AgentClient::connect_uds(&sock).await else { continue };
        let Ok(identities) = agent.request_identities().await else { continue };
        for ident in identities {
            let (pk, fp) = match &ident {
                AgentIdentity::PublicKey { key, .. } => (key.clone(), key.fingerprint(HashAlg::Sha256).to_string()),
                AgentIdentity::Certificate { certificate, .. } => {
                    let pk = russh::keys::PublicKey::from(certificate.public_key().clone());
                    let fp = pk.fingerprint(HashAlg::Sha256).to_string();
                    (pk, fp)
                }
            };
            if let Some(want) = only_fp
                && want != fp
            {
                continue;
            }
            tried += 1;
            let ok = match ident {
                AgentIdentity::PublicKey { key, .. } => {
                    let hash = if key.algorithm().is_rsa() { rsa_hash } else { None };
                    handle.authenticate_publickey_with(ssh_user, key, hash, &mut agent).await.map(|r| r.success()).unwrap_or(false)
                }
                AgentIdentity::Certificate { certificate, .. } => {
                    let hash = if certificate.algorithm().is_rsa() { rsa_hash } else { None };
                    handle.authenticate_certificate_with(ssh_user, certificate, hash, &mut agent).await.map(|r| r.success()).unwrap_or(false)
                }
            };
            if ok {
                return Ok(AuthenticatedKeyInfo { openssh_pubkey: pubkey_openssh_line(&pk), fingerprint: fp });
            }
        }
    }
    if tried == 0 { Err("SSH agent has no matching keys loaded".into()) } else { Err(format!("server rejected all {tried} key(s) offered by SSH agent")) }
}

#[cfg(not(unix))]
async fn try_auth_agent(_handle: &mut russh::client::Handle<SshClientHandler>, _ssh_user: &str, _rsa_hash: Option<HashAlg>, _only_fp: Option<&str>) -> Result<AuthenticatedKeyInfo, String> {
    Err("SSH agent is only supported on Unix platforms".into())
}

/// Execute a command on an open `russh` session, optionally piping `stdin_bytes`
/// and streaming stdout/stderr lines to `on_line`.
pub async fn ssh_exec(handle: &russh::client::Handle<SshClientHandler>, command: &str, stdin_bytes: Option<&[u8]>, timeout: Duration, mut on_line: impl FnMut(&str)) -> Result<ExecOutput, String> {
    let mut channel = handle.channel_open_session().await.map_err(|e| format!("SSH open channel: {e}"))?;
    channel.exec(true, command).await.map_err(|e| format!("SSH exec: {e}"))?;

    if let Some(bytes) = stdin_bytes {
        // Chunk writes so large uploads (e.g. olo-factoryd binary) respect SSH windowing.
        for chunk in bytes.chunks(32 * 1024) {
            channel.data(chunk).await.map_err(|e| format!("SSH stdin write: {e}"))?;
        }
        channel.eof().await.map_err(|e| format!("SSH stdin eof: {e}"))?;
    }

    let mut stdout = String::new();
    let mut stderr = String::new();
    let mut pending_line = String::new();
    let mut exit_code: Option<u32> = None;

    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            let _ = channel.close().await;
            return Err(format!("remote command timed out after {}s", timeout.as_secs()));
        }
        match tokio::time::timeout(deadline - now, channel.wait()).await {
            Ok(Some(russh::ChannelMsg::Data { data })) => {
                let s = String::from_utf8_lossy(&data);
                stdout.push_str(&s);
                pending_line.push_str(&s);
                while let Some(nl) = pending_line.find('\n') {
                    let line = pending_line[..nl].trim();
                    if !line.is_empty() {
                        on_line(line);
                    }
                    pending_line.drain(..=nl);
                }
            }
            Ok(Some(russh::ChannelMsg::ExtendedData { data, .. })) => {
                let s = String::from_utf8_lossy(&data);
                stderr.push_str(&s);
                for line in s.lines() {
                    let t = line.trim();
                    if !t.is_empty() {
                        on_line(t);
                    }
                }
            }
            Ok(Some(russh::ChannelMsg::ExitStatus { exit_status })) => {
                exit_code = Some(exit_status);
            }
            Ok(None) => break,
            Ok(_) => {}
            Err(_) => {
                let _ = channel.close().await;
                return Err(format!("remote command timed out after {}s", timeout.as_secs()));
            }
        }
    }
    if !pending_line.trim().is_empty() {
        on_line(pending_line.trim());
    }

    Ok(ExecOutput { exit_code: exit_code.unwrap_or(0), stdout, stderr })
}

async fn try_bootstrap_quic(
    handle: Arc<russh::client::Handle<SshClientHandler>>,
    ssh_host: &str,
    local_user: &LocalUserConfig,
    key_info: &AuthenticatedKeyInfo,
) -> Result<(quinn::Connection, String, UserIdentity), String> {
    let mut channel = handle.channel_open_session().await.map_err(|e| format!("SSH open channel: {e}"))?;
    let fp_flag = format!("--key-fp '{}'", sh_escape(&key_info.fingerprint));
    let cmd = format!(
        "if [ -x \"$HOME/.local/bin/olo-factoryd\" ]; then exec \"$HOME/.local/bin/olo-factoryd\" quic-bridge --user '{}' --email '{}' --name '{}' {fp_flag}; \
         elif [ -x /usr/local/bin/olo-factoryd ]; then exec /usr/local/bin/olo-factoryd quic-bridge --user '{}' --email '{}' --name '{}' {fp_flag}; \
         else exec olo-factoryd quic-bridge --user '{}' --email '{}' --name '{}' {fp_flag}; fi",
        sh_escape(&local_user.handle),
        sh_escape(&local_user.email),
        sh_escape(&local_user.display_name),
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
        match tokio::time::timeout(Duration::from_secs(10), channel.wait()).await {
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
            Ok(None) => return Err(format!("olo-factoryd quic-bridge closed early: {}", stderr_buf.trim())),
            Err(_) => return Err("timed out waiting for olo-factoryd quic-bridge handshake".into()),
            _ => {}
        }
    };

    let port = ready["port"].as_u64().ok_or("missing port in quic-bridge handshake")? as u16;
    let bound_ip = ready["bind"].as_str().unwrap_or("");
    let cert_sha384 = ready["cert_sha384"].as_str().ok_or("missing cert_sha384")?.to_owned();
    let token = ready["token"].as_str().ok_or("missing token")?.to_owned();
    let auth_level: AuthLevel = serde_json::from_value(ready["auth_level"].clone()).unwrap_or(AuthLevel::VerifiedKey { fingerprint: key_info.fingerprint.clone() });

    let is_local_ssh = matches!(ssh_host, "localhost" | "127.0.0.1" | "::1");
    if (bound_ip == "127.0.0.1" || bound_ip == "::1") && !is_local_ssh {
        return Err(format!("quic-bridge bound loopback {bound_ip} only"));
    }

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
    // Use a fast 4s UDP handshake timeout so firewalled hosts fail over smoothly to SSH stdio-bridge.
    let connecting = endpoint.connect(addr, "olo-factoryd").map_err(|e| format!("QUIC connect: {e}"))?;
    let quic_conn = tokio::time::timeout(Duration::from_secs(4), connecting).await.map_err(|_| format!("QUIC UDP handshake timed out to {addr}"))?.map_err(|e| format!("QUIC handshake: {e}"))?;

    // Keep SSH handle & bridge channel alive for the duration of the QUIC connection.
    tokio::spawn(async move {
        let _keep = (handle, channel);
        futures_util_keep().await;
    });

    let user = UserIdentity { handle: local_user.handle.clone(), email: local_user.email.clone(), display_name: local_user.display_name.clone(), auth_level };
    Ok((quic_conn, token, user))
}

fn stdio_bridge_cmd(mode: &str, user: &UserIdentity, key_fp: Option<&str>) -> String {
    let fp_flag = key_fp.map(|f| format!(" --key-fp '{}'", sh_escape(f))).unwrap_or_default();
    let args = format!("stdio-bridge --mode {} --user '{}' --email '{}' --name '{}'{fp_flag}", sh_escape(mode), sh_escape(&user.handle), sh_escape(&user.email), sh_escape(&user.display_name),);
    format!(
        "if [ -x \"$HOME/.local/bin/olo-factoryd\" ]; then exec \"$HOME/.local/bin/olo-factoryd\" {args}; \
         elif [ -x /usr/local/bin/olo-factoryd ]; then exec /usr/local/bin/olo-factoryd {args}; \
         else exec olo-factoryd {args}; fi"
    )
}

async fn futures_util_keep() {
    tokio::time::sleep(Duration::from_secs(86400 * 365)).await;
}

pub fn sh_escape(s: &str) -> String {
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
            Err(rustls::Error::General(format!("ML-DSA-87 cert pin mismatch: expected {}, got {actual}", self.expected_hex)))
        }
    }

    fn verify_tls12_signature(&self, _m: &[u8], _c: &CertificateDer<'_>, _d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("TLS 1.2 forbidden under CNSA 2.0".into()))
    }

    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &olo_pqc::tls::strict_provider().signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        olo_pqc::tls::strict_provider().signature_verification_algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ssh_addresses_with_or_without_scheme_user_and_port() {
        assert_eq!(parse_ssh_address("ben@15.204.241.82"), ("ben".into(), "15.204.241.82".into(), 22));
        assert_eq!(parse_ssh_address("ssh://ubuntu@build.example:2222"), ("ubuntu".into(), "build.example".into(), 2222));
        assert_eq!(parse_ssh_address("ssh://ben@[2001:db8::1]:2200"), ("ben".into(), "2001:db8::1".into(), 2200));
        assert_eq!(default_host_label("ssh://ben@build.example:2222"), "build");
        assert_eq!(default_host_label("ben@15.204.241.82"), "15.204.241.82");
        assert_eq!(default_host_label("local"), "This Computer");
    }
}
