//! Cross-platform host configuration & user identity persistence.
//!
//! Stores host entries (including SSH auth method / `op://` references — NEVER
//! raw private keys or sudo passwords!) and the local operator's
//! `{ handle, email, display_name }` under:
//! - Linux: `$XDG_CONFIG_HOME/olo-agent-armada/hosts.json` (or `~/.config/olo-agent-armada/hosts.json`)
//! - macOS: `~/Library/Application Support/Olo Agent Armada/hosts.json`

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// How `Olo Agent Armada` authenticates over SSH to a remote host.
/// Raw private keys and passwords are NEVER persisted to disk.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SshAuth {
    /// Automatically try the SSH agent (Olo Passwords / 1Password / `SSH_AUTH_SOCK`),
    /// then standard `~/.ssh/id_ed25519`, `~/.ssh/id_ecdsa`, and `~/.ssh/id_rsa`.
    #[default]
    Auto,
    /// Use an SSH agent socket (Olo Passwords, 1Password, or `SSH_AUTH_SOCK`),
    /// optionally pinned to a single SHA-256 key fingerprint.
    Agent {
        #[serde(default)]
        key_fingerprint: Option<String>,
    },
    /// Resolve an SSH private key in memory via `op` CLI (`op://VAULT/ITEM[/FIELD]`),
    /// working with both Olo Passwords and 1Password.
    OpRef { reference: String },
    /// Load a local SSH private key file (e.g. `~/.ssh/id_ed25519`).
    KeyFile { path: String },
}

impl SshAuth {
    pub fn summary(&self) -> String {
        match self {
            SshAuth::Auto => "Auto (SSH Agent or ~/.ssh)".into(),
            SshAuth::Agent { key_fingerprint: Some(fp) } => format!("SSH Agent ({})", short_fp(fp)),
            SshAuth::Agent { key_fingerprint: None } => "SSH Agent".into(),
            SshAuth::OpRef { reference } => reference.clone(),
            SshAuth::KeyFile { path } => path.clone(),
        }
    }
}

fn short_fp(fp: &str) -> &str {
    if fp.len() > 18 { &fp[..18] } else { fp }
}

/// Saved connection entry for one remote (or local) `olo-armadad` host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostEntry {
    pub id: String,
    pub label: String,
    /// `"local"` for local Unix socket, or `"[ssh://]user@hostname[:22]"`.
    pub address: String,
    /// Legacy optional `op://VAULT/ITEM[/FIELD]` reference (kept for backward compatibility).
    #[serde(default)]
    pub ssh_key_op_ref: Option<String>,
    /// Structured SSH authentication method for remote hosts.
    #[serde(default)]
    pub ssh_auth: SshAuth,
    /// Optional local Unix socket path override for `"local"` hosts.
    #[serde(default)]
    pub socket_path: Option<String>,
    /// Optional SSH admin address (`user@host[:port]`) used during provisioning,
    /// kept so one-click Deprovision can sign in with sudo without re-typing it.
    #[serde(default)]
    pub admin_address: Option<String>,
    /// Provisioning mode recorded by the setup wizard (`"dedicated"` or `"login_user"`).
    #[serde(default)]
    pub setup_mode: Option<String>,
    /// Programs on the host, its agents among them, may ask this desktop for the person's
    /// SSH keys through the terminals they type in, while the app is connected to it: Olo
    /// Passwords on Olo, asking the person first, or the desktop's own SSH agent elsewhere
    /// (the keys channel, `keys_channel.rs`). Off for a host made now
    /// ([`NEW_HOSTS_SSH_KEYS`]; Ben, 2026-12-08: "Off for new hosts; plain words; hosts you
    /// have keep their setting"), till the person turns it on in Edit Host; a host stored
    /// before, which says nothing of it, keeps it on, as it was.
    #[serde(default = "yes")]
    pub ssh_keys: bool,
}

/// Whether a host made now lets its programs ask for the person's SSH keys
/// ([`HostEntry::ssh_keys`]): not till the person says so.
pub const NEW_HOSTS_SSH_KEYS: bool = false;

fn yes() -> bool {
    true
}

impl HostEntry {
    pub fn is_local(&self) -> bool {
        self.address.trim().eq_ignore_ascii_case("local")
    }

    /// Resolve effective SSH authentication method, honoring legacy `ssh_key_op_ref`.
    pub fn effective_ssh_auth(&self) -> SshAuth {
        match &self.ssh_auth {
            SshAuth::Auto => match self.ssh_key_op_ref.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(r) => SshAuth::OpRef { reference: r.to_owned() },
                None => SshAuth::Auto,
            },
            other => other.clone(),
        }
    }

    pub fn auth_summary(&self) -> String {
        if self.is_local() { "Local Unix socket".into() } else { self.effective_ssh_auth().summary() }
    }
}

/// Local operator identity sent in `Hello` (and saved alongside host entries).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalUserConfig {
    pub handle: String,
    pub email: String,
    pub display_name: String,
}

impl Default for LocalUserConfig {
    fn default() -> Self {
        let user = std::env::var("USER").unwrap_or_else(|_| "operator".into());
        Self { handle: user.clone(), email: String::new(), display_name: user }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ClientConfig {
    #[serde(default)]
    pub user: LocalUserConfig,
    #[serde(default)]
    pub hosts: Vec<HostEntry>,
    #[serde(default)]
    pub active_host_id: Option<String>,
    /// Standalone theme override (`"system"`, `"light"`, `"dark"`).
    #[serde(default)]
    pub standalone_theme: Option<String>,
    /// The terminals' look: the text's size, and which of Olo's terminal themes they
    /// are in for light and for dark (none: the look's own, followed).
    #[serde(default)]
    pub terminal: olo_rex_term::settings::TermLook,
    /// The Vault tab's notices of the update that shared a project's Vault with every agent,
    /// closed by this person: each by host, project and the update's time (said once).
    #[serde(default)]
    pub vault_notices_closed: Vec<String>,
}

pub fn config_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
        PathBuf::from(home).join("Library/Application Support/Olo Agent Armada")
    }
    #[cfg(not(target_os = "macos"))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            PathBuf::from(xdg).join("olo-agent-armada")
        } else {
            let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
            PathBuf::from(home).join(".config/olo-agent-armada")
        }
    }
}

pub fn config_path() -> PathBuf {
    config_dir().join("hosts.json")
}

pub fn load_config() -> ClientConfig {
    load_config_at(&config_path())
}

/// [`load_config`] of the hosts file `p`.
fn load_config_at(p: &std::path::Path) -> ClientConfig {
    let mut cfg: ClientConfig = std::fs::read_to_string(p).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    for h in &mut cfg.hosts {
        if h.is_local() && (h.label == "This Computer (local)" || h.label == "This Host (local)") {
            h.label = "This Computer".into();
        }
    }
    if cfg.hosts.is_empty() {
        cfg.hosts.push(HostEntry {
            id: "local".into(),
            label: "This Computer".into(),
            address: "local".into(),
            ssh_key_op_ref: None,
            ssh_auth: SshAuth::Auto,
            socket_path: None,
            admin_address: None,
            setup_mode: None,
            ssh_keys: NEW_HOSTS_SSH_KEYS,
        });
        cfg.active_host_id = Some("local".into());
    }
    cfg
}

pub fn save_config(cfg: &ClientConfig) -> std::io::Result<()> {
    let dir = config_dir();
    std::fs::create_dir_all(&dir)?;
    let path = config_path();
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(cfg).map_err(std::io::Error::other)?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_hosts_json_loads_with_op_ref_preserved() {
        let json = r#"{
            "id": "h1",
            "label": "Prod",
            "address": "olo-agent-armada@prod.example",
            "ssh_key_op_ref": "op://Team/Key/private key"
        }"#;
        let entry: HostEntry = serde_json::from_str(json).unwrap();
        assert_eq!(entry.effective_ssh_auth(), SshAuth::OpRef { reference: "op://Team/Key/private key".into() });
    }

    /// A host's "Let this host sign in to other hosts with your SSH keys" is off for one made
    /// now (This Computer, made where there is no hosts file yet), and a host stored before,
    /// whose entry says nothing of it, keeps it on as it was (Ben's K1, 2026-12-08).
    #[test]
    fn hosts_made_now_have_ssh_keys_off_and_stored_ones_keep_theirs() {
        let dir = std::path::PathBuf::from(format!("/var/tmp/olo-armada-config-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let fresh = load_config_at(&dir.join("hosts.json"));
        assert_eq!(fresh.hosts.iter().map(|h| (h.id.as_str(), h.ssh_keys)).collect::<Vec<_>>(), [("local", false)]);
        let stored = r#"{"hosts":[{"id":"h1","label":"Prod","address":"olo-agent-armada@prod.example"},{"id":"h2","label":"Lab","address":"lab","ssh_keys":false}]}"#;
        std::fs::write(dir.join("hosts.json"), stored).unwrap();
        let kept = load_config_at(&dir.join("hosts.json"));
        assert_eq!(kept.hosts.iter().map(|h| (h.id.as_str(), h.ssh_keys)).collect::<Vec<_>>(), [("h1", true), ("h2", false)]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
