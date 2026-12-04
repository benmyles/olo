//! Zero-manual-steps host onboarding engine for Olo Agent Factory.
//!
//! Handles both:
//! - **Remote Linux hosts over SSH** (prereq: SSH key for a user with sudo access), and
//! - **This Computer (local Linux)** (prereq: your local user with sudo access).
//!
//! Design mirrors Olo Rex's transparent provisioning model:
//! 1. [`inspect_host`] probes OS, architecture, systemd, sudo capability, existing
//!    `olo-factoryd` / `of`, Olo Rex presence, installed agent CLIs, and (for SSH)
//!    the exact server IP from `$SSH_CONNECTION` — changing NOTHING on the host.
//! 2. [`plan_setup`] is a pure function turning a [`HostProbe`] + [`SetupRequest`]
//!    into the exact minimal idempotent [`SetupStep`] list (or a clear [`CantReason`]).
//! 3. [`execute_setup`] runs each step off the UI thread with live progress,
//!    streaming output lines, cancellation after the current step, masked sudo
//!    password stdin handling (zeroized, never persisted or logged), SHA-256
//!    binary verification, and an end-to-end connection check.
//!
//! Never modifies Olo Rex (`rex.service`, `rex-login-server.service`,
//! `olo-pool.service`, `olo-rex-link`, `~/.local/state/olo`, `~/.local/bin/olo`).

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use base64::Engine as _;
use olo_factory_proto::DEFAULT_HOST_USER;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::config::{HostEntry, LocalUserConfig, SshAuth};
use crate::transport::{ExecOutput, FactoryConn, SshClientHandler, connect_and_auth_ssh, default_host_label, parse_ssh_address, sh_escape, ssh_exec};

const RELEASE_DOWNLOAD_BASE: &str = "https://github.com/benmyles/olo/releases/latest/download";
const INSTALL_BIN_PATH: &str = "/usr/local/bin/olo-factoryd";
const INSTALL_CLI_PATH: &str = "/usr/local/bin/of";
const SYSTEM_RECEIPT_PATH: &str = "/etc/olo-agent-factory/provision-receipt.json";

/// Receipt saved on the target host during provisioning so Deprovision knows
/// the exact pre-existing state (e.g. whether lingering or the dedicated user
/// already existed beforehand) and can restore the host without disturbing
/// Olo Rex or pre-existing accounts.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProvisionReceipt {
    pub mode: String,
    pub target_user: String,
    pub created_dedicated_user: bool,
    pub installed_sudoers: bool,
    pub enabled_linger: bool,
    pub installed_usr_local_bin: bool,
    pub installed_quic_wrapper: bool,
    pub installed_system_unit: bool,
    pub installed_user_unit: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetupMode {
    /// Dedicated isolated Linux account (`olo-agent-factory`) with system systemd unit.
    DedicatedUser,
    /// Reuse the login/local user in place with a lingering systemd user unit
    /// (preserves existing repos, CLIs, SSH keys, and Token Pool without touching Olo Rex).
    LoginUser,
}

impl SetupMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::DedicatedUser => "Dedicated olo-agent-factory user",
            Self::LoginUser => "Use login user in place",
        }
    }

    pub fn description(self, is_local: bool) -> &'static str {
        match (self, is_local) {
            (Self::DedicatedUser, false) => "Creates an isolated olo-agent-factory user and system daemon. Your account and Olo\u{00a0}Rex stay untouched.",
            (Self::DedicatedUser, true) => "Creates an isolated olo-agent-factory user and system daemon on this computer.",
            (Self::LoginUser, false) => "Runs a lingering user daemon as your SSH account, reusing its repos, CLIs, and SSH keys. Olo\u{00a0}Rex stays untouched.",
            (Self::LoginUser, true) => "Runs a lingering user daemon as your account, reusing your repos, CLIs, and local Unix socket. Olo\u{00a0}Rex stays untouched.",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SetupTarget {
    Remote { address: String, auth: SshAuth },
    Local,
}

impl SetupTarget {
    pub fn is_local(&self) -> bool {
        matches!(self, Self::Local)
    }

    pub fn display_host(&self) -> String {
        match self {
            Self::Local => "this computer".into(),
            Self::Remote { address, .. } => {
                let (_, host, _) = parse_ssh_address(address);
                if host.is_empty() { address.clone() } else { host }
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct SetupRequest {
    pub label: String,
    pub target: SetupTarget,
    pub mode: SetupMode,
    /// Only used in `DedicatedUser` mode; defaults to false (least privilege).
    pub allow_dedicated_sudo: bool,
    /// Operator identity saved into config and verified on connect.
    pub user: LocalUserConfig,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fetcher {
    Curl,
    Wget,
}

/// Read-only inspection snapshot collected from the target host before changing anything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostProbe {
    pub is_local: bool,
    pub os: String,
    pub arch: String,
    pub distro: String,
    pub has_systemd: bool,
    pub login_user: String,
    pub login_home: String,
    pub login_uid: u32,
    pub is_root: bool,
    pub has_sudo: bool,
    pub passwordless_sudo: bool,
    /// Exact IP on the target host that accepted our SSH connection (`$SSH_CONNECTION` col 3).
    pub detected_server_ip: Option<String>,
    pub fetcher: Option<Fetcher>,
    pub factoryd_installed_path: Option<String>,
    pub factoryd_version: Option<String>,
    pub of_installed: bool,
    pub dedicated_user_exists: bool,
    pub dedicated_key_authorized: bool,
    pub quic_wrapper_ready: bool,
    pub linger_enabled: bool,
    pub service_active: bool,
    pub service_enabled: bool,
    pub daemon_healthy: bool,
    pub rex_detected: bool,
    pub installed_clis: Vec<String>,
    /// OpenSSH public key line that succeeded during SSH auth (auto-installed for dedicated user).
    pub authenticated_pubkey: Option<String>,
    /// Matching-arch local `olo-factoryd` binary path (if present on the client machine).
    pub local_binary_path: Option<PathBuf>,
    /// Existing provisioning receipt already on the host (preserved & OR-merged on re-runs).
    pub existing_receipt: Option<ProvisionReceipt>,
}

impl HostProbe {
    /// Human-readable one-line host summary for the Confirm screen.
    pub fn summary_line(&self, target_host: Option<&str>) -> String {
        let mut parts = Vec::new();
        if let Some(h) = target_host
            && !h.is_empty()
            && !self.is_local
        {
            parts.push(h.to_owned());
        }
        parts.push(format!("{} ({})", if self.distro.is_empty() { &self.os } else { &self.distro }, self.arch));
        if !self.installed_clis.is_empty() {
            parts.push(format!("CLIs: {}", self.installed_clis.join(", ")));
        }
        if self.rex_detected {
            parts.push("Olo\u{00a0}Rex detected (untouched)".into());
        }
        parts.join(" · ")
    }

    pub fn needs_sudo_password(&self, steps: &[SetupStep]) -> bool {
        !self.is_root && !self.passwordless_sudo && steps.iter().any(|s| s.needs_root)
    }
}

/// Why a host cannot be set up automatically (retrying alone won't fix it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CantReason {
    pub title: String,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StepAction {
    CreateDedicatedUser { user: String, pubkey: Option<String>, allow_sudo: bool },
    InstallBinaryFromLocal { local_path: PathBuf, sha256_hex: String, staging_path: String },
    InstallBinaryFromRelease { arch: String, fetcher: Fetcher },
    InstallQuicWrapper { target_user: String, target_home: String, bind_ip: String, needs_root: bool },
    InstallDedicatedService { user: String },
    EnableUserLinger { user: String },
    InstallLoginUserService { target_home: String },
    VerifyDaemon { target_user: String, as_dedicated: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetupStep {
    pub id: &'static str,
    pub title: String,
    pub detail: String,
    pub needs_root: bool,
    pub preview_cmd: String,
    pub action: StepAction,
}

/// Live progress updates emitted from the setup worker thread to the UI.
#[derive(Clone, Debug)]
pub enum SetupProgress {
    StepStarted { index: usize },
    OutputLine { line: String },
    StepDone { index: usize },
}

/// Outcome of a completed host setup run.
#[derive(Clone, Debug)]
pub struct SetupSuccess {
    pub host_entry: HostEntry,
    pub daemon_version: String,
    pub transport_label: String,
    pub rex_untouched: bool,
}

/// Failure report from inspection or execution.
#[derive(Clone, Debug)]
pub struct SetupFailure {
    pub title: String,
    pub detail: String,
    pub output: String,
    pub is_cant: bool,
    /// True once at least one mutating step has already been started/run on the host.
    pub changed_host: bool,
    /// True when pre-flight `sudo -v` rejected the entered password before step 1 ran.
    pub sudo_rejected: bool,
    /// Titles of steps that completed before the failure (shown when failing partway through).
    pub completed_steps: Vec<String>,
}

/// Pure planner: turns a read-only [`HostProbe`] + [`SetupRequest`] into the
/// exact minimal idempotent list of steps needed to bring the host online.
pub fn plan_setup(probe: &HostProbe, req: &SetupRequest) -> Result<Vec<SetupStep>, CantReason> {
    if probe.os != "Linux" {
        return Err(CantReason {
            title: format!("{} hosts are not supported yet", probe.os),
            detail: "Olo Agent Factory's host daemon (olo-factoryd) runs on Linux with systemd. Choose a Linux host over SSH or run on a Linux machine.".into(),
        });
    }
    let release_arch = match probe.arch.as_str() {
        "x86_64" | "amd64" => "x86_64",
        "aarch64" | "arm64" => "aarch64",
        other => {
            return Err(CantReason { title: format!("Unsupported CPU architecture ({other})"), detail: "Automatic host setup currently supports Linux x86_64 and aarch64.".into() });
        }
    };
    if !probe.has_systemd {
        return Err(CantReason {
            title: "systemd is required on the target host".into(),
            detail: "No systemctl was found on this host, so olo-factoryd cannot be installed as a persistent service automatically.".into(),
        });
    }

    let mut steps = Vec::new();
    let target_user = match req.mode {
        SetupMode::DedicatedUser => DEFAULT_HOST_USER.to_owned(),
        SetupMode::LoginUser => probe.login_user.clone(),
    };
    let target_home = match req.mode {
        SetupMode::DedicatedUser => format!("/home/{DEFAULT_HOST_USER}"),
        SetupMode::LoginUser => probe.login_home.clone(),
    };

    // 1. Dedicated Linux user & idempotent SSH key authorization.
    if req.mode == SetupMode::DedicatedUser {
        let need_user = !probe.dedicated_user_exists;
        let need_key = probe.authenticated_pubkey.is_some() && !probe.dedicated_key_authorized;
        if need_user || need_key || req.allow_dedicated_sudo {
            let action =
                StepAction::CreateDedicatedUser { user: DEFAULT_HOST_USER.to_owned(), pubkey: if need_key { probe.authenticated_pubkey.clone() } else { None }, allow_sudo: req.allow_dedicated_sudo };
            steps.push(SetupStep {
                id: "dedicated-user",
                title: if need_user { format!("Create isolated {DEFAULT_HOST_USER} user and authorize SSH key") } else { format!("Authorize your SSH key on {DEFAULT_HOST_USER}") },
                detail: "Creates a dedicated account for Agent Factory so your own Linux user and Olo\u{00a0}Rex stay untouched.".into(),
                needs_root: true,
                preview_cmd: render_step_script(&action, probe.is_local, true),
                action,
            });
        }
    }

    // 2. Install `olo-factoryd` + `of` symlink at `/usr/local/bin/`.
    let need_binary = probe.factoryd_installed_path.as_deref() != Some(INSTALL_BIN_PATH) || !probe.of_installed;
    if need_binary {
        if let Some(local_path) = &probe.local_binary_path {
            let sha = file_sha256_hex(local_path).unwrap_or_default();
            let staging_path = if probe.is_local { String::new() } else { format!("/var/tmp/olo-factoryd-upload-{}", olo_factory_proto::now_ms()) };
            let action = StepAction::InstallBinaryFromLocal { local_path: local_path.clone(), sha256_hex: sha, staging_path };
            steps.push(SetupStep {
                id: "install-binary",
                title: "Install olo-factoryd and the \u{201c}of\u{201d} command".into(),
                detail: if probe.is_local {
                    "Copies the matching olo-factoryd binary to /usr/local/bin and links /usr/local/bin/of.".into()
                } else {
                    "Uploads this computer’s matching olo-factoryd binary, verifies its SHA-256 checksum, installs /usr/local/bin/olo-factoryd, and links /usr/local/bin/of.".into()
                },
                needs_root: true,
                preview_cmd: render_step_script(&action, probe.is_local, true),
                action,
            });
        } else {
            let Some(fetcher) = probe.fetcher else {
                return Err(CantReason {
                    title: "Cannot download olo-factoryd on this host".into(),
                    detail: "Neither curl nor wget was found on the target host, and no matching-architecture local olo-factoryd binary is available to upload.".into(),
                });
            };
            let action = StepAction::InstallBinaryFromRelease { arch: release_arch.to_owned(), fetcher };
            steps.push(SetupStep {
                id: "install-binary",
                title: "Download and install olo-factoryd and the \u{201c}of\u{201d} command".into(),
                detail: "Downloads the release binary and SHA-256 file into a temporary directory, verifies the checksum, installs /usr/local/bin/olo-factoryd, and links /usr/local/bin/of.".into(),
                needs_root: true,
                preview_cmd: render_step_script(&action, probe.is_local, true),
                action,
            });
        }
    }

    // 3. Configure non-wildcard QUIC bind wrapper for remote SSH hosts.
    if !probe.is_local
        && let Some(bind_ip) = &probe.detected_server_ip
        && !bind_ip.is_empty()
        && bind_ip != "127.0.0.1"
        && bind_ip != "::1"
        && !probe.quic_wrapper_ready
    {
        let needs_root = req.mode == SetupMode::DedicatedUser;
        let action = StepAction::InstallQuicWrapper { target_user: target_user.clone(), target_home: target_home.clone(), bind_ip: bind_ip.clone(), needs_root };
        steps.push(SetupStep {
            id: "quic-wrapper",
            title: format!("Configure CNSA 2.0 QUIC wrapper on {bind_ip}"),
            detail: format!("Writes {target_home}/.local/bin/olo-factoryd setting OLO_FACTORY_QUIC_BIND=\"{bind_ip}:0\" (never 0.0.0.0) and execing {INSTALL_BIN_PATH}."),
            needs_root,
            preview_cmd: render_step_script(&action, probe.is_local, true),
            action,
        });
    }

    // 4. Systemd unit + linger + start.
    match req.mode {
        SetupMode::DedicatedUser => {
            if !probe.service_active || !probe.service_enabled {
                let action = StepAction::InstallDedicatedService { user: target_user.clone() };
                steps.push(SetupStep {
                    id: "systemd-system",
                    title: "Install and start olo-factoryd.service".into(),
                    detail: "Installs the systemd service (KillMode=process, SIGURG hot-upgrade) and starts it now.".into(),
                    needs_root: true,
                    preview_cmd: render_step_script(&action, probe.is_local, true),
                    action,
                });
            }
        }
        SetupMode::LoginUser => {
            if !probe.linger_enabled {
                let action = StepAction::EnableUserLinger { user: target_user.clone() };
                steps.push(SetupStep {
                    id: "enable-linger",
                    title: format!("Enable systemd lingering for {target_user}"),
                    detail: "Keeps your olo-factoryd user daemon and agent trees running across SSH disconnects and reboots.".into(),
                    needs_root: true,
                    preview_cmd: render_step_script(&action, probe.is_local, true),
                    action,
                });
            }
            if !probe.service_active || !probe.service_enabled {
                let action = StepAction::InstallLoginUserService { target_home: target_home.clone() };
                steps.push(SetupStep {
                    id: "systemd-user",
                    title: format!("Install and start user olo-factoryd.service for {target_user}"),
                    detail: format!("Writes {target_home}/.config/systemd/user/olo-factoryd.service alongside (never touching) Olo\u{00a0}Rex."),
                    needs_root: false,
                    preview_cmd: render_step_script(&action, probe.is_local, true),
                    action,
                });
            }
        }
    }

    // 5. Verify daemon health if any setup steps ran or daemon isn't healthy yet.
    if !steps.is_empty() || !probe.daemon_healthy {
        let as_dedicated = req.mode == SetupMode::DedicatedUser;
        let action = StepAction::VerifyDaemon { target_user, as_dedicated };
        steps.push(SetupStep {
            id: "verify-daemon",
            title: "Verify olo-factoryd is healthy".into(),
            detail: "Checks that the daemon socket responds to \u{201c}of status --json\u{201d} and is ready to accept connections.".into(),
            needs_root: as_dedicated,
            preview_cmd: render_step_script(&action, probe.is_local, true),
            action,
        });
    }

    // Check sudo requirement only if at least one step actually needs root.
    if steps.iter().any(|s| s.needs_root) && !probe.is_root && !probe.has_sudo {
        return Err(CantReason {
            title: format!("{} does not have sudo on this host", probe.login_user),
            detail: "Automatic setup requires a user with sudo access (or root). Connect as a user in the sudo or wheel group.".into(),
        });
    }

    Ok(steps)
}

/// Locate a local matching-architecture `olo-factoryd` binary if one is available on this client.
pub fn find_local_factoryd_binary(target_arch: &str) -> Option<PathBuf> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let local_arch = std::env::consts::ARCH;
    fn norm(a: &str) -> &str {
        match a {
            "amd64" => "x86_64",
            "arm64" => "aarch64",
            other => other,
        }
    }
    if norm(local_arch) != norm(target_arch) {
        return None;
    }
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join("olo-factoryd"));
    }
    candidates.push(PathBuf::from(INSTALL_BIN_PATH));
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        candidates.push(PathBuf::from(&home).join(".local/bin/olo-factoryd-bin"));
    }
    candidates.into_iter().find(|cand| cand.is_file() && is_elf_binary(cand))
}

fn is_elf_binary(path: &Path) -> bool {
    let Ok(mut f) = std::fs::File::open(path) else { return false };
    let mut magic = [0u8; 4];
    std::io::Read::read_exact(&mut f, &mut magic).is_ok() && magic == *b"\x7fELF"
}

fn file_sha256_hex(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let mut h = Sha256::new();
    h.update(&bytes);
    let digest = h.finalize();
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
}

enum Runner {
    Local,
    Remote { rt: tokio::runtime::Runtime, ssh: russh::client::Handle<SshClientHandler> },
}

impl Runner {
    fn exec(&self, cmd: &str, stdin_bytes: Option<&[u8]>, timeout: Duration, mut on_line: impl FnMut(&str)) -> Result<ExecOutput, String> {
        match self {
            Runner::Local => exec_local(cmd, stdin_bytes, on_line),
            Runner::Remote { rt, ssh } => rt.block_on(ssh_exec(ssh, cmd, stdin_bytes, timeout, &mut on_line)),
        }
    }

    fn verify_sudo_password(&self, probe: &HostProbe, sudo_password: Option<&str>) -> Result<(), SetupFailure> {
        if probe.is_root || probe.passwordless_sudo {
            return Ok(());
        }
        let Some(pw) = sudo_password else {
            return Err(SetupFailure {
                title: "Sudo Password Required".into(),
                detail: "Enter your sudo password to continue.".into(),
                output: String::new(),
                is_cant: false,
                changed_host: false,
                sudo_rejected: true,
                completed_steps: Vec::new(),
            });
        };
        let stdin = Zeroizing::new(format!("{pw}\n"));
        let out = self.exec("sudo -k -S -p '' -v", Some(stdin.as_bytes()), Duration::from_secs(15), |_| {}).map_err(|e| SetupFailure {
            title: "Couldn’t Verify Sudo Password".into(),
            detail: "Failed to run sudo validation on the host. Nothing was changed.".into(),
            output: e,
            is_cant: false,
            changed_host: false,
            sudo_rejected: false,
            completed_steps: Vec::new(),
        })?;
        if out.exit_code != 0 {
            return Err(SetupFailure {
                title: "Sudo Password Rejected".into(),
                detail: "sudo rejected the password. Check your sudo password and try again.".into(),
                output: out.stderr.trim().to_owned(),
                is_cant: false,
                changed_host: false,
                sudo_rejected: true,
                completed_steps: Vec::new(),
            });
        }
        Ok(())
    }

    fn exec_as_root(&self, probe: &HostProbe, cmd: &str, sudo_password: Option<&str>, timeout: Duration, on_line: impl FnMut(&str)) -> Result<ExecOutput, String> {
        if probe.is_root {
            return self.exec(cmd, None, timeout, on_line);
        }
        let wrapped = format!("sh -c '{}'", sh_escape(cmd));
        if probe.passwordless_sudo {
            self.exec(&format!("sudo -n {wrapped}"), None, timeout, on_line)
        } else if let Some(pw) = sudo_password {
            let stdin = Zeroizing::new(format!("{pw}\n"));
            let out = self.exec(&format!("sudo -S -p '' {wrapped}"), Some(stdin.as_bytes()), timeout, on_line)?;
            if out.exit_code != 0 && (out.stderr.contains("Sorry, try again") || out.stderr.contains("incorrect password") || out.stderr.contains("authentication failure")) {
                return Err("sudo rejected the password. Check your sudo password and try again.".into());
            }
            Ok(out)
        } else {
            Err("sudo requires a password on this host".into())
        }
    }
}

fn exec_local(cmd: &str, stdin_bytes: Option<&[u8]>, mut on_line: impl FnMut(&str)) -> Result<ExecOutput, String> {
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .stdin(if stdin_bytes.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn sh: {e}"))?;

    if let Some(bytes) = stdin_bytes
        && let Some(mut stdin) = child.stdin.take()
    {
        stdin.write_all(bytes).map_err(|e| format!("write stdin: {e}"))?;
    }

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stderr_handle = std::thread::spawn(move || {
        let mut buf = String::new();
        if let Some(err) = stderr_pipe {
            let _ = std::io::Read::read_to_string(&mut BufReader::new(err), &mut buf);
        }
        buf
    });

    let mut stdout = String::new();
    if let Some(out) = stdout_pipe {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            let t = line.trim();
            if !t.is_empty() {
                on_line(t);
            }
            stdout.push_str(&line);
            stdout.push('\n');
        }
    }

    let status = child.wait().map_err(|e| format!("wait sh: {e}"))?;
    let stderr = stderr_handle.join().unwrap_or_default();
    for line in stderr.lines() {
        let t = line.trim();
        if !t.is_empty() {
            on_line(t);
        }
    }
    Ok(ExecOutput { exit_code: status.code().unwrap_or(1) as u32, stdout, stderr })
}

/// Probe script executed read-only on the target host (changes NOTHING).
fn probe_script(mode: SetupMode, auth_pubkey_blob: Option<&str>) -> String {
    let mode_tag = match mode {
        SetupMode::DedicatedUser => "dedicated",
        SetupMode::LoginUser => "login",
    };
    let key_blob_escaped = sh_escape(auth_pubkey_blob.unwrap_or(""));
    format!(
        r#"
echo "OS=$(uname -s 2>/dev/null || true)"
echo "ARCH=$(uname -m 2>/dev/null || true)"
if [ -r /etc/os-release ]; then
  DISTRO=$(sed -n 's/^PRETTY_NAME=//p' /etc/os-release | head -n1 | tr -d '"')
else
  DISTRO=""
fi
echo "DISTRO=$DISTRO"
echo "SYSTEMD=$(command -v systemctl >/dev/null 2>&1 && echo 1 || echo 0)"
echo "USER=$(id -un 2>/dev/null || true)"
echo "HOME=$HOME"
echo "UID=$(id -u 2>/dev/null || echo 1000)"
echo "HAS_SUDO=$(command -v sudo >/dev/null 2>&1 && echo 1 || echo 0)"
echo "NOPASS_SUDO=$(sudo -n true >/dev/null 2>&1 && echo 1 || echo 0)"
echo "SSH_SERVER_IP=$(printf '%s' "${{SSH_CONNECTION:-}}" | awk '{{print $3}}')"
if command -v curl >/dev/null 2>&1; then
  echo "FETCHER=curl"
elif command -v wget >/dev/null 2>&1; then
  echo "FETCHER=wget"
else
  echo "FETCHER="
fi
if [ -x "{INSTALL_BIN_PATH}" ]; then
  echo "FACTORYD_PATH={INSTALL_BIN_PATH}"
  echo "FACTORYD_VER=$("{INSTALL_BIN_PATH}" --version 2>/dev/null | head -n1 || true)"
elif command -v olo-factoryd >/dev/null 2>&1; then
  FP=$(command -v olo-factoryd)
  echo "FACTORYD_PATH=$FP"
  echo "FACTORYD_VER=$("$FP" --version 2>/dev/null | head -n1 || true)"
else
  echo "FACTORYD_PATH="
  echo "FACTORYD_VER="
fi
echo "OF_INSTALLED=$([ -x "{INSTALL_CLI_PATH}" ] && echo 1 || echo 0)"
echo "DEDICATED_EXISTS=$(id -u {DEFAULT_HOST_USER} >/dev/null 2>&1 && echo 1 || echo 0)"
BLOB='{key_blob_escaped}'
if [ -n "$BLOB" ] && [ -r "/home/{DEFAULT_HOST_USER}/.ssh/authorized_keys" ] && grep -Fq "$BLOB" "/home/{DEFAULT_HOST_USER}/.ssh/authorized_keys" 2>/dev/null; then
  echo "DEDICATED_KEY=1"
else
  echo "DEDICATED_KEY=0"
fi
if [ "{mode_tag}" = "dedicated" ]; then
  WRAP="/home/{DEFAULT_HOST_USER}/.local/bin/olo-factoryd"
  SVC_ACT=$(systemctl is-active olo-factoryd.service >/dev/null 2>&1 && echo 1 || echo 0)
  SVC_EN=$(systemctl is-enabled olo-factoryd.service >/dev/null 2>&1 && echo 1 || echo 0)
  HEALTH=$(sudo -n -u {DEFAULT_HOST_USER} -H "{INSTALL_CLI_PATH}" status --json >/dev/null 2>&1 && echo 1 || echo 0)
else
  WRAP="$HOME/.local/bin/olo-factoryd"
  export XDG_RUNTIME_DIR="${{XDG_RUNTIME_DIR:-/run/user/$(id -u)}}"
  SVC_ACT=$(systemctl --user is-active olo-factoryd.service >/dev/null 2>&1 && echo 1 || echo 0)
  SVC_EN=$(systemctl --user is-enabled olo-factoryd.service >/dev/null 2>&1 && echo 1 || echo 0)
  HEALTH=$("{INSTALL_CLI_PATH}" status --json >/dev/null 2>&1 && echo 1 || echo 0)
fi
echo "QUIC_WRAP=$([ -x "$WRAP" ] && grep -q 'OLO_FACTORY_QUIC_BIND' "$WRAP" 2>/dev/null && echo 1 || echo 0)"
echo "SVC_ACTIVE=$SVC_ACT"
echo "SVC_ENABLED=$SVC_EN"
echo "DAEMON_HEALTHY=$HEALTH"
LINGER=$(loginctl show-user "$(id -un)" -p Linger --value 2>/dev/null || echo no)
echo "LINGER=$([ "$LINGER" = "yes" ] && echo 1 || echo 0)"
export XDG_RUNTIME_DIR="${{XDG_RUNTIME_DIR:-/run/user/$(id -u)}}"
REX_U=$(systemctl --user is-active rex.service olo-pool.service >/dev/null 2>&1 && echo 1 || echo 0)
REX_S=$(systemctl is-active rex-login-server.service >/dev/null 2>&1 && echo 1 || echo 0)
echo "REX=$([ "$REX_U" = "1" ] || [ "$REX_S" = "1" ] && echo 1 || echo 0)"
CLIS=""
for c in claude codex agy pi jato op; do
  if command -v "$c" >/dev/null 2>&1 || [ -x "$HOME/.local/bin/$c" ] || [ -x "$HOME/.cargo/bin/$c" ]; then
    CLIS="$CLIS $c"
  fi
done
echo "CLIS=$CLIS"
if [ -r "{SYSTEM_RECEIPT_PATH}" ]; then
  echo "SYS_RECEIPT_B64=$(base64 -w0 "{SYSTEM_RECEIPT_PATH}" 2>/dev/null || base64 "{SYSTEM_RECEIPT_PATH}" | tr -d '\n')"
else
  echo "SYS_RECEIPT_B64="
fi
if [ -r "$HOME/.local/state/olo-factory/provision-receipt.json" ]; then
  echo "USR_RECEIPT_B64=$(base64 -w0 "$HOME/.local/state/olo-factory/provision-receipt.json" 2>/dev/null || base64 "$HOME/.local/state/olo-factory/provision-receipt.json" | tr -d '\n')"
else
  echo "USR_RECEIPT_B64="
fi
"#
    )
}

fn extract_key_blob(openssh_pubkey: Option<&str>) -> Option<String> {
    let line = openssh_pubkey?;
    let mut parts = line.split_whitespace();
    let kind = parts.next()?;
    let blob = parts.next()?;
    Some(format!("{kind} {blob}"))
}

fn decode_single_receipt(b64: &str) -> Option<ProvisionReceipt> {
    if b64.is_empty() {
        return None;
    }
    base64::engine::general_purpose::STANDARD.decode(b64.as_bytes()).ok().and_then(|bytes| serde_json::from_slice::<ProvisionReceipt>(&bytes).ok())
}

/// Decode both system (`/etc/olo-agent-factory/provision-receipt.json`) and user
/// (`~/.local/state/olo-factory/provision-receipt.json`) receipts and OR-merge their
/// creation flags so switching between dedicated and login-user modes never hides
/// what Agent Factory originally created.
pub fn decode_and_merge_receipts(sys_b64: &str, usr_b64: &str) -> Option<ProvisionReceipt> {
    let sys = decode_single_receipt(sys_b64);
    let usr = decode_single_receipt(usr_b64);
    match (sys, usr) {
        (None, None) => None,
        (Some(r), None) | (None, Some(r)) => Some(r),
        (Some(a), Some(b)) => Some(ProvisionReceipt {
            mode: if !a.mode.is_empty() { a.mode } else { b.mode },
            target_user: if !a.target_user.is_empty() { a.target_user } else { b.target_user },
            created_dedicated_user: a.created_dedicated_user || b.created_dedicated_user,
            installed_sudoers: a.installed_sudoers || b.installed_sudoers,
            enabled_linger: a.enabled_linger || b.enabled_linger,
            installed_usr_local_bin: a.installed_usr_local_bin || b.installed_usr_local_bin,
            installed_quic_wrapper: a.installed_quic_wrapper || b.installed_quic_wrapper,
            installed_system_unit: a.installed_system_unit || b.installed_system_unit,
            installed_user_unit: a.installed_user_unit || b.installed_user_unit,
        }),
    }
}

/// Parse key=value lines returned by [`probe_script`] into a [`HostProbe`].
pub fn parse_probe_output(stdout: &str, is_local: bool, authenticated_pubkey: Option<String>) -> HostProbe {
    let mut kv = std::collections::HashMap::<String, String>::new();
    for line in stdout.lines() {
        if let Some((k, v)) = line.split_once('=') {
            kv.insert(k.trim().to_owned(), v.trim().to_owned());
        }
    }
    let get = |k: &str| kv.get(k).cloned().unwrap_or_default();
    let flag = |k: &str| get(k) == "1";

    let arch = get("ARCH");
    let uid = get("UID").parse::<u32>().unwrap_or(1000);
    let fetcher = match get("FETCHER").as_str() {
        "curl" => Some(Fetcher::Curl),
        "wget" => Some(Fetcher::Wget),
        _ => None,
    };
    let detected_server_ip = {
        let s = get("SSH_SERVER_IP");
        if s.is_empty() { None } else { Some(s) }
    };
    let factoryd_installed_path = {
        let s = get("FACTORYD_PATH");
        if s.is_empty() { None } else { Some(s) }
    };
    let factoryd_version = {
        let s = get("FACTORYD_VER");
        if s.is_empty() { None } else { Some(s) }
    };
    let installed_clis = get("CLIS").split_whitespace().map(str::to_owned).collect();
    let local_binary_path = find_local_factoryd_binary(&arch);
    let existing_receipt = decode_and_merge_receipts(&get("SYS_RECEIPT_B64"), &get("USR_RECEIPT_B64")).or_else(|| decode_single_receipt(&get("RECEIPT_B64")));

    HostProbe {
        is_local,
        os: get("OS"),
        arch,
        distro: get("DISTRO"),
        has_systemd: flag("SYSTEMD"),
        login_user: get("USER"),
        login_home: get("HOME"),
        login_uid: uid,
        is_root: uid == 0,
        has_sudo: flag("HAS_SUDO"),
        passwordless_sudo: flag("NOPASS_SUDO"),
        detected_server_ip,
        fetcher,
        factoryd_installed_path,
        factoryd_version,
        of_installed: flag("OF_INSTALLED"),
        dedicated_user_exists: flag("DEDICATED_EXISTS"),
        dedicated_key_authorized: flag("DEDICATED_KEY"),
        quic_wrapper_ready: flag("QUIC_WRAP"),
        linger_enabled: flag("LINGER"),
        service_active: flag("SVC_ACTIVE"),
        service_enabled: flag("SVC_ENABLED"),
        daemon_healthy: flag("DAEMON_HEALTHY"),
        rex_detected: flag("REX"),
        installed_clis,
        authenticated_pubkey,
        local_binary_path,
        existing_receipt,
    }
}

/// Step 1 of the wizard: read-only host inspection + setup plan generation.
pub fn inspect_host(req: &SetupRequest, key_passphrase: Option<&str>) -> Result<(HostProbe, Vec<SetupStep>), SetupFailure> {
    let (runner, auth_pubkey) = connect_runner(&req.target, key_passphrase)?;
    let blob = extract_key_blob(auth_pubkey.as_deref());
    let script = probe_script(req.mode, blob.as_deref());
    let out = runner.exec(&script, None, Duration::from_secs(20), |_| {}).map_err(|e| SetupFailure {
        title: format!("Couldn’t Inspect {}", req.target.display_host()),
        detail: format!("Connected to the host, but reading system information failed. Nothing on {} was changed.", req.target.display_host()),
        output: e,
        is_cant: false,
        changed_host: false,
        sudo_rejected: false,
        completed_steps: Vec::new(),
    })?;
    let probe = parse_probe_output(&out.stdout, req.target.is_local(), auth_pubkey);
    let steps = plan_setup(&probe, req).map_err(|cant| SetupFailure {
        title: cant.title,
        detail: cant.detail,
        output: String::new(),
        is_cant: true,
        changed_host: false,
        sudo_rejected: false,
        completed_steps: Vec::new(),
    })?;
    Ok((probe, steps))
}

/// Merge any pre-existing provisioning receipt with the current setup plan using
/// OR semantics so retrying a partial run or re-adding an already-provisioned host
/// never forgets that Agent Factory originally created `olo-agent-factory` or enabled linger.
pub fn merge_provision_receipt(existing: Option<&ProvisionReceipt>, probe: &HostProbe, req: &SetupRequest, steps: &[SetupStep]) -> ProvisionReceipt {
    let prev = existing.cloned().unwrap_or(ProvisionReceipt {
        mode: String::new(),
        target_user: String::new(),
        created_dedicated_user: false,
        installed_sudoers: false,
        enabled_linger: false,
        installed_usr_local_bin: false,
        installed_quic_wrapper: false,
        installed_system_unit: false,
        installed_user_unit: false,
    });
    let has = |id: &str| steps.iter().any(|s| s.id == id);
    ProvisionReceipt {
        mode: match req.mode {
            SetupMode::DedicatedUser => "dedicated".into(),
            SetupMode::LoginUser => "login_user".into(),
        },
        target_user: match req.mode {
            SetupMode::DedicatedUser => DEFAULT_HOST_USER.into(),
            SetupMode::LoginUser => probe.login_user.clone(),
        },
        created_dedicated_user: prev.created_dedicated_user || (req.mode == SetupMode::DedicatedUser && !probe.dedicated_user_exists && has("dedicated-user")),
        installed_sudoers: prev.installed_sudoers || (req.mode == SetupMode::DedicatedUser && req.allow_dedicated_sudo && has("dedicated-user")),
        enabled_linger: prev.enabled_linger || (req.mode == SetupMode::LoginUser && !probe.linger_enabled && has("enable-linger")),
        installed_usr_local_bin: prev.installed_usr_local_bin || has("install-binary"),
        installed_quic_wrapper: prev.installed_quic_wrapper || has("quic-wrapper"),
        installed_system_unit: prev.installed_system_unit || has("systemd-system"),
        installed_user_unit: prev.installed_user_unit || has("systemd-user"),
    }
}

/// Step 2 of the wizard: execute each planned step sequentially, streaming live output
/// and verifying the live connection at the end.
pub fn execute_setup(
    req: &SetupRequest,
    probe: &HostProbe,
    steps: &[SetupStep],
    key_passphrase: Option<&str>,
    sudo_password: Option<Zeroizing<String>>,
    stop_flag: Arc<AtomicBool>,
    on_progress: impl Fn(SetupProgress),
) -> Result<SetupSuccess, SetupFailure> {
    let (runner, _) = connect_runner(&req.target, key_passphrase)?;
    let total = steps.len();
    let pw_ref = sudo_password.as_deref().map(String::as_str);

    // Pre-validate sudo password before step 1 runs so a wrong password returns cleanly
    // to Confirm with an inline error and zero host changes.
    if probe.needs_sudo_password(steps) {
        runner.verify_sudo_password(probe, pw_ref)?;
    }

    // Check for an early stop BEFORE writing the receipt so stopping before Step 1
    // leaves the host completely untouched (`changed_host: false`).
    if !steps.is_empty() && stop_flag.load(Ordering::SeqCst) {
        return Err(SetupFailure {
            title: "Setup Stopped".into(),
            detail: format!("Stopped before step 1 of {} ({}). Nothing on the host was changed.", total, steps[0].title),
            output: String::new(),
            is_cant: false,
            changed_host: false,
            sudo_rejected: false,
            completed_steps: Vec::new(),
        });
    }

    // Write the merged receipt BEFORE step 1 (skipping completely when the plan is empty,
    // e.g. "Already Set Up -> Save & Connect") so even a run that fails partway preserves
    // `created_dedicated_user` / `enabled_linger` for later retries or deprovisioning.
    let mode_tag = match req.mode {
        SetupMode::DedicatedUser => "dedicated".to_owned(),
        SetupMode::LoginUser => "login_user".to_owned(),
    };
    if !steps.is_empty() {
        let receipt = merge_provision_receipt(probe.existing_receipt.as_ref(), probe, req, steps);
        if let Err(warn) = write_provision_receipt(&runner, probe, req.mode, &receipt, pw_ref) {
            on_progress(SetupProgress::OutputLine { line: format!("Note: could not record provisioning receipt ({warn})") });
        }
    }

    let mut completed = Vec::new();

    for (idx, step) in steps.iter().enumerate() {
        if stop_flag.load(Ordering::SeqCst) {
            return Err(SetupFailure {
                title: "Setup Stopped".into(),
                detail: format!("Stopped before step {} of {} ({}). No further changes were made.", idx + 1, total, step.title),
                output: String::new(),
                is_cant: false,
                changed_host: !completed.is_empty(),
                sudo_rejected: false,
                completed_steps: completed,
            });
        }
        on_progress(SetupProgress::StepStarted { index: idx });
        let emit = |line: &str| {
            on_progress(SetupProgress::OutputLine { line: line.to_owned() });
        };

        run_step(&runner, probe, &step.action, pw_ref, emit).map_err(|(reason, output)| {
            let detail = if completed.is_empty() {
                format!("{reason} Click Try Again to re-inspect the host and retry.")
            } else {
                let n = completed.len();
                let s = if n == 1 { "" } else { "s" };
                format!("{reason} {n} earlier step{s} completed — click Try Again to re-inspect the host and resume from what remains.")
            };
            SetupFailure { title: format!("Step {} Failed: {}", idx + 1, step.title), detail, output, is_cant: false, changed_host: true, sudo_rejected: false, completed_steps: completed.clone() }
        })?;
        completed.push(step.title.clone());
        on_progress(SetupProgress::StepDone { index: idx });
    }

    // Build final HostEntry pointing at the provisioned target account!
    let (final_address, admin_address) = match &req.target {
        SetupTarget::Local => ("local".to_owned(), None),
        SetupTarget::Remote { address, .. } => {
            let (login_user, host, port) = parse_ssh_address(address);
            let connect_user = match req.mode {
                SetupMode::DedicatedUser => DEFAULT_HOST_USER.to_owned(),
                SetupMode::LoginUser => login_user.clone(),
            };
            let final_addr = if port == 22 { format!("{connect_user}@{host}") } else { format!("{connect_user}@{host}:{port}") };
            let admin_addr = if port == 22 { format!("{login_user}@{host}") } else { format!("{login_user}@{host}:{port}") };
            (final_addr, Some(admin_addr))
        }
    };
    let ssh_auth = match &req.target {
        SetupTarget::Local => SshAuth::Auto,
        SetupTarget::Remote { auth, .. } => auth.clone(),
    };
    let legacy_op = match &ssh_auth {
        SshAuth::OpRef { reference } => Some(reference.clone()),
        _ => None,
    };
    let label = if req.label.trim().is_empty() { default_host_label(&final_address) } else { req.label.trim().to_owned() };
    let host_entry = HostEntry {
        id: if req.target.is_local() { "local".into() } else { format!("host-{}", olo_factory_proto::now_ms()) },
        label,
        address: final_address,
        ssh_key_op_ref: legacy_op,
        ssh_auth,
        socket_path: None,
        admin_address,
        setup_mode: Some(mode_tag),
    };

    // Final end-to-end connection verification (Local socket, CNSA 2.0 QUIC, or SSH Tunnel fallback).
    let (conn, hello) = FactoryConn::connect(&host_entry, &req.user).map_err(|e| SetupFailure {
        title: "Daemon Started, but Connecting Failed".into(),
        detail: "Agent Factory installed and started olo-factoryd, but the client could not complete the final handshake.".into(),
        output: e,
        is_cant: false,
        changed_host: true,
        sudo_rejected: false,
        completed_steps: completed,
    })?;
    let daemon_version = match hello {
        olo_factory_proto::ResponseData::Hello { status, .. } => status.version,
        _ => env!("CARGO_PKG_VERSION").to_owned(),
    };

    Ok(SetupSuccess { host_entry, daemon_version, transport_label: conn.transport_label().to_owned(), rex_untouched: probe.rex_detected })
}

fn connect_runner(target: &SetupTarget, key_passphrase: Option<&str>) -> Result<(Runner, Option<String>), SetupFailure> {
    match target {
        SetupTarget::Local => Ok((Runner::Local, None)),
        SetupTarget::Remote { address, auth } => {
            let (user, host, port) = parse_ssh_address(address);
            if host.is_empty() {
                return Err(SetupFailure {
                    title: "Missing SSH Host".into(),
                    detail: "Enter an SSH address such as user@host or user@15.204.241.82.".into(),
                    output: String::new(),
                    is_cant: false,
                    changed_host: false,
                    sudo_rejected: false,
                    completed_steps: Vec::new(),
                });
            }
            let rt = tokio::runtime::Builder::new_multi_thread().enable_all().worker_threads(2).build().map_err(|e| SetupFailure {
                title: "Internal Runtime Error".into(),
                detail: "Could not start background SSH runtime.".into(),
                output: e.to_string(),
                is_cant: false,
                changed_host: false,
                sudo_rejected: false,
                completed_steps: Vec::new(),
            })?;
            let (ssh, info) = rt.block_on(connect_and_auth_ssh(&user, &host, port, auth, key_passphrase)).map_err(|e| SetupFailure {
                title: format!("Couldn’t Sign In to {user}@{host}"),
                detail: format!("Verify the SSH address and that your SSH key (agent, op://, or key file) is authorized for this user. Nothing on {host} was changed."),
                output: e,
                is_cant: false,
                changed_host: false,
                sudo_rejected: false,
                completed_steps: Vec::new(),
            })?;
            Ok((Runner::Remote { rt, ssh }, info.openssh_pubkey))
        }
    }
}

/// Exact SSH stdin upload command used by both Confirm preview and execution when
/// uploading a matching-architecture local `olo-factoryd` binary to a remote host.
pub fn remote_upload_script(staging_path: &str) -> String {
    let st = sh_escape(staging_path);
    format!("cat > '{st}' \\\n  && chmod 0755 '{st}'")
}

/// Single source of truth for EVERY setup command: generates both the exact
/// shell script executed on the target host (`preview == false`) and the exact
/// human-readable command preview displayed on the Confirm page (`preview == true`,
/// shortening only inline file payloads / raw SSH public key bytes).
/// Every line is wrapped cleanly at argument or operator boundaries (`\` + 2-space
/// indent) so continuations never soft-wrap into looking like new commands.
pub fn render_step_script(action: &StepAction, is_local: bool, preview: bool) -> String {
    match action {
        StepAction::CreateDedicatedUser { user, pubkey, allow_sudo } => {
            let u = sh_escape(user);
            let mut cmds = Vec::new();
            if !preview {
                cmds.push("set -eu".to_owned());
            }
            cmds.push(format!("id -u '{u}' >/dev/null 2>&1 \\\n  || useradd -m -s /bin/bash '{u}'"));
            cmds.push(format!("install -d -o '{u}' -g '{u}' -m 0755 \\\n  '/home/{u}/.local/bin'"));
            if let Some(pk) = pubkey {
                let blob = extract_key_blob(Some(pk)).unwrap_or_else(|| pk.clone());
                cmds.push(format!("install -d -o '{u}' -g '{u}' -m 0700 \\\n  '/home/{u}/.ssh'"));
                cmds.push(format!("touch '/home/{u}/.ssh/authorized_keys'"));
                if preview {
                    cmds.push(format!("grep -Fq \"<your SSH key>\" '/home/{u}/.ssh/authorized_keys' \\\n  || printf '%s\\n' \"<your SSH public key>\" \\\n  >> '/home/{u}/.ssh/authorized_keys'"));
                } else {
                    cmds.push(format!(
                        "grep -Fq '{blob}' '/home/{u}/.ssh/authorized_keys' \\\n  || printf '%s\\n' '{pk}' \\\n  >> '/home/{u}/.ssh/authorized_keys'",
                        blob = sh_escape(&blob),
                        pk = sh_escape(pk.trim()),
                    ));
                }
                cmds.push(format!("chown '{u}:{u}' \\\n  '/home/{u}/.ssh/authorized_keys' \\\n  && chmod 0600 '/home/{u}/.ssh/authorized_keys'"));
            }
            if *allow_sudo {
                let sudoers = format!("# Olo Agent Factory host account (agents drop privileges with PR_SET_NO_NEW_PRIVS by default)\n{user} ALL=(ALL) NOPASSWD: ALL\n");
                cmds.push("tmp=$(mktemp /var/tmp/olo-factory-sudoers.XXXXXX)".into());
                if preview {
                    cmds.push(format!("printf '%s\\n' '{u} ALL=(ALL) NOPASSWD: ALL' > \"$tmp\""));
                } else {
                    let b64 = base64::engine::general_purpose::STANDARD.encode(sudoers.as_bytes());
                    cmds.push("trap 'rm -f \"$tmp\"' EXIT".into());
                    cmds.push(format!("printf '%s' '{b64}' | base64 -d > \"$tmp\""));
                }
                cmds.push(format!("visudo -cf \"$tmp\" \\\n  && install -m 0440 \"$tmp\" '/etc/sudoers.d/{u}' \\\n  && rm -f \"$tmp\""));
            }
            cmds.join("\n")
        }
        StepAction::InstallBinaryFromLocal { local_path, sha256_hex, staging_path } => {
            if is_local {
                let src = sh_escape(&local_path.to_string_lossy());
                let mut cmds = Vec::new();
                if !preview {
                    cmds.push("set -eu".into());
                }
                cmds.push(format!("install -m 0755 '{src}' \\\n  '{INSTALL_BIN_PATH}.tmp' \\\n  && mv -f '{INSTALL_BIN_PATH}.tmp' \\\n  '{INSTALL_BIN_PATH}'"));
                cmds.push(format!("ln -sf '{INSTALL_BIN_PATH}' '{INSTALL_CLI_PATH}'"));
                cmds.push(format!("'{INSTALL_BIN_PATH}' --version"));
                cmds.join("\n")
            } else {
                let st = sh_escape(staging_path);
                let sha = sh_escape(sha256_hex);
                let mut cmds = Vec::new();
                if preview {
                    cmds.push(format!("# Upload {}", local_path.display()));
                    cmds.push(remote_upload_script(staging_path));
                } else {
                    cmds.push("set -eu".into());
                    cmds.push(format!("trap 'rm -f \"{st}\"' EXIT"));
                }
                cmds.push(format!("printf '%s  %s\\n' \\\n  '{sha}' \\\n  '{st}' | sha256sum -c -"));
                cmds.push(format!("install -m 0755 '{st}' \\\n  '{INSTALL_BIN_PATH}.tmp' \\\n  && mv -f '{INSTALL_BIN_PATH}.tmp' \\\n  '{INSTALL_BIN_PATH}'"));
                cmds.push(format!("ln -sf '{INSTALL_BIN_PATH}' '{INSTALL_CLI_PATH}'"));
                cmds.push(format!("'{INSTALL_BIN_PATH}' --version"));
                if preview {
                    cmds.push(format!("rm -f '{st}'"));
                }
                cmds.join("\n")
            }
        }
        StepAction::InstallBinaryFromRelease { arch, fetcher } => {
            let asset = format!("olo-factoryd-linux-{arch}");
            let mut cmds = Vec::new();
            if !preview {
                cmds.push("set -eu".into());
            }
            cmds.push("tmp=$(mktemp -d /var/tmp/olo-factory-dl.XXXXXX)".into());
            if !preview {
                cmds.push("trap 'rm -rf \"$tmp\"' EXIT".into());
            }
            cmds.push(format!("base='{RELEASE_DOWNLOAD_BASE}'"));
            match fetcher {
                Fetcher::Curl => {
                    cmds.push(format!("curl -fsSL -o \"$tmp/{asset}\" \\\n  \"$base/{asset}\""));
                    cmds.push(format!("curl -fsSL -o \"$tmp/{asset}.sha256\" \\\n  \"$base/{asset}.sha256\""));
                }
                Fetcher::Wget => {
                    cmds.push(format!("wget -qO \"$tmp/{asset}\" \\\n  \"$base/{asset}\""));
                    cmds.push(format!("wget -qO \"$tmp/{asset}.sha256\" \\\n  \"$base/{asset}.sha256\""));
                }
            }
            cmds.push(format!("(cd \"$tmp\" && sha256sum -c '{asset}.sha256')"));
            cmds.push(format!("install -m 0755 \"$tmp/{asset}\" \\\n  '{INSTALL_BIN_PATH}.tmp' \\\n  && mv -f '{INSTALL_BIN_PATH}.tmp' \\\n  '{INSTALL_BIN_PATH}'"));
            cmds.push(format!("ln -sf '{INSTALL_BIN_PATH}' '{INSTALL_CLI_PATH}'"));
            cmds.push(format!("'{INSTALL_BIN_PATH}' --version"));
            cmds.join("\n")
        }
        StepAction::InstallQuicWrapper { target_user, target_home, bind_ip, needs_root } => {
            let u = sh_escape(target_user);
            let dir = sh_escape(&format!("{target_home}/.local/bin"));
            let path = sh_escape(&format!("{target_home}/.local/bin/olo-factoryd"));
            let of_link = sh_escape(&format!("{target_home}/.local/bin/of"));
            let wrapper = format!("#!/bin/sh\nexport OLO_FACTORY_QUIC_BIND=\"{bind_ip}:0\"\nexec {INSTALL_BIN_PATH} \"$@\"\n");
            let b64 = base64::engine::general_purpose::STANDARD.encode(wrapper.as_bytes());
            let mut cmds = Vec::new();
            if !preview {
                cmds.push("set -eu".into());
            }
            if *needs_root {
                cmds.push(format!("install -d -o '{u}' -g '{u}' -m 0755 \\\n  '{dir}'"));
                cmds.push("tmp=$(mktemp /var/tmp/olo-factory-wrap.XXXXXX)".into());
                if preview {
                    cmds.push(format!("# write wrapper: OLO_FACTORY_QUIC_BIND=\"{bind_ip}:0\""));
                } else {
                    cmds.push("trap 'rm -f \"$tmp\"' EXIT".into());
                    cmds.push(format!("printf '%s' '{b64}' | base64 -d > \"$tmp\""));
                }
                cmds.push(format!("install -o '{u}' -g '{u}' -m 0755 \"$tmp\" \\\n  '{path}' \\\n  && rm -f \"$tmp\""));
                cmds.push(format!("ln -sf '{INSTALL_BIN_PATH}' '{of_link}' \\\n  && chown -h '{u}:{u}' '{of_link}'"));
            } else {
                cmds.push(format!("mkdir -p '{dir}'"));
                cmds.push("tmp=$(mktemp /var/tmp/olo-factory-wrap.XXXXXX)".into());
                if preview {
                    cmds.push(format!("# write wrapper: OLO_FACTORY_QUIC_BIND=\"{bind_ip}:0\""));
                } else {
                    cmds.push("trap 'rm -f \"$tmp\"' EXIT".into());
                    cmds.push(format!("printf '%s' '{b64}' | base64 -d > \"$tmp\""));
                }
                cmds.push(format!("install -m 0755 \"$tmp\" '{path}' \\\n  && rm -f \"$tmp\""));
                cmds.push(format!("ln -sf '{INSTALL_BIN_PATH}' '{of_link}'"));
            }
            cmds.join("\n")
        }
        StepAction::InstallDedicatedService { user } => {
            let unit = format!(
                "[Unit]\n\
                 Description=Olo Agent Factory Host Daemon ({user})\n\
                 After=network-online.target\n\
                 Wants=network-online.target\n\
                 \n\
                 [Service]\n\
                 Type=simple\n\
                 User={user}\n\
                 WorkingDirectory=/home/{user}\n\
                 Environment=HOME=/home/{user}\n\
                 Environment=USER={user}\n\
                 ExecStart={INSTALL_BIN_PATH} daemon\n\
                 ExecReload=/bin/kill -URG $MAINPID\n\
                 KillMode=process\n\
                 Restart=on-failure\n\
                 RestartSec=2\n\
                 \n\
                 [Install]\n\
                 WantedBy=multi-user.target\n"
            );
            let mut cmds = Vec::new();
            if !preview {
                cmds.push("set -eu".into());
            }
            cmds.push("tmp=$(mktemp /var/tmp/olo-factoryd-unit.XXXXXX)".into());
            if preview {
                cmds.push("# write systemd unit (17 lines)".into());
            } else {
                let b64 = base64::engine::general_purpose::STANDARD.encode(unit.as_bytes());
                cmds.push("trap 'rm -f \"$tmp\"' EXIT".into());
                cmds.push(format!("printf '%s' '{b64}' | base64 -d > \"$tmp\""));
            }
            cmds.push("install -m 0644 \"$tmp\" \\\n  /etc/systemd/system/olo-factoryd.service \\\n  && rm -f \"$tmp\"".into());
            cmds.push("systemctl daemon-reload \\\n  && systemctl enable --now olo-factoryd.service".into());
            cmds.push("systemctl is-active olo-factoryd.service".into());
            cmds.join("\n")
        }
        StepAction::EnableUserLinger { user } => {
            let u = sh_escape(user);
            if preview {
                format!("loginctl enable-linger '{u}'")
            } else {
                format!("set -eu\nloginctl enable-linger '{u}'\nuid=$(id -u '{u}')\nfor i in 1 2 3 4 5 6 7 8 9 10; do [ -S \"/run/user/$uid/bus\" ] && break; sleep 0.5; done")
            }
        }
        StepAction::InstallLoginUserService { target_home } => {
            let unit = format!(
                "[Unit]\n\
                 Description=Olo Agent Factory Host Daemon\n\
                 After=network-online.target\n\
                 \n\
                 [Service]\n\
                 Type=simple\n\
                 WorkingDirectory=%h\n\
                 ExecStart={INSTALL_BIN_PATH} daemon\n\
                 ExecReload=/bin/kill -URG $MAINPID\n\
                 KillMode=process\n\
                 Restart=on-failure\n\
                 RestartSec=2\n\
                 \n\
                 [Install]\n\
                 WantedBy=default.target\n"
            );
            let dir = sh_escape(&format!("{target_home}/.config/systemd/user"));
            let unit_path = sh_escape(&format!("{target_home}/.config/systemd/user/olo-factoryd.service"));
            let mut cmds = Vec::new();
            if !preview {
                cmds.push("set -eu".into());
            }
            cmds.push(format!("mkdir -p '{dir}'"));
            cmds.push("tmp=$(mktemp /var/tmp/olo-factoryd-user.XXXXXX)".into());
            if preview {
                cmds.push("# write user systemd unit (14 lines)".into());
            } else {
                let b64 = base64::engine::general_purpose::STANDARD.encode(unit.as_bytes());
                cmds.push("trap 'rm -f \"$tmp\"' EXIT".into());
                cmds.push(format!("printf '%s' '{b64}' | base64 -d > \"$tmp\""));
                cmds.push("export XDG_RUNTIME_DIR=\"${XDG_RUNTIME_DIR:-/run/user/$(id -u)}\"".into());
            }
            cmds.push(format!("install -m 0644 \"$tmp\" \\\n  '{unit_path}' \\\n  && rm -f \"$tmp\""));
            cmds.push("systemctl --user daemon-reload \\\n  && systemctl --user enable --now olo-factoryd.service".into());
            cmds.push("systemctl --user is-active olo-factoryd.service".into());
            cmds.join("\n")
        }
        StepAction::VerifyDaemon { target_user, as_dedicated } => {
            let u = sh_escape(target_user);
            if preview {
                if *as_dedicated { format!("sudo -u '{u}' -H '{INSTALL_CLI_PATH}' status --json") } else { format!("'{INSTALL_CLI_PATH}' status --json") }
            } else if *as_dedicated {
                format!("for i in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15; do if sudo -u '{u}' -H '{INSTALL_CLI_PATH}' status --json; then exit 0; fi; sleep 0.4; done; exit 1")
            } else {
                format!("for i in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15; do if '{INSTALL_CLI_PATH}' status --json; then exit 0; fi; sleep 0.4; done; exit 1")
            }
        }
    }
}

fn run_step(runner: &Runner, probe: &HostProbe, action: &StepAction, sudo_pw: Option<&str>, mut emit: impl FnMut(&str)) -> Result<(), (String, String)> {
    // When uploading a local binary to a remote host, stream bytes via the exact shared upload command
    // first, then execute the exact shared root-install script from `render_step_script`.
    if let StepAction::InstallBinaryFromLocal { local_path, staging_path, .. } = action
        && !probe.is_local
    {
        emit(&format!("Uploading {} over SSH…", local_path.display()));
        let bytes = std::fs::read(local_path).map_err(|e| ("Could not read local olo-factoryd binary.".into(), e.to_string()))?;
        let upload_cmd = remote_upload_script(staging_path);
        let up = runner.exec(&upload_cmd, Some(&bytes), Duration::from_secs(120), &mut emit).map_err(|e| ("Uploading binary over SSH failed.".into(), e))?;
        check_ok(up)?;
        emit("Verifying SHA-256 and installing to /usr/local/bin…");
    }

    let script = render_step_script(action, probe.is_local, false);
    let needs_root = matches!(
        action,
        StepAction::CreateDedicatedUser { .. }
            | StepAction::InstallBinaryFromLocal { .. }
            | StepAction::InstallBinaryFromRelease { .. }
            | StepAction::InstallDedicatedService { .. }
            | StepAction::EnableUserLinger { .. }
    ) || matches!(action, StepAction::InstallQuicWrapper { needs_root: true, .. } | StepAction::VerifyDaemon { as_dedicated: true, .. });
    let timeout = if matches!(action, StepAction::InstallBinaryFromRelease { .. }) { Duration::from_secs(180) } else { Duration::from_secs(30) };
    let out = if needs_root { runner.exec_as_root(probe, &script, sudo_pw, timeout, &mut emit) } else { runner.exec(&script, None, timeout, &mut emit) }
        .map_err(|e| ("Command execution failed.".into(), e))?;
    check_ok(out)
}

fn check_ok(out: ExecOutput) -> Result<(), (String, String)> {
    if out.exit_code == 0 {
        return Ok(());
    }
    let combined = format!("{}\n{}", out.stdout.trim(), out.stderr.trim()).trim().to_owned();
    Err((format!("Exited with status {}.", out.exit_code), combined))
}

fn write_provision_receipt(runner: &Runner, probe: &HostProbe, mode: SetupMode, receipt: &ProvisionReceipt, sudo_pw: Option<&str>) -> Result<(), String> {
    let json = serde_json::to_string_pretty(receipt).map_err(|e| e.to_string())?;
    let b64 = base64::engine::general_purpose::STANDARD.encode(json.as_bytes());
    let user_receipt = format!("{}/.local/state/olo-factory/provision-receipt.json", probe.login_home);
    let out = match mode {
        SetupMode::DedicatedUser => {
            let cmd = format!("set -eu\ninstall -d -m 0755 /etc/olo-agent-factory\nprintf '%s' '{b64}' | base64 -d > '{SYSTEM_RECEIPT_PATH}'\nchmod 0644 '{SYSTEM_RECEIPT_PATH}'");
            runner.exec_as_root(probe, &cmd, sudo_pw, Duration::from_secs(15), |_| {})?
        }
        SetupMode::LoginUser => {
            let cmd =
                format!("set -eu\nmkdir -p '{h}/.local/state/olo-factory'\nprintf '%s' '{b64}' | base64 -d > '{p}'\nchmod 0600 '{p}'", h = sh_escape(&probe.login_home), p = sh_escape(&user_receipt),);
            runner.exec(&cmd, None, Duration::from_secs(15), |_| {})?
        }
    };
    if out.exit_code == 0 { Ok(()) } else { Err(format!("exit {}: {}", out.exit_code, out.stderr.trim())) }
}

// ============================================================================
// Deprovisioning — cleanly undoes everything provisioning installed and puts
// the host back to how it was without disturbing Olo Rex or user data.
// ============================================================================

#[derive(Clone, Debug)]
pub struct DeprovisionRequest {
    pub host_id: String,
    pub label: String,
    pub target: SetupTarget,
    /// When true (default), deletes Agent Factory state dirs (`~/.local/state/olo-factory`)
    /// and (in dedicated mode) removes the `olo-agent-factory` Linux user + home dir.
    pub remove_data_and_user: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeprovisionProbe {
    pub is_local: bool,
    pub os: String,
    pub arch: String,
    pub distro: String,
    pub login_user: String,
    pub login_home: String,
    pub is_root: bool,
    pub has_sudo: bool,
    pub passwordless_sudo: bool,
    pub has_system_unit: bool,
    pub has_template_unit: bool,
    pub system_unit_active: bool,
    pub has_user_unit: bool,
    pub user_unit_active: bool,
    pub has_usr_local_factoryd: bool,
    pub has_usr_local_of: bool,
    pub has_user_quic_wrapper: bool,
    pub has_user_of_link: bool,
    pub has_user_state_dir: bool,
    pub dedicated_user_exists: bool,
    pub has_dedicated_sudoers: bool,
    pub has_system_receipt_dir: bool,
    pub linger_enabled: bool,
    pub rex_detected: bool,
    pub receipt: Option<ProvisionReceipt>,
}

impl DeprovisionProbe {
    pub fn summary_line(&self, target_host: Option<&str>) -> String {
        let mut parts = Vec::new();
        if let Some(h) = target_host
            && !h.is_empty()
            && !self.is_local
        {
            parts.push(h.to_owned());
        }
        parts.push(format!("{} ({})", if self.distro.is_empty() { &self.os } else { &self.distro }, self.arch));
        if self.dedicated_user_exists {
            parts.push(format!("user {DEFAULT_HOST_USER} present"));
        }
        if self.system_unit_active || self.user_unit_active {
            parts.push("olo-factoryd running".into());
        }
        if self.rex_detected {
            parts.push("Olo\u{00a0}Rex detected (untouched)".into());
        }
        parts.join(" · ")
    }

    pub fn has_any_leftover_data_or_user(&self) -> bool {
        self.dedicated_user_exists || self.has_user_state_dir
    }

    pub fn needs_sudo_password(&self, steps: &[DeprovisionStep]) -> bool {
        !self.is_root && !self.passwordless_sudo && steps.iter().any(|s| s.needs_root)
    }

    fn as_host_probe_auth(&self) -> HostProbe {
        HostProbe {
            is_local: self.is_local,
            os: self.os.clone(),
            arch: self.arch.clone(),
            distro: self.distro.clone(),
            has_systemd: true,
            login_user: self.login_user.clone(),
            login_home: self.login_home.clone(),
            login_uid: if self.is_root { 0 } else { 1000 },
            is_root: self.is_root,
            has_sudo: self.has_sudo,
            passwordless_sudo: self.passwordless_sudo,
            detected_server_ip: None,
            fetcher: None,
            factoryd_installed_path: None,
            factoryd_version: None,
            of_installed: false,
            dedicated_user_exists: self.dedicated_user_exists,
            dedicated_key_authorized: false,
            quic_wrapper_ready: false,
            linger_enabled: self.linger_enabled,
            service_active: false,
            service_enabled: false,
            daemon_healthy: false,
            rex_detected: self.rex_detected,
            installed_clis: Vec::new(),
            authenticated_pubkey: None,
            local_binary_path: None,
            existing_receipt: self.receipt.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeprovisionAction {
    RemoveSystemService,
    RemoveUserService { target_home: String },
    DisableUserLinger { user: String },
    RemoveUserWrappers { target_home: String, remove_wrapper: bool, remove_of_link: bool },
    RemoveUserStateDir { target_home: String },
    RemoveSystemBinaries,
    RemoveDedicatedSudoers { user: String },
    RemoveDedicatedUser { user: String, delete_home: bool },
    RemoveSystemReceipt,
    VerifyClean { expect_user_removed: bool, dedicated_user: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeprovisionStep {
    pub id: &'static str,
    pub title: String,
    pub detail: String,
    pub needs_root: bool,
    pub preview_cmd: String,
    pub action: DeprovisionAction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeptReason {
    ByRequest,
    ExistedBefore,
}

#[derive(Clone, Debug)]
pub struct DeprovisionSuccess {
    pub host_id: String,
    pub label: String,
    pub any_step_ran: bool,
    pub removed_daemon_or_cli: bool,
    pub removed_dedicated_user: bool,
    pub removed_user_state: bool,
    pub removed_linger: bool,
    pub removed_sudoers: bool,
    pub kept_dedicated_user: Option<KeptReason>,
    pub kept_user_state: bool,
    pub rex_untouched: bool,
}

/// Pure deprovision planner: computes the exact minimal set of inverse steps
/// needed to return the host to its pre-Agent-Factory state, while guaranteeing
/// Olo Rex and pre-existing user settings (such as pre-existing linger) are never disturbed.
pub fn plan_deprovision(probe: &DeprovisionProbe, req: &DeprovisionRequest) -> Result<Vec<DeprovisionStep>, CantReason> {
    if probe.os != "Linux" {
        return Err(CantReason { title: format!("{} hosts cannot be deprovisioned automatically", probe.os), detail: "Automatic host deprovisioning supports Linux hosts with systemd.".into() });
    }

    let mut steps = Vec::new();

    // 1. Stop & remove system-level `olo-factoryd.service` / template unit.
    if probe.has_system_unit || probe.has_template_unit || probe.system_unit_active {
        let action = DeprovisionAction::RemoveSystemService;
        steps.push(DeprovisionStep {
            id: "rm-system-service",
            title: "Stop and remove system olo-factoryd.service".into(),
            detail: "Stops the dedicated Agent Factory daemon and removes its systemd unit files.".into(),
            needs_root: true,
            preview_cmd: render_deprovision_script(&action, true),
            action,
        });
    }

    // 2. Stop & remove login-user `olo-factoryd.service`.
    if probe.has_user_unit || probe.user_unit_active {
        let action = DeprovisionAction::RemoveUserService { target_home: probe.login_home.clone() };
        steps.push(DeprovisionStep {
            id: "rm-user-service",
            title: format!("Stop and remove user olo-factoryd.service for {}", probe.login_user),
            detail: "Stops your user-level Agent Factory daemon without touching rex.service or olo-pool.service.".into(),
            needs_root: false,
            preview_cmd: render_deprovision_script(&action, true),
            action,
        });
    }

    // 3. Undo systemd linger ONLY if our receipt proves provisioning turned it on AND Olo Rex isn't using it!
    let should_disable_linger = probe.linger_enabled && !probe.rex_detected && probe.receipt.as_ref().is_some_and(|r| r.enabled_linger);
    if should_disable_linger {
        let action = DeprovisionAction::DisableUserLinger { user: probe.login_user.clone() };
        steps.push(DeprovisionStep {
            id: "disable-linger",
            title: format!("Restore systemd lingering to off for {}", probe.login_user),
            detail: "Lingering was disabled before Agent Factory was set up; turning it back off restores the original state.".into(),
            needs_root: true,
            preview_cmd: render_deprovision_script(&action, true),
            action,
        });
    }

    // 4. Remove login-user QUIC wrapper & `~/.local/bin/of` symlink (never touches `~/.local/bin/olo`).
    if probe.has_user_quic_wrapper || probe.has_user_of_link {
        let action = DeprovisionAction::RemoveUserWrappers { target_home: probe.login_home.clone(), remove_wrapper: probe.has_user_quic_wrapper, remove_of_link: probe.has_user_of_link };
        steps.push(DeprovisionStep {
            id: "rm-user-wrappers",
            title: "Remove ~/.local/bin Agent Factory wrappers".into(),
            detail: "Removes the QUIC bridge wrapper and \u{201c}of\u{201d} symlink while leaving ~/.local/bin/olo untouched.".into(),
            needs_root: false,
            preview_cmd: render_deprovision_script(&action, true),
            action,
        });
    }

    // 5. Remove `/usr/local/bin/olo-factoryd` and `/usr/local/bin/of` (receipt is removed LAST,
    //    only once every account/setting it tracks is also gone).
    if probe.has_usr_local_factoryd || probe.has_usr_local_of {
        let action = DeprovisionAction::RemoveSystemBinaries;
        steps.push(DeprovisionStep {
            id: "rm-system-binaries",
            title: "Remove /usr/local/bin/olo-factoryd and the \u{201c}of\u{201d} command".into(),
            detail: "Removes the installed Agent Factory binaries from /usr/local/bin.".into(),
            needs_root: true,
            preview_cmd: render_deprovision_script(&action, true),
            action,
        });
    }

    // 6. Remove `/etc/sudoers.d/olo-agent-factory` if present.
    if probe.has_dedicated_sudoers {
        let action = DeprovisionAction::RemoveDedicatedSudoers { user: DEFAULT_HOST_USER.into() };
        steps.push(DeprovisionStep {
            id: "rm-sudoers",
            title: format!("Remove /etc/sudoers.d/{DEFAULT_HOST_USER}"),
            detail: "Removes the dedicated Agent Factory sudoers drop-in.".into(),
            needs_root: true,
            preview_cmd: render_deprovision_script(&action, true),
            action,
        });
    }

    // 7. Remove dedicated `olo-agent-factory` user & home (when opted in and present).
    if probe.dedicated_user_exists && req.remove_data_and_user {
        let should_delete_user = probe.receipt.as_ref().is_none_or(|r| r.created_dedicated_user);
        if should_delete_user {
            let action = DeprovisionAction::RemoveDedicatedUser { user: DEFAULT_HOST_USER.into(), delete_home: true };
            steps.push(DeprovisionStep {
                id: "rm-dedicated-user",
                title: format!("Remove dedicated {DEFAULT_HOST_USER} user and home directory"),
                detail: "Terminates any remaining processes of olo-agent-factory and deletes the dedicated account and /home/olo-agent-factory.".into(),
                needs_root: true,
                preview_cmd: render_deprovision_script(&action, true),
                action,
            });
        }
    }

    // 8. Remove login-user Agent Factory state dir (`~/.local/state/olo-factory`) when opted in.
    if probe.has_user_state_dir && req.remove_data_and_user {
        let action = DeprovisionAction::RemoveUserStateDir { target_home: probe.login_home.clone() };
        steps.push(DeprovisionStep {
            id: "rm-user-state",
            title: "Remove Agent Factory state and logs".into(),
            detail: "Deletes ~/.local/state/olo-factory (database, socket, job logs). Leaves ~/.local/state/olo and repos untouched.".into(),
            needs_root: false,
            preview_cmd: render_deprovision_script(&action, true),
            action,
        });
    }

    // 9. Remove `/etc/olo-agent-factory` receipt LAST — and ONLY when nothing created by
    //    Agent Factory (dedicated account or linger) is being left behind, so a later
    //    re-setup or full deprovision never forgets what Agent Factory originally created.
    let will_remove_dedicated_user = steps.iter().any(|s| s.id == "rm-dedicated-user");
    let leaves_tracked_user = probe.dedicated_user_exists && !will_remove_dedicated_user && probe.receipt.as_ref().is_none_or(|r| r.created_dedicated_user);
    let will_disable_linger = steps.iter().any(|s| s.id == "disable-linger");
    let leaves_tracked_linger = probe.linger_enabled && !will_disable_linger && probe.receipt.as_ref().is_some_and(|r| r.enabled_linger);
    if probe.has_system_receipt_dir && !leaves_tracked_user && !leaves_tracked_linger {
        let action = DeprovisionAction::RemoveSystemReceipt;
        steps.push(DeprovisionStep {
            id: "rm-system-receipt",
            title: "Remove Agent Factory provisioning receipt".into(),
            detail: "Removes /etc/olo-agent-factory now that all Agent Factory components are gone.".into(),
            needs_root: true,
            preview_cmd: render_deprovision_script(&action, true),
            action,
        });
    }

    // 10. Verify clean state if we did anything.
    if !steps.is_empty() {
        let expect_user_removed = steps.iter().any(|s| s.id == "rm-dedicated-user");
        let action = DeprovisionAction::VerifyClean { expect_user_removed, dedicated_user: DEFAULT_HOST_USER.into() };
        steps.push(DeprovisionStep {
            id: "verify-clean",
            title: "Verify Agent Factory is completely removed".into(),
            detail: if expect_user_removed {
                "Confirms olo-factoryd is inactive, /usr/local/bin/olo-factoryd is gone, and olo-agent-factory was removed.".into()
            } else {
                "Confirms olo-factoryd is inactive and /usr/local/bin/olo-factoryd is gone.".into()
            },
            needs_root: false,
            preview_cmd: render_deprovision_script(&action, true),
            action,
        });
    }

    if steps.iter().any(|s| s.needs_root) && !probe.is_root && !probe.has_sudo {
        return Err(CantReason {
            title: format!("{} does not have sudo on this host", probe.login_user),
            detail: "Deprovisioning system binaries and services requires a user with sudo access (for example your admin SSH user, not olo-agent-factory).".into(),
        });
    }

    Ok(steps)
}

fn deprovision_probe_script() -> String {
    format!(
        r#"
echo "OS=$(uname -s 2>/dev/null || true)"
echo "ARCH=$(uname -m 2>/dev/null || true)"
if [ -r /etc/os-release ]; then
  DISTRO=$(sed -n 's/^PRETTY_NAME=//p' /etc/os-release | head -n1 | tr -d '"')
else
  DISTRO=""
fi
echo "DISTRO=$DISTRO"
echo "USER=$(id -un 2>/dev/null || true)"
echo "HOME=$HOME"
echo "UID=$(id -u 2>/dev/null || echo 1000)"
echo "HAS_SUDO=$(command -v sudo >/dev/null 2>&1 && echo 1 || echo 0)"
echo "NOPASS_SUDO=$(sudo -n true >/dev/null 2>&1 && echo 1 || echo 0)"
echo "SYS_UNIT=$([ -e /etc/systemd/system/olo-factoryd.service ] && echo 1 || echo 0)"
echo "TPL_UNIT=$([ -e /etc/systemd/system/olo-factoryd@.service ] && echo 1 || echo 0)"
echo "SYS_ACTIVE=$(systemctl is-active olo-factoryd.service >/dev/null 2>&1 && echo 1 || echo 0)"
export XDG_RUNTIME_DIR="${{XDG_RUNTIME_DIR:-/run/user/$(id -u)}}"
echo "USR_UNIT=$([ -e "$HOME/.config/systemd/user/olo-factoryd.service" ] && echo 1 || echo 0)"
echo "USR_ACTIVE=$(systemctl --user is-active olo-factoryd.service >/dev/null 2>&1 && echo 1 || echo 0)"
echo "USR_LOCAL_FD=$([ -e "{INSTALL_BIN_PATH}" ] && echo 1 || echo 0)"
echo "USR_LOCAL_OF=$([ -e "{INSTALL_CLI_PATH}" ] || [ -L "{INSTALL_CLI_PATH}" ] && echo 1 || echo 0)"
echo "USR_WRAP=$([ -e "$HOME/.local/bin/olo-factoryd" ] && echo 1 || echo 0)"
echo "USR_OF_LINK=$([ -L "$HOME/.local/bin/of" ] && echo 1 || echo 0)"
echo "USR_STATE=$([ -d "$HOME/.local/state/olo-factory" ] && echo 1 || echo 0)"
echo "DED_USER=$(id -u {DEFAULT_HOST_USER} >/dev/null 2>&1 && echo 1 || echo 0)"
echo "DED_SUDOERS=$([ -e "/etc/sudoers.d/{DEFAULT_HOST_USER}" ] || sudo -n test -e "/etc/sudoers.d/{DEFAULT_HOST_USER}" >/dev/null 2>&1 && echo 1 || echo 0)"
echo "SYS_RECEIPT_DIR=$([ -d /etc/olo-agent-factory ] && echo 1 || echo 0)"
LINGER=$(loginctl show-user "$(id -un)" -p Linger --value 2>/dev/null || echo no)
echo "LINGER=$([ "$LINGER" = "yes" ] && echo 1 || echo 0)"
REX_U=$(systemctl --user is-active rex.service olo-pool.service >/dev/null 2>&1 && echo 1 || echo 0)
REX_S=$(systemctl is-active rex-login-server.service >/dev/null 2>&1 && echo 1 || echo 0)
echo "REX=$([ "$REX_U" = "1" ] || [ "$REX_S" = "1" ] && echo 1 || echo 0)"
if [ -r "{SYSTEM_RECEIPT_PATH}" ]; then
  echo "SYS_RECEIPT_B64=$(base64 -w0 "{SYSTEM_RECEIPT_PATH}" 2>/dev/null || base64 "{SYSTEM_RECEIPT_PATH}" | tr -d '\n')"
else
  echo "SYS_RECEIPT_B64="
fi
if [ -r "$HOME/.local/state/olo-factory/provision-receipt.json" ]; then
  echo "USR_RECEIPT_B64=$(base64 -w0 "$HOME/.local/state/olo-factory/provision-receipt.json" 2>/dev/null || base64 "$HOME/.local/state/olo-factory/provision-receipt.json" | tr -d '\n')"
else
  echo "USR_RECEIPT_B64="
fi
"#
    )
}

pub fn parse_deprovision_probe(stdout: &str, is_local: bool) -> DeprovisionProbe {
    let mut kv = std::collections::HashMap::<String, String>::new();
    for line in stdout.lines() {
        if let Some((k, v)) = line.split_once('=') {
            kv.insert(k.trim().to_owned(), v.trim().to_owned());
        }
    }
    let get = |k: &str| kv.get(k).cloned().unwrap_or_default();
    let flag = |k: &str| get(k) == "1";
    let uid = get("UID").parse::<u32>().unwrap_or(1000);
    let receipt = decode_and_merge_receipts(&get("SYS_RECEIPT_B64"), &get("USR_RECEIPT_B64")).or_else(|| decode_single_receipt(&get("RECEIPT_B64")));

    DeprovisionProbe {
        is_local,
        os: get("OS"),
        arch: get("ARCH"),
        distro: get("DISTRO"),
        login_user: get("USER"),
        login_home: get("HOME"),
        is_root: uid == 0,
        has_sudo: flag("HAS_SUDO"),
        passwordless_sudo: flag("NOPASS_SUDO"),
        has_system_unit: flag("SYS_UNIT"),
        has_template_unit: flag("TPL_UNIT"),
        system_unit_active: flag("SYS_ACTIVE"),
        has_user_unit: flag("USR_UNIT"),
        user_unit_active: flag("USR_ACTIVE"),
        has_usr_local_factoryd: flag("USR_LOCAL_FD"),
        has_usr_local_of: flag("USR_LOCAL_OF"),
        has_user_quic_wrapper: flag("USR_WRAP"),
        has_user_of_link: flag("USR_OF_LINK"),
        has_user_state_dir: flag("USR_STATE"),
        dedicated_user_exists: flag("DED_USER"),
        has_dedicated_sudoers: flag("DED_SUDOERS"),
        has_system_receipt_dir: flag("SYS_RECEIPT_DIR"),
        linger_enabled: flag("LINGER"),
        rex_detected: flag("REX"),
        receipt,
    }
}

/// Read-only inspection before deprovisioning.
pub fn inspect_for_deprovision(req: &DeprovisionRequest, key_passphrase: Option<&str>) -> Result<(DeprovisionProbe, Vec<DeprovisionStep>), SetupFailure> {
    let (runner, _) = connect_runner(&req.target, key_passphrase)?;
    let out = runner.exec(&deprovision_probe_script(), None, Duration::from_secs(20), |_| {}).map_err(|e| SetupFailure {
        title: format!("Couldn’t Inspect {}", req.target.display_host()),
        detail: format!("Connected to the host, but checking Agent Factory installation failed. Nothing on {} was changed.", req.target.display_host()),
        output: e,
        is_cant: false,
        changed_host: false,
        sudo_rejected: false,
        completed_steps: Vec::new(),
    })?;
    let probe = parse_deprovision_probe(&out.stdout, req.target.is_local());
    let steps = plan_deprovision(&probe, req).map_err(|cant| SetupFailure {
        title: cant.title,
        detail: cant.detail,
        output: String::new(),
        is_cant: true,
        changed_host: false,
        sudo_rejected: false,
        completed_steps: Vec::new(),
    })?;
    Ok((probe, steps))
}

/// Execute every planned deprovision step off the UI thread.
pub fn execute_deprovision(
    req: &DeprovisionRequest,
    probe: &DeprovisionProbe,
    steps: &[DeprovisionStep],
    key_passphrase: Option<&str>,
    sudo_password: Option<Zeroizing<String>>,
    stop_flag: Arc<AtomicBool>,
    on_progress: impl Fn(SetupProgress),
) -> Result<DeprovisionSuccess, SetupFailure> {
    let (runner, _) = connect_runner(&req.target, key_passphrase)?;
    let auth_probe = probe.as_host_probe_auth();
    let total = steps.len();
    let pw_ref = sudo_password.as_deref().map(String::as_str);

    // Pre-validate sudo password before step 1 runs so a wrong password returns cleanly
    // to Confirm with an inline error and zero host changes.
    if probe.needs_sudo_password(steps) {
        runner.verify_sudo_password(&auth_probe, pw_ref)?;
    }

    let mut completed = Vec::new();
    let any_step_ran = !steps.is_empty();
    let removed_daemon_or_cli = steps.iter().any(|s| matches!(s.id, "rm-system-service" | "rm-user-service" | "rm-system-binaries" | "rm-user-wrappers"));
    let removed_dedicated_user = steps.iter().any(|s| s.id == "rm-dedicated-user");
    let removed_user_state = steps.iter().any(|s| s.id == "rm-user-state");
    let removed_linger = steps.iter().any(|s| s.id == "disable-linger");
    let removed_sudoers = steps.iter().any(|s| s.id == "rm-sudoers");

    for (idx, step) in steps.iter().enumerate() {
        if stop_flag.load(Ordering::SeqCst) {
            return Err(SetupFailure {
                title: "Deprovision Stopped".into(),
                detail: format!("Stopped before step {} of {} ({}). No further changes were made.", idx + 1, total, step.title),
                output: String::new(),
                is_cant: false,
                changed_host: !completed.is_empty(),
                sudo_rejected: false,
                completed_steps: completed,
            });
        }
        on_progress(SetupProgress::StepStarted { index: idx });
        let emit = |line: &str| {
            on_progress(SetupProgress::OutputLine { line: line.to_owned() });
        };
        run_deprovision_step(&runner, &auth_probe, &step.action, pw_ref, emit).map_err(|(reason, output)| {
            let detail = if completed.is_empty() {
                format!("{reason} Click Try Again to re-inspect the host and retry.")
            } else {
                let n = completed.len();
                let s = if n == 1 { "" } else { "s" };
                format!("{reason} {n} earlier step{s} completed — click Try Again to re-inspect the host and remove what remains.")
            };
            SetupFailure { title: format!("Step {} Failed: {}", idx + 1, step.title), detail, output, is_cant: false, changed_host: true, sudo_rejected: false, completed_steps: completed.clone() }
        })?;
        completed.push(step.title.clone());
        on_progress(SetupProgress::StepDone { index: idx });
    }

    let kept_dedicated_user =
        if probe.dedicated_user_exists && !removed_dedicated_user { Some(if !req.remove_data_and_user { KeptReason::ByRequest } else { KeptReason::ExistedBefore }) } else { None };

    Ok(DeprovisionSuccess {
        host_id: req.host_id.clone(),
        label: req.label.clone(),
        any_step_ran,
        removed_daemon_or_cli,
        removed_dedicated_user,
        removed_user_state,
        removed_linger,
        removed_sudoers,
        kept_dedicated_user,
        kept_user_state: probe.has_user_state_dir && !removed_user_state,
        rex_untouched: probe.rex_detected,
    })
}

/// Single source of truth for EVERY deprovision command: produces both the
/// exact shell script run on the host (`preview == false`) and the exact
/// command list displayed on Confirm (`preview == true`).
pub fn render_deprovision_script(action: &DeprovisionAction, preview: bool) -> String {
    match action {
        DeprovisionAction::RemoveSystemService => {
            let mut cmds: Vec<String> = Vec::new();
            if !preview {
                cmds.push("set -eu".into());
            }
            cmds.push("systemctl disable --now olo-factoryd.service \\\n  2>/dev/null || true".into());
            cmds.push("rm -f /etc/systemd/system/olo-factoryd.service \\\n  /etc/systemd/system/olo-factoryd@.service".into());
            cmds.push("systemctl daemon-reload".into());
            cmds.push("systemctl reset-failed olo-factoryd.service \\\n  2>/dev/null || true".into());
            cmds.join("\n")
        }
        DeprovisionAction::RemoveUserService { target_home } => {
            let unit_path = sh_escape(&format!("{target_home}/.config/systemd/user/olo-factoryd.service"));
            let mut cmds = Vec::new();
            if !preview {
                cmds.push("set -eu".into());
                cmds.push("export XDG_RUNTIME_DIR=\"${XDG_RUNTIME_DIR:-/run/user/$(id -u)}\"".into());
            }
            cmds.push("systemctl --user disable --now olo-factoryd.service \\\n  2>/dev/null || true".into());
            cmds.push(format!("rm -f '{unit_path}'"));
            cmds.push("systemctl --user daemon-reload 2>/dev/null || true".into());
            cmds.push("systemctl --user reset-failed olo-factoryd.service \\\n  2>/dev/null || true".into());
            cmds.join("\n")
        }
        DeprovisionAction::DisableUserLinger { user } => format!("loginctl disable-linger '{}'", sh_escape(user)),
        DeprovisionAction::RemoveUserWrappers { target_home, remove_wrapper, remove_of_link } => {
            let h = sh_escape(target_home);
            let mut cmds = Vec::new();
            if !preview {
                cmds.push("set -eu".into());
            }
            if *remove_wrapper {
                cmds.push(format!("rm -f '{h}/.local/bin/olo-factoryd'"));
            }
            if *remove_of_link {
                cmds.push(format!("if [ -L '{h}/.local/bin/of' ]; then\n  rm -f '{h}/.local/bin/of'\nfi"));
            }
            cmds.join("\n")
        }
        DeprovisionAction::RemoveUserStateDir { target_home } => format!("rm -rf '{}/.local/state/olo-factory'", sh_escape(target_home)),
        DeprovisionAction::RemoveSystemBinaries => {
            let mut cmds = Vec::new();
            if !preview {
                cmds.push("set -eu".into());
            }
            cmds.push(format!("rm -f '{INSTALL_CLI_PATH}' '{INSTALL_BIN_PATH}'"));
            cmds.join("\n")
        }
        DeprovisionAction::RemoveSystemReceipt => "rm -rf /etc/olo-agent-factory".into(),
        DeprovisionAction::RemoveDedicatedSudoers { user } => format!("rm -f '/etc/sudoers.d/{}'", sh_escape(user)),
        DeprovisionAction::RemoveDedicatedUser { user, delete_home } => {
            let u = sh_escape(user);
            let del_flag = if *delete_home { "-r " } else { "" };
            let mut cmds = Vec::new();
            if !preview {
                cmds.push("set -eu".into());
            }
            cmds.push(format!("pkill -TERM -u '{u}' 2>/dev/null || true"));
            cmds.push("sleep 0.5".into());
            cmds.push(format!("pkill -KILL -u '{u}' 2>/dev/null || true"));
            cmds.push(format!("if id -u '{u}' >/dev/null 2>&1; then\n  userdel {del_flag}'{u}'\nfi"));
            cmds.push(format!("if id -u '{u}' >/dev/null 2>&1; then\n  echo 'failed to remove user {u}' >&2; exit 1\nfi"));
            cmds.join("\n")
        }
        DeprovisionAction::VerifyClean { expect_user_removed, dedicated_user } => {
            let mut cmds = Vec::new();
            if !preview {
                cmds.push("set -eu".into());
                cmds.push("export XDG_RUNTIME_DIR=\"${XDG_RUNTIME_DIR:-/run/user/$(id -u)}\"".into());
            }
            cmds.push(format!("if [ -e '{INSTALL_BIN_PATH}' ]; then\n  echo '{INSTALL_BIN_PATH} still exists' >&2; exit 1\nfi"));
            cmds.push("if systemctl is-active -q olo-factoryd.service 2>/dev/null; then\n  echo 'system olo-factoryd.service still active' >&2; exit 1\nfi".into());
            cmds.push("if systemctl --user is-active -q olo-factoryd.service \\\n  2>/dev/null; then\n  echo 'user olo-factoryd.service still active' >&2; exit 1\nfi".into());
            if *expect_user_removed {
                let u = sh_escape(dedicated_user);
                cmds.push(format!("if id -u '{u}' >/dev/null 2>&1; then\n  echo 'user {u} still exists' >&2; exit 1\nfi"));
            }
            cmds.join("\n")
        }
    }
}

fn run_deprovision_step(runner: &Runner, probe: &HostProbe, action: &DeprovisionAction, sudo_pw: Option<&str>, mut emit: impl FnMut(&str)) -> Result<(), (String, String)> {
    let script = render_deprovision_script(action, false);
    let needs_root = matches!(
        action,
        DeprovisionAction::RemoveSystemService
            | DeprovisionAction::DisableUserLinger { .. }
            | DeprovisionAction::RemoveSystemBinaries
            | DeprovisionAction::RemoveSystemReceipt
            | DeprovisionAction::RemoveDedicatedSudoers { .. }
            | DeprovisionAction::RemoveDedicatedUser { .. }
    );
    let out = if needs_root { runner.exec_as_root(probe, &script, sudo_pw, Duration::from_secs(30), &mut emit) } else { runner.exec(&script, None, Duration::from_secs(30), &mut emit) }
        .map_err(|e| ("Command execution failed.".into(), e))?;
    check_ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_probe(is_local: bool) -> HostProbe {
        HostProbe {
            is_local,
            os: "Linux".into(),
            arch: "x86_64".into(),
            distro: "Ubuntu 24.04.2 LTS".into(),
            has_systemd: true,
            login_user: "ben".into(),
            login_home: "/home/ben".into(),
            login_uid: 1000,
            is_root: false,
            has_sudo: true,
            passwordless_sudo: true,
            detected_server_ip: if is_local { None } else { Some("15.204.241.82".into()) },
            fetcher: Some(Fetcher::Curl),
            factoryd_installed_path: None,
            factoryd_version: None,
            of_installed: false,
            dedicated_user_exists: false,
            dedicated_key_authorized: false,
            quic_wrapper_ready: false,
            linger_enabled: false,
            service_active: false,
            service_enabled: false,
            daemon_healthy: false,
            rex_detected: true,
            installed_clis: vec!["claude".into(), "codex".into(), "agy".into(), "pi".into()],
            authenticated_pubkey: Some("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKey ben@workstation".into()),
            local_binary_path: None,
            existing_receipt: None,
        }
    }

    fn sample_req(target: SetupTarget, mode: SetupMode) -> SetupRequest {
        SetupRequest {
            label: "ShiftUp Server".into(),
            target,
            mode,
            allow_dedicated_sudo: false,
            user: LocalUserConfig { handle: "ben".into(), email: "ben@shiftup.ai".into(), display_name: "Ben".into() },
        }
    }

    #[test]
    fn remote_dedicated_plan_includes_user_binary_quic_service_and_verify() {
        let probe = sample_probe(false);
        let req = sample_req(SetupTarget::Remote { address: "ben@15.204.241.82".into(), auth: SshAuth::Auto }, SetupMode::DedicatedUser);
        let steps = plan_setup(&probe, &req).unwrap();
        let ids: Vec<&str> = steps.iter().map(|s| s.id).collect();
        assert_eq!(ids, vec!["dedicated-user", "install-binary", "quic-wrapper", "systemd-system", "verify-daemon"]);
        assert!(!probe.needs_sudo_password(&steps));
        // QUIC wrapper binds strictly to detected SSH server IP, never 0.0.0.0.
        let quic = steps.iter().find(|s| s.id == "quic-wrapper").unwrap();
        assert!(matches!(&quic.action, StepAction::InstallQuicWrapper { bind_ip, .. } if bind_ip == "15.204.241.82"));
        assert!(quic.detail.contains("15.204.241.82:0"));
    }

    #[test]
    fn login_user_plan_never_touches_authorized_keys_and_enables_linger() {
        let mut probe = sample_probe(false);
        probe.passwordless_sudo = false;
        let req = sample_req(SetupTarget::Remote { address: "ben@15.204.241.82".into(), auth: SshAuth::Auto }, SetupMode::LoginUser);
        let steps = plan_setup(&probe, &req).unwrap();
        let ids: Vec<&str> = steps.iter().map(|s| s.id).collect();
        assert_eq!(ids, vec!["install-binary", "quic-wrapper", "enable-linger", "systemd-user", "verify-daemon"]);
        assert!(probe.needs_sudo_password(&steps));
        assert!(steps.iter().all(|s| !s.preview_cmd.contains("authorized_keys")));
    }

    #[test]
    fn already_configured_local_host_produces_empty_plan() {
        let mut probe = sample_probe(true);
        probe.factoryd_installed_path = Some(INSTALL_BIN_PATH.into());
        probe.of_installed = true;
        probe.linger_enabled = true;
        probe.service_active = true;
        probe.service_enabled = true;
        probe.daemon_healthy = true;
        let req = sample_req(SetupTarget::Local, SetupMode::LoginUser);
        let steps = plan_setup(&probe, &req).unwrap();
        assert!(steps.is_empty());
    }

    #[test]
    fn rejects_non_linux_or_missing_sudo_with_cant_reason() {
        let mut probe = sample_probe(false);
        probe.os = "Darwin".into();
        let req = sample_req(SetupTarget::Remote { address: "ben@mac".into(), auth: SshAuth::Auto }, SetupMode::DedicatedUser);
        assert!(plan_setup(&probe, &req).is_err());

        let mut no_sudo = sample_probe(false);
        no_sudo.has_sudo = false;
        no_sudo.passwordless_sudo = false;
        assert!(plan_setup(&no_sudo, &req).is_err());
    }

    #[test]
    fn parses_probe_output_including_rex_and_server_ip() {
        let raw = "OS=Linux\nARCH=x86_64\nDISTRO=Ubuntu 24.04 LTS\nSYSTEMD=1\nUSER=ben\nHOME=/home/ben\nUID=1000\nHAS_SUDO=1\nNOPASS_SUDO=1\nSSH_SERVER_IP=15.204.241.82\nFETCHER=curl\nFACTORYD_PATH=\nFACTORYD_VER=\nOF_INSTALLED=0\nDEDICATED_EXISTS=0\nDEDICATED_KEY=0\nQUIC_WRAP=0\nSVC_ACTIVE=0\nSVC_ENABLED=0\nDAEMON_HEALTHY=0\nLINGER=1\nREX=1\nCLIS= claude codex agy pi\n";
        let p = parse_probe_output(raw, false, None);
        assert_eq!(p.os, "Linux");
        assert_eq!(p.detected_server_ip.as_deref(), Some("15.204.241.82"));
        assert!(p.rex_detected);
        assert!(p.linger_enabled);
        assert_eq!(p.installed_clis, vec!["claude", "codex", "agy", "pi"]);
        assert!(p.summary_line(Some("15.204.241.82")).contains("Olo\u{00a0}Rex detected (untouched)"));
    }

    #[test]
    fn every_preview_command_appears_in_executed_script() {
        let setup_cases: Vec<(bool, StepAction)> = vec![
            (false, StepAction::CreateDedicatedUser { user: DEFAULT_HOST_USER.into(), pubkey: Some("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKey ben@workstation".into()), allow_sudo: true }),
            (
                false,
                StepAction::InstallBinaryFromLocal {
                    local_path: PathBuf::from("/usr/local/bin/olo-factoryd"),
                    sha256_hex: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
                    staging_path: "/var/tmp/olo-factoryd-upload-1234".into(),
                },
            ),
            (
                true,
                StepAction::InstallBinaryFromLocal {
                    local_path: PathBuf::from("/usr/local/bin/olo-factoryd"),
                    sha256_hex: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
                    staging_path: String::new(),
                },
            ),
            (false, StepAction::InstallBinaryFromRelease { arch: "x86_64".into(), fetcher: Fetcher::Curl }),
            (false, StepAction::InstallBinaryFromRelease { arch: "aarch64".into(), fetcher: Fetcher::Wget }),
            (false, StepAction::InstallQuicWrapper { target_user: DEFAULT_HOST_USER.into(), target_home: "/home/olo-agent-factory".into(), bind_ip: "15.204.241.82".into(), needs_root: true }),
            (false, StepAction::InstallQuicWrapper { target_user: "ben".into(), target_home: "/home/ben".into(), bind_ip: "15.204.241.82".into(), needs_root: false }),
            (false, StepAction::InstallDedicatedService { user: DEFAULT_HOST_USER.into() }),
            (false, StepAction::EnableUserLinger { user: "ben".into() }),
            (true, StepAction::InstallLoginUserService { target_home: "/home/ben".into() }),
            (false, StepAction::VerifyDaemon { target_user: DEFAULT_HOST_USER.into(), as_dedicated: true }),
            (true, StepAction::VerifyDaemon { target_user: "ben".into(), as_dedicated: false }),
        ];

        for (is_local, action) in &setup_cases {
            let preview = render_step_script(action, *is_local, true);
            let mut executed = render_step_script(action, *is_local, false);
            if let StepAction::InstallBinaryFromLocal { staging_path, .. } = action
                && !*is_local
            {
                executed = format!("{}\n{executed}", remote_upload_script(staging_path));
            }
            assert!(!executed.trim().is_empty(), "executed script empty for {action:?}");
            for line in preview.lines() {
                let t = line.trim();
                if t.is_empty() || t.starts_with('#') || t.contains("<your SSH") || t.contains("ALL=(ALL)") || t.starts_with("rm -f '/var/tmp/olo-factoryd-upload-") {
                    continue;
                }
                assert!(executed.contains(t), "preview line {t:?} missing from executed script for {action:?}:\n{executed}");
            }
        }

        let deprov_cases = vec![
            DeprovisionAction::RemoveSystemService,
            DeprovisionAction::RemoveUserService { target_home: "/home/ben".into() },
            DeprovisionAction::DisableUserLinger { user: "ben".into() },
            DeprovisionAction::RemoveUserWrappers { target_home: "/home/ben".into(), remove_wrapper: true, remove_of_link: true },
            DeprovisionAction::RemoveUserStateDir { target_home: "/home/ben".into() },
            DeprovisionAction::RemoveSystemBinaries,
            DeprovisionAction::RemoveSystemReceipt,
            DeprovisionAction::RemoveDedicatedSudoers { user: DEFAULT_HOST_USER.into() },
            DeprovisionAction::RemoveDedicatedUser { user: DEFAULT_HOST_USER.into(), delete_home: true },
            DeprovisionAction::VerifyClean { expect_user_removed: true, dedicated_user: DEFAULT_HOST_USER.into() },
        ];
        for action in &deprov_cases {
            let preview = render_deprovision_script(action, true);
            let executed = render_deprovision_script(action, false);
            for line in preview.lines() {
                let t = line.trim();
                if t.is_empty() || t.starts_with('#') {
                    continue;
                }
                assert!(executed.contains(t), "deprovision preview line {t:?} missing from executed script for {action:?}:\n{executed}");
            }
        }
    }

    #[test]
    fn verify_clean_script_fails_when_system_unit_still_active() {
        use std::os::unix::fs::PermissionsExt;

        let dir = PathBuf::from(format!("/var/tmp/olo-factory-test-verify-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let stub = dir.join("systemctl");
        // System unit reports active (exit 0), user unit reports inactive (exit 3).
        std::fs::write(&stub, "#!/bin/sh\nif [ \"$1\" = \"--user\" ]; then exit 3; fi\nexit 0\n").unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();

        let script = render_deprovision_script(&DeprovisionAction::VerifyClean { expect_user_removed: false, dedicated_user: DEFAULT_HOST_USER.into() }, false);
        let path_env = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap_or_default());
        let out = Command::new("/bin/sh").arg("-c").arg(&script).env("PATH", &path_env).output().unwrap();
        assert!(
            !out.status.success(),
            "VerifyClean MUST fail when system olo-factoryd.service is active (stdout={}, stderr={})",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );

        // Now flip stub so both system & user units are inactive (exit 3) -> succeeds if binary is absent.
        std::fs::write(&stub, "#!/bin/sh\nexit 3\n").unwrap();
        if !Path::new(INSTALL_BIN_PATH).exists() {
            let out_clean = Command::new("/bin/sh").arg("-c").arg(&script).env("PATH", &path_env).output().unwrap();
            assert!(out_clean.status.success(), "VerifyClean should pass when inactive & binary absent (stderr={})", String::from_utf8_lossy(&out_clean.stderr));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remove_dedicated_user_script_fails_when_userdel_fails() {
        use std::os::unix::fs::PermissionsExt;

        let dir = PathBuf::from(format!("/var/tmp/olo-factory-test-userdel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (name, body) in [
            ("id", "#!/bin/sh\necho 999\nexit 0\n"),
            ("pkill", "#!/bin/sh\nexit 0\n"),
            ("sleep", "#!/bin/sh\nexit 0\n"),
            ("userdel", "#!/bin/sh\necho 'userdel: user olo-agent-factory is currently used by process 42' >&2\nexit 8\n"),
        ] {
            let p = dir.join(name);
            std::fs::write(&p, body).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let script = render_deprovision_script(&DeprovisionAction::RemoveDedicatedUser { user: DEFAULT_HOST_USER.into(), delete_home: true }, false);
        let path_env = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap_or_default());
        let out = Command::new("/bin/sh").arg("-c").arg(&script).env("PATH", &path_env).output().unwrap();
        assert!(!out.status.success(), "RemoveDedicatedUser MUST fail when userdel fails");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deprovision_undoes_dedicated_install_and_preserves_rex_linger() {
        let probe = DeprovisionProbe {
            is_local: false,
            os: "Linux".into(),
            arch: "x86_64".into(),
            distro: "Ubuntu 24.04.2 LTS".into(),
            login_user: "ben".into(),
            login_home: "/home/ben".into(),
            is_root: false,
            has_sudo: true,
            passwordless_sudo: true,
            has_system_unit: true,
            has_template_unit: true,
            system_unit_active: true,
            has_user_unit: false,
            user_unit_active: false,
            has_usr_local_factoryd: true,
            has_usr_local_of: true,
            has_user_quic_wrapper: false,
            has_user_of_link: false,
            has_user_state_dir: false,
            dedicated_user_exists: true,
            has_dedicated_sudoers: true,
            has_system_receipt_dir: true,
            linger_enabled: true,
            rex_detected: true,
            receipt: Some(ProvisionReceipt {
                mode: "dedicated".into(),
                target_user: DEFAULT_HOST_USER.into(),
                created_dedicated_user: true,
                installed_sudoers: true,
                enabled_linger: false,
                installed_usr_local_bin: true,
                installed_quic_wrapper: true,
                installed_system_unit: true,
                installed_user_unit: false,
            }),
        };
        let req = DeprovisionRequest {
            host_id: "h1".into(),
            label: "shiftup-rex-server-ovh".into(),
            target: SetupTarget::Remote { address: "ben@15.204.241.82".into(), auth: SshAuth::Auto },
            remove_data_and_user: true,
        };
        let steps = plan_deprovision(&probe, &req).unwrap();
        let ids: Vec<&str> = steps.iter().map(|s| s.id).collect();
        assert_eq!(ids, vec!["rm-system-service", "rm-system-binaries", "rm-sudoers", "rm-dedicated-user", "rm-system-receipt", "verify-clean"]);
        // Never disables linger when Olo Rex is present!
        assert!(!ids.contains(&"disable-linger"));
    }

    #[test]
    fn deprovision_keeping_user_preserves_receipt_so_later_deprovision_still_removes_it() {
        let receipt = ProvisionReceipt {
            mode: "dedicated".into(),
            target_user: DEFAULT_HOST_USER.into(),
            created_dedicated_user: true,
            installed_sudoers: false,
            enabled_linger: false,
            installed_usr_local_bin: true,
            installed_quic_wrapper: true,
            installed_system_unit: true,
            installed_user_unit: false,
        };
        let mut dprobe = DeprovisionProbe {
            is_local: false,
            os: "Linux".into(),
            arch: "x86_64".into(),
            distro: "Ubuntu 24.04.2 LTS".into(),
            login_user: "ben".into(),
            login_home: "/home/ben".into(),
            is_root: false,
            has_sudo: true,
            passwordless_sudo: true,
            has_system_unit: true,
            has_template_unit: false,
            system_unit_active: true,
            has_user_unit: false,
            user_unit_active: false,
            has_usr_local_factoryd: true,
            has_usr_local_of: true,
            has_user_quic_wrapper: false,
            has_user_of_link: false,
            has_user_state_dir: false,
            dedicated_user_exists: true,
            has_dedicated_sudoers: false,
            has_system_receipt_dir: true,
            linger_enabled: false,
            rex_detected: false,
            receipt: Some(receipt.clone()),
        };
        // Step 1: Deprovision with box UNCHECKED -> keeps dedicated user AND MUST KEEP receipt!
        let keep_req = DeprovisionRequest {
            host_id: "h1".into(),
            label: "ShiftUp Server".into(),
            target: SetupTarget::Remote { address: "ben@15.204.241.82".into(), auth: SshAuth::Auto },
            remove_data_and_user: false,
        };
        let keep_steps = plan_deprovision(&dprobe, &keep_req).unwrap();
        let keep_ids: Vec<&str> = keep_steps.iter().map(|s| s.id).collect();
        assert!(!keep_ids.contains(&"rm-dedicated-user"));
        assert!(!keep_ids.contains(&"rm-system-receipt"), "receipt MUST NOT be deleted while created dedicated user still exists: {keep_ids:?}");

        // Step 2: Re-setup on that host (user exists, receipt preserved) -> merged receipt still keeps created_dedicated_user=true.
        let mut re_probe = sample_probe(false);
        re_probe.dedicated_user_exists = true;
        re_probe.existing_receipt = Some(receipt);
        let setup_req = sample_req(SetupTarget::Remote { address: "ben@15.204.241.82".into(), auth: SshAuth::Auto }, SetupMode::DedicatedUser);
        let re_steps = plan_setup(&re_probe, &setup_req).unwrap();
        let merged = merge_provision_receipt(re_probe.existing_receipt.as_ref(), &re_probe, &setup_req, &re_steps);
        assert!(merged.created_dedicated_user);

        // Step 3: Full deprovision with box CHECKED -> removes user FIRST, then removes receipt LAST!
        dprobe.receipt = Some(merged);
        let full_req = DeprovisionRequest { remove_data_and_user: true, ..keep_req };
        let full_steps = plan_deprovision(&dprobe, &full_req).unwrap();
        let full_ids: Vec<&str> = full_steps.iter().map(|s| s.id).collect();
        let u_pos = full_ids.iter().position(|&id| id == "rm-dedicated-user").expect("must remove dedicated user");
        let r_pos = full_ids.iter().position(|&id| id == "rm-system-receipt").expect("must remove receipt once user is removed");
        assert!(r_pos > u_pos, "receipt must be deleted AFTER dedicated user removal: {full_ids:?}");
    }

    #[test]
    fn decode_and_merge_receipts_combines_system_and_user_receipts() {
        let sys = ProvisionReceipt {
            mode: "dedicated".into(),
            target_user: DEFAULT_HOST_USER.into(),
            created_dedicated_user: true,
            installed_sudoers: false,
            enabled_linger: false,
            installed_usr_local_bin: true,
            installed_quic_wrapper: false,
            installed_system_unit: true,
            installed_user_unit: false,
        };
        let usr = ProvisionReceipt {
            mode: "login_user".into(),
            target_user: "ben".into(),
            created_dedicated_user: false,
            installed_sudoers: false,
            enabled_linger: true,
            installed_usr_local_bin: false,
            installed_quic_wrapper: true,
            installed_system_unit: false,
            installed_user_unit: true,
        };
        let sb64 = base64::engine::general_purpose::STANDARD.encode(serde_json::to_vec(&sys).unwrap());
        let ub64 = base64::engine::general_purpose::STANDARD.encode(serde_json::to_vec(&usr).unwrap());
        let combined = decode_and_merge_receipts(&sb64, &ub64).unwrap();
        assert!(combined.created_dedicated_user);
        assert!(combined.enabled_linger);
        assert!(combined.installed_system_unit);
        assert!(combined.installed_user_unit);
    }

    #[test]
    fn deprovision_disables_linger_only_when_receipt_created_it_and_no_rex() {
        let probe = DeprovisionProbe {
            is_local: true,
            os: "Linux".into(),
            arch: "x86_64".into(),
            distro: "Fedora 44".into(),
            login_user: "ben".into(),
            login_home: "/home/ben".into(),
            is_root: false,
            has_sudo: true,
            passwordless_sudo: false,
            has_system_unit: false,
            has_template_unit: false,
            system_unit_active: false,
            has_user_unit: true,
            user_unit_active: true,
            has_usr_local_factoryd: true,
            has_usr_local_of: true,
            has_user_quic_wrapper: true,
            has_user_of_link: true,
            has_user_state_dir: true,
            dedicated_user_exists: false,
            has_dedicated_sudoers: false,
            has_system_receipt_dir: false,
            linger_enabled: true,
            rex_detected: false,
            receipt: Some(ProvisionReceipt {
                mode: "login_user".into(),
                target_user: "ben".into(),
                created_dedicated_user: false,
                installed_sudoers: false,
                enabled_linger: true,
                installed_usr_local_bin: true,
                installed_quic_wrapper: true,
                installed_system_unit: false,
                installed_user_unit: true,
            }),
        };
        let req = DeprovisionRequest { host_id: "local".into(), label: "This Computer (local)".into(), target: SetupTarget::Local, remove_data_and_user: true };
        let steps = plan_deprovision(&probe, &req).unwrap();
        let ids: Vec<&str> = steps.iter().map(|s| s.id).collect();
        assert_eq!(ids, vec!["rm-user-service", "disable-linger", "rm-user-wrappers", "rm-system-binaries", "rm-user-state", "verify-clean"]);
        assert!(probe.needs_sudo_password(&steps));
    }

    #[test]
    fn rerun_setup_merges_existing_receipt_so_deprovision_still_removes_created_user_and_linger() {
        // First run created olo-agent-factory and failed partway; retry inspects the host and
        // now sees `dedicated_user_exists == true` plus the existing receipt written before step 1.
        let prev = ProvisionReceipt {
            mode: "dedicated".into(),
            target_user: DEFAULT_HOST_USER.into(),
            created_dedicated_user: true,
            installed_sudoers: true,
            enabled_linger: true,
            installed_usr_local_bin: true,
            installed_quic_wrapper: false,
            installed_system_unit: false,
            installed_user_unit: false,
        };
        let mut retry_probe = sample_probe(false);
        retry_probe.dedicated_user_exists = true;
        retry_probe.linger_enabled = true;
        retry_probe.existing_receipt = Some(prev.clone());
        let req = sample_req(SetupTarget::Remote { address: "ben@15.204.241.82".into(), auth: SshAuth::Auto }, SetupMode::DedicatedUser);
        let retry_steps = plan_setup(&retry_probe, &req).unwrap();
        let merged = merge_provision_receipt(retry_probe.existing_receipt.as_ref(), &retry_probe, &req, &retry_steps);
        assert!(merged.created_dedicated_user, "retry MUST preserve created_dedicated_user=true");
        assert!(merged.installed_sudoers, "retry MUST preserve installed_sudoers=true");
        assert!(merged.enabled_linger, "retry MUST preserve enabled_linger=true");

        // Now confirm deprovision using that merged receipt still removes the dedicated user!
        let dprobe = DeprovisionProbe {
            is_local: false,
            os: "Linux".into(),
            arch: "x86_64".into(),
            distro: "Ubuntu 24.04.2 LTS".into(),
            login_user: "ben".into(),
            login_home: "/home/ben".into(),
            is_root: false,
            has_sudo: true,
            passwordless_sudo: true,
            has_system_unit: true,
            has_template_unit: false,
            system_unit_active: true,
            has_user_unit: false,
            user_unit_active: false,
            has_usr_local_factoryd: true,
            has_usr_local_of: true,
            has_user_quic_wrapper: false,
            has_user_of_link: false,
            has_user_state_dir: false,
            dedicated_user_exists: true,
            has_dedicated_sudoers: true,
            has_system_receipt_dir: true,
            linger_enabled: true,
            rex_detected: false,
            receipt: Some(merged),
        };
        let dreq = DeprovisionRequest {
            host_id: "h1".into(),
            label: "ShiftUp Server".into(),
            target: SetupTarget::Remote { address: "ben@15.204.241.82".into(), auth: SshAuth::Auto },
            remove_data_and_user: true,
        };
        let dsteps = plan_deprovision(&dprobe, &dreq).unwrap();
        let dids: Vec<&str> = dsteps.iter().map(|s| s.id).collect();
        assert!(dids.contains(&"rm-dedicated-user"), "deprovision must still remove dedicated user after retry: {dids:?}");
        assert!(dids.contains(&"disable-linger"), "deprovision must still disable linger after retry when no Rex: {dids:?}");
    }
}
