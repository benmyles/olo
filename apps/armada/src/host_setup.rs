//! Zero-manual-steps host onboarding engine for Olo Agent Armada.
//!
//! Handles both:
//! - **Remote Linux hosts over SSH** (prereq: SSH key for a user with sudo access), and
//! - **This Computer (local Linux)** (prereq: your local user with sudo access).
//!
//! Design mirrors Olo Rex's transparent provisioning model:
//! 1. [`inspect_host`] probes OS, architecture, systemd, sudo capability, existing
//!    `olo-armadad` / `oa`, Olo Rex presence, installed agent CLIs, and (for SSH)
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
use olo_armada_proto::DEFAULT_HOST_USER;
use olo_host_setup::BRUSH;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::config::{HostEntry, LocalUserConfig, SshAuth};
use crate::transport::{ArmadaConn, ExecOutput, SshClientHandler, connect_and_auth_ssh, default_host_label, parse_ssh_address, sh_escape, ssh_exec};

const RELEASE_DOWNLOAD_BASE: &str = "https://github.com/benmyles/olo/releases/latest/download";
const INSTALL_BIN_PATH: &str = "/usr/local/bin/olo-armadad";
const INSTALL_CLI_PATH: &str = "/usr/local/bin/oa";
const SYSTEM_RECEIPT_PATH: &str = "/etc/olo-agent-armada/provision-receipt.json";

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
    /// brush was put on the host by set-up (none was there): Deprovision takes it off
    /// again once no account signs in to it.
    #[serde(default)]
    pub installed_brush: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetupMode {
    /// Dedicated isolated Linux account (`olo-agent-armada`) with system systemd unit.
    DedicatedUser,
    /// Reuse the login/local user in place with a lingering systemd user unit
    /// (preserves existing repos, CLIs, SSH keys, and Token Pool without touching Olo Rex).
    LoginUser,
}

impl SetupMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::DedicatedUser => "Dedicated olo-agent-armada user",
            Self::LoginUser => "Use login user in place",
        }
    }

    pub fn description(self, is_local: bool) -> &'static str {
        match (self, is_local) {
            (Self::DedicatedUser, false) => "Creates an isolated olo-agent-armada user and system daemon. Your account and Olo\u{00a0}Rex stay untouched.",
            (Self::DedicatedUser, true) => "Creates an isolated olo-agent-armada user and system daemon on this computer.",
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
    /// The entry this sets up again (a host already listed: updated, mended, or set up
    /// anew after a deprovision); none for a new host. Its entry keeps its id.
    pub host_id: Option<String>,
    pub label: String,
    pub target: SetupTarget,
    pub mode: SetupMode,
    /// Only used in `DedicatedUser` mode; defaults to false (least privilege).
    pub allow_dedicated_sudo: bool,
    /// Operator identity saved into config and verified on connect.
    pub user: LocalUserConfig,
    /// The entry's SSH keys permission ([`HostEntry::ssh_keys`]): kept when a host is set
    /// up again, on for a new one.
    pub ssh_keys: bool,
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
    pub armadad_installed_path: Option<String>,
    pub armadad_version: Option<String>,
    /// SHA-256 of the daemon installed on the host, to tell another build from ours.
    pub armadad_sha256: Option<String>,
    /// Bubblewrap, which every agent's sandbox is made with (the daemon starts none without it).
    pub bwrap_installed: bool,
    /// The host's package manager (`dnf`, `apt-get`, `pacman` or `zypper`), to install it with.
    pub pkg_manager: Option<String>,
    /// What an Agent Screen draws with is on the host: Mesa's EGL and its software renderer,
    /// and the system libraries Olo's session is linked against (a server has none of them).
    pub screen_libs: bool,
    /// brush is at `/usr/local/bin/brush`, and the shell the dedicated account signs in to.
    pub brush_installed: bool,
    pub dedicated_shell: Option<String>,
    pub oa_installed: bool,
    pub dedicated_user_exists: bool,
    pub dedicated_key_authorized: bool,
    /// The dedicated account's own services run with nobody signed in to it (systemd
    /// lingering): what keeps its Token Pool serving its agents.
    pub dedicated_linger: bool,
    pub quic_wrapper_ready: bool,
    pub linger_enabled: bool,
    pub service_active: bool,
    pub service_enabled: bool,
    /// The daemon's unit puts no limit on how many tasks run under it (`TasksMax=infinity`).
    /// Every agent, every build an agent runs and every program of every Agent Screen is a
    /// task of the daemon's unit, and systemd's default for a service is 15% of the
    /// system's: a screen's own programs could start no thread ("failed to spawn thread:
    /// Resource temporarily unavailable") on a host with a handful of agents.
    pub service_unbounded: bool,
    /// The daemon's unit stops being restarted after [`START_LIMIT_BURST`] starts in two
    /// minutes. One from before it did restarted a daemon that couldn't start every two
    /// seconds for good (a fault that can't mend itself: a state folder it can't write,
    /// a program the host can't run).
    pub service_start_limited: bool,
    pub daemon_healthy: bool,
    pub rex_detected: bool,
    pub installed_clis: Vec<String>,
    /// OpenSSH public key line that succeeded during SSH auth (auto-installed for dedicated user).
    pub authenticated_pubkey: Option<String>,
    /// Matching-arch local `olo-armadad` binary path (if present on the client machine).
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
    CreateDedicatedUser {
        user: String,
        pubkey: Option<String>,
        allow_sudo: bool,
    },
    InstallBinaryFromLocal {
        local_path: PathBuf,
        sha256_hex: String,
        staging_path: String,
    },
    InstallBinaryFromRelease {
        arch: String,
        fetcher: Fetcher,
    },
    /// Give the dedicated account brush as its shell, installing brush first where the host
    /// has none (`olo_host_setup::brush_install_script`, as Rex's host tuning does).
    InstallShell {
        user: String,
        install: bool,
    },
    /// Install bubblewrap with the host's package manager.
    InstallSandbox {
        manager: String,
    },
    /// Install what an Agent Screen draws with, with the host's package manager: each
    /// package the manager knows, and no failure for one it doesn't (the Agent Screens tab
    /// says what the host still lacks, in the words of Olo's helper there).
    InstallScreenLibraries {
        manager: String,
    },
    /// Have the running daemon take up the build just installed (`systemctl reload`: it
    /// re-executes itself holding every agent's terminal), and see that it did.
    ReloadDaemon {
        target_user: String,
        as_dedicated: bool,
        sha256_hex: String,
    },
    InstallQuicWrapper {
        target_user: String,
        target_home: String,
        bind_ip: String,
        needs_root: bool,
    },
    InstallDedicatedService {
        user: String,
    },
    EnableUserLinger {
        user: String,
    },
    InstallLoginUserService {
        target_home: String,
    },
    VerifyDaemon {
        target_user: String,
        as_dedicated: bool,
    },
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
            detail: "Olo Agent Armada's host daemon (olo-armadad) runs on Linux with systemd. Choose a Linux host over SSH or run on a Linux machine.".into(),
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
            detail: "No systemctl was found on this host, so olo-armadad cannot be installed as a persistent service automatically.".into(),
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
        if need_user || need_key || req.allow_dedicated_sudo || !probe.dedicated_linger {
            let action =
                StepAction::CreateDedicatedUser { user: DEFAULT_HOST_USER.to_owned(), pubkey: if need_key { probe.authenticated_pubkey.clone() } else { None }, allow_sudo: req.allow_dedicated_sudo };
            steps.push(SetupStep {
                id: "dedicated-user",
                title: if need_user {
                    format!("Create isolated {DEFAULT_HOST_USER} user and authorize SSH key")
                } else if need_key {
                    format!("Authorize your SSH key on {DEFAULT_HOST_USER}")
                } else {
                    format!("Bring the {DEFAULT_HOST_USER} account up to date")
                },
                detail: "Creates a dedicated account for Agent Armada so your own Linux user and Olo\u{00a0}Rex stay untouched.".into(),
                needs_root: true,
                preview_cmd: render_step_script(&action, probe.is_local, true),
                action,
            });
        }
    }

    // 2. Install `olo-armadad` + `oa` symlink at `/usr/local/bin/`: where there is none, and
    //    where the one there is another build than the one this computer carries (a host set
    //    up by an older Agent Armada never had what a newer one asks of it otherwise).
    let local_sha = probe.local_binary_path.as_ref().and_then(|p| file_sha256_hex(p).ok());
    let installed = probe.armadad_installed_path.as_deref() == Some(INSTALL_BIN_PATH) && probe.oa_installed;
    let another_build = installed && local_sha.is_some() && probe.armadad_sha256.is_some() && local_sha != probe.armadad_sha256;
    let need_binary = !installed || another_build;
    if need_binary {
        if let Some(local_path) = &probe.local_binary_path {
            let sha = local_sha.clone().unwrap_or_default();
            let staging_path = if probe.is_local { String::new() } else { format!("/var/tmp/olo-armadad-upload-{}", olo_armada_proto::now_ms()) };
            let action = StepAction::InstallBinaryFromLocal { local_path: local_path.clone(), sha256_hex: sha, staging_path };
            steps.push(SetupStep {
                id: "install-binary",
                title: if another_build { "Update olo-armadad and the \u{201c}oa\u{201d} command".into() } else { "Install olo-armadad and the \u{201c}oa\u{201d} command".into() },
                detail: if probe.is_local {
                    "Copies the olo-armadad this app carries to /usr/local/bin and links /usr/local/bin/oa.".into()
                } else {
                    "Uploads the olo-armadad this app carries for the host’s machine, verifies its SHA-256 checksum, installs /usr/local/bin/olo-armadad, and links /usr/local/bin/oa.".into()
                },
                needs_root: true,
                preview_cmd: render_step_script(&action, probe.is_local, true),
                action,
            });
        } else {
            let Some(fetcher) = probe.fetcher else {
                return Err(CantReason {
                    title: "Cannot download olo-armadad on this host".into(),
                    detail: "Neither curl nor wget was found on the target host, and no matching-architecture local olo-armadad binary is available to upload.".into(),
                });
            };
            let action = StepAction::InstallBinaryFromRelease { arch: release_arch.to_owned(), fetcher };
            steps.push(SetupStep {
                id: "install-binary",
                title: "Download and install olo-armadad and the \u{201c}oa\u{201d} command".into(),
                detail: "Downloads the release binary and SHA-256 file into a temporary directory, verifies the checksum, installs /usr/local/bin/olo-armadad, and links /usr/local/bin/oa.".into(),
                needs_root: true,
                preview_cmd: render_step_script(&action, probe.is_local, true),
                action,
            });
        }
    }

    // 2b. Bubblewrap: every agent runs in a sandbox made with it (the daemon's own state is
    //     closed to them), and the daemon starts none without it.
    if !probe.bwrap_installed {
        let Some(manager) = probe.pkg_manager.clone() else {
            return Err(CantReason {
                title: "Bubblewrap is needed on this host".into(),
                detail: "Agents run in a sandbox made with bubblewrap (bwrap), and none of dnf, apt-get, pacman or zypper was found to install it with. Install bubblewrap on the host, then set it up again.".into(),
            });
        };
        let action = StepAction::InstallSandbox { manager };
        steps.push(SetupStep {
            id: "install-sandbox",
            title: "Install bubblewrap, the agents\u{2019} sandbox".into(),
            detail: "Agents run in a sandbox that hides the daemon\u{2019}s own state and vault key from them. The daemon starts no agent without it.".into(),
            needs_root: true,
            preview_cmd: render_step_script(&action, probe.is_local, true),
            action,
        });
    }

    // 2b'. What an Agent Screen draws with. A screen is a whole Olo session on the host, drawn
    //      in software: Mesa and a handful of system libraries a server doesn't come with,
    //      which only root can install (Olo itself goes under the account, from the app's
    //      Agent Screens tab, and needs none). Where the host has no package manager the app
    //      knows, the tab says what is missing instead. (The look doesn't ask for
    //      libdisplay-info, which the step installs where the host's packages have it:
    //      Debian 12 and Ubuntu 22.04 have none, and were offered this step again every
    //      time they were set up. The tab names it if it is what a screen lacks.)
    if !probe.screen_libs
        && let Some(manager) = probe.pkg_manager.clone()
    {
        let action = StepAction::InstallScreenLibraries { manager };
        steps.push(SetupStep {
            id: "install-screen-libraries",
            title: "Install what Agent Screens draw with".into(),
            detail: "A screen is a whole Olo desktop of an agent\u{2019}s own, drawn in software on the host. This installs Mesa\u{2019}s software renderer and the system libraries it needs (about 150 MB); Olo itself is put under the account later, from the Agent Screens tab.".into(),
            needs_root: true,
            preview_cmd: render_step_script(&action, probe.is_local, true),
            action,
        });
    }

    // 2c. brush as the dedicated account's shell (Ben, 2026-12-04: "when setting up the host
    //     have it install and set brush as the shell for the olo armada user"): what its
    //     terminals open, and what its agents' commands run in. An account of the person's
    //     own (the login-user mode) keeps the shell they chose.
    if req.mode == SetupMode::DedicatedUser && probe.dedicated_shell.as_deref() != Some(BRUSH) {
        let action = StepAction::InstallShell { user: DEFAULT_HOST_USER.to_owned(), install: !probe.brush_installed };
        steps.push(SetupStep {
            id: "install-shell",
            title: if probe.brush_installed { format!("Make brush {DEFAULT_HOST_USER}\u{2019}s shell") } else { format!("Install brush and make it {DEFAULT_HOST_USER}\u{2019}s shell") },
            detail: format!(
                "brush {} is downloaded from its project on GitHub, checked against the build Olo knows, and tried before the account is given it. Your own account\u{2019}s shell is not changed.",
                olo_host_setup::BRUSH_VERSION
            ),
            needs_root: true,
            preview_cmd: render_step_script(&action, probe.is_local, true),
            action,
        });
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
            detail: format!("Writes {target_home}/.local/bin/olo-armadad setting OLO_ARMADA_QUIC_BIND=\"{bind_ip}:0\" (never 0.0.0.0) and execing {INSTALL_BIN_PATH}."),
            needs_root,
            preview_cmd: render_step_script(&action, probe.is_local, true),
            action,
        });
    }

    // 4. Systemd unit + linger + start.
    match req.mode {
        SetupMode::DedicatedUser => {
            if service_step_needed(probe) {
                let action = StepAction::InstallDedicatedService { user: target_user.clone() };
                steps.push(SetupStep {
                    id: "systemd-system",
                    title: "Install and start olo-armadad.service".into(),
                    detail: "Installs the systemd service (KillMode=process, SIGURG hot-upgrade), starts it, and waits for the daemon to answer.".into(),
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
                    detail: "Keeps your olo-armadad user daemon and agent trees running across SSH disconnects and reboots.".into(),
                    needs_root: true,
                    preview_cmd: render_step_script(&action, probe.is_local, true),
                    action,
                });
            }
            if service_step_needed(probe) {
                let action = StepAction::InstallLoginUserService { target_home: target_home.clone() };
                steps.push(SetupStep {
                    id: "systemd-user",
                    title: format!("Install and start user olo-armadad.service for {target_user}"),
                    detail: format!("Writes {target_home}/.config/systemd/user/olo-armadad.service alongside (never touching) Olo\u{00a0}Rex."),
                    needs_root: false,
                    preview_cmd: render_step_script(&action, probe.is_local, true),
                    action,
                });
            }
        }
    }

    // 4b. A daemon that was running takes up the build just installed, its agents kept.
    if another_build
        && probe.service_active
        && let Some(sha) = local_sha
    {
        let as_dedicated = req.mode == SetupMode::DedicatedUser;
        let action = StepAction::ReloadDaemon { target_user: target_user.clone(), as_dedicated, sha256_hex: sha };
        steps.push(SetupStep {
            id: "reload-daemon",
            title: "Switch the running daemon to the new build".into(),
            detail: "Reloads olo-armadad.service: the daemon re-executes itself and keeps every agent and terminal running. (A daemon from before in-place updates is restarted instead; its agents can be resumed.)".into(),
            needs_root: as_dedicated,
            preview_cmd: render_step_script(&action, probe.is_local, true),
            action,
        });
    }

    // 5. Verify daemon health if any setup steps ran or daemon isn't healthy yet.
    if !steps.is_empty() || !probe.daemon_healthy {
        let as_dedicated = req.mode == SetupMode::DedicatedUser;
        let action = StepAction::VerifyDaemon { target_user, as_dedicated };
        steps.push(SetupStep {
            id: "verify-daemon",
            title: "Verify olo-armadad is healthy".into(),
            detail: "Checks that the daemon socket responds to \u{201c}oa status --json\u{201d} and is ready to accept connections.".into(),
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

/// Whether the step that installs and starts the service is part of the plan: not only when the
/// unit is missing or stopped, but whenever the daemon doesn't answer. A daemon that can't start
/// is restarted by systemd every two seconds, and between two tries its unit reads "active": a
/// plan made from the unit's state alone could leave the one step that repairs it out, so Try
/// Again would verify, fail, and never mend anything. The step is idempotent (a daemon that is
/// running is never restarted), so planning it for one that answers to nobody we can ask as
/// (a sudo that wants a password) costs nothing.
/// The unit is written (again) where the service isn't there and answering, and where it
/// is but its unit is one from before it said `TasksMax=infinity` or bounded its
/// restarts (written again, it takes the new limits at once: the daemon that runs is not
/// restarted).
fn service_step_needed(probe: &HostProbe) -> bool {
    !probe.service_active || !probe.service_enabled || !probe.daemon_healthy || !probe.service_unbounded || !probe.service_start_limited
}

/// How many times the daemon's unit is started in two minutes before systemd leaves it
/// failed (`StartLimitBurst`, with `StartLimitIntervalSec=120`): restarted every two
/// seconds, a daemon that can't start is given up on after a quarter of a minute.
const START_LIMIT_BURST: u32 = 8;

/// A file panel for a private key, opened on the account's `~/.ssh` (its home where it has
/// none): `chosen` is told the file picked, as a key file's field shows it (`~/…` for
/// what is under the home). The field was the only way to say which: a path to type from
/// memory. Answers on the panel's looper.
pub fn choose_key_file(chosen: impl FnOnce(String) + Send + 'static) {
    use olo_kit::file_panel::{self, FilePanel, PanelResult};
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let ssh = home.join(".ssh");
    file_panel::show("Choose a Private Key", FilePanel::open(if ssh.is_dir() { ssh } else { home.clone() }), move |answer| {
        if let PanelResult::Chosen(path) = answer.result {
            chosen(match path.strip_prefix(&home) {
                Ok(rest) if !home.as_os_str().is_empty() => format!("~/{}", rest.display()),
                _ => path.display().to_string(),
            });
        }
    });
}

/// The daemon this app has for a host whose machine is `target_arch`, as a file: the one
/// it carries, built static for that machine (any Linux of it runs it, whatever its C
/// library; an arm64 host too, from an x86 computer), kept under the person's cache
/// folder to be sent from; else, for a host of this computer's own machine, this
/// computer's own build of it (linked to this computer's C library: an older host can't
/// start it).
pub fn find_local_armadad_binary(target_arch: &str) -> Option<PathBuf> {
    fn norm(a: &str) -> &str {
        match a {
            "amd64" => "x86_64",
            "arm64" => "aarch64",
            other => other,
        }
    }
    if let Some(carried) = carried_daemon_file(norm(target_arch)) {
        return Some(carried);
    }
    if !cfg!(target_os = "linux") {
        return None;
    }
    let local_arch = std::env::consts::ARCH;
    if norm(local_arch) != norm(target_arch) {
        return None;
    }
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join("olo-armadad"));
    }
    candidates.push(PathBuf::from(INSTALL_BIN_PATH));
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        candidates.push(PathBuf::from(&home).join(".local/bin/olo-armadad-bin"));
    }
    candidates.into_iter().find(|cand| cand.is_file() && is_elf_binary(cand))
}

/// What the plan says it uploads: the daemon the app carries, by its machine (its file
/// is a long name in the cache folder, which ran out of the plan's box), or a file of
/// the person's, its home said `~`.
fn upload_said(local_path: &Path) -> String {
    let name = local_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    for arch in ["x86_64", "aarch64"] {
        if name.starts_with(&format!("olo-armadad-{arch}-")) {
            return format!("olo-armadad for {arch}, carried in this app");
        }
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).filter(|h| !h.as_os_str().is_empty());
    match home.and_then(|h| local_path.strip_prefix(&h).ok().map(|rest| format!("~/{}", rest.display()))) {
        Some(short) => short,
        None => local_path.display().to_string(),
    }
}

/// The daemon carried for `arch` hosts (`olo_armadad_carried`), as a file under the
/// person's cache folder (`$XDG_CACHE_HOME/olo-agent-armada/daemon`), where set-up reads
/// what it sends. None where the app carries none for that machine.
fn carried_daemon_file(arch: &str) -> Option<PathBuf> {
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").filter(|dir| !dir.is_empty()).map(|home| PathBuf::from(home).join(".cache")))?;
    carried_daemon_file_in(&cache.join("olo-agent-armada/daemon"), arch)
}

/// [`carried_daemon_file`], kept in `dir`: written once to a file named by its build;
/// builds kept there from before are removed. None where the file can't be written.
fn carried_daemon_file_in(dir: &Path, arch: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;
    let bytes = olo_armadad_carried::for_machine(arch)?;
    let name = format!("olo-armadad-{arch}-{}", olo_armadad_carried::ID);
    let file = dir.join(&name);
    if std::fs::metadata(&file).is_ok_and(|meta| meta.is_file() && meta.len() == bytes.len() as u64) {
        return Some(file);
    }
    std::fs::create_dir_all(dir).ok()?;
    let tmp = dir.join(format!(".{name}.{}", std::process::id()));
    let written = std::fs::write(&tmp, bytes).and_then(|()| std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))).and_then(|()| std::fs::rename(&tmp, &file));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
        return None;
    }
    // (Another build's, of this machine: nothing sends it any more.)
    let ours = format!("olo-armadad-{arch}-");
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let other = entry.file_name();
        if other.to_string_lossy().starts_with(&ours) && other.to_string_lossy() != name {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    Some(file)
}

/// Whether the daemon a host runs (`status`) is another build than the one this app
/// carries for that host's machine: set-up run again would update it. False where this
/// app carries none for it (nothing to update it with).
pub fn daemon_is_behind(status: &olo_armada_proto::DaemonStatus) -> bool {
    // (A daemon from before it said its machine is on the one kind there was: this one's.)
    let arch = status.arch.as_deref().unwrap_or(std::env::consts::ARCH);
    let Some(ours) = find_local_armadad_binary(arch) else { return false };
    // (Read once a path: tens of megabytes, hashed.)
    static SUMS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<PathBuf, Option<String>>>> = std::sync::OnceLock::new();
    let mut sums = SUMS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    let Some(our_sum) = sums.entry(ours.clone()).or_insert_with(|| file_sha256_hex(&ours).ok()).clone() else { return false };
    status.build_sha256.as_deref() != Some(our_sum.as_str())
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
  echo "ARMADAD_PATH={INSTALL_BIN_PATH}"
  echo "ARMADAD_VER=$("{INSTALL_BIN_PATH}" --version 2>/dev/null | head -n1 || true)"
elif command -v olo-armadad >/dev/null 2>&1; then
  FP=$(command -v olo-armadad)
  echo "ARMADAD_PATH=$FP"
  echo "ARMADAD_VER=$("$FP" --version 2>/dev/null | head -n1 || true)"
else
  echo "ARMADAD_PATH="
  echo "ARMADAD_VER="
fi
echo "ARMADAD_SHA=$([ -r "{INSTALL_BIN_PATH}" ] && sha256sum "{INSTALL_BIN_PATH}" 2>/dev/null | cut -d' ' -f1)"
echo "BWRAP=$(command -v bwrap >/dev/null 2>&1 && echo 1 || echo 0)"
PKG=""
for m in dnf apt-get pacman zypper; do
  if command -v "$m" >/dev/null 2>&1; then PKG="$m"; break; fi
done
echo "PKG=$PKG"
LIBS=$( (ldconfig -p || /sbin/ldconfig -p || /usr/sbin/ldconfig -p) 2>/dev/null )
SCREEN_LIBS=1
for l in libEGL.so.1 libEGL_mesa.so.0 libwayland-server.so.0 libwayland-client.so.0 libgbm.so.1 libinput.so.10 libseat.so.1 libpixman-1.so.0 libpipewire-0.3.so.0 libxkbcommon.so.0 libvulkan.so.1 libvulkan_lvp.so; do
  case "$LIBS" in *"$l"*) ;; *) SCREEN_LIBS=0;; esac
done
ls /usr/lib64/libgallium* /usr/lib/*/libgallium* /usr/lib/libgallium* /usr/lib64/dri/swrast_dri.so /usr/lib/*/dri/swrast_dri.so >/dev/null 2>&1 || ls /usr/lib64/libgallium* /usr/lib/*/libgallium* /usr/lib/libgallium* /usr/lib64/dri/swrast_dri.so /usr/lib/*/dri/swrast_dri.so 2>/dev/null | grep -q . || SCREEN_LIBS=0
echo "SCREEN_LIBS=$SCREEN_LIBS"
echo "BRUSH=$([ -x "{BRUSH}" ] && echo 1 || echo 0)"
echo "DEDICATED_SHELL=$(getent passwd {DEFAULT_HOST_USER} 2>/dev/null | cut -d: -f7)"
echo "OA_INSTALLED=$([ -x "{INSTALL_CLI_PATH}" ] && echo 1 || echo 0)"
echo "DEDICATED_EXISTS=$(id -u {DEFAULT_HOST_USER} >/dev/null 2>&1 && echo 1 || echo 0)"
if command -v loginctl >/dev/null 2>&1 && loginctl list-users >/dev/null 2>&1; then
  echo "DEDICATED_LINGER=$([ -e /var/lib/systemd/linger/{DEFAULT_HOST_USER} ] && echo 1 || echo 0)"
else
  echo "DEDICATED_LINGER=1"
fi
BLOB='{key_blob_escaped}'
# (The account's own folder: read as it, where sudo asks nothing; one who must be asked
# for a password can't look, and the step that authorizes the key changes nothing then.)
KEYS="/home/{DEFAULT_HOST_USER}/.ssh/authorized_keys"
if [ -n "$BLOB" ] && {{ grep -Fq "$BLOB" "$KEYS" 2>/dev/null || sudo -n grep -Fq "$BLOB" "$KEYS" 2>/dev/null; }}; then
  echo "DEDICATED_KEY=1"
else
  echo "DEDICATED_KEY=0"
fi
if [ "{mode_tag}" = "dedicated" ]; then
  WRAP="/home/{DEFAULT_HOST_USER}/.local/bin/olo-armadad"
  # (As root where who signed in can't ask: a host with no system bus, a minimal
  # install, answers systemctl to root alone, and its service was "not there" on every
  # look.)
  sysd() {{ systemctl "$@" 2>/dev/null || sudo -n systemctl "$@" 2>/dev/null; }}
  SVC_ACT=$(sysd is-active olo-armadad.service >/dev/null 2>&1 && echo 1 || echo 0)
  SVC_EN=$(sysd is-enabled olo-armadad.service >/dev/null 2>&1 && echo 1 || echo 0)
  SVC_TASKS=$(sysd show olo-armadad.service -p TasksMax --value)
  SVC_BURST=$(sysd show olo-armadad.service -p StartLimitBurst --value)
  HEALTH=$(sudo -n -u {DEFAULT_HOST_USER} -H "{INSTALL_CLI_PATH}" status --json >/dev/null 2>&1 && echo 1 || echo 0)
else
  WRAP="$HOME/.local/bin/olo-armadad"
  export XDG_RUNTIME_DIR="${{XDG_RUNTIME_DIR:-/run/user/$(id -u)}}"
  SVC_ACT=$(systemctl --user is-active olo-armadad.service >/dev/null 2>&1 && echo 1 || echo 0)
  SVC_EN=$(systemctl --user is-enabled olo-armadad.service >/dev/null 2>&1 && echo 1 || echo 0)
  SVC_TASKS=$(systemctl --user show olo-armadad.service -p TasksMax --value 2>/dev/null)
  SVC_BURST=$(systemctl --user show olo-armadad.service -p StartLimitBurst --value 2>/dev/null)
  HEALTH=$("{INSTALL_CLI_PATH}" status --json >/dev/null 2>&1 && echo 1 || echo 0)
fi
# (The dedicated account's home is closed to who signed in on most systems: the wrapper
# is looked for as root then, as the key above is. Without that it was "not there" on
# every look, and a host that was set up was offered its step again each time.)
if {{ [ -x "$WRAP" ] && grep -q 'OLO_ARMADA_QUIC_BIND' "$WRAP" 2>/dev/null; }} || sudo -n sh -c '[ -x "$1" ] && grep -q OLO_ARMADA_QUIC_BIND "$1"' sh "$WRAP" 2>/dev/null; then
  echo "QUIC_WRAP=1"
else
  echo "QUIC_WRAP=0"
fi
echo "SVC_ACTIVE=$SVC_ACT"
echo "SVC_ENABLED=$SVC_EN"
echo "SVC_UNBOUNDED=$([ "$SVC_TASKS" = "infinity" ] && echo 1 || echo 0)"
echo "SVC_START_LIMITED=$([ "$SVC_BURST" = "{START_LIMIT_BURST}" ] && echo 1 || echo 0)"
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
if [ -r "$HOME/.local/state/olo-armada/provision-receipt.json" ]; then
  echo "USR_RECEIPT_B64=$(base64 -w0 "$HOME/.local/state/olo-armada/provision-receipt.json" 2>/dev/null || base64 "$HOME/.local/state/olo-armada/provision-receipt.json" | tr -d '\n')"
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

/// Decode both system (`/etc/olo-agent-armada/provision-receipt.json`) and user
/// (`~/.local/state/olo-armada/provision-receipt.json`) receipts and OR-merge their
/// creation flags so switching between dedicated and login-user modes never hides
/// what Agent Armada originally created.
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
            installed_brush: a.installed_brush || b.installed_brush,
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
    let armadad_installed_path = {
        let s = get("ARMADAD_PATH");
        if s.is_empty() { None } else { Some(s) }
    };
    let armadad_version = {
        let s = get("ARMADAD_VER");
        if s.is_empty() { None } else { Some(s) }
    };
    let installed_clis = get("CLIS").split_whitespace().map(str::to_owned).collect();
    let some = |k: &str| Some(get(k)).filter(|v| !v.is_empty());
    let local_binary_path = find_local_armadad_binary(&arch);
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
        armadad_installed_path,
        armadad_version,
        armadad_sha256: some("ARMADAD_SHA"),
        bwrap_installed: flag("BWRAP"),
        pkg_manager: some("PKG"),
        screen_libs: flag("SCREEN_LIBS"),
        brush_installed: flag("BRUSH"),
        dedicated_shell: some("DEDICATED_SHELL"),
        oa_installed: flag("OA_INSTALLED"),
        dedicated_user_exists: flag("DEDICATED_EXISTS"),
        dedicated_key_authorized: flag("DEDICATED_KEY"),
        dedicated_linger: flag("DEDICATED_LINGER"),
        quic_wrapper_ready: flag("QUIC_WRAP"),
        linger_enabled: flag("LINGER"),
        service_active: flag("SVC_ACTIVE"),
        service_enabled: flag("SVC_ENABLED"),
        service_unbounded: flag("SVC_UNBOUNDED"),
        service_start_limited: flag("SVC_START_LIMITED"),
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
/// never forgets that Agent Armada originally created `olo-agent-armada` or enabled linger.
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
        installed_brush: false,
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
        installed_brush: prev.installed_brush || (has("install-shell") && !probe.brush_installed),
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
        id: match &req.host_id {
            Some(id) => id.clone(),
            None if req.target.is_local() => "local".into(),
            None => format!("host-{}", olo_armada_proto::now_ms()),
        },
        label,
        address: final_address,
        ssh_key_op_ref: legacy_op,
        ssh_auth,
        socket_path: None,
        admin_address,
        setup_mode: Some(mode_tag),
        ssh_keys: req.ssh_keys,
    };

    // Final end-to-end connection verification (Local socket, CNSA 2.0 QUIC, or SSH Tunnel fallback).
    let (conn, hello) = ArmadaConn::connect(&host_entry, &req.user).map_err(|e| SetupFailure {
        title: "Daemon Started, but Connecting Failed".into(),
        detail: "Agent Armada installed and started olo-armadad, but the client could not complete the final handshake.".into(),
        output: e,
        is_cant: false,
        changed_host: true,
        sudo_rejected: false,
        completed_steps: completed,
    })?;
    let daemon_version = match hello {
        olo_armada_proto::ResponseData::Hello { status, .. } => status.version,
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
                    detail: "Enter an SSH address such as user@host or user@host:2222.".into(),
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
            let (ssh, info) = rt.block_on(connect_and_auth_ssh(&user, &host, port, auth, key_passphrase, None)).map_err(|e| SetupFailure {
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
/// uploading a matching-architecture local `olo-armadad` binary to a remote host.
pub fn remote_upload_script(staging_path: &str) -> String {
    let st = sh_escape(staging_path);
    format!("cat > '{st}' \\\n  && chmod 0755 '{st}'")
}

/// Directories of account `user`'s that a step run as root needs, each named, parents first.
/// `install -d` gives the owner and mode it is told to only to the directories it is named: a
/// parent it has to make on the way is root's. `~/.local`, made that way for `~/.local/bin`,
/// was one the account couldn't write in, so its daemon (whose state is `~/.local/state`) could
/// never start and systemd restarted it for good (2026-12-04, the first host set up for real).
/// Naming one that is already there gives it back to the account, which is how setting a host
/// up again mends one left that way.
fn owned_dirs_cmd(user: &str, dirs: &[String]) -> String {
    let u = sh_escape(user);
    let mut cmd = format!("install -d -o '{u}' -g '{u}' -m 0755");
    for dir in dirs {
        cmd.push_str(&format!(" \\\n  '{}'", sh_escape(dir)));
    }
    cmd
}

/// How long a step waits for the daemon to answer after starting it (or finding it started).
const DAEMON_ANSWER_SECS: u32 = 10;

/// The command that asks the daemon how it is, as the account it runs as. A step for the
/// dedicated account runs as root, and root becomes that account with `runuser` (util-linux,
/// on every systemd host), not `sudo -u`: root is not always in sudoers, and a host signed in
/// to as root may have no sudo at all.
fn daemon_status_cmd(target_user: &str, as_dedicated: bool) -> String {
    if as_dedicated { format!("runuser -u '{}' -- '{INSTALL_CLI_PATH}' status --json", sh_escape(target_user)) } else { format!("'{INSTALL_CLI_PATH}' status --json") }
}

/// The end of every step that needs the daemon up: wait for it to answer `oa status`, and when
/// it doesn't, say why in the few lines the wizard shows — what it last answered, what its
/// service is doing, and the daemon's own last words from the journal (each said once: a daemon
/// that can't start says the same thing every two seconds). `systemctl is-active` just after a
/// start can't be the test: a `Type=simple` unit is active the moment its process exists, and
/// one that exits at once is active again at every restart.
fn await_daemon_script(target_user: &str, as_dedicated: bool) -> String {
    let status = daemon_status_cmd(target_user, as_dedicated);
    let tries = DAEMON_ANSWER_SECS * 4;
    let (path, systemctl, journal) = if as_dedicated {
        ("PATH=\"$PATH:/usr/sbin:/sbin\"\n", "systemctl", "_SYSTEMD_UNIT=olo-armadad.service")
    } else {
        ("export XDG_RUNTIME_DIR=\"${XDG_RUNTIME_DIR:-/run/user/$(id -u)}\"\n", "systemctl --user", "_SYSTEMD_USER_UNIT=olo-armadad.service \"_UID=$(id -u)\"")
    };
    format!(
        r#"{path}ready=0
tries=0
while [ "$tries" -lt {tries} ]; do
  if said=$({status} 2>&1); then
    ready=1
    break
  fi
  tries=$((tries + 1))
  sleep 0.25
done
if [ "$ready" = 1 ]; then
  printf '%s\n' "$said"
else
  echo "olo-armadad did not answer in {DAEMON_ANSWER_SECS} seconds: $said"
  unit() {{ {systemctl} show olo-armadad.service -p "$1" --value 2>/dev/null || true; }}
  echo "olo-armadad.service is $(unit ActiveState) ($(unit SubState)); restarts so far: $(unit NRestarts)."
  esc=$(printf '\033')
  log=$(journalctl {journal} -n 20 -o cat --no-pager 2>/dev/null | sed "s/$esc\[[0-9;]*m//g" | awk '!seen[$0]++' | tail -n 5 || true)
  if [ -n "$log" ]; then
    echo "Its last log lines:"
    printf '%s\n' "$log"
  fi
  exit 1
fi"#
    )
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
            cmds.push(format!("id -u '{u}' >/dev/null 2>&1 \\\n  || useradd -m -d '/home/{u}' -s /bin/bash '{u}'"));
            cmds.push(owned_dirs_cmd(user, &[format!("/home/{user}/.local"), format!("/home/{user}/.local/bin")]));
            // (Its own services, the Token Pool's among them, run with nobody signed in to
            // it. A host whose logind doesn't answer has no sessions to outlive.)
            cmds.push(if preview {
                format!("loginctl enable-linger '{u}'")
            } else {
                format!("if command -v loginctl >/dev/null 2>&1 && loginctl list-users >/dev/null 2>&1; then\n  loginctl enable-linger '{u}'\nfi")
            });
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
                let sudoers = format!("# Olo Agent Armada host account (agents drop privileges with PR_SET_NO_NEW_PRIVS by default)\n{user} ALL=(ALL) NOPASSWD: ALL\n");
                cmds.push("tmp=$(mktemp /var/tmp/olo-armada-sudoers.XXXXXX)".into());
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
                    cmds.push(format!("# Upload {}", upload_said(local_path)));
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
            let asset = format!("olo-armadad-linux-{arch}");
            let mut cmds = Vec::new();
            if !preview {
                cmds.push("set -eu".into());
            }
            cmds.push("tmp=$(mktemp -d /var/tmp/olo-armada-dl.XXXXXX)".into());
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
        StepAction::InstallShell { user, install } => {
            let give = format!("usermod -s '{BRUSH}' '{}'", sh_escape(user));
            match (preview, *install) {
                (true, true) => format!("# download brush {} from GitHub, check it, try it\n# install it at {BRUSH}, list it in /etc/shells\n{give}", olo_host_setup::BRUSH_VERSION),
                (true, false) => give,
                (false, true) => format!("set -e\n{}{give}", olo_host_setup::brush_install_script("Agent Armada")),
                (false, false) => format!("set -e\ngrep -qxF '{BRUSH}' /etc/shells 2>/dev/null || echo '{BRUSH}' >> /etc/shells\n{give}"),
            }
        }
        StepAction::InstallSandbox { manager } => {
            let install = match manager.as_str() {
                "dnf" => "dnf -y install bubblewrap",
                "apt-get" => "apt-get install -y bubblewrap \\\n  || { apt-get update && apt-get install -y bubblewrap; }",
                "pacman" => "pacman -S --noconfirm --needed bubblewrap",
                _ => "zypper --non-interactive install bubblewrap",
            };
            if preview { install.to_owned() } else { format!("set -eu\nexport DEBIAN_FRONTEND=noninteractive\n{install}\ncommand -v bwrap") }
        }
        StepAction::InstallScreenLibraries { manager } => {
            // (By each manager's own names for them. One a release doesn't have, or has
            // under another name, is passed over: the rest are still installed. apt's
            // differ by release: PipeWire's library is `…-0t64` since Ubuntu 24.04 and
            // Debian 13, and libdisplay-info is named by its version, 1 to 3; without
            // those names such a host never had them, and was offered this step again
            // each time it was set up.)
            let (one, packages) = match manager.as_str() {
                "dnf" => (
                    "dnf -y install",
                    "mesa-libEGL mesa-dri-drivers mesa-libgbm libglvnd-egl libwayland-server libwayland-client libwayland-egl libwayland-cursor libinput pipewire-libs pixman libseat libdisplay-info libxkbcommon fontconfig vulkan-loader mesa-vulkan-drivers",
                ),
                "apt-get" => (
                    "apt-get install -y",
                    "libegl1 libegl-mesa0 libgl1-mesa-dri libgbm1 libwayland-server0 libwayland-client0 libwayland-egl1 libwayland-cursor0 libinput10 libpipewire-0.3-0 libpipewire-0.3-0t64 libpixman-1-0 libseat1 libdisplay-info3 libdisplay-info2 libdisplay-info1 libxkbcommon0 fontconfig libvulkan1 mesa-vulkan-drivers",
                ),
                "pacman" => ("pacman -S --noconfirm --needed", "mesa libglvnd wayland libinput pipewire pixman seatd libdisplay-info libxkbcommon fontconfig vulkan-icd-loader vulkan-swrast"),
                _ => (
                    "zypper --non-interactive install",
                    "Mesa-libEGL1 Mesa-dri libgbm1 libwayland-server0 libwayland-client0 libwayland-egl1 libwayland-cursor0 libinput10 libpipewire-0_3-0 libpixman-1-0 libseat1 libdisplay-info3 libxkbcommon0 fontconfig libvulkan1 libvulkan_lvp",
                ),
            };
            if preview {
                format!("# each of these the host\u{2019}s packages have:\n{one} \\\n  {}", packages.replace(' ', " \\\n  "))
            } else {
                let refresh = if manager == "apt-get" { "apt-get update >/dev/null 2>&1 || true\n" } else { "" };
                format!(
                    "export DEBIAN_FRONTEND=noninteractive\n{refresh}if {one} {packages} >/dev/null 2>&1; then echo 'installed: {packages}'; else\n  for p in {packages}; do\n    if {one} \"$p\" >/dev/null 2>&1; then echo \"installed: $p\"; else echo \"not in this host\u{2019}s packages: $p\"; fi\n  done\nfi\nexit 0"
                )
            }
        }
        StepAction::ReloadDaemon { target_user, as_dedicated, sha256_hex } => {
            let reload = if *as_dedicated { "systemctl reload olo-armadad.service" } else { "systemctl --user reload olo-armadad.service" };
            if preview {
                format!("{reload}\n{}", daemon_status_cmd(target_user, *as_dedicated))
            } else {
                // A daemon that says its build can take a new one up in place; one from before
                // it did (2026-12-04's release) loses its socket trying, so it is restarted,
                // and its agents are there to resume. Either way the answer wanted is the new
                // build's; a daemon holding upgrades goes on answering as the old one, and
                // says why it holds.
                let status = daemon_status_cmd(target_user, *as_dedicated);
                let env = if *as_dedicated { "PATH=\"$PATH:/usr/sbin:/sbin\"" } else { "export XDG_RUNTIME_DIR=\"${XDG_RUNTIME_DIR:-/run/user/$(id -u)}\"" };
                let restart = reload.replace(" reload ", " restart ");
                format!(
                    r#"set -eu
{env}
if {status} 2>/dev/null | grep -q build_sha256; then
  {reload}
else
  echo "This daemon is from before in-place updates: restarting it. Its agents can be resumed."
  {restart}
fi
tries=0
while [ "$tries" -lt 60 ]; do
  said=$({status} 2>&1 || true)
  case "$said" in *'{sha}'*) printf '%s\n' "$said"; exit 0;; esac
  tries=$((tries + 1))
  sleep 0.25
done
echo "olo-armadad is not running the new build. Its answer:"
printf '%s\n' "$said" | grep -E 'upgrade_hold|error' || printf '%s\n' "$said" | tail -n 3
exit 1"#,
                    sha = sh_escape(sha256_hex)
                )
            }
        }
        StepAction::InstallQuicWrapper { target_user, target_home, bind_ip, needs_root } => {
            let u = sh_escape(target_user);
            let dir = sh_escape(&format!("{target_home}/.local/bin"));
            let owned_dirs = owned_dirs_cmd(target_user, &[format!("{target_home}/.local"), format!("{target_home}/.local/bin")]);
            let path = sh_escape(&format!("{target_home}/.local/bin/olo-armadad"));
            let oa_link = sh_escape(&format!("{target_home}/.local/bin/oa"));
            let wrapper = format!("#!/bin/sh\nexport OLO_ARMADA_QUIC_BIND=\"{bind_ip}:0\"\nexec {INSTALL_BIN_PATH} \"$@\"\n");
            let b64 = base64::engine::general_purpose::STANDARD.encode(wrapper.as_bytes());
            let mut cmds = Vec::new();
            if !preview {
                cmds.push("set -eu".into());
            }
            if *needs_root {
                cmds.push(owned_dirs);
                cmds.push("tmp=$(mktemp /var/tmp/olo-armada-wrap.XXXXXX)".into());
                if preview {
                    cmds.push(format!("# write wrapper: OLO_ARMADA_QUIC_BIND=\"{bind_ip}:0\""));
                } else {
                    cmds.push("trap 'rm -f \"$tmp\"' EXIT".into());
                    cmds.push(format!("printf '%s' '{b64}' | base64 -d > \"$tmp\""));
                }
                cmds.push(format!("install -o '{u}' -g '{u}' -m 0755 \"$tmp\" \\\n  '{path}' \\\n  && rm -f \"$tmp\""));
                cmds.push(format!("ln -sf '{INSTALL_BIN_PATH}' '{oa_link}' \\\n  && chown -h '{u}:{u}' '{oa_link}'"));
            } else {
                cmds.push(format!("mkdir -p '{dir}'"));
                cmds.push("tmp=$(mktemp /var/tmp/olo-armada-wrap.XXXXXX)".into());
                if preview {
                    cmds.push(format!("# write wrapper: OLO_ARMADA_QUIC_BIND=\"{bind_ip}:0\""));
                } else {
                    cmds.push("trap 'rm -f \"$tmp\"' EXIT".into());
                    cmds.push(format!("printf '%s' '{b64}' | base64 -d > \"$tmp\""));
                }
                cmds.push(format!("install -m 0755 \"$tmp\" '{path}' \\\n  && rm -f \"$tmp\""));
                cmds.push(format!("ln -sf '{INSTALL_BIN_PATH}' '{oa_link}'"));
            }
            cmds.join("\n")
        }
        StepAction::InstallDedicatedService { user } => {
            let unit = format!(
                "[Unit]\n\
                 Description=Olo Agent Armada Host Daemon ({user})\n\
                 After=network-online.target\n\
                 StartLimitIntervalSec=120\n\
                 StartLimitBurst={START_LIMIT_BURST}\n\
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
                 TasksMax=infinity\n\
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
            // (Where the daemon keeps its state: its own to make, in folders that are the account's.)
            cmds.push(owned_dirs_cmd(user, &[format!("/home/{user}/.local"), format!("/home/{user}/.local/state")]));
            cmds.push("tmp=$(mktemp /var/tmp/olo-armadad-unit.XXXXXX)".into());
            if preview {
                cmds.push(format!("# write systemd unit ({} lines)", unit.lines().filter(|line| !line.trim().is_empty()).count()));
            } else {
                let b64 = base64::engine::general_purpose::STANDARD.encode(unit.as_bytes());
                cmds.push("trap 'rm -f \"$tmp\"' EXIT".into());
                cmds.push(format!("printf '%s' '{b64}' | base64 -d > \"$tmp\""));
            }
            cmds.push("install -m 0644 \"$tmp\" \\\n  /etc/systemd/system/olo-armadad.service \\\n  && rm -f \"$tmp\"".into());
            // (A unit that hit its start limit refuses a start until the two minutes are
            // over: its count is cleared, so a host being mended starts at once.)
            cmds.push("systemctl daemon-reload \\\n  && { systemctl reset-failed olo-armadad.service 2>/dev/null || true; } \\\n  && systemctl enable --now olo-armadad.service".into());
            cmds.push(if preview { daemon_status_cmd(user, true) } else { await_daemon_script(user, true) });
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
                 Description=Olo Agent Armada Host Daemon\n\
                 After=network-online.target\n\
                 StartLimitIntervalSec=120\n\
                 StartLimitBurst={START_LIMIT_BURST}\n\
                 \n\
                 [Service]\n\
                 Type=simple\n\
                 WorkingDirectory=%h\n\
                 ExecStart={INSTALL_BIN_PATH} daemon\n\
                 ExecReload=/bin/kill -URG $MAINPID\n\
                 KillMode=process\n\
                 TasksMax=infinity\n\
                 Restart=on-failure\n\
                 RestartSec=2\n\
                 \n\
                 [Install]\n\
                 WantedBy=default.target\n"
            );
            let dir = sh_escape(&format!("{target_home}/.config/systemd/user"));
            let unit_path = sh_escape(&format!("{target_home}/.config/systemd/user/olo-armadad.service"));
            let mut cmds = Vec::new();
            if !preview {
                cmds.push("set -eu".into());
            }
            cmds.push(format!("mkdir -p '{dir}'"));
            cmds.push("tmp=$(mktemp /var/tmp/olo-armadad-user.XXXXXX)".into());
            if preview {
                cmds.push(format!("# write user systemd unit ({} lines)", unit.lines().filter(|line| !line.trim().is_empty()).count()));
            } else {
                let b64 = base64::engine::general_purpose::STANDARD.encode(unit.as_bytes());
                cmds.push("trap 'rm -f \"$tmp\"' EXIT".into());
                cmds.push(format!("printf '%s' '{b64}' | base64 -d > \"$tmp\""));
                cmds.push("export XDG_RUNTIME_DIR=\"${XDG_RUNTIME_DIR:-/run/user/$(id -u)}\"".into());
            }
            cmds.push(format!("install -m 0644 \"$tmp\" \\\n  '{unit_path}' \\\n  && rm -f \"$tmp\""));
            cmds.push(
                "systemctl --user daemon-reload \\\n  && { systemctl --user reset-failed olo-armadad.service 2>/dev/null || true; } \\\n  && systemctl --user enable --now olo-armadad.service".into(),
            );
            cmds.push(if preview { daemon_status_cmd("", false) } else { await_daemon_script("", false) });
            cmds.join("\n")
        }
        StepAction::VerifyDaemon { target_user, as_dedicated } => {
            if preview {
                daemon_status_cmd(target_user, *as_dedicated)
            } else {
                await_daemon_script(target_user, *as_dedicated)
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
        let bytes = std::fs::read(local_path).map_err(|e| ("Could not read local olo-armadad binary.".into(), e.to_string()))?;
        let upload_cmd = remote_upload_script(staging_path);
        let up = runner.exec(&upload_cmd, Some(&bytes), Duration::from_secs(120), &mut emit).map_err(|e| ("Uploading binary over SSH failed.".into(), e))?;
        check_ok(up)?;
        emit("Verifying SHA-256 and installing to /usr/local/bin…");
    }

    let script = render_step_script(action, probe.is_local, false);
    let needs_root =
        matches!(
            action,
            StepAction::CreateDedicatedUser { .. }
                | StepAction::InstallBinaryFromLocal { .. }
                | StepAction::InstallBinaryFromRelease { .. }
                | StepAction::InstallDedicatedService { .. }
                | StepAction::EnableUserLinger { .. }
                | StepAction::InstallSandbox { .. }
                | StepAction::InstallScreenLibraries { .. }
                | StepAction::InstallShell { .. }
        ) || matches!(action, StepAction::InstallQuicWrapper { needs_root: true, .. } | StepAction::VerifyDaemon { as_dedicated: true, .. } | StepAction::ReloadDaemon { as_dedicated: true, .. });
    let timeout = match action {
        // (Mesa and its renderer: some 150 MB, over whatever link the host has.)
        StepAction::InstallScreenLibraries { .. } => Duration::from_secs(900),
        StepAction::InstallBinaryFromRelease { .. } | StepAction::InstallSandbox { .. } | StepAction::InstallShell { .. } => Duration::from_secs(180),
        _ => Duration::from_secs(30),
    };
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
    let user_receipt = format!("{}/.local/state/olo-armada/provision-receipt.json", probe.login_home);
    let out = match mode {
        SetupMode::DedicatedUser => {
            let cmd = format!("set -eu\ninstall -d -m 0755 /etc/olo-agent-armada\nprintf '%s' '{b64}' | base64 -d > '{SYSTEM_RECEIPT_PATH}'\nchmod 0644 '{SYSTEM_RECEIPT_PATH}'");
            runner.exec_as_root(probe, &cmd, sudo_pw, Duration::from_secs(15), |_| {})?
        }
        SetupMode::LoginUser => {
            let cmd =
                format!("set -eu\nmkdir -p '{h}/.local/state/olo-armada'\nprintf '%s' '{b64}' | base64 -d > '{p}'\nchmod 0600 '{p}'", h = sh_escape(&probe.login_home), p = sh_escape(&user_receipt),);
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
    /// When true (default), deletes Agent Armada state dirs (`~/.local/state/olo-armada`)
    /// and (in dedicated mode) removes the `olo-agent-armada` Linux user + home dir.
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
    pub has_usr_local_armadad: bool,
    pub has_usr_local_of: bool,
    pub has_user_quic_wrapper: bool,
    pub has_user_oa_link: bool,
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
            parts.push("olo-armadad running".into());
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
            armadad_installed_path: None,
            armadad_version: None,
            armadad_sha256: None,
            bwrap_installed: true,
            pkg_manager: None,
            screen_libs: true,
            brush_installed: true,
            dedicated_shell: Some(BRUSH.into()),
            oa_installed: false,
            dedicated_user_exists: self.dedicated_user_exists,
            dedicated_key_authorized: false,
            dedicated_linger: true,
            quic_wrapper_ready: false,
            linger_enabled: self.linger_enabled,
            service_active: false,
            service_enabled: false,
            service_unbounded: false,
            service_start_limited: false,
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
    RemoveUserService {
        target_home: String,
    },
    DisableUserLinger {
        user: String,
    },
    RemoveUserWrappers {
        target_home: String,
        remove_wrapper: bool,
        remove_oa_link: bool,
    },
    RemoveUserStateDir {
        target_home: String,
    },
    RemoveSystemBinaries,
    /// brush, where set-up put it there and no account signs in to it any more.
    RemoveBrush,
    RemoveDedicatedSudoers {
        user: String,
    },
    RemoveDedicatedUser {
        user: String,
        delete_home: bool,
    },
    RemoveSystemReceipt,
    VerifyClean {
        expect_user_removed: bool,
        dedicated_user: String,
    },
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
/// needed to return the host to its pre-Agent-Armada state, while guaranteeing
/// Olo Rex and pre-existing user settings (such as pre-existing linger) are never disturbed.
pub fn plan_deprovision(probe: &DeprovisionProbe, req: &DeprovisionRequest) -> Result<Vec<DeprovisionStep>, CantReason> {
    if probe.os != "Linux" {
        return Err(CantReason { title: format!("{} hosts cannot be deprovisioned automatically", probe.os), detail: "Automatic host deprovisioning supports Linux hosts with systemd.".into() });
    }

    let mut steps = Vec::new();

    // 1. Stop & remove system-level `olo-armadad.service` / template unit.
    if probe.has_system_unit || probe.has_template_unit || probe.system_unit_active {
        let action = DeprovisionAction::RemoveSystemService;
        steps.push(DeprovisionStep {
            id: "rm-system-service",
            title: "Stop and remove system olo-armadad.service".into(),
            detail: "Stops the dedicated Agent Armada daemon and removes its systemd unit files.".into(),
            needs_root: true,
            preview_cmd: render_deprovision_script(&action, true),
            action,
        });
    }

    // 2. Stop & remove login-user `olo-armadad.service`.
    if probe.has_user_unit || probe.user_unit_active {
        let action = DeprovisionAction::RemoveUserService { target_home: probe.login_home.clone() };
        steps.push(DeprovisionStep {
            id: "rm-user-service",
            title: format!("Stop and remove user olo-armadad.service for {}", probe.login_user),
            detail: "Stops your user-level Agent Armada daemon without touching rex.service or olo-pool.service.".into(),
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
            detail: "Lingering was disabled before Agent Armada was set up; turning it back off restores the original state.".into(),
            needs_root: true,
            preview_cmd: render_deprovision_script(&action, true),
            action,
        });
    }

    // 4. Remove login-user QUIC wrapper & `~/.local/bin/oa` symlink (never touches `~/.local/bin/olo`).
    if probe.has_user_quic_wrapper || probe.has_user_oa_link {
        let action = DeprovisionAction::RemoveUserWrappers { target_home: probe.login_home.clone(), remove_wrapper: probe.has_user_quic_wrapper, remove_oa_link: probe.has_user_oa_link };
        steps.push(DeprovisionStep {
            id: "rm-user-wrappers",
            title: "Remove ~/.local/bin Agent Armada wrappers".into(),
            detail: "Removes the QUIC bridge wrapper and \u{201c}oa\u{201d} symlink while leaving ~/.local/bin/olo untouched.".into(),
            needs_root: false,
            preview_cmd: render_deprovision_script(&action, true),
            action,
        });
    }

    // 5. Remove `/usr/local/bin/olo-armadad` and `/usr/local/bin/oa` (receipt is removed LAST,
    //    only once every account/setting it tracks is also gone).
    if probe.has_usr_local_armadad || probe.has_usr_local_of {
        let action = DeprovisionAction::RemoveSystemBinaries;
        steps.push(DeprovisionStep {
            id: "rm-system-binaries",
            title: "Remove /usr/local/bin/olo-armadad and the \u{201c}oa\u{201d} command".into(),
            detail: "Removes the installed Agent Armada binaries from /usr/local/bin.".into(),
            needs_root: true,
            preview_cmd: render_deprovision_script(&action, true),
            action,
        });
    }

    // 6. Remove `/etc/sudoers.d/olo-agent-armada` if present.
    if probe.has_dedicated_sudoers {
        let action = DeprovisionAction::RemoveDedicatedSudoers { user: DEFAULT_HOST_USER.into() };
        steps.push(DeprovisionStep {
            id: "rm-sudoers",
            title: format!("Remove /etc/sudoers.d/{DEFAULT_HOST_USER}"),
            detail: "Removes the dedicated Agent Armada sudoers drop-in.".into(),
            needs_root: true,
            preview_cmd: render_deprovision_script(&action, true),
            action,
        });
    }

    // 7. Remove dedicated `olo-agent-armada` user & home (when opted in and present).
    if probe.dedicated_user_exists && req.remove_data_and_user {
        let should_delete_user = probe.receipt.as_ref().is_none_or(|r| r.created_dedicated_user);
        if should_delete_user {
            let action = DeprovisionAction::RemoveDedicatedUser { user: DEFAULT_HOST_USER.into(), delete_home: true };
            steps.push(DeprovisionStep {
                id: "rm-dedicated-user",
                title: format!("Remove dedicated {DEFAULT_HOST_USER} user and home directory"),
                detail: "Terminates any remaining processes of olo-agent-armada and deletes the dedicated account and /home/olo-agent-armada.".into(),
                needs_root: true,
                preview_cmd: render_deprovision_script(&action, true),
                action,
            });
        }
    }

    // 7b. brush, where set-up was what put it on the host (the step leaves it where an
    //     account still signs in to it: the dedicated one kept, or one the person gave it to).
    if probe.receipt.as_ref().is_some_and(|r| r.installed_brush) {
        let action = DeprovisionAction::RemoveBrush;
        steps.push(DeprovisionStep {
            id: "rm-brush",
            title: "Remove brush".into(),
            detail: "Set-up installed brush as the dedicated account\u{2019}s shell. It is taken off again unless an account still signs in to it.".into(),
            needs_root: true,
            preview_cmd: render_deprovision_script(&action, true),
            action,
        });
    }

    // 8. Remove login-user Agent Armada state dir (`~/.local/state/olo-armada`) when opted in.
    if probe.has_user_state_dir && req.remove_data_and_user {
        let action = DeprovisionAction::RemoveUserStateDir { target_home: probe.login_home.clone() };
        steps.push(DeprovisionStep {
            id: "rm-user-state",
            title: "Remove Agent Armada state and logs".into(),
            detail: "Deletes ~/.local/state/olo-armada (database, socket, job logs). Leaves ~/.local/state/olo and repos untouched.".into(),
            needs_root: false,
            preview_cmd: render_deprovision_script(&action, true),
            action,
        });
    }

    // 9. Remove `/etc/olo-agent-armada` receipt LAST — and ONLY when nothing created by
    //    Agent Armada (dedicated account or linger) is being left behind, so a later
    //    re-setup or full deprovision never forgets what Agent Armada originally created.
    let will_remove_dedicated_user = steps.iter().any(|s| s.id == "rm-dedicated-user");
    let leaves_tracked_user = probe.dedicated_user_exists && !will_remove_dedicated_user && probe.receipt.as_ref().is_none_or(|r| r.created_dedicated_user);
    let will_disable_linger = steps.iter().any(|s| s.id == "disable-linger");
    let leaves_tracked_linger = probe.linger_enabled && !will_disable_linger && probe.receipt.as_ref().is_some_and(|r| r.enabled_linger);
    if probe.has_system_receipt_dir && !leaves_tracked_user && !leaves_tracked_linger {
        let action = DeprovisionAction::RemoveSystemReceipt;
        steps.push(DeprovisionStep {
            id: "rm-system-receipt",
            title: "Remove Agent Armada provisioning receipt".into(),
            detail: "Removes /etc/olo-agent-armada now that all Agent Armada components are gone.".into(),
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
            title: "Verify Agent Armada is completely removed".into(),
            detail: if expect_user_removed {
                "Confirms olo-armadad is inactive, /usr/local/bin/olo-armadad is gone, and olo-agent-armada was removed.".into()
            } else {
                "Confirms olo-armadad is inactive and /usr/local/bin/olo-armadad is gone.".into()
            },
            needs_root: false,
            preview_cmd: render_deprovision_script(&action, true),
            action,
        });
    }

    if steps.iter().any(|s| s.needs_root) && !probe.is_root && !probe.has_sudo {
        return Err(CantReason {
            title: format!("{} does not have sudo on this host", probe.login_user),
            detail: "Deprovisioning system binaries and services requires a user with sudo access (for example your admin SSH user, not olo-agent-armada).".into(),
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
echo "SYS_UNIT=$([ -e /etc/systemd/system/olo-armadad.service ] && echo 1 || echo 0)"
echo "TPL_UNIT=$([ -e /etc/systemd/system/olo-armadad@.service ] && echo 1 || echo 0)"
echo "SYS_ACTIVE=$(systemctl is-active olo-armadad.service >/dev/null 2>&1 && echo 1 || echo 0)"
export XDG_RUNTIME_DIR="${{XDG_RUNTIME_DIR:-/run/user/$(id -u)}}"
echo "USR_UNIT=$([ -e "$HOME/.config/systemd/user/olo-armadad.service" ] && echo 1 || echo 0)"
echo "USR_ACTIVE=$(systemctl --user is-active olo-armadad.service >/dev/null 2>&1 && echo 1 || echo 0)"
echo "USR_LOCAL_FD=$([ -e "{INSTALL_BIN_PATH}" ] && echo 1 || echo 0)"
echo "USR_LOCAL_OF=$([ -e "{INSTALL_CLI_PATH}" ] || [ -L "{INSTALL_CLI_PATH}" ] && echo 1 || echo 0)"
echo "USR_WRAP=$([ -e "$HOME/.local/bin/olo-armadad" ] && echo 1 || echo 0)"
echo "USR_OA_LINK=$([ -L "$HOME/.local/bin/oa" ] && echo 1 || echo 0)"
echo "USR_STATE=$([ -d "$HOME/.local/state/olo-armada" ] && echo 1 || echo 0)"
echo "DED_USER=$(id -u {DEFAULT_HOST_USER} >/dev/null 2>&1 && echo 1 || echo 0)"
echo "DED_SUDOERS=$([ -e "/etc/sudoers.d/{DEFAULT_HOST_USER}" ] || sudo -n test -e "/etc/sudoers.d/{DEFAULT_HOST_USER}" >/dev/null 2>&1 && echo 1 || echo 0)"
echo "SYS_RECEIPT_DIR=$([ -d /etc/olo-agent-armada ] && echo 1 || echo 0)"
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
if [ -r "$HOME/.local/state/olo-armada/provision-receipt.json" ]; then
  echo "USR_RECEIPT_B64=$(base64 -w0 "$HOME/.local/state/olo-armada/provision-receipt.json" 2>/dev/null || base64 "$HOME/.local/state/olo-armada/provision-receipt.json" | tr -d '\n')"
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
        has_usr_local_armadad: flag("USR_LOCAL_FD"),
        has_usr_local_of: flag("USR_LOCAL_OF"),
        has_user_quic_wrapper: flag("USR_WRAP"),
        has_user_oa_link: flag("USR_OA_LINK"),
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
        detail: format!("Connected to the host, but checking Agent Armada installation failed. Nothing on {} was changed.", req.target.display_host()),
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
            cmds.push("systemctl disable --now olo-armadad.service \\\n  2>/dev/null || true".into());
            cmds.push("rm -f /etc/systemd/system/olo-armadad.service \\\n  /etc/systemd/system/olo-armadad@.service".into());
            cmds.push("systemctl daemon-reload".into());
            cmds.push("systemctl reset-failed olo-armadad.service \\\n  2>/dev/null || true".into());
            cmds.join("\n")
        }
        DeprovisionAction::RemoveUserService { target_home } => {
            let unit_path = sh_escape(&format!("{target_home}/.config/systemd/user/olo-armadad.service"));
            let mut cmds = Vec::new();
            if !preview {
                cmds.push("set -eu".into());
                cmds.push("export XDG_RUNTIME_DIR=\"${XDG_RUNTIME_DIR:-/run/user/$(id -u)}\"".into());
            }
            cmds.push("systemctl --user disable --now olo-armadad.service \\\n  2>/dev/null || true".into());
            cmds.push(format!("rm -f '{unit_path}'"));
            cmds.push("systemctl --user daemon-reload 2>/dev/null || true".into());
            cmds.push("systemctl --user reset-failed olo-armadad.service \\\n  2>/dev/null || true".into());
            cmds.join("\n")
        }
        DeprovisionAction::DisableUserLinger { user } => format!("loginctl disable-linger '{}'", sh_escape(user)),
        DeprovisionAction::RemoveUserWrappers { target_home, remove_wrapper, remove_oa_link } => {
            let h = sh_escape(target_home);
            let mut cmds = Vec::new();
            if !preview {
                cmds.push("set -eu".into());
            }
            if *remove_wrapper {
                cmds.push(format!("rm -f '{h}/.local/bin/olo-armadad'"));
            }
            if *remove_oa_link {
                cmds.push(format!("if [ -L '{h}/.local/bin/oa' ]; then\n  rm -f '{h}/.local/bin/oa'\nfi"));
            }
            cmds.join("\n")
        }
        DeprovisionAction::RemoveUserStateDir { target_home } => format!("rm -rf '{}/.local/state/olo-armada'", sh_escape(target_home)),
        DeprovisionAction::RemoveSystemBinaries => {
            let mut cmds = Vec::new();
            if !preview {
                cmds.push("set -eu".into());
            }
            cmds.push(format!("rm -f '{INSTALL_CLI_PATH}' '{INSTALL_BIN_PATH}'"));
            cmds.join("\n")
        }
        DeprovisionAction::RemoveBrush => {
            let take = format!("rm -f '{BRUSH}'\nsed -i '\\|^{BRUSH}$|d' /etc/shells");
            if preview {
                take
            } else {
                format!(
                    "set -eu\nif awk -F: -v b='{BRUSH}' '$7 == b {{ found = 1 }} END {{ exit !found }}' /etc/passwd; then\n  echo 'brush stays: an account still signs in to it.'\nelse\n{take}\nfi"
                )
            }
        }
        DeprovisionAction::RemoveSystemReceipt => "rm -rf /etc/olo-agent-armada".into(),
        DeprovisionAction::RemoveDedicatedSudoers { user } => format!("rm -f '/etc/sudoers.d/{}'", sh_escape(user)),
        DeprovisionAction::RemoveDedicatedUser { user, delete_home } => {
            let u = sh_escape(user);
            let del_flag = if *delete_home { "-r " } else { "" };
            let mut cmds = Vec::new();
            if !preview {
                cmds.push("set -eu".into());
            }
            // (Its lingering first: its own services, its Token Pool among them, end with it.)
            cmds.push(format!("loginctl disable-linger '{u}' 2>/dev/null || true"));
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
            cmds.push("if systemctl is-active -q olo-armadad.service 2>/dev/null; then\n  echo 'system olo-armadad.service still active' >&2; exit 1\nfi".into());
            cmds.push("if systemctl --user is-active -q olo-armadad.service \\\n  2>/dev/null; then\n  echo 'user olo-armadad.service still active' >&2; exit 1\nfi".into());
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
            | DeprovisionAction::RemoveBrush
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
            login_user: "sam".into(),
            login_home: "/home/sam".into(),
            login_uid: 1000,
            is_root: false,
            has_sudo: true,
            passwordless_sudo: true,
            detected_server_ip: if is_local { None } else { Some("203.0.113.7".into()) },
            fetcher: Some(Fetcher::Curl),
            armadad_installed_path: None,
            armadad_version: None,
            armadad_sha256: None,
            bwrap_installed: true,
            pkg_manager: Some("dnf".into()),
            screen_libs: true,
            brush_installed: true,
            dedicated_shell: Some(BRUSH.into()),
            oa_installed: false,
            dedicated_user_exists: false,
            dedicated_key_authorized: false,
            dedicated_linger: true,
            quic_wrapper_ready: false,
            linger_enabled: false,
            service_active: false,
            service_enabled: false,
            service_unbounded: false,
            service_start_limited: false,
            daemon_healthy: false,
            rex_detected: true,
            installed_clis: vec!["claude".into(), "codex".into(), "agy".into(), "pi".into()],
            authenticated_pubkey: Some("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKey sam@workstation".into()),
            local_binary_path: None,
            existing_receipt: None,
        }
    }

    fn sample_req(target: SetupTarget, mode: SetupMode) -> SetupRequest {
        SetupRequest {
            host_id: None,
            label: "Build Server".into(),
            target,
            mode,
            allow_dedicated_sudo: false,
            user: LocalUserConfig { handle: "sam".into(), email: "sam@example.com".into(), display_name: "Sam".into() },
            ssh_keys: false,
        }
    }

    #[test]
    fn remote_dedicated_plan_includes_user_binary_quic_service_and_verify() {
        let probe = sample_probe(false);
        let req = sample_req(SetupTarget::Remote { address: "sam@203.0.113.7".into(), auth: SshAuth::Auto }, SetupMode::DedicatedUser);
        let steps = plan_setup(&probe, &req).unwrap();
        let ids: Vec<&str> = steps.iter().map(|s| s.id).collect();
        assert_eq!(ids, vec!["dedicated-user", "install-binary", "quic-wrapper", "systemd-system", "verify-daemon"]);
        assert!(!probe.needs_sudo_password(&steps));
        // QUIC wrapper binds strictly to detected SSH server IP, never 0.0.0.0.
        let quic = steps.iter().find(|s| s.id == "quic-wrapper").unwrap();
        assert!(matches!(&quic.action, StepAction::InstallQuicWrapper { bind_ip, .. } if bind_ip == "203.0.113.7"));
        assert!(quic.detail.contains("203.0.113.7:0"));
    }

    #[test]
    fn login_user_plan_never_touches_authorized_keys_and_enables_linger() {
        let mut probe = sample_probe(false);
        probe.passwordless_sudo = false;
        let req = sample_req(SetupTarget::Remote { address: "sam@203.0.113.7".into(), auth: SshAuth::Auto }, SetupMode::LoginUser);
        let steps = plan_setup(&probe, &req).unwrap();
        let ids: Vec<&str> = steps.iter().map(|s| s.id).collect();
        assert_eq!(ids, vec!["install-binary", "quic-wrapper", "enable-linger", "systemd-user", "verify-daemon"]);
        assert!(probe.needs_sudo_password(&steps));
        assert!(steps.iter().all(|s| !s.preview_cmd.contains("authorized_keys")));
    }

    #[test]
    fn already_configured_local_host_produces_empty_plan() {
        let mut probe = sample_probe(true);
        probe.armadad_installed_path = Some(INSTALL_BIN_PATH.into());
        probe.oa_installed = true;
        probe.linger_enabled = true;
        probe.service_active = true;
        probe.service_enabled = true;
        probe.service_unbounded = true;
        probe.service_start_limited = true;
        probe.daemon_healthy = true;
        let req = sample_req(SetupTarget::Local, SetupMode::LoginUser);
        let steps = plan_setup(&probe, &req).unwrap();
        assert!(steps.is_empty());
    }

    #[test]
    fn rejects_non_linux_or_missing_sudo_with_cant_reason() {
        let mut probe = sample_probe(false);
        probe.os = "Darwin".into();
        let req = sample_req(SetupTarget::Remote { address: "sam@mac".into(), auth: SshAuth::Auto }, SetupMode::DedicatedUser);
        assert!(plan_setup(&probe, &req).is_err());

        let mut no_sudo = sample_probe(false);
        no_sudo.has_sudo = false;
        no_sudo.passwordless_sudo = false;
        assert!(plan_setup(&no_sudo, &req).is_err());
    }

    #[test]
    fn parses_probe_output_including_rex_and_server_ip() {
        let raw = "OS=Linux\nARCH=x86_64\nDISTRO=Ubuntu 24.04 LTS\nSYSTEMD=1\nUSER=sam\nHOME=/home/sam\nUID=1000\nHAS_SUDO=1\nNOPASS_SUDO=1\nSSH_SERVER_IP=203.0.113.7\nFETCHER=curl\nARMADAD_PATH=\nARMADAD_VER=\nOF_INSTALLED=0\nDEDICATED_EXISTS=0\nDEDICATED_KEY=0\nQUIC_WRAP=0\nSVC_ACTIVE=0\nSVC_ENABLED=0\nDAEMON_HEALTHY=0\nLINGER=1\nREX=1\nCLIS= claude codex agy pi\n";
        let p = parse_probe_output(raw, false, None);
        assert_eq!(p.os, "Linux");
        assert_eq!(p.detected_server_ip.as_deref(), Some("203.0.113.7"));
        assert!(p.rex_detected);
        assert!(p.linger_enabled);
        assert_eq!(p.installed_clis, vec!["claude", "codex", "agy", "pi"]);
        assert!(p.summary_line(Some("203.0.113.7")).contains("Olo\u{00a0}Rex detected (untouched)"));
    }

    #[test]
    fn every_preview_command_appears_in_executed_script() {
        let setup_cases: Vec<(bool, StepAction)> = vec![
            (false, StepAction::CreateDedicatedUser { user: DEFAULT_HOST_USER.into(), pubkey: Some("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKey sam@workstation".into()), allow_sudo: true }),
            (
                false,
                StepAction::InstallBinaryFromLocal {
                    local_path: PathBuf::from("/usr/local/bin/olo-armadad"),
                    sha256_hex: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
                    staging_path: "/var/tmp/olo-armadad-upload-1234".into(),
                },
            ),
            (
                true,
                StepAction::InstallBinaryFromLocal {
                    local_path: PathBuf::from("/usr/local/bin/olo-armadad"),
                    sha256_hex: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
                    staging_path: String::new(),
                },
            ),
            (false, StepAction::InstallBinaryFromRelease { arch: "x86_64".into(), fetcher: Fetcher::Curl }),
            (false, StepAction::InstallBinaryFromRelease { arch: "aarch64".into(), fetcher: Fetcher::Wget }),
            (false, StepAction::InstallQuicWrapper { target_user: DEFAULT_HOST_USER.into(), target_home: "/home/olo-agent-armada".into(), bind_ip: "203.0.113.7".into(), needs_root: true }),
            (false, StepAction::InstallQuicWrapper { target_user: "sam".into(), target_home: "/home/sam".into(), bind_ip: "203.0.113.7".into(), needs_root: false }),
            (false, StepAction::InstallDedicatedService { user: DEFAULT_HOST_USER.into() }),
            (false, StepAction::EnableUserLinger { user: "sam".into() }),
            (true, StepAction::InstallLoginUserService { target_home: "/home/sam".into() }),
            (false, StepAction::VerifyDaemon { target_user: DEFAULT_HOST_USER.into(), as_dedicated: true }),
            (true, StepAction::VerifyDaemon { target_user: "sam".into(), as_dedicated: false }),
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
                if t.is_empty() || t.starts_with('#') || t.contains("<your SSH") || t.contains("ALL=(ALL)") || t.starts_with("rm -f '/var/tmp/olo-armadad-upload-") {
                    continue;
                }
                assert!(executed.contains(t), "preview line {t:?} missing from executed script for {action:?}:\n{executed}");
            }
        }

        let deprov_cases = vec![
            DeprovisionAction::RemoveSystemService,
            DeprovisionAction::RemoveUserService { target_home: "/home/sam".into() },
            DeprovisionAction::DisableUserLinger { user: "sam".into() },
            DeprovisionAction::RemoveUserWrappers { target_home: "/home/sam".into(), remove_wrapper: true, remove_oa_link: true },
            DeprovisionAction::RemoveUserStateDir { target_home: "/home/sam".into() },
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

    /// A host of our own for the live tests: Fedora with systemd as PID 1, sshd, and `admin`, a
    /// login user with sudo (`tools/dev/armada-host/Containerfile`), in a container that is
    /// removed when this is dropped, however the test ends.
    struct TestHost {
        name: String,
        port: u16,
        dir: PathBuf,
    }

    /// The test hosts there are now: the known-hosts file they share goes with the last.
    static TEST_HOSTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    fn podman(args: &[&str], stdin: Option<&[u8]>) -> (bool, String) {
        let mut child = Command::new("podman")
            .args(args)
            .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("podman is needed for the live host tests");
        if let Some(bytes) = stdin {
            child.stdin.take().unwrap().write_all(bytes).unwrap();
        }
        let out = child.wait_with_output().unwrap();
        (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
    }

    /// What a test host runs: Fedora (this computer's own kind), or Debian 12, whose C
    /// library is older than the one this computer's programs are linked to
    /// (`tools/dev/armada-host/Containerfile.debian`).
    #[derive(Clone, Copy)]
    enum Image {
        Fedora,
        Debian12,
    }

    impl TestHost {
        fn start(tag: &str) -> Self {
            Self::start_on(Image::Fedora, tag)
        }

        fn start_on(image: Image, tag: &str) -> Self {
            let context = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/dev/armada-host");
            let (file, named) = match image {
                Image::Fedora => ("Containerfile", "localhost/olo-armada-host-test"),
                Image::Debian12 => ("Containerfile.debian", "localhost/olo-armada-host-test-debian"),
            };
            let (built, said) = podman(&["build", "-q", "--http-proxy=false", "-f", context.join(file).to_str().unwrap(), "-t", named, context.to_str().unwrap()], None);
            assert!(built, "the test host's image did not build:\n{said}");

            // (Host keys the tests trust go in a file of their own, never the person's.)
            crate::transport::TEST_KNOWN_HOSTS.get_or_init(|| PathBuf::from(format!("/var/tmp/olo-armada-host-test-{}-known_hosts", std::process::id())));
            TEST_HOSTS.fetch_add(1, Ordering::SeqCst);
            let name = format!("olo-armada-host-test-{}-{tag}", std::process::id());
            let dir = PathBuf::from(format!("/var/tmp/{name}"));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let mut host = Self { name, port: 0, dir };
            let (ran, said) = podman(&["run", "-d", "--rm", "--systemd=always", "--http-proxy=false", "--name", &host.name, "-p", "127.0.0.1::22", named], None);
            assert!(ran, "the test host did not start:\n{said}");

            let deadline = std::time::Instant::now() + Duration::from_secs(40);
            // (Debian's is `ssh.service`.)
            while !host.sh("systemctl is-active sshd.service || systemctl is-active ssh.service").0 {
                assert!(std::time::Instant::now() < deadline, "the test host's sshd was not up in 40 s:\n{}", host.sh("systemctl status sshd.service ssh.service --no-pager").1);
                std::thread::sleep(Duration::from_millis(200));
            }

            let key = host.dir.join("key");
            let made = Command::new("ssh-keygen").args(["-q", "-t", "ed25519", "-N", "", "-C", "olo-armada-host-test", "-f"]).arg(&key).status().expect("ssh-keygen is needed for the live host tests");
            assert!(made.success(), "ssh-keygen made no key");
            let public = std::fs::read(key.with_extension("pub")).unwrap();
            let (ok, said) = podman(
                &["exec", "-i", &host.name, "sh", "-c", "cat > /home/admin/.ssh/authorized_keys && chown admin:admin /home/admin/.ssh/authorized_keys && chmod 0600 /home/admin/.ssh/authorized_keys"],
                Some(&public),
            );
            assert!(ok, "the test host took no key:\n{said}");

            let (ok, said) = podman(&["port", &host.name, "22/tcp"], None);
            host.port = said.trim().rsplit(':').next().and_then(|p| p.parse().ok()).filter(|_| ok).unwrap_or_else(|| panic!("the test host has no SSH port: {said}"));
            host
        }

        /// Runs `script` on the host as root: whether it succeeded, and what it said.
        fn sh(&self, script: &str) -> (bool, String) {
            podman(&["exec", &self.name, "sh", "-c", script], None)
        }

        /// The daemon's answer to `oa status`, asked as its own account, if it answers.
        fn daemon_status(&self) -> Option<serde_json::Value> {
            let (ok, said) = self.sh("runuser -u olo-agent-armada -- /usr/local/bin/oa status --json");
            let reply: serde_json::Value = serde_json::from_str(&said).ok().filter(|_| ok)?;
            Some(reply["data"]["data"].clone())
        }

        fn daemon_pid(&self) -> Option<u64> {
            self.daemon_status()?["pid"].as_u64()
        }

        /// Runs `oa ARGS` as the daemon's account.
        fn oa(&self, args: &str) -> (bool, String) {
            self.sh(&format!("cd /home/olo-agent-armada && runuser -u olo-agent-armada -- /usr/local/bin/oa {args}"))
        }

        /// Sets the host up as the wizard does for a remote host and a dedicated account: sign in
        /// over SSH with a key file, look, plan (uploading the tree's own daemon), run the plan.
        fn set_up(&self) -> Result<SetupSuccess, SetupFailure> {
            self.set_up_with(&tree_daemon())
        }

        /// [`Self::set_up`], carrying `daemon` as this computer's build of it.
        fn set_up_with(&self, daemon: &Path) -> Result<SetupSuccess, SetupFailure> {
            match self.set_up_once(daemon) {
                // (Its key, new to this computer as any new host's is: trusted, as the person does.)
                Err(failure) => match crate::transport::HostKey::in_error(&failure.output) {
                    Some(key) => {
                        key.trust().expect("the tests' known-hosts file can be written");
                        self.set_up_once(daemon)
                    }
                    None => Err(failure),
                },
                done => done,
            }
        }

        fn request(&self) -> SetupRequest {
            SetupRequest {
                host_id: None,
                label: "Test Host".into(),
                target: SetupTarget::Remote { address: format!("admin@127.0.0.1:{}", self.port), auth: SshAuth::KeyFile { path: self.dir.join("key").to_string_lossy().into_owned() } },
                mode: SetupMode::DedicatedUser,
                allow_dedicated_sudo: false,
                user: LocalUserConfig { handle: "tester".into(), email: "tester@example.com".into(), display_name: "Tester".into() },
                ssh_keys: false,
            }
        }

        /// The wizard, looking at the host as it is now and carrying `daemon`, offers no
        /// step: what a host that is set up is shown (set-up is idempotent to the person
        /// too, not only in what its steps do).
        fn assert_nothing_is_left_to_do(&self, daemon: &Path) {
            let req = self.request();
            let (mut probe, _) = inspect_host(&req, None).unwrap_or_else(|f| panic!("the host could not be looked at:\n{}", said(&f)));
            probe.local_binary_path = Some(daemon.to_path_buf());
            let steps: Vec<&str> = plan_setup(&probe, &req).expect("a host that can be set up").iter().map(|step| step.id).collect();
            assert!(steps.is_empty(), "a host just set up is offered steps again: {steps:?}\nas the look found it: {probe:#?}");
        }

        fn set_up_once(&self, daemon: &Path) -> Result<SetupSuccess, SetupFailure> {
            let req = self.request();
            let (mut probe, _) = inspect_host(&req, None)?;
            probe.local_binary_path = Some(daemon.to_path_buf());
            let steps = plan_setup(&probe, &req).expect("a host that can be set up");
            execute_setup(&req, &probe, &steps, None, None, Arc::new(AtomicBool::new(false)), |_| {})
        }

        /// Leaves the host with the account and the daemon's binary, but no service.
        fn with_account_and_daemon(&self) {
            let (ok, said) = self.sh("useradd -m -s /bin/bash olo-agent-armada");
            assert!(ok, "{said}");
            let (ok, said) = podman(&["cp", tree_daemon().to_str().unwrap(), &format!("{}:/usr/local/bin/olo-armadad", self.name)], None);
            assert!(ok, "{said}");
            let (ok, said) = self.sh("chmod 0755 /usr/local/bin/olo-armadad && ln -sf /usr/local/bin/olo-armadad /usr/local/bin/oa");
            assert!(ok, "{said}");
        }
    }

    impl Drop for TestHost {
        fn drop(&mut self) {
            let _ = podman(&["rm", "-f", "-t", "0", &self.name], None);
            let _ = std::fs::remove_dir_all(&self.dir);
            // (Each run left its file in /var/tmp for good.)
            if TEST_HOSTS.fetch_sub(1, Ordering::SeqCst) == 1
                && let Some(known) = crate::transport::TEST_KNOWN_HOSTS.get()
            {
                let _ = std::fs::remove_file(known);
            }
        }
    }

    /// The tree's own build of the daemon: in the profile's folder, which the test's binary is
    /// somewhere under (`deps/`, or `build/<package>/<hash>/out/` as Jato lays tests out).
    fn tree_daemon() -> PathBuf {
        let exe = std::env::current_exe().unwrap();
        exe.ancestors()
            .skip(1)
            .take(6)
            .map(|dir| dir.join("olo-armadad"))
            .find(|daemon| daemon.is_file())
            .unwrap_or_else(|| panic!("no olo-armadad above {}: jato build -p olo-armadad", exe.display()))
    }

    fn said(failure: &SetupFailure) -> String {
        format!("{}\n{}\n{}", failure.title, failure.detail, failure.output)
    }

    /// The whole wizard on a host nothing was done to: what it leaves is a daemon that answers,
    /// and a host entry the client connects to. (The first real host, 2026-12-04, ended at
    /// "Verify olo-armadad is healthy": the account's `~/.local` was root's, so its daemon
    /// could not make its state folder and never started.) Setting the same host up again
    /// leaves that daemon running: it is the one holding every agent's terminal.
    #[test]
    #[ignore = "live: a Fedora host in a container (podman), set up over SSH"]
    fn a_fresh_host_is_set_up_and_its_daemon_answers() {
        let host = TestHost::start("fresh");
        // A host this computer has never seen is not spoken to before its key is trusted:
        // what comes back is its key to check, and nothing on it has changed. (Any key was
        // taken for the host's: a sudo password and the daemon went to whoever answered.)
        let unknown = host.set_up_once(&tree_daemon()).expect_err("a host never seen was set up without its key being trusted");
        let key = crate::transport::HostKey::in_error(&unknown.output).unwrap_or_else(|| panic!("no host key in the refusal:\n{}", said(&unknown)));
        assert!(key.fingerprint.starts_with("SHA256:") && !unknown.changed_host, "{key:?}");
        assert!(!host.sh("id -u olo-agent-armada").0, "the host was changed before its key was trusted");

        let done = host.set_up().unwrap_or_else(|f| panic!("setting a fresh host up failed:\n{}", said(&f)));
        assert_eq!(done.host_entry.address, format!("olo-agent-armada@127.0.0.1:{}", host.port));
        assert!(!done.daemon_version.is_empty(), "the client's connection said no version");
        let pid = host.daemon_pid().expect("the daemon answers its own account");

        host.assert_nothing_is_left_to_do(&tree_daemon());
        host.set_up().unwrap_or_else(|f| panic!("setting the host up a second time failed:\n{}", said(&f)));
        assert_eq!(host.daemon_pid(), Some(pid), "setting up a host that is set up restarted its daemon");

        // What an Agent Screen draws with is there (the image is a server's: no Mesa, none of
        // the libraries Olo's session links; a screen could not be started on a host set up).
        let (drawn, lacking) = host.sh("L=$(ldconfig -p); for l in libEGL_mesa.so.0 libwayland-server.so.0 libvulkan.so.1 libgbm.so.1 libinput.so.10 libseat.so.1 libpixman-1.so.0 libpipewire-0.3.so.0 libdisplay-info.so; do case \"$L\" in *\"$l\"*) ;; *) echo \"no $l\"; exit 1;; esac; done; ls /usr/lib64/libgallium* >/dev/null");
        assert!(drawn, "setting up left the host without what a screen draws with: {lacking}");

        // What the host is for: an agent starts on it (the image has no bubblewrap, which every
        // agent's sandbox needs: setting up installed it).
        let (started, out) = host.oa("agent add scratch shell --cli command --cwd /home/olo-agent-armada --start");
        assert!(started, "no agent could be started on the host just set up:\n{out}");

        // An agent whose program the host doesn't have is refused in words, and nothing of
        // it is started (it started, exited, and left a dead terminal).
        let (launched, out) = host.oa("agent add scratch lead --cli claude --cwd /home/olo-agent-armada --start");
        assert!(!launched && out.contains("isn’t installed on this host"), "a lead whose CLI the host lacks was not refused in words:\n{out}");

        // The account's shell is brush, installed by setting up (the image has none).
        let (_, shell) = host.sh("getent passwd olo-agent-armada | cut -d: -f7");
        assert_eq!(shell.trim(), BRUSH, "the dedicated account does not sign in to brush");
        let (runs, out) = host.sh(&format!("runuser -u olo-agent-armada -- {BRUSH} -c 'echo it-runs'"));
        assert!(runs && out.contains("it-runs"), "brush does not run as the account: {out}");

        // A host that answers with another key than the one trusted is refused, in words.
        let (ok, out) = host.sh("rm -f /etc/ssh/ssh_host_* && ssh-keygen -A >/dev/null && systemctl restart sshd.service");
        assert!(ok, "{out}");
        let changed = host.set_up_once(&tree_daemon()).expect_err("a host whose key changed was set up again");
        assert!(changed.output.contains("another key than the one this computer knows"), "{}", said(&changed));
    }

    /// A host with an older C library than this computer's (Debian 12: what most servers
    /// are) is set up with the daemon the app carries, built static: the daemon answers,
    /// an agent starts in its sandbox, and the account signs in to brush. This computer's
    /// own build of the daemon, which the app sent before, doesn't start there ("version
    /// `GLIBC_2.38' not found"): a host of the commonest kind could not be set up at all.
    #[test]
    #[ignore = "live: a Debian 12 host in a container (podman), set up over SSH"]
    fn an_older_host_is_set_up_with_the_daemon_the_app_carries() {
        let host = TestHost::start_on(Image::Debian12, "debian");
        // (Kept in the test's own folder, not the person's cache.)
        let carried = carried_daemon_file_in(&host.dir.join("daemon"), "x86_64").expect("the app carries a daemon for x86_64 hosts");
        host.set_up_with(&carried).unwrap_or_else(|f| panic!("setting the Debian host up failed:\n{}", said(&f)));
        assert!(host.daemon_pid().is_some(), "the daemon doesn’t answer on the host just set up");
        // What an Agent Screen draws with is there, by Debian's names for it (the image is a
        // server's: no Mesa, none of the libraries Olo's session links), but for
        // libdisplay-info, which Debian 12 has no package of; and with that the host is
        // set up: no step is offered for it again (the one that installs these was, every
        // time, for the library that can't be had).
        let (drawn, lacking) =
            host.sh("L=$(ldconfig -p); for l in libEGL_mesa.so.0 libwayland-server.so.0 libvulkan.so.1 libgbm.so.1 libinput.so.10 libseat.so.1 libpixman-1.so.0 libpipewire-0.3.so.0 libvulkan_lvp.so; do case \"$L\" in *\"$l\"*) ;; *) echo \"no $l\"; exit 1;; esac; done");
        assert!(drawn, "setting up left the Debian host without what a screen draws with: {lacking}");
        host.assert_nothing_is_left_to_do(&carried);
        let (started, out) = host.oa("agent add scratch shell --cli command --cwd /home/olo-agent-armada --start");
        assert!(started, "no agent could be started on the host just set up:\n{out}");
        let (_, shell) = host.sh("getent passwd olo-agent-armada | cut -d: -f7");
        assert_eq!(shell.trim(), BRUSH, "the dedicated account does not sign in to brush");
        let (runs, out) = host.sh(&format!("runuser -u olo-agent-armada -- {BRUSH} -c 'echo it-runs'"));
        assert!(runs && out.contains("it-runs"), "brush does not run as the account: {out}");
        // Set up again, nothing is done over: the daemon is the one that was running.
        let pid = host.daemon_pid();
        host.set_up_with(&carried).unwrap_or_else(|f| panic!("setting the Debian host up a second time failed:\n{}", said(&f)));
        assert_eq!(host.daemon_pid(), pid, "setting up a host that is set up restarted its daemon");
    }

    /// A host whose daemon is another build than the one the app carries is updated by
    /// setting it up again, and the daemon that was running takes the new build up without
    /// ending what it runs: the shell started under the old one is the same process after.
    /// The older build here is this computer's own (linked to its C library), which is what
    /// every host set up before the app carried a static daemon runs; the new one is the
    /// static one: the path each of those hosts takes at its next update.
    #[test]
    #[ignore = "live: a Fedora host in a container (podman), set up over SSH"]
    fn a_host_with_another_build_of_the_daemon_is_updated_and_keeps_its_agents() {
        let host = TestHost::start("update");
        let carried = carried_daemon_file_in(&host.dir.join("daemon"), "x86_64").expect("the app carries a daemon for x86_64 hosts");
        host.set_up_with(&tree_daemon()).unwrap_or_else(|f| panic!("setting the host up failed:\n{}", said(&f)));
        let old_build = host.daemon_status().and_then(|s| s["build_sha256"].as_str().map(str::to_owned)).expect("the daemon says its build");
        let (started, out) = host.oa("agent add scratch shell --cli command --cwd /home/olo-agent-armada --start");
        assert!(started, "{out}");
        let shell_pid = |host: &TestHost| -> Option<u64> {
            let (ok, out) = host.oa("list --tree scratch --json");
            let reply: serde_json::Value = serde_json::from_str(&out).ok().filter(|_| ok)?;
            reply["data"]["data"].as_array()?.iter().find(|a| a["handle"] == "shell" && a["has_pty"] == true)?["pid"].as_u64()
        };
        let before = shell_pid(&host).expect("the shell runs under the older daemon");
        // (Something on its screen, and a way to wait for what it shows.)
        let shows = |host: &TestHost, text: &str| {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            loop {
                let (_, screen) = host.oa("read scratch shell --lines 60");
                if screen.contains(text) || std::time::Instant::now() > deadline {
                    return screen.contains(text);
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        };
        host.oa("send scratch shell 'echo before-$((40+2))'");
        assert!(shows(&host, "before-42"), "the shell did not run what was typed");

        host.set_up_with(&carried).unwrap_or_else(|f| panic!("updating the host failed:\n{}", said(&f)));
        let new_build = host.daemon_status().and_then(|s| s["build_sha256"].as_str().map(str::to_owned)).expect("the daemon says its build");
        assert_eq!(new_build, file_sha256_hex(&carried).unwrap(), "the running daemon is not the build the app carries (it was {old_build})");
        assert_eq!(shell_pid(&host), Some(before), "the shell did not survive the daemon's update");
        let (alive, out) = host.sh(&format!("kill -0 {before}"));
        assert!(alive, "the shell's process is gone: {out}");
        // Its terminal is as it was, and goes on: what was on its screen is there under the
        // new build, and what is typed now is run and read.
        let (_, screen) = host.oa("read scratch shell --lines 60");
        assert!(screen.contains("before-42"), "the shell's screen was not kept across the update:\n{screen}");
        host.oa("send scratch shell 'echo after-$((40+3))'");
        assert!(shows(&host, "after-43"), "the shell's terminal is not read after the update");
    }

    /// `ssh` and `git` in an agent's terminal on a Fedora host: ssh reads its configuration
    /// in the agent's sandbox (Fedora's `/etc/ssh/ssh_config.d` is root's, which is nobody's
    /// in the sandbox's user namespace, and ssh refused it: "Bad owner or permissions", every
    /// `git clone` over SSH failed), and the person's SSH keys reach it from Passwords on the
    /// computer connected, said as this host's asking, while connected and allowed (they
    /// never did: Ben, 2026-12-05, "ssh agent forwarding not working in the terminal?").
    #[test]
    #[ignore = "live: a Fedora host in a container (podman), set up over SSH"]
    fn ssh_in_an_agents_terminal_reads_its_config_and_is_given_the_keys() {
        use std::io::{BufRead as _, Write as _};
        let host = TestHost::start("keys");
        let done = host.set_up().unwrap_or_else(|f| panic!("setting the host up failed:\n{}", said(&f)));
        // Passwords, the test's own (never the person's): one key, and who asked for it.
        let public = std::fs::read_to_string(host.dir.join("key.pub")).unwrap();
        let blob = public.split_whitespace().nth(1).unwrap().to_owned();
        let socket = host.dir.join("passwords.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let asked_in = asked.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut line = String::new();
                let _ = std::io::BufReader::new(&stream).read_line(&mut line);
                if let Ok(olo_keychain::Request::SshKeysFor { ref origin }) = serde_json::from_str(&line) {
                    asked_in.lock().unwrap().push(origin.clone());
                    let keys = olo_keychain::Response::SshKeys { keys: vec![olo_keychain::SshKey { key: blob.clone(), comment: "armada-keys-test".into() }] };
                    let _ = writeln!(&stream, "{}", serde_json::to_string(&keys).unwrap());
                }
            }
        });
        // SAFETY: set before the connection that reads it is made, and read by nothing else
        // this test binary runs at the same time (the live tests are run one by one).
        unsafe { std::env::set_var("OLO_KEYCHAIN_SOCKET", &socket) };
        let entry = HostEntry { ssh_keys: true, ..done.host_entry.clone() };
        let (conn, _) = crate::transport::ArmadaConn::connect(&entry, &host.request().user).unwrap_or_else(|e| panic!("no connection to the host: {e}"));
        let link = "/home/olo-agent-armada/.local/state/olo-armada-keys/agent.sock";
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        while !host.sh(&format!("test -S {link}")).0 {
            assert!(std::time::Instant::now() < deadline, "the host was not given the keys in 15 s");
            std::thread::sleep(Duration::from_millis(200));
        }

        let (started, out) = host.oa("agent add scratch shell --cli command --cwd /home/olo-agent-armada --start");
        assert!(started, "{out}");
        let shows = |text: &str| {
            let deadline = std::time::Instant::now() + Duration::from_secs(15);
            loop {
                let (_, screen) = host.oa("read scratch shell --lines 60");
                if screen.contains(text) || std::time::Instant::now() > deadline {
                    return (screen.contains(text), screen);
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        };
        // What ssh would use, read from its configuration in the sandbox: the agent the
        // host was given, the shell having none of its own.
        let agent_line = |n: u32| format!("send scratch shell 'echo \"agent-{n}:[$(ssh -G example.invalid | grep -i ^identityagent)]\"'");
        host.oa(&agent_line(1));
        let (read, screen) = shows(&format!("agent-1:[identityagent {link}]"));
        assert!(read, "ssh in the agent's terminal didn't read its configuration as meant:\n{screen}");
        // And that agent is Passwords' here, asked as this host.
        host.oa(&format!("send scratch shell 'SSH_AUTH_SOCK={link} ssh-add -l; echo listed-$((40+2))'"));
        let (listed, screen) = shows("listed-42");
        assert!(listed && screen.contains("armada-keys-test"), "the agent's terminal wasn't given the person's keys:\n{screen}");
        assert_eq!(asked.lock().unwrap().first().map(|o| o.host.clone()), Some(entry.label.clone()), "Passwords wasn't told which host asked");

        // Taken back (Edit Host's choice turned off, the app connected again without it):
        // the keys go with the connection that gave them, and ssh there is as it was.
        drop(conn);
        let entry = HostEntry { ssh_keys: false, ..entry };
        let (conn, _) = crate::transport::ArmadaConn::connect(&entry, &host.request().user).unwrap_or_else(|e| panic!("no connection to the host: {e}"));
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        while host.sh(&format!("test -S {link}")).0 {
            assert!(std::time::Instant::now() < deadline, "the keys stayed on the host after the connection that gave them ended");
            std::thread::sleep(Duration::from_millis(200));
        }
        host.oa(&agent_line(2));
        let (plain, screen) = shows("agent-2:[]");
        assert!(plain, "ssh on the host still names an agent the host wasn't given:\n{screen}");
        drop(conn);
    }

    /// Removing Agent Armada from a host it was set up on, with an agent at work there,
    /// leaves the host as it was found: the daemon and its agent ended, its service, `oa`,
    /// the shell it installed, the account and its home gone; who signed in still signs
    /// in, a second look finds nothing left to remove, and the host can be set up again.
    /// (Nothing ran the removal against a real host: a step that fails there leaves an
    /// account and a daemon running behind the word "removed".)
    #[test]
    #[ignore = "live: a Fedora host in a container (podman), set up over SSH"]
    fn armada_removed_from_a_host_leaves_it_as_it_was_found() {
        let host = TestHost::start("remove");
        host.set_up().unwrap_or_else(|f| panic!("setting the host up failed:\n{}", said(&f)));
        let (started, out) = host.oa("agent add scratch shell --cli command --cwd /home/olo-agent-armada --start");
        assert!(started, "{out}");

        let req = DeprovisionRequest { host_id: "test".into(), label: "Test Host".into(), target: host.request().target, remove_data_and_user: true };
        let look = |what: &str| inspect_for_deprovision(&req, None).unwrap_or_else(|f| panic!("{what}:\n{}", said(&f)));
        let (probe, steps) = look("the host could not be looked at");
        assert!(!steps.is_empty(), "a host just set up has nothing to remove: {probe:#?}");
        let removed = execute_deprovision(&req, &probe, &steps, None, None, Arc::new(AtomicBool::new(false)), |_| {}).unwrap_or_else(|f| panic!("removing Agent Armada failed:\n{}", said(&f)));
        assert!(removed.removed_daemon_or_cli && removed.removed_dedicated_user, "{removed:?}");

        let (gone, left) = host.sh(&format!(
            "for f in {INSTALL_BIN_PATH} {INSTALL_CLI_PATH} {BRUSH} /etc/systemd/system/olo-armadad.service /home/{DEFAULT_HOST_USER} /etc/sudoers.d/{DEFAULT_HOST_USER}; do [ -e \"$f\" ] && {{ echo \"left: $f\"; exit 1; }}; done; id {DEFAULT_HOST_USER} >/dev/null 2>&1 && {{ echo 'left: the account'; exit 1; }}; pgrep -x olo-armadad >/dev/null && {{ echo 'left: a daemon running'; exit 1; }}; exit 0"
        ));
        assert!(gone, "removing Agent Armada left something on the host: {left}");
        let (_, again) = look("who signed in can no longer look at the host");
        assert!(again.is_empty(), "a host Agent Armada was removed from is offered steps again: {:?}", again.iter().map(|step| step.id).collect::<Vec<_>>());

        host.set_up().unwrap_or_else(|f| panic!("setting the host up after removing Agent Armada failed:\n{}", said(&f)));
        assert!(host.daemon_pid().is_some(), "the daemon doesn’t answer on the host set up again");
    }

    /// A host as the build of 2026-12-04 left it (the account, a `~/.local` that is root's, a
    /// service restarting a daemon that can't start) is mended by setting it up again: what
    /// Try Again does.
    #[test]
    #[ignore = "live: a Fedora host in a container (podman), set up over SSH"]
    fn a_host_whose_daemon_could_not_start_is_mended_by_setting_it_up_again() {
        let host = TestHost::start("mend");
        host.with_account_and_daemon();
        let unit = "[Service]\nUser=olo-agent-armada\nEnvironment=HOME=/home/olo-agent-armada\nExecStart=/usr/local/bin/olo-armadad daemon\nRestart=on-failure\nRestartSec=2\n[Install]\nWantedBy=multi-user.target\n";
        let (ok, out) = host.sh(&format!(
            "install -d -o olo-agent-armada -g olo-agent-armada -m 0755 /home/olo-agent-armada/.local/bin && printf '%s' '{unit}' > /etc/systemd/system/olo-armadad.service && systemctl daemon-reload && systemctl enable --now olo-armadad.service && sleep 1"
        ));
        assert!(ok, "{out}");
        assert_eq!(host.daemon_pid(), None, "the host was not left broken: its daemon answers");

        host.set_up().unwrap_or_else(|f| panic!("setting the broken host up again failed:\n{}", said(&f)));
        assert!(host.daemon_pid().is_some(), "the daemon still does not answer");
    }

    /// When the daemon can't start for a reason setting up doesn't mend (here a file where its
    /// state folder goes), the step that starts it is the one that fails, and what the wizard
    /// shows of its output (the last eight lines) has the daemon's own words and what its
    /// service is doing. (It used to pass, the unit being "active" between two restarts, and
    /// the next step then said "cannot connect" fifteen times.) The service then gives the
    /// daemon up (it was restarted every two seconds for good), and once what stood in its
    /// way is gone, setting up again starts it at once: a unit that hit its start limit
    /// refuses a start for two minutes unless its count is cleared.
    #[test]
    #[ignore = "live: a Fedora host in a container (podman), set up over SSH"]
    fn a_daemon_that_cannot_start_fails_the_step_that_starts_it_in_its_own_words() {
        let host = TestHost::start("words");
        host.with_account_and_daemon();
        let (ok, out) =
            host.sh("install -d -o olo-agent-armada -g olo-agent-armada /home/olo-agent-armada/.local /home/olo-agent-armada/.local/state && touch /home/olo-agent-armada/.local/state/olo-armada");
        assert!(ok, "{out}");

        let failure = host.set_up().expect_err("a host whose daemon can't start was said to be set up");
        assert!(failure.title.contains("Install and start olo-armadad.service"), "another step failed:\n{}", said(&failure));
        let shown: Vec<&str> = failure.output.trim().lines().rev().take(8).collect();
        assert!(
            shown.iter().any(|l| l.contains("cannot create its state folder /home/olo-agent-armada/.local/state/olo-armada")),
            "the daemon's own words are not in what is shown:\n{}",
            said(&failure)
        );
        assert!(shown.iter().any(|l| l.contains("olo-armadad.service is ")), "what the service is doing is not in what is shown:\n{}", said(&failure));

        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while !host.sh("systemctl is-failed olo-armadad.service").0 {
            assert!(
                std::time::Instant::now() < deadline,
                "the service still restarts a daemon that can't start: {}",
                host.sh("systemctl show olo-armadad.service -p ActiveState -p SubState -p NRestarts").1
            );
            std::thread::sleep(Duration::from_millis(500));
        }
        let (ok, out) = host.sh("rm -f /home/olo-agent-armada/.local/state/olo-armada");
        assert!(ok, "{out}");
        host.set_up().unwrap_or_else(|f| panic!("setting the host up again, what stood in the daemon's way gone, failed:\n{}", said(&f)));
        assert!(host.daemon_pid().is_some(), "the daemon still does not answer");
    }

    #[test]
    fn verify_clean_script_fails_when_system_unit_still_active() {
        use std::os::unix::fs::PermissionsExt;

        let dir = PathBuf::from(format!("/var/tmp/olo-armada-test-verify-{}", std::process::id()));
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
            "VerifyClean MUST fail when system olo-armadad.service is active (stdout={}, stderr={})",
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

        let dir = PathBuf::from(format!("/var/tmp/olo-armada-test-userdel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (name, body) in [
            ("id", "#!/bin/sh\necho 999\nexit 0\n"),
            ("pkill", "#!/bin/sh\nexit 0\n"),
            ("sleep", "#!/bin/sh\nexit 0\n"),
            ("userdel", "#!/bin/sh\necho 'userdel: user olo-agent-armada is currently used by process 42' >&2\nexit 8\n"),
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
            login_user: "sam".into(),
            login_home: "/home/sam".into(),
            is_root: false,
            has_sudo: true,
            passwordless_sudo: true,
            has_system_unit: true,
            has_template_unit: true,
            system_unit_active: true,
            has_user_unit: false,
            user_unit_active: false,
            has_usr_local_armadad: true,
            has_usr_local_of: true,
            has_user_quic_wrapper: false,
            has_user_oa_link: false,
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
                installed_brush: false,
            }),
        };
        let req = DeprovisionRequest {
            host_id: "h1".into(),
            label: "build-server".into(),
            target: SetupTarget::Remote { address: "sam@203.0.113.7".into(), auth: SshAuth::Auto },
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
            installed_brush: false,
        };
        let mut dprobe = DeprovisionProbe {
            is_local: false,
            os: "Linux".into(),
            arch: "x86_64".into(),
            distro: "Ubuntu 24.04.2 LTS".into(),
            login_user: "sam".into(),
            login_home: "/home/sam".into(),
            is_root: false,
            has_sudo: true,
            passwordless_sudo: true,
            has_system_unit: true,
            has_template_unit: false,
            system_unit_active: true,
            has_user_unit: false,
            user_unit_active: false,
            has_usr_local_armadad: true,
            has_usr_local_of: true,
            has_user_quic_wrapper: false,
            has_user_oa_link: false,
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
            label: "Build Server".into(),
            target: SetupTarget::Remote { address: "sam@203.0.113.7".into(), auth: SshAuth::Auto },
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
        let setup_req = sample_req(SetupTarget::Remote { address: "sam@203.0.113.7".into(), auth: SshAuth::Auto }, SetupMode::DedicatedUser);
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
            installed_brush: false,
        };
        let usr = ProvisionReceipt {
            mode: "login_user".into(),
            target_user: "sam".into(),
            created_dedicated_user: false,
            installed_sudoers: false,
            enabled_linger: true,
            installed_usr_local_bin: false,
            installed_quic_wrapper: true,
            installed_system_unit: false,
            installed_user_unit: true,
            installed_brush: false,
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
            login_user: "sam".into(),
            login_home: "/home/sam".into(),
            is_root: false,
            has_sudo: true,
            passwordless_sudo: false,
            has_system_unit: false,
            has_template_unit: false,
            system_unit_active: false,
            has_user_unit: true,
            user_unit_active: true,
            has_usr_local_armadad: true,
            has_usr_local_of: true,
            has_user_quic_wrapper: true,
            has_user_oa_link: true,
            has_user_state_dir: true,
            dedicated_user_exists: false,
            has_dedicated_sudoers: false,
            has_system_receipt_dir: false,
            linger_enabled: true,
            rex_detected: false,
            receipt: Some(ProvisionReceipt {
                mode: "login_user".into(),
                target_user: "sam".into(),
                created_dedicated_user: false,
                installed_sudoers: false,
                enabled_linger: true,
                installed_usr_local_bin: true,
                installed_quic_wrapper: true,
                installed_system_unit: false,
                installed_user_unit: true,
                installed_brush: false,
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
        // First run created olo-agent-armada and failed partway; retry inspects the host and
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
            installed_brush: false,
        };
        let mut retry_probe = sample_probe(false);
        retry_probe.dedicated_user_exists = true;
        retry_probe.linger_enabled = true;
        retry_probe.existing_receipt = Some(prev.clone());
        let req = sample_req(SetupTarget::Remote { address: "sam@203.0.113.7".into(), auth: SshAuth::Auto }, SetupMode::DedicatedUser);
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
            login_user: "sam".into(),
            login_home: "/home/sam".into(),
            is_root: false,
            has_sudo: true,
            passwordless_sudo: true,
            has_system_unit: true,
            has_template_unit: false,
            system_unit_active: true,
            has_user_unit: false,
            user_unit_active: false,
            has_usr_local_armadad: true,
            has_usr_local_of: true,
            has_user_quic_wrapper: false,
            has_user_oa_link: false,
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
            label: "Build Server".into(),
            target: SetupTarget::Remote { address: "sam@203.0.113.7".into(), auth: SshAuth::Auto },
            remove_data_and_user: true,
        };
        let dsteps = plan_deprovision(&dprobe, &dreq).unwrap();
        let dids: Vec<&str> = dsteps.iter().map(|s| s.id).collect();
        assert!(dids.contains(&"rm-dedicated-user"), "deprovision must still remove dedicated user after retry: {dids:?}");
        assert!(dids.contains(&"disable-linger"), "deprovision must still disable linger after retry when no Rex: {dids:?}");
    }
}
