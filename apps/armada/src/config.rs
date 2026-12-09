//! Cross-platform host configuration & user identity persistence.
//!
//! Stores host entries (including SSH auth method / `op://` references — NEVER
//! raw private keys or sudo passwords!) and the local operator's
//! `{ handle, email, display_name }` under:
//! - Linux: `$XDG_CONFIG_HOME/olo-agent-armada/hosts.json` (or `~/.config/olo-agent-armada/hosts.json`)
//! - macOS: `~/Library/Application Support/Olo Agent Armada/hosts.json`

use std::path::{Path, PathBuf};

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
    /// The agents' account's passwordless sudo here, as this app's last Set Up of the host
    /// found it: Set Up's own is said over the agents' list till the person keeps it or takes
    /// it back (Ben's E5). None where this app hasn't set the host up: nothing is said that
    /// no probe of its saw.
    #[serde(default)]
    pub agents_sudo: AgentsSudo,
    /// The person kept it (Keep It), for this host alone: not said over the list again.
    #[serde(default)]
    pub agents_sudo_kept: bool,
    /// The person chose that agents here run no containers, for this host alone: Set Up's
    /// "Let ACCOUNT run containers" unticked where it was offered. Set Up Again still shows
    /// the box, unticked as the person left it.
    #[serde(default)]
    pub containers_declined: bool,
}

/// The agents' account's passwordless sudo on a host, as Set Up's probe found it. Set Up
/// gives it no more (Ben's E5): with no sandbox, it made every agent there root. What an
/// earlier Set Up gave is said, and taken back at the person's press; a file written by hand
/// is named and left.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentsSudo {
    /// None there, or none Set Up can speak of.
    #[default]
    None,
    /// Set Up's own file, read: its text is one a Set Up wrote.
    SetUps,
    /// Set Up's record on the host says a Set Up gave it; the file itself can't be read
    /// without the person's sudo password.
    Recorded,
    /// A file there that no Set Up wrote: left as it is.
    ByHand,
}

impl AgentsSudo {
    /// A Set Up's own, read or recorded: what Take Back… takes back.
    pub fn set_ups(self) -> bool {
        matches!(self, Self::SetUps | Self::Recorded)
    }

    /// What is said of it, where it is said: in Set Up's summary, over the agents' list, in
    /// Manage Hosts. None where there is nothing to say.
    pub fn said(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::SetUps => Some("olo-agent-armada has passwordless sudo here, from an earlier Set Up: with no sandbox, every agent on this host can be root."),
            Self::Recorded => Some("An earlier Set Up gave olo-agent-armada passwordless sudo here, as its record on the host says: while it has it, every agent on this host can be root, with no sandbox."),
            Self::ByHand => Some("/etc/sudoers.d/olo-agent-armada wasn’t written by Set Up, and Set Up leaves it: whatever it lets olo-agent-armada do as root, every agent on this host can do."),
        }
    }
}

/// Whether a host made now lets its programs ask for the person's SSH keys
/// ([`HostEntry::ssh_keys`]): not till the person says so.
pub const NEW_HOSTS_SSH_KEYS: bool = false;

fn yes() -> bool {
    true
}

/// The local host's name where the person has given it none: ours, stored as it is here, in
/// English, and shown in the person's language ([`HostEntry::shown_label`]).
pub const THIS_COMPUTER: &str = "This Computer";

impl HostEntry {
    pub fn is_local(&self) -> bool {
        self.address.trim().eq_ignore_ascii_case("local")
    }

    /// The host's name as shown: the local host's own default ([`THIS_COMPUTER`], ours) in the
    /// person's language, and any other as it is stored, never translated: a name the person
    /// gave. (A local host the person named "This Computer" by hand is shown in their
    /// language too: the same words, ours.)
    pub fn shown_label(&self) -> String {
        if self.is_local() && self.label == THIS_COMPUTER { olo_kit::words::tr(THIS_COMPUTER).to_owned() } else { self.label.clone() }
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
    /// are in for light and for dark (none: the look's own, followed). Read as
    /// [`kept_look`] has it: its size always one the terminals draw.
    #[serde(default, deserialize_with = "kept_look")]
    pub terminal: olo_rex_term::settings::TermLook,
    /// The Vault tab's notices of the update that shared a project's Vault with every agent,
    /// closed by this person: each by host, project and the update's time (said once).
    #[serde(default)]
    pub vault_notices_closed: Vec<String>,
}

/// The terminals' look as the file keeps it, its text's size the nearest of those Bigger and
/// Smaller Text give (their least or their most, past them): the one drawn, and the one they
/// step from. A size that isn't a number, or a look that isn't one, is the default's, and the
/// rest of the file is read. (Kept as written past their bounds, a size was drawn at the
/// bound, so the terminal's measuring never matched it and was done again at each of its
/// frames, and Smaller Text stepped down from it unseen; one not a number lost the whole
/// file, every host in it, and the next connection wrote that out.) Not written back here:
/// the file has it so at its next save.
fn kept_look<'de, D: serde::Deserializer<'de>>(d: D) -> Result<olo_rex_term::settings::TermLook, D::Error> {
    use olo_rex_term::settings::{TEXT_SIZES, TermLook};
    let mut kept = serde_json::Value::deserialize(d)?;
    if let Some(look) = kept.as_object_mut()
        && look.get("font_size").is_some_and(|size| !size.is_number())
    {
        look.remove("font_size");
    }
    let mut look = TermLook::deserialize(kept).unwrap_or_default();
    look.font_size = look.font_size.clamp(TEXT_SIZES.0, TEXT_SIZES.1);
    Ok(look)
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

/// The account's settings file. Never a test's: a test's window keeps its own
/// ([`AppFiles::of_a_test`]), and a test that reaches the account's panics.
pub fn config_path() -> PathBuf {
    account_file(config_dir().join("hosts.json"))
}

pub fn load_config() -> ClientConfig {
    load_config_at(&config_path())
}

/// `path`, one of the account's own files (its settings, where Activity saved each item, its
/// Downloads, its known hosts, the cache it opens a host's files from), as the app reaches it.
/// Under test, only where it is in a test's own folder (a test given a home of its own, as
/// `pin_files`' is): a test that reaches the account's files panics. (Every test window
/// saved its made-up hosts over the account's settings as it connected, found-7.)
pub(crate) fn account_file(path: PathBuf) -> PathBuf {
    #[cfg(test)]
    assert!(crate::test_dir::is_a_tests(&path), "a test reached one of the account's files, {}: give it one of its own", path.display());
    path
}

/// The account's files a window of the app keeps as it goes: its settings, and where
/// Activity saved each item. A test's window keeps them in a folder of its own.
pub(crate) struct AppFiles {
    pub(crate) hosts: PathBuf,
    pub(crate) activity_saved: PathBuf,
    /// (A test's window's folder, removed with the window.)
    #[cfg(test)]
    _dir: Option<crate::test_dir::TestDir>,
}

impl AppFiles {
    /// The account's.
    pub(crate) fn the_accounts() -> AppFiles {
        AppFiles {
            hosts: config_path(),
            activity_saved: account_file(crate::activity_tab::Saved::file_in(&olo_kit::state_dir())),
            #[cfg(test)]
            _dir: None,
        }
    }

    /// A test's window's: in a folder of the window's own, made as it first saves and removed
    /// with it; or the account's where the test was given a home of its own (`pin_files`',
    /// whose window opened after finds what the first saved).
    #[cfg(test)]
    pub(crate) fn of_a_test() -> AppFiles {
        let (hosts, activity_saved) = (config_dir().join("hosts.json"), crate::activity_tab::Saved::file_in(&olo_kit::state_dir()));
        if crate::test_dir::is_a_tests(&hosts) && crate::test_dir::is_a_tests(&activity_saved) {
            return AppFiles { hosts, activity_saved, _dir: None };
        }
        let dir = crate::test_dir::TestDir::unmade("window-files");
        AppFiles { hosts: dir.join("hosts.json"), activity_saved: dir.join("saved.json"), _dir: Some(dir) }
    }
}

/// [`load_config`] of the hosts file `p`.
pub(crate) fn load_config_at(p: &std::path::Path) -> ClientConfig {
    let mut cfg: ClientConfig = std::fs::read_to_string(p).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    for h in &mut cfg.hosts {
        if h.is_local() && (h.label == "This Computer (local)" || h.label == "This Host (local)") {
            h.label = THIS_COMPUTER.into();
        }
    }
    if cfg.hosts.is_empty() {
        cfg.hosts.push(HostEntry {
            id: "local".into(),
            label: THIS_COMPUTER.into(),
            address: "local".into(),
            ssh_key_op_ref: None,
            ssh_auth: SshAuth::Auto,
            socket_path: None,
            admin_address: None,
            setup_mode: None,
            ssh_keys: NEW_HOSTS_SSH_KEYS,
            agents_sudo: AgentsSudo::None,
            agents_sudo_kept: false,
            containers_declined: false,
        });
        cfg.active_host_id = Some("local".into());
    }
    cfg
}

/// `cfg` in place of the settings file `path` (the window's, [`AppFiles`]).
pub fn save_config_at(path: &Path, cfg: &ClientConfig) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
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

    /// The guard: a test's own file is given back as it is; one of the account's, reached
    /// from a test, panics, saying which. (It had no test: had it stopped asserting, every
    /// test window would save its made-up hosts over the account's settings again unseen,
    /// found-7.)
    #[test]
    #[should_panic(expected = "a test reached one of the account's files, /home/sam/.config/olo-agent-armada/hosts.json: give it one of its own")]
    fn a_file_of_the_accounts_reached_from_a_test_panics() {
        let dir = crate::test_dir::TestDir::new("guard-test");
        assert_eq!(account_file(dir.join("hosts.json")), dir.join("hosts.json"));
        account_file(PathBuf::from("/home/sam/.config/olo-agent-armada/hosts.json"));
    }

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
        let dir = crate::test_dir::TestDir::new("config-test");
        let fresh = load_config_at(&dir.join("hosts.json"));
        assert_eq!(fresh.hosts.iter().map(|h| (h.id.as_str(), h.ssh_keys)).collect::<Vec<_>>(), [("local", false)]);
        let stored = r#"{"hosts":[{"id":"h1","label":"Prod","address":"olo-agent-armada@prod.example"},{"id":"h2","label":"Lab","address":"lab","ssh_keys":false}]}"#;
        std::fs::write(dir.join("hosts.json"), stored).unwrap();
        let kept = load_config_at(&dir.join("hosts.json"));
        assert_eq!(kept.hosts.iter().map(|h| (h.id.as_str(), h.ssh_keys)).collect::<Vec<_>>(), [("h1", true), ("h2", false)]);
    }
}
