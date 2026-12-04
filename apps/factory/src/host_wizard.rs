//! Full zero-manual-steps **Set Up Agent Factory Host** & **Deprovision Host**
//! wizards for Olo Agent Factory.
//!
//! Guides an operator through onboarding or cleanly undoing either a **Remote
//! Linux Host** (prerequisite: SSH key for a user with sudo access) or **This
//! Computer (local)** (prerequisite: local user with sudo access) with zero
//! manual commands.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use olo_kit::{
    Child, Cx, Element, IntoElement as _, ParentElement as _, ScrollHandle, SharedString, Styled as _, TimerId, View, WindowOptions, canvas, div, metrics as m, open_window, point, px, style, theme,
    widgets::{
        AlertFrame, BBox, Button, CheckBox, Light, MenuField, ScrollView, StatusBar, StringView, TextControl, TextField, TextFieldEvent, alert_title, button_row, divider_for, inline_error, light,
        separator,
    },
};
use olo_theme::{Rgba, ThemeMode};
use zeroize::Zeroizing;

use crate::config::{HostEntry, LocalUserConfig, SshAuth};
use crate::host_setup::{
    DeprovisionProbe, DeprovisionRequest, DeprovisionStep, DeprovisionSuccess, Fetcher, HostProbe, KeptReason, ProvisionReceipt, SetupFailure, SetupMode, SetupProgress, SetupRequest, SetupStep,
    SetupSuccess, SetupTarget, StepAction, execute_deprovision, execute_setup, inspect_for_deprovision, inspect_host, plan_deprovision, plan_setup, render_step_script,
};
use crate::transport::{default_host_label, parse_ssh_address};

pub type OnWizardComplete = Arc<dyn Fn(HostEntry, LocalUserConfig) + Send + Sync>;
pub type OnDeprovisionComplete = Arc<dyn Fn(String) + Send + Sync>;

const WIZARD_WIDTH: f32 = 660.0;
const AMBER_WARN: Rgba = [0xE3, 0xA0, 0x08, 0xFF];
const SLATE_BAR_LIGHT: Rgba = [0x5E, 0x6E, 0x84, 0xFF];
const SLATE_BAR_DARK: Rgba = [0x8C, 0x9D, 0xB3, 0xFF];

/// Unified label column across EVERY box and section of the wizard so stacked
/// controls share one vertical axis to 0 px across all scales.
fn wizard_divider() -> f32 {
    divider_for(&["Target:", "Host Label:", "SSH Address:", "SSH Key:", "Key Reference:", "Key File:", "Daemon Mode:", "Handle:", "Email:", "Display Name:", "Sudo Password:"])
}

fn box_inner_width() -> f32 {
    WIZARD_WIDTH - 2.0 * m::WINDOW_INSET - 2.0 * m::BOX_INSET
}

fn checkbox_hint_indent() -> f32 {
    m::MARK_SIZE + m::MARK_GAP
}

fn neutral_bar_color() -> olo_kit::Hsla {
    let p = theme::palette();
    style::c(if p.mode == ThemeMode::Dark { SLATE_BAR_DARK } else { SLATE_BAR_LIGHT })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TargetKind {
    Remote,
    Local,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AuthKind {
    Auto,
    Agent,
    OpRef,
    KeyFile,
}

impl AuthKind {
    const ALL: [AuthKind; 4] = [AuthKind::Auto, AuthKind::Agent, AuthKind::OpRef, AuthKind::KeyFile];

    fn labels() -> Vec<SharedString> {
        vec!["Auto (SSH Agent or ~/.ssh)".into(), "SSH Agent (Olo Passwords / 1Password)".into(), "1Password / Olo Passwords (op://)".into(), "Private Key File (~/.ssh/…)".into()]
    }

    fn index(self) -> usize {
        Self::ALL.iter().position(|k| *k == self).unwrap_or(0)
    }
}

#[derive(Clone)]
enum Stage {
    Configure,
    Looking,
    Confirm { probe: Box<HostProbe>, steps: Vec<SetupStep> },
    Working { steps: Vec<SetupStep>, at: usize, done_count: usize, said: String, stopping: bool },
    Done { success: SetupSuccess },
    Failed { failure: SetupFailure },
}

#[derive(Clone)]
pub enum WizardMsg {
    SetTarget(usize),
    SetAuthKind(usize),
    SetMode(usize),
    ToggleDedicatedSudo(bool),
    ToggleEditIdentity,
    FieldChanged,
    Inspect,
    InspectResult(u64, Result<(HostProbe, Vec<SetupStep>), SetupFailure>),
    StartSetup,
    Progress(u64, SetupProgress),
    SetupResult(u64, Result<SetupSuccess, SetupFailure>),
    StopAfterStep,
    Back,
    TryAgain,
    Tick,
    Close,
}

pub struct HostSetupWizard {
    stage: Stage,
    turn: u64,
    target_kind: TargetKind,
    auth_kind: AuthKind,
    mode: SetupMode,
    allow_dedicated_sudo: bool,
    editing_identity: bool,

    label: Child<TextField>,
    address: Child<TextField>,
    op_ref: Child<TextField>,
    key_file: Child<TextField>,
    handle: Child<TextField>,
    email: Child<TextField>,
    display_name: Child<TextField>,
    sudo_pw: Child<TextField>,

    form_error: Option<String>,
    last_request: Option<SetupRequest>,
    last_confirm: Option<(Box<HostProbe>, Vec<SetupStep>)>,
    confirm_scroll: ScrollHandle,
    stop_flag: Arc<AtomicBool>,
    phase: f32,
    tick: Option<TimerId>,
    on_complete: OnWizardComplete,
}

impl HostSetupWizard {
    pub fn open(user: LocalUserConfig, default_local: bool, on_complete: OnWizardComplete) {
        let opts = WindowOptions::new("Set Up Agent Factory Host", WIZARD_WIDTH, 120.0).dialog().child().fits_content();
        open_window(opts, move |cx| Self::new(user, default_local, on_complete, cx));
    }

    /// Open a pre-populated wizard stage in demo mode for deterministic visual review.
    pub fn open_demo_stage(stage_name: &str, user: LocalUserConfig, on_complete: OnWizardComplete) {
        let stage_key = stage_name.to_owned();
        let opts = WindowOptions::new("Set Up Agent Factory Host", WIZARD_WIDTH, 120.0).dialog().child().fits_content();
        open_window(opts, move |cx| {
            let default_local = matches!(stage_key.as_str(), "wizard-local" | "wizard-confirm-local" | "wizard-confirm-short");
            let mut w = Self::new(user, default_local, on_complete, cx);
            w.apply_demo_stage(&stage_key, cx);
            w
        });
    }

    fn new(user: LocalUserConfig, default_local: bool, on_complete: OnWizardComplete, cx: &mut Cx<Self>) -> Self {
        let target_kind = if default_local { TargetKind::Local } else { TargetKind::Remote };
        let mode = if default_local { SetupMode::LoginUser } else { SetupMode::DedicatedUser };
        let editing_identity = user.handle.trim().is_empty();
        let label = cx.new_view(|_| TextField::new().name("Host Label").hint("Optional — defaults to hostname"));
        let address = cx.new_view(|_| TextField::new().name("SSH Address").hint("user@host or user@15.204.241.82:22"));
        let op_ref = cx.new_view(|_| TextField::new().name("Key Reference").hint("op://VAULT/ITEM/private key"));
        let key_file = cx.new_view(|_| TextField::new().name("Key File").hint("~/.ssh/id_ed25519").with_text("~/.ssh/id_ed25519"));
        let handle = cx.new_view(|_| TextField::new().name("Handle").hint("e.g. ben").with_text(user.handle));
        let email = cx.new_view(|_| TextField::new().name("Email").hint("e.g. ben@shiftup.ai").with_text(user.email));
        let display_name = cx.new_view(|_| TextField::new().name("Display Name").hint("e.g. Ben").with_text(user.display_name));
        let sudo_pw = cx.new_view(|_| TextField::new().name("Sudo Password").hint("Enter sudo password").password(true));

        for field in [&label, &address, &op_ref, &key_file, &handle, &email, &display_name] {
            cx.subscribe(field, |this, ev: &TextFieldEvent, cx| match ev {
                TextFieldEvent::Changed | TextFieldEvent::Typed(_) => this.message(WizardMsg::FieldChanged, cx),
                TextFieldEvent::Entered => {
                    if matches!(this.stage, Stage::Configure) {
                        this.message(WizardMsg::Inspect, cx);
                    }
                }
            });
        }
        cx.subscribe(&sudo_pw, |this, ev: &TextFieldEvent, cx| match ev {
            TextFieldEvent::Changed | TextFieldEvent::Typed(_) => this.message(WizardMsg::FieldChanged, cx),
            TextFieldEvent::Entered => {
                if matches!(this.stage, Stage::Confirm { .. }) {
                    this.message(WizardMsg::StartSetup, cx);
                }
            }
        });

        if default_local {
            label.focus(cx);
        } else {
            address.focus(cx);
        }

        Self {
            stage: Stage::Configure,
            turn: 0,
            target_kind,
            auth_kind: AuthKind::Auto,
            mode,
            allow_dedicated_sudo: false,
            editing_identity,
            label,
            address,
            op_ref,
            key_file,
            handle,
            email,
            display_name,
            sudo_pw,
            form_error: None,
            last_request: None,
            last_confirm: None,
            confirm_scroll: ScrollHandle::new(),
            stop_flag: Arc::new(AtomicBool::new(false)),
            phase: 0.0,
            tick: None,
            on_complete,
        }
    }

    fn apply_demo_stage(&mut self, stage_key: &str, cx: &mut Cx<Self>) {
        self.label.update(cx, |f, cx| f.set_text("shiftup-rex-server-ovh", cx));
        self.address.update(cx, |f, cx| f.set_text("ben@15.204.241.82", cx));
        self.email.update(cx, |f, cx| f.set_text("ben@shiftup.ai", cx));
        let mut probe = HostProbe {
            is_local: false,
            os: "Linux".into(),
            arch: "x86_64".into(),
            distro: "Ubuntu 24.04.2 LTS".into(),
            has_systemd: true,
            login_user: "ben".into(),
            login_home: "/home/ben".into(),
            login_uid: 1000,
            is_root: false,
            has_sudo: true,
            passwordless_sudo: !matches!(stage_key, "wizard-confirm-sudo" | "wizard-confirm-sudo-err"),
            detected_server_ip: Some("15.204.241.82".into()),
            fetcher: Some(Fetcher::Curl),
            factoryd_installed_path: None,
            factoryd_version: None,
            of_installed: false,
            dedicated_user_exists: false,
            dedicated_key_authorized: false,
            quic_wrapper_ready: false,
            linger_enabled: true,
            service_active: false,
            service_enabled: false,
            daemon_healthy: false,
            rex_detected: true,
            installed_clis: vec!["claude".into(), "codex".into(), "agy".into(), "pi".into()],
            authenticated_pubkey: Some("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIDemoKey ben@workstation".into()),
            local_binary_path: None,
            existing_receipt: None,
        };
        let mut req = SetupRequest {
            label: "shiftup-rex-server-ovh".into(),
            target: SetupTarget::Remote { address: "ben@15.204.241.82".into(), auth: SshAuth::Auto },
            mode: SetupMode::DedicatedUser,
            allow_dedicated_sudo: matches!(stage_key, "wizard-sudo-checked" | "wizard-confirm-allow-sudo"),
            user: LocalUserConfig { handle: "ben".into(), email: "ben@shiftup.ai".into(), display_name: "Ben".into() },
        };
        self.last_request = Some(req.clone());
        match stage_key {
            "wizard-remote" => {
                self.target_kind = TargetKind::Remote;
                self.editing_identity = true;
                self.stage = Stage::Configure;
            }
            "wizard-local" => {
                self.target_kind = TargetKind::Local;
                self.mode = SetupMode::LoginUser;
                self.editing_identity = false;
                self.label.update(cx, |f, cx| f.set_text("This Computer", cx));
                self.stage = Stage::Configure;
            }
            "wizard-op-ref" => {
                self.target_kind = TargetKind::Remote;
                self.auth_kind = AuthKind::OpRef;
                self.op_ref.update(cx, |f, cx| f.set_text("op://Team/ShiftUp SSH Key/private key", cx));
                self.stage = Stage::Configure;
            }
            "wizard-key-file" => {
                self.target_kind = TargetKind::Remote;
                self.auth_kind = AuthKind::KeyFile;
                self.key_file.update(cx, |f, cx| f.set_text("~/.ssh/id_ed25519", cx));
                self.stage = Stage::Configure;
            }
            "wizard-sudo-checked" => {
                self.target_kind = TargetKind::Remote;
                self.allow_dedicated_sudo = true;
                self.stage = Stage::Configure;
            }
            "wizard-form-error" => {
                self.target_kind = TargetKind::Remote;
                self.address.update(cx, |f, cx| f.set_text("", cx));
                self.form_error = Some("Enter an SSH address for a user with sudo access (e.g. ben@15.204.241.82).".into());
                self.stage = Stage::Configure;
            }
            "wizard-looking" => {
                self.phase = 0.35;
                self.stage = Stage::Looking;
            }
            "wizard-confirm" | "wizard-confirm-allow-sudo" | "wizard-confirm-sudo" | "wizard-confirm-sudo-err" => {
                if matches!(stage_key, "wizard-confirm-sudo" | "wizard-confirm-sudo-err") {
                    probe.passwordless_sudo = false;
                }
                let steps = plan_setup(&probe, &req).unwrap_or_default();
                if stage_key == "wizard-confirm-sudo-err" {
                    // Drive through the exact runtime `sudo_rejected` return-to-Confirm path!
                    self.turn += 1;
                    self.last_confirm = Some((Box::new(probe), steps));
                    let turn = self.turn;
                    self.message(
                        WizardMsg::SetupResult(
                            turn,
                            Err(SetupFailure {
                                title: "Sudo Password Rejected".into(),
                                detail: "sudo rejected the password. Check your sudo password and try again.".into(),
                                output: "sudo: 1 incorrect password attempt".into(),
                                is_cant: false,
                                changed_host: false,
                                sudo_rejected: true,
                                completed_steps: Vec::new(),
                            }),
                        ),
                        cx,
                    );
                } else {
                    if stage_key == "wizard-confirm-sudo" {
                        self.sudo_pw.focus(cx);
                    }
                    self.stage = Stage::Confirm { probe: Box::new(probe), steps };
                }
            }
            "wizard-confirm-upload" => {
                probe.local_binary_path = Some(PathBuf::from("/usr/local/bin/olo-factoryd"));
                let mut steps = plan_setup(&probe, &req).unwrap_or_default();
                if let Some(step) = steps.iter_mut().find(|s| s.id == "install-binary") {
                    let action = StepAction::InstallBinaryFromLocal {
                        local_path: PathBuf::from("/usr/local/bin/olo-factoryd"),
                        sha256_hex: "8f4b2e91c7d03a65f1e24b89c0d7a312e5f67890abcd1234ef567890abcdef12".into(),
                        staging_path: "/var/tmp/olo-factoryd-upload-1796339095".into(),
                    };
                    step.preview_cmd = render_step_script(&action, false, true);
                    step.action = action;
                }
                self.stage = Stage::Confirm { probe: Box::new(probe), steps };
            }
            "wizard-confirm-local" | "wizard-confirm-short" => {
                self.target_kind = TargetKind::Local;
                self.mode = SetupMode::LoginUser;
                self.label.update(cx, |f, cx| f.set_text("This Computer", cx));
                probe.is_local = true;
                probe.detected_server_ip = None;
                probe.rex_detected = false;
                if stage_key == "wizard-confirm-short" {
                    probe.factoryd_installed_path = Some("/usr/local/bin/olo-factoryd".into());
                    probe.of_installed = true;
                }
                req.label = "This Computer".into();
                req.target = SetupTarget::Local;
                req.mode = SetupMode::LoginUser;
                req.allow_dedicated_sudo = false;
                self.last_request = Some(req.clone());
                let steps = plan_setup(&probe, &req).unwrap_or_default();
                self.stage = Stage::Confirm { probe: Box::new(probe), steps };
            }
            "wizard-already-setup" => {
                probe.factoryd_installed_path = Some("/usr/local/bin/olo-factoryd".into());
                probe.factoryd_version = Some(env!("CARGO_PKG_VERSION").into());
                probe.of_installed = true;
                probe.dedicated_user_exists = true;
                probe.dedicated_key_authorized = true;
                probe.quic_wrapper_ready = true;
                probe.service_active = true;
                probe.service_enabled = true;
                probe.daemon_healthy = true;
                let steps = plan_setup(&probe, &req).unwrap_or_default();
                self.stage = Stage::Confirm { probe: Box::new(probe), steps };
            }
            "wizard-working" | "wizard-stopping" => {
                let steps = plan_setup(&probe, &req).unwrap_or_default();
                self.stage = Stage::Working {
                    steps,
                    at: 2,
                    done_count: 2,
                    said: "sha256sum: olo-factoryd-linux-x86_64: OK · writing QUIC wrapper on 15.204.241.82:0".into(),
                    stopping: stage_key == "wizard-stopping",
                };
            }
            "wizard-stopped" => {
                self.stage = Stage::Failed {
                    failure: SetupFailure {
                        title: "Setup Stopped".into(),
                        detail: "Stopped before step 3 of 5 (Configure CNSA 2.0 QUIC wrapper on 15.204.241.82). No further changes were made.".into(),
                        output: String::new(),
                        is_cant: false,
                        changed_host: true,
                        sudo_rejected: false,
                        completed_steps: vec!["Create isolated olo-agent-factory user and authorize SSH key".into(), "Download and install olo-factoryd and the “of” command".into()],
                    },
                };
            }
            "wizard-done" => {
                self.stage = Stage::Done {
                    success: SetupSuccess {
                        host_entry: HostEntry {
                            id: "demo-host".into(),
                            label: "shiftup-rex-server-ovh".into(),
                            address: "olo-agent-factory@15.204.241.82".into(),
                            ssh_key_op_ref: None,
                            ssh_auth: SshAuth::Auto,
                            socket_path: None,
                            admin_address: Some("ben@15.204.241.82".into()),
                            setup_mode: Some("dedicated".into()),
                        },
                        daemon_version: env!("CARGO_PKG_VERSION").into(),
                        transport_label: "CNSA 2.0 QUIC".into(),
                        rex_untouched: true,
                    },
                };
            }
            "wizard-failed" => {
                self.stage = Stage::Failed {
                    failure: SetupFailure {
                        title: "Couldn’t Sign In to ben@15.204.241.82".into(),
                        detail: "Verify the SSH address and that your SSH key (agent, op://, or key file) is authorized for this user. Nothing on 15.204.241.82 was changed.".into(),
                        output: "SSH agent: server rejected all 2 key(s) offered by SSH agent\n~/.ssh/id_ed25519: key file not found".into(),
                        is_cant: false,
                        changed_host: false,
                        sudo_rejected: false,
                        completed_steps: Vec::new(),
                    },
                };
            }
            "wizard-step-failed" => {
                self.stage = Stage::Failed {
                    failure: SetupFailure {
                        title: "Step 3 Failed: Configure CNSA 2.0 QUIC wrapper on 15.204.241.82".into(),
                        detail: "Exited with status 1. 2 earlier steps completed — click Try Again to re-inspect the host and resume from what remains.".into(),
                        output: "line 1: verifying /home/olo-agent-factory ownership\nline 2: checking /usr/local/bin/olo-factoryd\nline 3: preparing ~/.local/bin directory\nline 4: install -d -m 0755 -o olo-agent-factory -g olo-agent-factory /home/olo-agent-factory/.local/bin\nline 5: generating wrapper for OLO_FACTORY_QUIC_BIND=15.204.241.82:0\nline 6: writing wrapper script via tee\nline 7: checking mount options on /home/olo-agent-factory\nline 8: verifying permissions on ~/.local/bin\nline 9: chmod 0755 /home/olo-agent-factory/.local/bin/olo-factoryd\nline 10: chown olo-agent-factory:olo-agent-factory /home/olo-agent-factory/.local/bin/olo-factoryd\nline 11: install: cannot create regular file '/home/olo-agent-factory/.local/bin/olo-factoryd': Read-only file system".into(),
                        is_cant: false,
                        changed_host: true,
                        sudo_rejected: false,
                        completed_steps: vec!["Create isolated olo-agent-factory user and authorize SSH key".into(), "Download and install olo-factoryd and the “of” command".into()],
                    },
                };
            }
            _ => {}
        }
    }

    fn set_busy_timer(&mut self, active: bool, cx: &mut Cx<Self>) {
        match (active, self.tick) {
            (true, None) => {
                self.phase = 0.0;
                // 30 fps smooth barber-pole motion while actively waiting; cancelled immediately on stage change.
                self.tick = Some(cx.every(Duration::from_millis(33), || WizardMsg::Tick));
            }
            (false, Some(id)) => {
                cx.cancel(id);
                self.tick = None;
            }
            _ => {}
        }
    }

    fn build_request(&mut self, cx: &mut Cx<Self>) -> Result<SetupRequest, String> {
        let label = self.label.read(cx).text().trim().to_owned();
        let handle = self.handle.read(cx).text().trim().to_owned();
        let email = self.email.read(cx).text().trim().to_owned();
        let display_name = self.display_name.read(cx).text().trim().to_owned();
        if handle.is_empty() {
            return Err("Enter your handle so the host can identify your operator session.".into());
        }
        let user = LocalUserConfig { handle: handle.clone(), email, display_name: if display_name.is_empty() { handle } else { display_name } };

        let (target, mode) = match self.target_kind {
            TargetKind::Local => (SetupTarget::Local, SetupMode::LoginUser),
            TargetKind::Remote => {
                let addr = self.address.read(cx).text().trim().to_owned();
                if addr.is_empty() {
                    return Err("Enter an SSH address for a user with sudo access (e.g. ben@15.204.241.82).".into());
                }
                let (_, host, _) = parse_ssh_address(&addr);
                if host.is_empty() {
                    return Err("SSH address must include a host name or IP address (e.g. user@host).".into());
                }
                let auth = match self.auth_kind {
                    AuthKind::Auto => SshAuth::Auto,
                    AuthKind::Agent => SshAuth::Agent { key_fingerprint: None },
                    AuthKind::OpRef => {
                        let r = self.op_ref.read(cx).text().trim().to_owned();
                        if !r.starts_with("op://") {
                            return Err("Enter an op://VAULT/ITEM/private key reference.".into());
                        }
                        SshAuth::OpRef { reference: r }
                    }
                    AuthKind::KeyFile => {
                        let p = self.key_file.read(cx).text().trim().to_owned();
                        if p.is_empty() {
                            return Err("Enter the path to your SSH private key file (e.g. ~/.ssh/id_ed25519).".into());
                        }
                        SshAuth::KeyFile { path: p }
                    }
                };
                (SetupTarget::Remote { address: addr, auth }, self.mode)
            }
        };

        let resolved_label = if label.is_empty() {
            match &target {
                SetupTarget::Local => "This Computer".into(),
                SetupTarget::Remote { address, .. } => default_host_label(address),
            }
        } else {
            label
        };

        Ok(SetupRequest { label: resolved_label, target, mode, allow_dedicated_sudo: self.allow_dedicated_sudo, user })
    }

    fn begin_inspect(&mut self, cx: &mut Cx<Self>) {
        let req = match self.build_request(cx) {
            Ok(r) => r,
            Err(e) => {
                self.form_error = Some(e);
                cx.invalidate();
                return;
            }
        };
        self.form_error = None;
        self.turn += 1;
        let turn = self.turn;
        self.last_request = Some(req.clone());
        self.stage = Stage::Looking;
        self.set_busy_timer(true, cx);
        cx.invalidate();

        let messenger = cx.messenger();
        let _ = std::thread::Builder::new().name("factory-host-inspect".into()).spawn(move || {
            let res = inspect_host(&req, None);
            messenger.send(WizardMsg::InspectResult(turn, res));
        });
    }

    fn begin_execute(&mut self, cx: &mut Cx<Self>) {
        let (probe, steps) = match &self.stage {
            Stage::Confirm { probe, steps } => ((**probe).clone(), steps.clone()),
            _ => return,
        };
        let Some(req) = self.last_request.clone() else { return };

        let needs_pw = probe.needs_sudo_password(&steps);
        let sudo_pw = if needs_pw {
            let raw = self.sudo_pw.read(cx).text().to_owned();
            if raw.is_empty() {
                self.form_error = Some("Enter your sudo password to continue.".into());
                cx.invalidate();
                return;
            }
            self.sudo_pw.update(cx, |f, cx| f.set_text("", cx));
            Some(Zeroizing::new(raw))
        } else {
            None
        };

        self.form_error = None;
        self.last_confirm = Some((Box::new(probe.clone()), steps.clone()));
        self.turn += 1;
        let turn = self.turn;
        let stop_flag = Arc::new(AtomicBool::new(false));
        self.stop_flag = stop_flag.clone();
        self.stage =
            Stage::Working { steps: steps.clone(), at: 0, done_count: 0, said: if steps.is_empty() { "Verifying live connection…".into() } else { "Connecting…".into() }, stopping: false };
        self.set_busy_timer(steps.is_empty(), cx);
        cx.invalidate();

        let messenger = cx.messenger();
        let _ = std::thread::Builder::new().name("factory-host-setup".into()).spawn(move || {
            let m_prog = messenger.clone();
            let res = execute_setup(&req, &probe, &steps, None, sudo_pw, stop_flag, move |p| {
                m_prog.send(WizardMsg::Progress(turn, p));
            });
            messenger.send(WizardMsg::SetupResult(turn, res));
        });
    }

    fn target_display_label(&self) -> String {
        self.last_request.as_ref().map(|r| if r.label.trim().is_empty() { r.target.display_host() } else { r.label.clone() }).unwrap_or_else(|| "Host".into())
    }

    fn target_display_host(&self) -> String {
        self.last_request.as_ref().map(|r| r.target.display_host()).unwrap_or_else(|| "host".into())
    }

    fn render_configure(&mut self, cx: &mut Cx<Self>) -> Element {
        let div_x = wizard_divider();
        let control_w = box_inner_width();

        let target_menu = MenuField::new("wizard-target", vec!["Remote Linux Host (SSH)".into(), "This Computer (local)".into()], usize::from(self.target_kind == TargetKind::Local))
            .label("Target:")
            .divider(div_x)
            .width(control_w)
            .on_change(cx.msg_with(|i: &usize| WizardMsg::SetTarget(*i)));

        let mut host_box = BBox::new("Host & Access").child(target_menu).child(TextControl::new(cx, &self.label).label("Host Label:").divider(div_x));

        if self.target_kind == TargetKind::Remote {
            let auth_menu = MenuField::new("wizard-auth", AuthKind::labels(), self.auth_kind.index())
                .label("SSH Key:")
                .divider(div_x)
                .width(control_w)
                .on_change(cx.msg_with(|i: &usize| WizardMsg::SetAuthKind(*i)));

            let mode_menu = MenuField::new("wizard-mode", vec![SetupMode::DedicatedUser.label().into(), SetupMode::LoginUser.label().into()], usize::from(self.mode == SetupMode::LoginUser))
                .label("Daemon Mode:")
                .divider(div_x)
                .width(control_w)
                .on_change(cx.msg_with(|i: &usize| WizardMsg::SetMode(*i)));

            host_box = host_box
                .child(TextControl::new(cx, &self.address).label("SSH Address:").divider(div_x))
                .child(div().pl(px(div_x)).child(StringView::new("Use any account with sudo access (e.g. ben@15.204.241.82 or ubuntu@box).").small(true).dim(true).wrap(true)))
                .child(auth_menu);

            if self.auth_kind == AuthKind::OpRef {
                host_box = host_box.child(TextControl::new(cx, &self.op_ref).label("Key Reference:").divider(div_x));
            } else if self.auth_kind == AuthKind::KeyFile {
                host_box = host_box.child(TextControl::new(cx, &self.key_file).label("Key File:").divider(div_x));
            }

            host_box = host_box.child(mode_menu).child(div().pl(px(div_x)).child(StringView::new(self.mode.description(false)).small(true).dim(true).wrap(true)));

            if self.mode == SetupMode::DedicatedUser {
                host_box = host_box
                    .child(
                        div().pl(px(div_x)).pt(px(2.0)).child(
                            CheckBox::new("Allow olo-agent-factory passwordless sudo", self.allow_dedicated_sudo)
                                .id("wizard-allow-sudo")
                                .on_toggle(cx.msg_with(|on: &bool| WizardMsg::ToggleDedicatedSudo(*on))),
                        ),
                    )
                    .child(
                        div()
                            .pl(px(div_x + checkbox_hint_indent()))
                            .child(StringView::new("Optional. Agents still drop privileges (PR_SET_NO_NEW_PRIVS) unless opted in per agent.").small(true).dim(true).wrap(true)),
                    );
            }
        } else {
            host_box = host_box.child(div().pl(px(div_x)).child(StringView::new(SetupMode::LoginUser.description(true)).small(true).dim(true).wrap(true)));
        }

        let id_el: Element = if self.editing_identity {
            BBox::new("Your Operator Identity")
                .child(TextControl::new(cx, &self.handle).label("Handle:").divider(div_x))
                .child(TextControl::new(cx, &self.email).label("Email:").divider(div_x))
                .child(TextControl::new(cx, &self.display_name).label("Display Name:").divider(div_x))
                .into_element()
        } else {
            let h = self.handle.read(cx).text().trim().to_owned();
            let e = self.email.read(cx).text().trim().to_owned();
            let summary = if e.is_empty() { format!("Operator: {h}") } else { format!("Operator: {h} ({e})") };
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(StringView::new(summary).small(true).dim(true).cut(true).height(m::CONTROL_HEIGHT))
                .child(Button::new("Change Identity…").small().on_click(cx.msg(WizardMsg::ToggleEditIdentity)))
                .into_element()
        };

        let mut col = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(m::SPACING))
            .p(px(m::WINDOW_INSET))
            .child(StringView::new("Set Up Agent Factory Host").bold(true).size(style::PLAIN_SIZE + 2.0))
            .child(StringView::new("Inspects the host first and shows every step before changing anything. Olo\u{00a0}Rex stays untouched.").small(true).dim(true).wrap(true))
            .child(host_box)
            .child(id_el);

        if let Some(err) = &self.form_error {
            col = col.child(inline_error(err.clone()));
        }

        let buttons = button_row()
            .pt(px(m::TIGHT))
            .child(Button::new("Cancel").on_click(cx.msg(WizardMsg::Close)))
            .child(Button::new("Inspect Host…").id("wizard-inspect").default(true).on_click(cx.msg(WizardMsg::Inspect)));

        col.child(buttons).into_element()
    }

    fn render_looking(&self, cx: &mut Cx<Self>) -> Element {
        let label = self.target_display_label();
        let host = self.target_display_host();
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(m::SPACING))
            .p(px(m::WINDOW_INSET))
            .child(StringView::new(format!("Looking at {label}…")).bold(true).size(style::PLAIN_SIZE + 2.0).wrap(true))
            .child(StatusBar::busy(self.phase).color(neutral_bar_color()).label("Checking Linux, systemd, sudo, Olo\u{00a0}Rex, and existing binaries"))
            .child(StringView::new(format!("Nothing on {host} has been changed yet.")).small(true).dim(true).cut(true).height(m::LABEL_ROW))
            .child(button_row().pt(px(m::TIGHT)).child(Button::new("Cancel").on_click(cx.msg(WizardMsg::Back))))
            .into_element()
    }

    fn render_confirm(&self, probe: &HostProbe, steps: &[SetupStep], cx: &mut Cx<Self>) -> Element {
        let label = self.target_display_label();
        let host = self.target_display_host();
        let needs_pw = probe.needs_sudo_password(steps);
        let pw_empty = self.sudo_pw.read(cx).text().is_empty();
        let div_x = wizard_divider();

        let mut col = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(m::SPACING))
            .p(px(m::WINDOW_INSET))
            .child(StringView::new(if steps.is_empty() { format!("{label} Is Already Set Up") } else { format!("Set Up {label}") }).bold(true).size(style::PLAIN_SIZE + 2.0).wrap(true))
            .child(StringView::new(probe.summary_line(Some(&host))).small(true).dim(true).wrap(true));

        if steps.is_empty() {
            col = col.child(
                StringView::new("olo-factoryd and the “of” command are already installed, active, and healthy on this host. No changes are needed — save the connection to start using it now.")
                    .wrap(true),
            );
        } else {
            let p = theme::palette();
            let number_w = f32::from(style::text_width(format!("{}.", steps.len()), style::PLAIN_SIZE, style::ui_font(olo_kit::FontWeight::NORMAL))).ceil() + m::TIGHT;
            let mut list = div().flex().flex_col().w_full().p(px(10.0));
            for (idx, step) in steps.iter().enumerate() {
                if idx == 0 || steps[idx - 1].needs_root != step.needs_root {
                    let (who, how) = if step.needs_root && probe.is_root {
                        ("As root".to_owned(), format!("Signed in directly as root on {host}."))
                    } else if step.needs_root && probe.passwordless_sudo {
                        ("As root, with sudo".to_owned(), format!("{} can use passwordless sudo on {host}.", probe.login_user))
                    } else if step.needs_root {
                        ("As root, with sudo".to_owned(), format!("Runs with sudo as {} using the password entered below.", probe.login_user))
                    } else {
                        (format!("As {}", probe.login_user), "Runs as your user account without root privileges.".to_owned())
                    };
                    list = list
                        .children((idx > 0).then(|| div().h(px(m::SECTION)).flex_shrink_0()))
                        .child(StringView::new(who).bold(true).height(m::LABEL_ROW))
                        .child(div().h(px(2.0)).flex_shrink_0())
                        .child(separator())
                        .child(div().h(px(4.0)).flex_shrink_0())
                        .child(StringView::new(how).small(true).dim(true).wrap(true))
                        .child(div().h(px(m::TIGHT)).flex_shrink_0());
                } else {
                    list = list.child(div().h(px(m::TIGHT + 2.0)).flex_shrink_0());
                }

                let step_body = div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(StringView::new(step.title.clone()).bold(true).wrap(true))
                    .child(StringView::new(step.detail.clone()).small(true).dim(true).wrap(true))
                    .child(sunken_mono_well(&step.preview_cmd, idx, false));

                list = list.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_start()
                        // `.wrap(true)` matches the title's top baseline exactly (no 4pt vertical centering drift).
                        .child(div().w(px(number_w)).flex_shrink_0().child(StringView::new(format!("{}.", idx + 1)).wrap(true)))
                        .child(step_body),
                );
            }
            // Size Confirm well cleanly to content for short plans (zero dead space) and cap in a ScrollView for tall plans so Sudo Authentication + buttons always fit 1280×800.
            let sections = steps.iter().enumerate().filter(|(i, s)| *i == 0 || steps[i - 1].needs_root != s.needs_root).count();
            let cmd_lines: usize = steps.iter().map(|s| s.preview_cmd.lines().count()).sum();
            let cap_h = if needs_pw { 320.0 } else { 420.0 };
            let est_h = estimate_steps_height(sections, steps.len(), cmd_lines);
            if est_h <= cap_h - 16.0 {
                col = col.child(sunken_panel_box("wizard-confirm-panel", list.into_element()));
            } else {
                col = col.child(div().w_full().h(px(cap_h)).child(ScrollView::new(&self.confirm_scroll).border(true).background(p.panel_background).child(list)));
            }
        }

        if needs_pw {
            // Consistent m::SECTION gap and ruled heading matching "As root, with sudo" above.
            let sudo_sec = div()
                .w_full()
                .flex()
                .flex_col()
                .pt(px(m::SECTION - m::SPACING))
                .child(StringView::new("Sudo Authentication").bold(true).height(m::LABEL_ROW))
                .child(div().h(px(2.0)).flex_shrink_0())
                .child(separator())
                .child(div().h(px(m::TIGHT)).flex_shrink_0())
                .child(TextControl::new(cx, &self.sudo_pw).label("Sudo Password:").divider(div_x))
                .child(
                    div()
                        .pl(px(div_x))
                        .pt(px(2.0))
                        .child(StringView::new(format!("Passwordless sudo is off for {}. Used once for setup and never saved.", probe.login_user)).small(true).dim(true).wrap(true)),
                );
            col = col.child(sudo_sec);
        }

        if let Some(err) = &self.form_error {
            col = col.child(inline_error(err.clone()));
        }

        let go_label = if steps.is_empty() { "Save & Connect" } else { "Set Up Host" };
        let can_go = !needs_pw || !pw_empty;
        let buttons = button_row()
            .pt(px(m::TIGHT))
            .child(Button::new("Back").on_click(cx.msg(WizardMsg::Back)))
            .child(Button::new(go_label).id("wizard-go").default(true).enabled(can_go).on_click(cx.msg(WizardMsg::StartSetup)));

        col.child(buttons).into_element()
    }

    fn render_working(&self, steps: &[SetupStep], at: usize, done_count: usize, said: &str, stopping: bool, cx: &mut Cx<Self>) -> Element {
        let label = self.target_display_label();
        let total = steps.len().max(1);
        let cur_title = steps.get(at).map(|s| s.title.clone()).unwrap_or_else(|| "Verifying connection".into());
        let bar = if steps.is_empty() {
            StatusBar::busy(self.phase).color(neutral_bar_color()).label("Verifying live connection")
        } else {
            StatusBar::new((at as f32 + 0.15) / total as f32).color(neutral_bar_color()).label(cur_title).trailing(format!("{} of {}", (at + 1).min(total), total))
        };
        let under = if stopping {
            StringView::new("Stopping after this step…").small(true).dim(true).cut(true).height(m::LABEL_ROW)
        } else {
            StringView::new(if said.is_empty() { " ".to_owned() } else { said.to_owned() }).mono(true).small(true).dim(true).cut(true).height(m::LABEL_ROW)
        };

        let mut checklist = div().w_full().flex().flex_col().gap(px(4.0)).p(px(8.0));
        for (idx, step) in steps.iter().enumerate() {
            let is_done = idx < done_count;
            let is_active = idx == at;
            let mark = step_mark_dot(is_done, is_active, idx);
            // Distinct non-colour states inside fixed 12×12 mark column (checkmark / spinner / off dot)
            // so all step titles share one exact x-coordinate across states.
            let title_sv = if is_active {
                StringView::new(step.title.clone()).bold(true).cut(true).height(m::LABEL_ROW)
            } else if is_done {
                StringView::new(step.title.clone()).cut(true).height(m::LABEL_ROW)
            } else {
                StringView::new(step.title.clone()).dim(true).cut(true).height(m::LABEL_ROW)
            };
            checklist = checklist.child(div().w_full().flex().flex_row().items_center().gap(px(m::TIGHT)).child(mark).child(div().flex_1().min_w_0().child(title_sv)));
        }

        let checklist_well = sunken_box("wizard-working-well", checklist.into_element());

        let mut col = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(m::SPACING))
            .p(px(m::WINDOW_INSET))
            .child(StringView::new(format!("Setting Up {label}…")).bold(true).size(style::PLAIN_SIZE + 2.0).wrap(true))
            .child(bar)
            .child(under);

        if !steps.is_empty() {
            col = col.child(checklist_well);
        }

        col.child(button_row().pt(px(m::TIGHT)).child(Button::new("Stop After This Step").enabled(!stopping).on_click(cx.msg(WizardMsg::StopAfterStep)))).into_element()
    }

    fn render_done(&self, success: &SetupSuccess, cx: &mut Cx<Self>) -> Element {
        let mut rows = vec![("Address:", success.host_entry.address.clone()), ("Daemon:", format!("olo-factoryd v{} active", success.daemon_version)), ("Transport:", success.transport_label.clone())];
        if success.rex_untouched {
            rows.push(("Olo Rex:", "Untouched".into()));
        }

        AlertFrame::new("info")
            .child(alert_title(format!("{} Is Ready", success.host_entry.label)))
            .child(div().h(px(m::TIGHT)).flex_shrink_0())
            .child(StringView::new("Agent Factory installed, verified, and saved this host. Your main window is connecting now.").wrap(true))
            .child(div().h(px(m::SPACING)).flex_shrink_0())
            .child(key_value_well("wizard-done-well", &rows))
            .child(div().h(px(m::SPACING)).flex_shrink_0())
            .child(button_row().child(Button::new("Done").default(true).on_click(cx.msg(WizardMsg::Close))))
            .into_element()
    }

    fn render_failed(&self, failure: &SetupFailure, cx: &mut Cx<Self>) -> Element {
        let icon = if failure.is_cant { "warning" } else { "stop" };
        let mut frame = AlertFrame::new(icon).child(alert_title(failure.title.clone())).child(div().h(px(m::TIGHT)).flex_shrink_0()).child(StringView::new(failure.detail.clone()).wrap(true));

        if !failure.completed_steps.is_empty() {
            let heading = if failure.title.contains("Stopped") { "Completed before stopping:" } else { "Completed before failure:" };
            frame = frame.child(div().h(px(m::TIGHT)).flex_shrink_0()).child(render_completed_steps_box("wizard-partial-done", heading, &failure.completed_steps));
        }

        if !failure.output.trim().is_empty() {
            frame = frame.child(div().h(px(m::TIGHT)).flex_shrink_0()).child(sunken_mono_well(failure.output.trim(), 999, true));
        }

        // Before anything changed (e.g. rejected SSH key), Back is the default so Enter lets you fix the key/address (M5).
        let buttons = if failure.is_cant {
            button_row().child(Button::new("Back").default(true).on_click(cx.msg(WizardMsg::Back)))
        } else if !failure.changed_host {
            button_row().child(Button::new("Try Again").on_click(cx.msg(WizardMsg::TryAgain))).child(Button::new("Back").default(true).on_click(cx.msg(WizardMsg::Back)))
        } else {
            button_row().child(Button::new("Back").on_click(cx.msg(WizardMsg::Back))).child(Button::new("Try Again").default(true).on_click(cx.msg(WizardMsg::TryAgain)))
        };

        frame.child(div().h(px(m::SPACING)).flex_shrink_0()).child(buttons).into_element()
    }
}

fn sunken_box(key: &'static str, child: Element) -> Element {
    div()
        .relative()
        .w_full()
        .child(
            canvas(|g, b| {
                let p = theme::palette();
                let inner = style::inset(g, b, 2.0);
                style::fill_rect(g, inner, style::c(style::card_paper(&p).0));
                style::sunken(g, b, &p, false);
            })
            .paint_key(style::key(key))
            .absolute()
            .inset_0(),
        )
        .child(child)
        .into_element()
}

fn sunken_panel_box(key: &'static str, child: Element) -> Element {
    div()
        .relative()
        .w_full()
        .child(
            canvas(|g, b| {
                let p = theme::palette();
                let inner = style::inset(g, b, 2.0);
                style::fill_rect(g, inner, style::c(p.panel_background));
                style::sunken(g, b, &p, false);
            })
            .paint_key(style::key(key))
            .absolute()
            .inset_0(),
        )
        .child(child)
        .into_element()
}

fn estimate_steps_height(sections: usize, step_count: usize, cmd_lines: usize) -> f32 {
    24.0 + sections as f32 * 52.0 + sections.saturating_sub(1) as f32 * m::SECTION + step_count as f32 * 64.0 + cmd_lines as f32 * 15.0
}

fn render_completed_steps_box(key: &'static str, heading: &str, completed_steps: &[String]) -> Element {
    let mut done_col = div().w_full().flex().flex_col().gap(px(2.0)).px(px(8.0)).py(px(6.0));
    done_col = done_col.child(StringView::new(heading.to_owned()).small(true).bold(true).height(m::LABEL_ROW));
    for (idx, title) in completed_steps.iter().enumerate() {
        done_col = done_col.child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(m::TIGHT))
                .child(step_mark_dot(true, false, 300 + idx))
                .child(div().flex_1().min_w_0().child(StringView::new(title.clone()).small(true).cut(true).height(m::LABEL_ROW))),
        );
    }
    sunken_box(key, done_col.into_element())
}

fn key_value_well(key: &'static str, rows: &[(&'static str, String)]) -> Element {
    let labels: Vec<&str> = rows.iter().map(|(k, _)| *k).collect();
    let key_w = divider_for(&labels);
    let mut col = div().w_full().flex().flex_col().gap(px(2.0)).px(px(10.0)).py(px(8.0));
    for (k, v) in rows {
        col = col.child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .h(px(m::LABEL_ROW))
                .child(div().w(px(key_w)).flex_shrink_0().child(StringView::new(*k).small(true).dim(true).height(m::LABEL_ROW)))
                .child(div().flex_1().min_w_0().child(StringView::new(v.clone()).small(true).cut(true).height(m::LABEL_ROW))),
        );
    }
    sunken_box(key, col.into_element())
}

fn step_mark_dot(done: bool, active: bool, idx: usize) -> Element {
    let inner: Element = if active {
        canvas(|g, b| {
            olo_kit::widgets::paint_busy(g, b.center(), 9.0);
        })
        .paint_key(style::key(("wizard-step-busy", idx)))
        .size_full()
        .into_element()
    } else if done {
        canvas(|g, b| {
            let p = theme::palette();
            style::check_mark(g, style::inset(g, b, 1.5), style::c(p.success));
        })
        .paint_key(style::key(("wizard-step-done", idx)))
        .size_full()
        .into_element()
    } else {
        light(Light::Off).into_element()
    };
    div().w(px(12.0)).h(px(12.0)).flex().items_center().justify_center().flex_shrink_0().child(inner).into_element()
}

/// Monospace command / output well. When `tail_mode` is true (error output),
/// keeps the LAST 8 lines (where the actual error lives) and indicates omitted
/// earlier lines; otherwise renders every command line with clean hanging indent.
fn sunken_mono_well(text: &str, key_idx: usize, tail_mode: bool) -> Element {
    let all_lines: Vec<&str> = text.lines().collect();
    let mut shown: Vec<Element> = Vec::new();
    const MAX_ERR_LINES: usize = 8;
    if tail_mode && all_lines.len() > MAX_ERR_LINES {
        let omitted = all_lines.len() - MAX_ERR_LINES;
        shown.push(StringView::new(format!("… ({omitted} earlier lines omitted)")).mono(true).size(style::SMALL_SIZE).dim(true).wrap(true).into_element());
        for l in &all_lines[omitted..] {
            shown.push(StringView::new((*l).to_owned()).mono(true).size(style::SMALL_SIZE).wrap(true).into_element());
        }
    } else {
        for l in all_lines {
            let is_cont = l.starts_with("  ");
            let sv = StringView::new(l.trim_start().to_owned()).mono(true).size(style::SMALL_SIZE).wrap(true);
            if is_cont {
                shown.push(div().pl(px(12.0)).w_full().child(sv).into_element());
            } else {
                shown.push(sv.into_element());
            }
        }
    }
    div()
        .relative()
        .w_full()
        .child(
            canvas(|g, b| {
                let p = theme::palette();
                let inner = style::inset(g, b, 2.0);
                style::fill_rect(g, inner, style::c(style::card_paper(&p).0));
                style::sunken(g, b, &p, false);
            })
            .paint_key(style::key(("wizard-mono-well", key_idx)))
            .absolute()
            .inset_0(),
        )
        .child(div().w_full().flex().flex_col().gap(px(1.0)).px(px(8.0)).py(px(5.0)).children(shown))
        .into_element()
}

impl View for HostSetupWizard {
    type Message = WizardMsg;

    fn window_closing(&mut self, cx: &mut Cx<Self>) {
        self.stop_flag.store(true, Ordering::SeqCst);
        self.set_busy_timer(false, cx);
    }

    fn message(&mut self, msg: WizardMsg, cx: &mut Cx<Self>) {
        match msg {
            WizardMsg::SetTarget(i) => {
                self.target_kind = if i == 1 { TargetKind::Local } else { TargetKind::Remote };
                self.mode = if self.target_kind == TargetKind::Local { SetupMode::LoginUser } else { SetupMode::DedicatedUser };
                self.form_error = None;
                cx.invalidate();
            }
            WizardMsg::SetAuthKind(i) => {
                self.auth_kind = AuthKind::ALL.get(i).copied().unwrap_or(AuthKind::Auto);
                self.form_error = None;
                cx.invalidate();
            }
            WizardMsg::SetMode(i) => {
                self.mode = if i == 1 { SetupMode::LoginUser } else { SetupMode::DedicatedUser };
                self.form_error = None;
                cx.invalidate();
            }
            WizardMsg::ToggleDedicatedSudo(on) => {
                self.allow_dedicated_sudo = on;
                cx.invalidate();
            }
            WizardMsg::ToggleEditIdentity => {
                self.editing_identity = !self.editing_identity;
                cx.invalidate();
            }
            WizardMsg::FieldChanged => {
                if self.form_error.is_some() {
                    self.form_error = None;
                    cx.invalidate();
                } else if matches!(self.stage, Stage::Confirm { .. }) {
                    cx.invalidate();
                }
            }
            WizardMsg::Inspect => self.begin_inspect(cx),
            WizardMsg::InspectResult(turn, res) => {
                if turn != self.turn {
                    return;
                }
                self.set_busy_timer(false, cx);
                match res {
                    Ok((probe, steps)) => {
                        let needs_pw = probe.needs_sudo_password(&steps);
                        self.confirm_scroll.set_offset(cx, point(px(0.0), px(0.0)));
                        self.stage = Stage::Confirm { probe: Box::new(probe), steps };
                        if needs_pw {
                            self.sudo_pw.focus(cx);
                        }
                    }
                    Err(failure) => {
                        self.stage = Stage::Failed { failure };
                    }
                }
                cx.invalidate();
            }
            WizardMsg::StartSetup => self.begin_execute(cx),
            WizardMsg::Progress(turn, prog) => {
                if turn != self.turn {
                    return;
                }
                if let Stage::Working { at, done_count, said, .. } = &mut self.stage {
                    match prog {
                        SetupProgress::StepStarted { index } => {
                            *at = index;
                            said.clear();
                        }
                        SetupProgress::OutputLine { line } => {
                            *said = line;
                        }
                        SetupProgress::StepDone { index } => {
                            *done_count = (*done_count).max(index + 1);
                        }
                    }
                    cx.invalidate();
                }
            }
            WizardMsg::SetupResult(turn, res) => {
                if turn != self.turn {
                    return;
                }
                self.set_busy_timer(false, cx);
                match res {
                    Ok(success) => {
                        if let Some(req) = &self.last_request {
                            (self.on_complete)(success.host_entry.clone(), req.user.clone());
                        }
                        self.stage = Stage::Done { success };
                    }
                    Err(failure) if failure.sudo_rejected => {
                        if let Some((probe, steps)) = self.last_confirm.take() {
                            self.stage = Stage::Confirm { probe, steps };
                            self.form_error = Some(failure.detail);
                            self.sudo_pw.update(cx, |f, cx| f.set_text("", cx));
                            self.sudo_pw.focus(cx);
                        } else {
                            self.stage = Stage::Failed { failure };
                        }
                    }
                    Err(failure) => {
                        self.stage = Stage::Failed { failure };
                    }
                }
                cx.invalidate();
            }
            WizardMsg::StopAfterStep => {
                self.stop_flag.store(true, Ordering::SeqCst);
                if let Stage::Working { stopping, .. } = &mut self.stage {
                    *stopping = true;
                }
                cx.invalidate();
            }
            WizardMsg::Back => {
                self.turn += 1;
                self.stop_flag.store(true, Ordering::SeqCst);
                self.set_busy_timer(false, cx);
                self.form_error = None;
                self.confirm_scroll.set_offset(cx, point(px(0.0), px(0.0)));
                self.stage = Stage::Configure;
                cx.invalidate();
            }
            WizardMsg::TryAgain => self.begin_inspect(cx),
            WizardMsg::Tick => {
                self.phase += 0.017;
                cx.invalidate();
            }
            WizardMsg::Close => {
                self.stop_flag.store(true, Ordering::SeqCst);
                self.set_busy_timer(false, cx);
                cx.close_window();
            }
        }
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let content = match self.stage.clone() {
            Stage::Configure => self.render_configure(cx),
            Stage::Looking => self.render_looking(cx),
            Stage::Confirm { probe, steps } => self.render_confirm(&probe, &steps, cx),
            Stage::Working { steps, at, done_count, said, stopping } => self.render_working(&steps, at, done_count, &said, stopping, cx),
            Stage::Done { success } => self.render_done(&success, cx),
            Stage::Failed { failure } => self.render_failed(&failure, cx),
        };
        crate::dialog_csd_wrap("Set Up Agent Factory Host", "host-wizard-border", content, cx)
    }
}

// ============================================================================
// Deprovision Host Wizard — cleanly reverses everything provisioning installed
// ============================================================================

#[derive(Clone)]
enum DeprovStage {
    Configure,
    Looking,
    Confirm { probe: Box<DeprovisionProbe>, steps: Vec<DeprovisionStep> },
    Working { steps: Vec<DeprovisionStep>, at: usize, done_count: usize, said: String, stopping: bool },
    Done { success: DeprovisionSuccess },
    Failed { failure: SetupFailure },
}

#[derive(Clone)]
pub enum DeprovMsg {
    SetAuthKind(usize),
    ToggleRemoveData(bool),
    FieldChanged,
    Inspect,
    InspectResult(u64, Result<(DeprovisionProbe, Vec<DeprovisionStep>), SetupFailure>),
    StartDeprovision,
    Progress(u64, SetupProgress),
    DeprovResult(u64, Result<DeprovisionSuccess, SetupFailure>),
    StopAfterStep,
    Back,
    TryAgain,
    Tick,
    Close,
}

pub struct HostDeprovisionWizard {
    host_id: String,
    host_label: String,
    is_local: bool,
    can_remove_entry: bool,
    stage: DeprovStage,
    turn: u64,
    auth_kind: AuthKind,
    remove_data_and_user: bool,

    admin_address: Child<TextField>,
    op_ref: Child<TextField>,
    key_file: Child<TextField>,
    sudo_pw: Child<TextField>,

    form_error: Option<String>,
    last_request: Option<DeprovisionRequest>,
    last_confirm: Option<(Box<DeprovisionProbe>, Vec<DeprovisionStep>)>,
    confirm_scroll: ScrollHandle,
    stop_flag: Arc<AtomicBool>,
    phase: f32,
    tick: Option<TimerId>,
    on_complete: OnDeprovisionComplete,
}

impl HostDeprovisionWizard {
    pub fn open(host: HostEntry, can_remove_entry: bool, on_complete: OnDeprovisionComplete) {
        let title = format!("Deprovision {}", host.label);
        let opts = WindowOptions::new(title, WIZARD_WIDTH, 120.0).dialog().child().fits_content();
        open_window(opts, move |cx| Self::new(host, can_remove_entry, on_complete, cx));
    }

    pub fn open_demo_stage(stage_key: &str, on_complete: OnDeprovisionComplete) {
        let is_local_demo = matches!(stage_key, "deprovision-form-local" | "deprovision-clean-local");
        let host = if is_local_demo {
            HostEntry {
                id: "local".into(),
                label: "This Computer".into(),
                address: "local".into(),
                ssh_key_op_ref: None,
                ssh_auth: SshAuth::Auto,
                socket_path: None,
                admin_address: None,
                setup_mode: Some("login_user".into()),
            }
        } else {
            HostEntry {
                id: "demo-host".into(),
                label: "shiftup-rex-server-ovh".into(),
                address: "olo-agent-factory@15.204.241.82".into(),
                ssh_key_op_ref: None,
                ssh_auth: SshAuth::Auto,
                socket_path: None,
                admin_address: Some("ben@15.204.241.82".into()),
                setup_mode: Some("dedicated".into()),
            }
        };
        let can_remove_entry = !is_local_demo && stage_key != "deprovision-clean-sole-remote";
        let title = format!("Deprovision {}", host.label);
        let key = stage_key.to_owned();
        let opts = WindowOptions::new(title, WIZARD_WIDTH, 120.0).dialog().child().fits_content();
        open_window(opts, move |cx| {
            let mut w = Self::new(host, can_remove_entry, on_complete, cx);
            w.apply_demo_stage(&key, cx);
            w
        });
    }

    fn new(host: HostEntry, can_remove_entry: bool, on_complete: OnDeprovisionComplete, cx: &mut Cx<Self>) -> Self {
        let is_local = host.is_local();
        let eff_auth = host.effective_ssh_auth();
        let auth_kind = match &eff_auth {
            SshAuth::Auto => AuthKind::Auto,
            SshAuth::Agent { .. } => AuthKind::Agent,
            SshAuth::OpRef { .. } => AuthKind::OpRef,
            SshAuth::KeyFile { .. } => AuthKind::KeyFile,
        };
        let default_admin = host.admin_address.clone().unwrap_or_else(|| host.address.clone());
        let op_default = match &eff_auth {
            SshAuth::OpRef { reference } => reference.clone(),
            _ => String::new(),
        };
        let kf_default = match &eff_auth {
            SshAuth::KeyFile { path } => path.clone(),
            _ => "~/.ssh/id_ed25519".into(),
        };

        let admin_address = cx.new_view(|_| TextField::new().name("SSH Address").hint("user-with-sudo@host:22").with_text(default_admin));
        let op_ref = cx.new_view(|_| TextField::new().name("Key Reference").hint("op://VAULT/ITEM/private key").with_text(op_default));
        let key_file = cx.new_view(|_| TextField::new().name("Key File").hint("~/.ssh/id_ed25519").with_text(kf_default));
        let sudo_pw = cx.new_view(|_| TextField::new().name("Sudo Password").hint("Enter sudo password").password(true));

        for field in [&admin_address, &op_ref, &key_file] {
            cx.subscribe(field, |this, ev: &TextFieldEvent, cx| match ev {
                TextFieldEvent::Changed | TextFieldEvent::Typed(_) => this.message(DeprovMsg::FieldChanged, cx),
                TextFieldEvent::Entered => {
                    if matches!(this.stage, DeprovStage::Configure) {
                        this.message(DeprovMsg::Inspect, cx);
                    }
                }
            });
        }
        cx.subscribe(&sudo_pw, |this, ev: &TextFieldEvent, cx| match ev {
            TextFieldEvent::Changed | TextFieldEvent::Typed(_) => this.message(DeprovMsg::FieldChanged, cx),
            TextFieldEvent::Entered => {}
        });

        Self {
            host_id: host.id,
            host_label: host.label,
            is_local,
            can_remove_entry,
            stage: DeprovStage::Configure,
            turn: 0,
            auth_kind,
            remove_data_and_user: true,
            admin_address,
            op_ref,
            key_file,
            sudo_pw,
            form_error: None,
            last_request: None,
            last_confirm: None,
            confirm_scroll: ScrollHandle::new(),
            stop_flag: Arc::new(AtomicBool::new(false)),
            phase: 0.0,
            tick: None,
            on_complete,
        }
    }

    fn apply_demo_stage(&mut self, key: &str, cx: &mut Cx<Self>) {
        let mut probe = DeprovisionProbe {
            is_local: false,
            os: "Linux".into(),
            arch: "x86_64".into(),
            distro: "Ubuntu 24.04.2 LTS".into(),
            login_user: "ben".into(),
            login_home: "/home/ben".into(),
            is_root: false,
            has_sudo: true,
            passwordless_sudo: !matches!(key, "deprovision-confirm-sudo" | "deprovision-confirm-sudo-err"),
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
            has_dedicated_sudoers: false,
            has_system_receipt_dir: true,
            linger_enabled: true,
            rex_detected: true,
            receipt: Some(ProvisionReceipt {
                mode: "dedicated".into(),
                target_user: "olo-agent-factory".into(),
                created_dedicated_user: true,
                installed_sudoers: false,
                enabled_linger: false,
                installed_usr_local_bin: true,
                installed_quic_wrapper: true,
                installed_system_unit: true,
                installed_user_unit: false,
            }),
        };
        let mut req = DeprovisionRequest {
            host_id: self.host_id.clone(),
            label: self.host_label.clone(),
            target: if self.is_local { SetupTarget::Local } else { SetupTarget::Remote { address: "ben@15.204.241.82".into(), auth: SshAuth::Auto } },
            remove_data_and_user: true,
        };
        self.last_request = Some(req.clone());
        match key {
            "deprovision-form" | "deprovision-form-local" => {
                self.stage = DeprovStage::Configure;
            }
            "deprovision-looking" => {
                self.phase = 0.35;
                self.stage = DeprovStage::Looking;
            }
            "deprovision-confirm" | "deprovision-confirm-sudo" | "deprovision-confirm-sudo-err" => {
                if matches!(key, "deprovision-confirm-sudo" | "deprovision-confirm-sudo-err") {
                    probe.passwordless_sudo = false;
                }
                let steps = plan_deprovision(&probe, &req).unwrap_or_default();
                if key == "deprovision-confirm-sudo-err" {
                    // Drive through the exact runtime `sudo_rejected` return-to-Confirm path!
                    self.turn += 1;
                    self.last_confirm = Some((Box::new(probe), steps));
                    let turn = self.turn;
                    self.message(
                        DeprovMsg::DeprovResult(
                            turn,
                            Err(SetupFailure {
                                title: "Sudo Password Rejected".into(),
                                detail: "sudo rejected the password. Check your sudo password and try again.".into(),
                                output: "sudo: 1 incorrect password attempt".into(),
                                is_cant: false,
                                changed_host: false,
                                sudo_rejected: true,
                                completed_steps: Vec::new(),
                            }),
                        ),
                        cx,
                    );
                } else {
                    if key == "deprovision-confirm-sudo" {
                        self.sudo_pw.focus(cx);
                    }
                    self.stage = DeprovStage::Confirm { probe: Box::new(probe), steps };
                }
            }
            "deprovision-already-clean" | "deprovision-clean-local" | "deprovision-clean-sole-remote" | "deprovision-nothing-to-remove" => {
                probe.is_local = self.is_local;
                if self.is_local {
                    probe.rex_detected = false;
                }
                probe.has_system_unit = false;
                probe.has_template_unit = false;
                probe.system_unit_active = false;
                probe.has_user_unit = false;
                probe.user_unit_active = false;
                probe.has_usr_local_factoryd = false;
                probe.has_usr_local_of = false;
                probe.has_user_quic_wrapper = false;
                probe.has_user_of_link = false;
                probe.has_user_state_dir = false;
                probe.has_dedicated_sudoers = false;
                probe.has_system_receipt_dir = false;
                probe.receipt = None;
                if key == "deprovision-nothing-to-remove" {
                    probe.dedicated_user_exists = true;
                    self.remove_data_and_user = false;
                    req.remove_data_and_user = false;
                    self.last_request = Some(req.clone());
                } else {
                    probe.dedicated_user_exists = false;
                }
                let steps = plan_deprovision(&probe, &req).unwrap_or_default();
                self.stage = DeprovStage::Confirm { probe: Box::new(probe), steps };
            }
            "deprovision-working" | "deprovision-stopping" => {
                let steps = plan_deprovision(&probe, &req).unwrap_or_default();
                self.stage = DeprovStage::Working { steps, at: 2, done_count: 2, said: "Removed /usr/local/bin/olo-factoryd and /usr/local/bin/of".into(), stopping: key == "deprovision-stopping" };
            }
            "deprovision-done" | "deprovision-done-kept" | "deprovision-done-clean" => {
                let kept = key == "deprovision-done-kept";
                let clean = key == "deprovision-done-clean";
                self.stage = DeprovStage::Done {
                    success: DeprovisionSuccess {
                        host_id: self.host_id.clone(),
                        label: self.host_label.clone(),
                        any_step_ran: !clean,
                        removed_daemon_or_cli: !clean,
                        removed_dedicated_user: !clean && !kept,
                        removed_user_state: false,
                        removed_linger: false,
                        removed_sudoers: false,
                        kept_dedicated_user: kept.then_some(KeptReason::ByRequest),
                        kept_user_state: false,
                        rex_untouched: true,
                    },
                };
            }
            "deprovision-failed" => {
                self.stage = DeprovStage::Failed {
                    failure: SetupFailure {
                        title: "Couldn’t Sign In to ben@15.204.241.82".into(),
                        detail: "Verify the SSH address and SSH key. Nothing on 15.204.241.82 was changed.".into(),
                        output: "SSH agent: server rejected all 2 key(s) offered by SSH agent".into(),
                        is_cant: false,
                        changed_host: false,
                        sudo_rejected: false,
                        completed_steps: Vec::new(),
                    },
                };
            }
            "deprovision-step-failed" => {
                self.stage = DeprovStage::Failed {
                    failure: SetupFailure {
                        title: "Step 3 Failed: Remove dedicated olo-agent-factory user and home directory".into(),
                        detail: "Exited with status 8. 2 earlier steps completed — click Try Again to re-inspect the host and remove what remains.".into(),
                        output: "pkill -TERM -u olo-agent-factory\nsleep 0.5\npkill -KILL -u olo-agent-factory\nuserdel: user olo-agent-factory is currently used by process 41822".into(),
                        is_cant: false,
                        changed_host: true,
                        sudo_rejected: false,
                        completed_steps: vec!["Stop and remove system olo-factoryd.service".into(), "Remove /usr/local/bin/olo-factoryd and the “of” command".into()],
                    },
                };
            }
            _ => {}
        }
    }

    fn target_display_host(&self) -> String {
        self.last_request.as_ref().map(|r| r.target.display_host()).unwrap_or_else(|| self.host_label.clone())
    }

    fn set_busy_timer(&mut self, active: bool, cx: &mut Cx<Self>) {
        match (active, self.tick) {
            (true, None) => {
                self.phase = 0.0;
                self.tick = Some(cx.every(Duration::from_millis(33), || DeprovMsg::Tick));
            }
            (false, Some(id)) => {
                cx.cancel(id);
                self.tick = None;
            }
            _ => {}
        }
    }

    fn build_request(&self, cx: &Cx<Self>) -> Result<DeprovisionRequest, String> {
        let target = if self.is_local {
            SetupTarget::Local
        } else {
            let addr = self.admin_address.read(cx).text().trim().to_owned();
            if addr.is_empty() {
                return Err("Enter an SSH address for a user with sudo access (e.g. ben@15.204.241.82).".into());
            }
            let (_, host, _) = parse_ssh_address(&addr);
            if host.is_empty() {
                return Err("SSH address must include a host name or IP address.".into());
            }
            let auth = match self.auth_kind {
                AuthKind::Auto => SshAuth::Auto,
                AuthKind::Agent => SshAuth::Agent { key_fingerprint: None },
                AuthKind::OpRef => {
                    let r = self.op_ref.read(cx).text().trim().to_owned();
                    if !r.starts_with("op://") {
                        return Err("Enter an op://VAULT/ITEM/private key reference.".into());
                    }
                    SshAuth::OpRef { reference: r }
                }
                AuthKind::KeyFile => {
                    let p = self.key_file.read(cx).text().trim().to_owned();
                    if p.is_empty() {
                        return Err("Enter the path to your SSH private key file.".into());
                    }
                    SshAuth::KeyFile { path: p }
                }
            };
            SetupTarget::Remote { address: addr, auth }
        };
        Ok(DeprovisionRequest { host_id: self.host_id.clone(), label: self.host_label.clone(), target, remove_data_and_user: self.remove_data_and_user })
    }

    fn begin_inspect(&mut self, cx: &mut Cx<Self>) {
        let req = match self.build_request(cx) {
            Ok(r) => r,
            Err(e) => {
                self.form_error = Some(e);
                cx.invalidate();
                return;
            }
        };
        self.form_error = None;
        self.turn += 1;
        let turn = self.turn;
        self.last_request = Some(req.clone());
        self.stage = DeprovStage::Looking;
        self.set_busy_timer(true, cx);
        cx.invalidate();

        let messenger = cx.messenger();
        let _ = std::thread::Builder::new().name("factory-host-deprov-inspect".into()).spawn(move || {
            let res = inspect_for_deprovision(&req, None);
            messenger.send(DeprovMsg::InspectResult(turn, res));
        });
    }

    fn begin_execute(&mut self, cx: &mut Cx<Self>) {
        let (probe, steps) = match &self.stage {
            DeprovStage::Confirm { probe, steps } => ((**probe).clone(), steps.clone()),
            _ => return,
        };
        let Some(req) = self.last_request.clone() else { return };

        let needs_pw = probe.needs_sudo_password(&steps);
        let sudo_pw = if needs_pw {
            let raw = self.sudo_pw.read(cx).text().to_owned();
            if raw.is_empty() {
                self.form_error = Some("Enter your sudo password to continue.".into());
                cx.invalidate();
                return;
            }
            self.sudo_pw.update(cx, |f, cx| f.set_text("", cx));
            Some(Zeroizing::new(raw))
        } else {
            None
        };

        self.form_error = None;
        self.last_confirm = Some((Box::new(probe.clone()), steps.clone()));
        self.turn += 1;
        let turn = self.turn;
        let stop_flag = Arc::new(AtomicBool::new(false));
        self.stop_flag = stop_flag.clone();
        self.stage = DeprovStage::Working { steps: steps.clone(), at: 0, done_count: 0, said: "Connecting…".into(), stopping: false };
        self.set_busy_timer(false, cx);
        cx.invalidate();

        let messenger = cx.messenger();
        let _ = std::thread::Builder::new().name("factory-host-deprov".into()).spawn(move || {
            let m_prog = messenger.clone();
            let res = execute_deprovision(&req, &probe, &steps, None, sudo_pw, stop_flag, move |p| {
                m_prog.send(DeprovMsg::Progress(turn, p));
            });
            messenger.send(DeprovMsg::DeprovResult(turn, res));
        });
    }

    fn render_configure(&mut self, cx: &mut Cx<Self>) -> Element {
        let div_x = wizard_divider();
        let control_w = box_inner_width();

        let mut box_el = BBox::new("Deprovision Access");
        if self.is_local {
            box_el = box_el.child(
                StringView::new("Inspects this computer and removes Agent Factory binaries, systemd unit, and state while leaving Olo\u{00a0}Rex and your files untouched.")
                    .small(true)
                    .dim(true)
                    .wrap(true),
            );
        } else {
            let auth_menu = MenuField::new("deprov-auth", AuthKind::labels(), self.auth_kind.index())
                .label("SSH Key:")
                .divider(div_x)
                .width(control_w)
                .on_change(cx.msg_with(|i: &usize| DeprovMsg::SetAuthKind(*i)));

            box_el = box_el
                .child(TextControl::new(cx, &self.admin_address).label("SSH Address:").divider(div_x))
                .child(div().pl(px(div_x)).child(StringView::new("Sign in as an account with sudo access (e.g. ben@host, not olo-agent-factory).").small(true).dim(true).wrap(true)))
                .child(auth_menu);

            if self.auth_kind == AuthKind::OpRef {
                box_el = box_el.child(TextControl::new(cx, &self.op_ref).label("Key Reference:").divider(div_x));
            } else if self.auth_kind == AuthKind::KeyFile {
                box_el = box_el.child(TextControl::new(cx, &self.key_file).label("Key File:").divider(div_x));
            }
        }

        let cb_left = if self.is_local { 0.0 } else { div_x };
        let cb_label = if self.is_local { "Also remove Agent Factory state and logs" } else { "Also remove state, logs, and olo-agent-factory user" };
        let rm_hint = if self.is_local {
            "Deletes ~/.local/state/olo-factory. Olo\u{00a0}Rex, repos, and your SSH keys stay untouched."
        } else {
            "Deletes /home/olo-agent-factory and Agent Factory state. Olo\u{00a0}Rex, repos, and your SSH keys stay untouched."
        };
        box_el = box_el
            .child(
                div().pl(px(cb_left)).pt(px(4.0)).child(CheckBox::new(cb_label, self.remove_data_and_user).id("deprov-rm-data").on_toggle(cx.msg_with(|on: &bool| DeprovMsg::ToggleRemoveData(*on)))),
            )
            .child(div().pl(px(cb_left + checkbox_hint_indent())).child(StringView::new(rm_hint).small(true).dim(true).wrap(true)));

        let mut col = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(m::SPACING))
            .p(px(m::WINDOW_INSET))
            .child(StringView::new(format!("Deprovision {}", self.host_label)).bold(true).size(style::PLAIN_SIZE + 2.0).wrap(true))
            .child(StringView::new("Inspects the host first and shows every removal command before changing anything.").small(true).dim(true).wrap(true))
            .child(box_el);

        if let Some(err) = &self.form_error {
            col = col.child(inline_error(err.clone()));
        }

        col.child(button_row().pt(px(m::TIGHT)).child(Button::new("Cancel").on_click(cx.msg(DeprovMsg::Close))).child(Button::new("Inspect Host…").default(true).on_click(cx.msg(DeprovMsg::Inspect))))
            .into_element()
    }

    fn render_looking(&self, cx: &mut Cx<Self>) -> Element {
        let host = self.target_display_host();
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(m::SPACING))
            .p(px(m::WINDOW_INSET))
            .child(StringView::new(format!("Looking at {}…", self.host_label)).bold(true).size(style::PLAIN_SIZE + 2.0).wrap(true))
            .child(StatusBar::busy(self.phase).color(neutral_bar_color()).label("Checking Agent Factory services, binaries, user account, and Olo\u{00a0}Rex"))
            .child(StringView::new(format!("Nothing on {host} has been changed yet.")).small(true).dim(true).cut(true).height(m::LABEL_ROW))
            .child(button_row().pt(px(m::TIGHT)).child(Button::new("Cancel").on_click(cx.msg(DeprovMsg::Back))))
            .into_element()
    }

    fn render_confirm(&self, probe: &DeprovisionProbe, steps: &[DeprovisionStep], cx: &mut Cx<Self>) -> Element {
        let host = self.target_display_host();
        let needs_pw = probe.needs_sudo_password(steps);
        let pw_empty = self.sudo_pw.read(cx).text().is_empty();
        let div_x = wizard_divider();
        let removes_user = steps.iter().any(|s| s.id == "rm-dedicated-user");
        let removes_state = steps.iter().any(|s| s.id == "rm-user-state");
        let has_leftover = probe.has_any_leftover_data_or_user();

        let confirm_title = if steps.is_empty() {
            if has_leftover && !self.remove_data_and_user { format!("Nothing to Remove on {}", self.host_label) } else { format!("{} Is Already Clean", self.host_label) }
        } else {
            format!("Deprovision {}", self.host_label)
        };

        let mut col = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(m::SPACING))
            .p(px(m::WINDOW_INSET))
            .child(StringView::new(confirm_title).bold(true).size(style::PLAIN_SIZE + 2.0).wrap(true))
            .child(StringView::new(probe.summary_line(Some(&host))).small(true).dim(true).wrap(true));

        if steps.is_empty() {
            let kept_what = match (probe.dedicated_user_exists, probe.has_user_state_dir) {
                (true, true) => "The olo-agent-factory account and ~/.local/state/olo-factory were",
                (true, false) => "The olo-agent-factory account and /home/olo-agent-factory were",
                (false, true) => "~/.local/state/olo-factory was",
                (false, false) => "Existing state was",
            };
            let empty_msg = match (has_leftover, self.remove_data_and_user, self.can_remove_entry) {
                (false, _, true) => "No Agent Factory binaries, services, state, or dedicated account were found on this host. Click Remove Host to remove it from this computer.".to_owned(),
                (false, _, false) => if self.is_local {
                    "No Agent Factory binaries, services, or state were found on this computer. Nothing needs to be removed.".to_owned()
                } else {
                    "No Agent Factory binaries, services, state, or dedicated account were found on this host. Nothing needs to be removed.".to_owned()
                },
                (true, false, true) => format!("No Agent Factory binaries or systemd services are installed. {kept_what} kept as requested. Click Remove Host to remove this entry from this computer, or go Back and check the removal box to delete it."),
                (true, false, false) => format!("No Agent Factory binaries or systemd services are installed. {kept_what} kept as requested. Go Back and check the removal box if you want to delete it."),
                (true, true, true) => "No Agent Factory binaries or systemd services remain on this host. The olo-agent-factory account already existed before setup and was left untouched. Click Remove Host to remove it from this computer.".to_owned(),
                (true, true, false) => "No Agent Factory binaries or systemd services remain on this host. The olo-agent-factory account already existed before setup and was left untouched.".to_owned(),
            };
            col = col.child(StringView::new(empty_msg).wrap(true));
        } else {
            let p = theme::palette();
            // Destructive BeOS warning banner explicitly naming what stops & gets deleted (B6).
            let pre_existing_user_kept = probe.dedicated_user_exists && self.remove_data_and_user && !removes_user;
            let warn_detail = if removes_user {
                "Stops olo-factoryd and all running agents, and permanently deletes the olo-agent-factory account, /home/olo-agent-factory, state, and logs. Olo\u{00a0}Rex and your own account are not touched."
            } else if removes_state {
                "Stops olo-factoryd and all running agents, and deletes ~/.local/state/olo-factory. Olo\u{00a0}Rex, your repos, and your SSH keys are not touched."
            } else if pre_existing_user_kept {
                "Stops olo-factoryd and removes Agent Factory binaries and systemd units. The olo-agent-factory account existed before setup and will be left untouched. Olo\u{00a0}Rex is not touched."
            } else {
                "Stops olo-factoryd and removes Agent Factory binaries and systemd units. Existing state directories and Olo\u{00a0}Rex are left intact."
            };
            let warn_banner = crate::beos_alert_card_opt(
                "deprov-destructive-warn",
                "warning",
                AMBER_WARN,
                if removes_user || removes_state { "Stops running agents and deletes Agent Factory data" } else { "Stops running agents and removes Agent Factory" },
                vec![StringView::new(warn_detail).small(true).dim(true).wrap(true).into_element()],
                None,
            );
            col = col.child(warn_banner);

            let number_w = f32::from(style::text_width(format!("{}.", steps.len()), style::PLAIN_SIZE, style::ui_font(olo_kit::FontWeight::NORMAL))).ceil() + m::TIGHT;
            let mut list = div().flex().flex_col().w_full().p(px(10.0));
            for (idx, step) in steps.iter().enumerate() {
                if idx == 0 || steps[idx - 1].needs_root != step.needs_root {
                    let (who, how) = if step.needs_root && probe.is_root {
                        ("As root".to_owned(), format!("Signed in directly as root on {host}."))
                    } else if step.needs_root && probe.passwordless_sudo {
                        ("As root, with sudo".to_owned(), format!("{} can use passwordless sudo on {host}.", probe.login_user))
                    } else if step.needs_root {
                        ("As root, with sudo".to_owned(), format!("Runs with sudo as {} using the password entered below.", probe.login_user))
                    } else {
                        (format!("As {}", probe.login_user), "Runs as your user account without root privileges.".to_owned())
                    };
                    list = list
                        .children((idx > 0).then(|| div().h(px(m::SECTION)).flex_shrink_0()))
                        .child(StringView::new(who).bold(true).height(m::LABEL_ROW))
                        .child(div().h(px(2.0)).flex_shrink_0())
                        .child(separator())
                        .child(div().h(px(4.0)).flex_shrink_0())
                        .child(StringView::new(how).small(true).dim(true).wrap(true))
                        .child(div().h(px(m::TIGHT)).flex_shrink_0());
                } else {
                    list = list.child(div().h(px(m::TIGHT + 2.0)).flex_shrink_0());
                }

                let step_body = div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(StringView::new(step.title.clone()).bold(true).wrap(true))
                    .child(StringView::new(step.detail.clone()).small(true).dim(true).wrap(true))
                    .child(sunken_mono_well(&step.preview_cmd, 500 + idx, false));

                list =
                    list.child(div().w_full().flex().flex_row().items_start().child(div().w(px(number_w)).flex_shrink_0().child(StringView::new(format!("{}.", idx + 1)).wrap(true))).child(step_body));
            }
            // Size Confirm well cleanly to content for short plans and cap in a ScrollView for tall plans so warning card, Sudo Authentication, and buttons stay fixed inside 1280×800.
            let sections = steps.iter().enumerate().filter(|(i, s)| *i == 0 || steps[i - 1].needs_root != s.needs_root).count();
            let cmd_lines: usize = steps.iter().map(|s| s.preview_cmd.lines().count()).sum();
            let cap_h = if needs_pw { 245.0 } else { 340.0 };
            let est_h = estimate_steps_height(sections, steps.len(), cmd_lines);
            if est_h <= cap_h - 16.0 {
                col = col.child(sunken_panel_box("deprov-confirm-panel", list.into_element()));
            } else {
                col = col.child(div().w_full().h(px(cap_h)).child(ScrollView::new(&self.confirm_scroll).border(true).background(p.panel_background).child(list)));
            }
        }

        if needs_pw {
            let sudo_sec = div()
                .w_full()
                .flex()
                .flex_col()
                .pt(px(m::SECTION - m::SPACING))
                .child(StringView::new("Sudo Authentication").bold(true).height(m::LABEL_ROW))
                .child(div().h(px(2.0)).flex_shrink_0())
                .child(separator())
                .child(div().h(px(m::TIGHT)).flex_shrink_0())
                .child(TextControl::new(cx, &self.sudo_pw).label("Sudo Password:").divider(div_x))
                .child(
                    div().pl(px(div_x)).pt(px(2.0)).child(StringView::new(format!("Passwordless sudo is off for {}. Used once and never saved.", probe.login_user)).small(true).dim(true).wrap(true)),
                );
            col = col.child(sudo_sec);
        }

        if let Some(err) = &self.form_error {
            col = col.child(inline_error(err.clone()));
        }

        let can_go = !needs_pw || !pw_empty;
        // Back is the default button on destructive deprovision so Enter never deletes data by mistake (B6).
        let buttons = if steps.is_empty() {
            if self.can_remove_entry {
                button_row().pt(px(m::TIGHT)).child(Button::new("Back").on_click(cx.msg(DeprovMsg::Back))).child(Button::new("Remove Host").default(true).on_click(cx.msg(DeprovMsg::StartDeprovision)))
            } else {
                button_row().pt(px(m::TIGHT)).child(Button::new("Back").on_click(cx.msg(DeprovMsg::Back))).child(Button::new("Close").default(true).on_click(cx.msg(DeprovMsg::Close)))
            }
        } else {
            button_row()
                .pt(px(m::TIGHT))
                .child(Button::new("Deprovision Host").enabled(can_go).on_click(cx.msg(DeprovMsg::StartDeprovision)))
                .child(Button::new("Back").default(true).on_click(cx.msg(DeprovMsg::Back)))
        };
        col.child(buttons).into_element()
    }

    fn render_working(&self, steps: &[DeprovisionStep], at: usize, done_count: usize, said: &str, stopping: bool, cx: &mut Cx<Self>) -> Element {
        let total = steps.len().max(1);
        let cur_title = steps.get(at).map(|s| s.title.clone()).unwrap_or_else(|| "Cleaning up".into());
        let bar = StatusBar::new((at as f32 + 0.15) / total as f32).color(neutral_bar_color()).label(cur_title).trailing(format!("{} of {}", (at + 1).min(total), total));
        let under = if stopping {
            StringView::new("Stopping after this step…").small(true).dim(true).cut(true).height(m::LABEL_ROW)
        } else {
            StringView::new(if said.is_empty() { " ".to_owned() } else { said.to_owned() }).mono(true).small(true).dim(true).cut(true).height(m::LABEL_ROW)
        };

        let mut checklist = div().w_full().flex().flex_col().gap(px(4.0)).p(px(8.0));
        for (idx, step) in steps.iter().enumerate() {
            let is_done = idx < done_count;
            let is_active = idx == at;
            let mark = step_mark_dot(is_done, is_active, 100 + idx);
            let title_sv = if is_active {
                StringView::new(step.title.clone()).bold(true).cut(true).height(m::LABEL_ROW)
            } else if is_done {
                StringView::new(step.title.clone()).cut(true).height(m::LABEL_ROW)
            } else {
                StringView::new(step.title.clone()).dim(true).cut(true).height(m::LABEL_ROW)
            };
            checklist = checklist.child(div().w_full().flex().flex_row().items_center().gap(px(m::TIGHT)).child(mark).child(div().flex_1().min_w_0().child(title_sv)));
        }

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(m::SPACING))
            .p(px(m::WINDOW_INSET))
            .child(StringView::new(format!("Deprovisioning {}…", self.host_label)).bold(true).size(style::PLAIN_SIZE + 2.0).wrap(true))
            .child(bar)
            .child(under)
            .child(sunken_box("deprov-working-well", checklist.into_element()))
            .child(button_row().pt(px(m::TIGHT)).child(Button::new("Stop After This Step").enabled(!stopping).on_click(cx.msg(DeprovMsg::StopAfterStep))))
            .into_element()
    }

    fn render_done(&self, success: &DeprovisionSuccess, cx: &mut Cx<Self>) -> Element {
        let mut rows: Vec<(&'static str, String)> = Vec::new();
        if !success.any_step_ran {
            rows.push(("Host Status:", "Already clean".into()));
        }
        if success.removed_daemon_or_cli {
            rows.push(("Daemon & CLI:", "Stopped and removed".into()));
        }
        if success.removed_linger {
            rows.push(("Systemd Linger:", "Restored to off".into()));
        }
        if success.removed_sudoers {
            rows.push(("Sudoers Drop-In:", "/etc/sudoers.d/olo-agent-factory removed".into()));
        }
        if success.removed_dedicated_user {
            rows.push(("Host Account:", "olo-agent-factory and home directory removed".into()));
        } else if let Some(reason) = success.kept_dedicated_user {
            let desc = match reason {
                KeptReason::ByRequest => "olo-agent-factory and /home/olo-agent-factory kept as requested",
                KeptReason::ExistedBefore => "olo-agent-factory existed before setup (left untouched)",
            };
            rows.push(("Host Account:", desc.into()));
        }
        if success.removed_user_state {
            rows.push(("State & Logs:", "~/.local/state/olo-factory removed".into()));
        } else if success.kept_user_state {
            rows.push(("State & Logs:", "~/.local/state/olo-factory kept as requested".into()));
        }
        if self.can_remove_entry {
            rows.push(("Host List:", "Removed from this computer".into()));
        }
        if success.rex_untouched {
            rows.push(("Olo Rex:", "Untouched".into()));
        }

        let entry_note = if self.can_remove_entry { " Its saved entry has been removed from this computer." } else { "" };
        let body_text = if !success.any_step_ran {
            format!("No Agent Factory installation was found on this host.{entry_note}")
        } else if success.kept_dedicated_user == Some(KeptReason::ByRequest) {
            format!("Agent Factory binaries and systemd units have been removed. The olo-agent-factory account and /home/olo-agent-factory were kept as requested.{entry_note}")
        } else if success.kept_dedicated_user == Some(KeptReason::ExistedBefore) {
            format!("Agent Factory has been removed from this host. The olo-agent-factory account existed before setup and was left untouched.{entry_note}")
        } else if success.kept_user_state {
            format!("Agent Factory binaries and systemd units have been removed. ~/.local/state/olo-factory was kept as requested.{entry_note}")
        } else {
            format!("Agent Factory has been removed from this host.{entry_note}")
        };

        AlertFrame::new("info")
            .child(alert_title(format!("{} Deprovisioned", success.label)))
            .child(div().h(px(m::TIGHT)).flex_shrink_0())
            .child(StringView::new(body_text).wrap(true))
            .child(div().h(px(m::SPACING)).flex_shrink_0())
            .child(key_value_well("deprov-done-well", &rows))
            .child(div().h(px(m::SPACING)).flex_shrink_0())
            .child(button_row().child(Button::new("Done").default(true).on_click(cx.msg(DeprovMsg::Close))))
            .into_element()
    }

    fn render_failed(&self, failure: &SetupFailure, cx: &mut Cx<Self>) -> Element {
        let icon = if failure.is_cant { "warning" } else { "stop" };
        let mut frame = AlertFrame::new(icon).child(alert_title(failure.title.clone())).child(div().h(px(m::TIGHT)).flex_shrink_0()).child(StringView::new(failure.detail.clone()).wrap(true));
        if !failure.completed_steps.is_empty() {
            let heading = if failure.title.contains("Stopped") { "Completed before stopping:" } else { "Completed before failure:" };
            frame = frame.child(div().h(px(m::TIGHT)).flex_shrink_0()).child(render_completed_steps_box("deprov-partial-done", heading, &failure.completed_steps));
        }
        if !failure.output.trim().is_empty() {
            frame = frame.child(div().h(px(m::TIGHT)).flex_shrink_0()).child(sunken_mono_well(failure.output.trim(), 998, true));
        }
        let buttons = if failure.is_cant {
            button_row().child(Button::new("Back").default(true).on_click(cx.msg(DeprovMsg::Back)))
        } else if !failure.changed_host {
            button_row().child(Button::new("Try Again").on_click(cx.msg(DeprovMsg::TryAgain))).child(Button::new("Back").default(true).on_click(cx.msg(DeprovMsg::Back)))
        } else {
            button_row().child(Button::new("Back").on_click(cx.msg(DeprovMsg::Back))).child(Button::new("Try Again").default(true).on_click(cx.msg(DeprovMsg::TryAgain)))
        };
        frame.child(div().h(px(m::SPACING)).flex_shrink_0()).child(buttons).into_element()
    }
}

impl View for HostDeprovisionWizard {
    type Message = DeprovMsg;

    fn window_closing(&mut self, cx: &mut Cx<Self>) {
        self.stop_flag.store(true, Ordering::SeqCst);
        self.set_busy_timer(false, cx);
    }

    fn message(&mut self, msg: DeprovMsg, cx: &mut Cx<Self>) {
        match msg {
            DeprovMsg::SetAuthKind(i) => {
                self.auth_kind = AuthKind::ALL.get(i).copied().unwrap_or(AuthKind::Auto);
                self.form_error = None;
                cx.invalidate();
            }
            DeprovMsg::ToggleRemoveData(on) => {
                self.remove_data_and_user = on;
                cx.invalidate();
            }
            DeprovMsg::FieldChanged => {
                if self.form_error.is_some() {
                    self.form_error = None;
                    cx.invalidate();
                } else if matches!(self.stage, DeprovStage::Confirm { .. }) {
                    cx.invalidate();
                }
            }
            DeprovMsg::Inspect => self.begin_inspect(cx),
            DeprovMsg::InspectResult(turn, res) => {
                if turn != self.turn {
                    return;
                }
                self.set_busy_timer(false, cx);
                match res {
                    Ok((probe, steps)) => {
                        let needs_pw = probe.needs_sudo_password(&steps);
                        self.confirm_scroll.set_offset(cx, point(px(0.0), px(0.0)));
                        self.stage = DeprovStage::Confirm { probe: Box::new(probe), steps };
                        if needs_pw {
                            self.sudo_pw.focus(cx);
                        }
                    }
                    Err(failure) => self.stage = DeprovStage::Failed { failure },
                }
                cx.invalidate();
            }
            DeprovMsg::StartDeprovision => self.begin_execute(cx),
            DeprovMsg::Progress(turn, prog) => {
                if turn != self.turn {
                    return;
                }
                if let DeprovStage::Working { at, done_count, said, .. } = &mut self.stage {
                    match prog {
                        SetupProgress::StepStarted { index } => {
                            *at = index;
                            said.clear();
                        }
                        SetupProgress::OutputLine { line } => {
                            *said = line;
                        }
                        SetupProgress::StepDone { index } => {
                            *done_count = (*done_count).max(index + 1);
                        }
                    }
                    cx.invalidate();
                }
            }
            DeprovMsg::DeprovResult(turn, res) => {
                if turn != self.turn {
                    return;
                }
                self.set_busy_timer(false, cx);
                match res {
                    Ok(success) => {
                        (self.on_complete)(success.host_id.clone());
                        self.stage = DeprovStage::Done { success };
                    }
                    Err(failure) if failure.sudo_rejected => {
                        if let Some((probe, steps)) = self.last_confirm.take() {
                            self.stage = DeprovStage::Confirm { probe, steps };
                            self.form_error = Some(failure.detail);
                            self.sudo_pw.update(cx, |f, cx| f.set_text("", cx));
                            self.sudo_pw.focus(cx);
                        } else {
                            self.stage = DeprovStage::Failed { failure };
                        }
                    }
                    Err(failure) => self.stage = DeprovStage::Failed { failure },
                }
                cx.invalidate();
            }
            DeprovMsg::StopAfterStep => {
                self.stop_flag.store(true, Ordering::SeqCst);
                if let DeprovStage::Working { stopping, .. } = &mut self.stage {
                    *stopping = true;
                }
                cx.invalidate();
            }
            DeprovMsg::Back => {
                self.turn += 1;
                self.stop_flag.store(true, Ordering::SeqCst);
                self.set_busy_timer(false, cx);
                self.form_error = None;
                self.confirm_scroll.set_offset(cx, point(px(0.0), px(0.0)));
                self.stage = DeprovStage::Configure;
                cx.invalidate();
            }
            DeprovMsg::TryAgain => self.begin_inspect(cx),
            DeprovMsg::Tick => {
                self.phase += 0.017;
                cx.invalidate();
            }
            DeprovMsg::Close => {
                self.stop_flag.store(true, Ordering::SeqCst);
                self.set_busy_timer(false, cx);
                cx.close_window();
            }
        }
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let content = match self.stage.clone() {
            DeprovStage::Configure => self.render_configure(cx),
            DeprovStage::Looking => self.render_looking(cx),
            DeprovStage::Confirm { probe, steps } => self.render_confirm(&probe, &steps, cx),
            DeprovStage::Working { steps, at, done_count, said, stopping } => self.render_working(&steps, at, done_count, &said, stopping, cx),
            DeprovStage::Done { success } => self.render_done(&success, cx),
            DeprovStage::Failed { failure } => self.render_failed(&failure, cx),
        };
        crate::dialog_csd_wrap(&format!("Deprovision {}", self.host_label), "host-deprov-border", content, cx)
    }
}
