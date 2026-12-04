//! Cross-platform host configuration & user identity persistence.
//!
//! Stores host entries (including `op://` SSH key references — NEVER raw private
//! keys!) and the local operator's `{ handle, email, display_name }` under:
//! - Linux: `$XDG_CONFIG_HOME/olo-agent-factory/hosts.json` (or `~/.config/olo-agent-factory/hosts.json`)
//! - macOS: `~/Library/Application Support/Olo Agent Factory/hosts.json`

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Saved connection entry for one remote (or local) `olo-factoryd` host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostEntry {
    pub id: String,
    pub label: String,
    /// `"local"` for local Unix socket, or `"olo-agent-factory@hostname[:22]"`.
    pub address: String,
    /// Optional `op://VAULT/ITEM[/FIELD]` reference resolved in memory via `op` CLI.
    #[serde(default)]
    pub ssh_key_op_ref: Option<String>,
    /// Optional local Unix socket path override for `"local"` hosts.
    #[serde(default)]
    pub socket_path: Option<String>,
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
}

pub fn config_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
        PathBuf::from(home).join("Library/Application Support/Olo Agent Factory")
    }
    #[cfg(not(target_os = "macos"))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            PathBuf::from(xdg).join("olo-agent-factory")
        } else {
            let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
            PathBuf::from(home).join(".config/olo-agent-factory")
        }
    }
}

pub fn config_path() -> PathBuf {
    config_dir().join("hosts.json")
}

pub fn load_config() -> ClientConfig {
    let p = config_path();
    let mut cfg: ClientConfig = std::fs::read_to_string(&p).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    if cfg.hosts.is_empty() {
        cfg.hosts.push(HostEntry { id: "local".into(), label: "This Host (local)".into(), address: "local".into(), ssh_key_op_ref: None, socket_path: None });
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
