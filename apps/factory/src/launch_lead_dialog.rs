//! Native BeOS dialog for launching a Lead Agent on a host tree with any of the
//! 4 first-class harnesses (`claude`, `codex`, `agy`, `pi`), full-permissions
//! skip-all-prompts mode, Rex-style Auto Approve, Keep It Going, and optional sudo.

use std::sync::Arc;

use olo_factory_proto::{AgentManifest, AgentView, CliKind, Effort, Request, ResponseData};
use olo_kit::{
    Child, Cx, Element, IntoElement as _, ParentElement as _, SharedString, Styled as _, View, WindowOptions, div, metrics as m, open_window, px, style, theme,
    widgets::{BBox, Button, CheckBox, MenuField, StringView, TextControl, TextField, TextFieldEvent, button_row, divider_for, inline_error},
};

use crate::transport::FactoryConn;

pub type OnLeadLaunched = Arc<dyn Fn(AgentView) + Send + Sync>;

const AMBER_WARN: olo_theme::Rgba = [0xE3, 0xA0, 0x08, 0xFF];

const HARNESSES: [(CliKind, &str); 4] = [(CliKind::Claude, "Claude Code (claude)"), (CliKind::Codex, "Codex (codex)"), (CliKind::Antigravity, "Antigravity (agy)"), (CliKind::Pi, "Pi (pi)")];

const EFFORTS: [(Effort, &str); 5] = [(Effort::Low, "Low"), (Effort::Medium, "Medium"), (Effort::High, "High"), (Effort::XHigh, "XHigh"), (Effort::Max, "Max")];

fn model_presets(cli: CliKind) -> &'static [(&'static str, Option<&'static str>)] {
    match cli {
        CliKind::Claude => &[("Default (claude-opus-5-5)", None), ("claude-opus-5-5", Some("claude-opus-5-5")), ("claude-sonnet-4-6", Some("claude-sonnet-4-6")), ("Custom…", Some(""))],
        CliKind::Codex => &[("Default (gpt-6.2-codex)", None), ("gpt-6.2-codex", Some("gpt-6.2-codex")), ("gpt-6.2-astra", Some("gpt-6.2-astra")), ("Custom…", Some(""))],
        CliKind::Antigravity => &[("Default (gemini-4-neon)", None), ("gemini-4-neon", Some("gemini-4-neon")), ("Custom…", Some(""))],
        CliKind::Pi => &[("Default (ep/deepseek-v4.1)", None), ("ep/deepseek-v4.1", Some("ep/deepseek-v4.1")), ("Custom…", Some(""))],
        CliKind::Command => &[("Default", None)],
    }
}

pub struct LaunchLeadDialog {
    conn: Option<Arc<FactoryConn>>,
    tree_id: Child<TextField>,
    handle: Child<TextField>,
    cwd: Child<TextField>,
    model: Child<TextField>,
    cli_idx: usize,
    effort_idx: usize,
    model_idx: usize,
    full_permissions: bool,
    auto_approve: bool,
    keep_going: bool,
    allow_sudo: bool,
    busy: bool,
    error: Option<String>,
    on_launched: OnLeadLaunched,
}

#[derive(Clone)]
pub enum LaunchLeadMsg {
    SelectCli(usize),
    SelectEffort(usize),
    SelectModelPreset(usize),
    ToggleFullPermissions(bool),
    ToggleAutoApprove(bool),
    ToggleKeepGoing(bool),
    ToggleAllowSudo(bool),
    CycleCommonCwd,
    Launch,
    Launched(Result<Box<AgentView>, String>),
    Changed,
    Cancel,
}

impl LaunchLeadDialog {
    pub fn open(conn: Option<Arc<FactoryConn>>, default_tree: String, default_cwd: String, on_launched: OnLeadLaunched) {
        let opts = WindowOptions::new("Launch Lead Agent", 560.0, 320.0).dialog().child().fits_content();
        open_window(opts, move |cx| Self::new(conn, default_tree, default_cwd, on_launched, cx));
    }

    fn new(conn: Option<Arc<FactoryConn>>, default_tree: String, default_cwd: String, on_launched: OnLeadLaunched, cx: &mut Cx<Self>) -> Self {
        let tree_id = cx.new_view(|_| TextField::new().name("Tree ID").hint("e.g. shiftup-v2").with_text(default_tree));
        let handle = cx.new_view(|_| TextField::new().name("Lead Handle").hint("lead").with_text("lead"));
        let cwd = cx.new_view(|_| TextField::new().name("Working Directory").hint("/home/olo-agent-factory/src/project").with_text(default_cwd));
        let model = cx.new_view(|_| TextField::new().name("Custom Model").hint("Enter model id…"));

        for f in [&tree_id, &handle, &cwd, &model] {
            cx.subscribe(f, |this, ev: &TextFieldEvent, cx| match ev {
                TextFieldEvent::Changed | TextFieldEvent::Typed(_) => this.message(LaunchLeadMsg::Changed, cx),
                TextFieldEvent::Entered => this.message(LaunchLeadMsg::Launch, cx),
            });
        }
        tree_id.focus(cx);

        Self {
            conn,
            tree_id,
            handle,
            cwd,
            model,
            cli_idx: 0,
            effort_idx: 4, // Max
            model_idx: 0,
            full_permissions: false,
            auto_approve: false,
            keep_going: false,
            allow_sudo: false,
            busy: false,
            error: None,
            on_launched,
        }
    }

    fn selected_cli(&self) -> CliKind {
        HARNESSES.get(self.cli_idx).map(|(c, _)| *c).unwrap_or(CliKind::Claude)
    }

    fn is_custom_model(&self) -> bool {
        let presets = model_presets(self.selected_cli());
        presets.get(self.model_idx).is_some_and(|(_, v)| *v == Some(""))
    }

    fn resolved_model(&self, cx: &Cx<Self>) -> Option<String> {
        let presets = model_presets(self.selected_cli());
        match presets.get(self.model_idx).and_then(|(_, v)| *v) {
            Some("") => {
                let raw = self.model.read(cx).text().trim().to_owned();
                (!raw.is_empty()).then_some(raw)
            }
            Some(m) => Some(m.to_owned()),
            None => None,
        }
    }

    fn full_perm_flag_desc(cli: CliKind) -> &'static str {
        match cli {
            CliKind::Claude => "Launches with --dangerously-skip-permissions.",
            CliKind::Codex => "Launches with --dangerously-bypass-approvals-and-sandbox.",
            CliKind::Antigravity => "Launches with --dangerously-skip-permissions.",
            CliKind::Pi => "Launches with --approve (trusts project tools without prompts).",
            CliKind::Command => "Runs command directly.",
        }
    }

    fn submit(&mut self, cx: &mut Cx<Self>) {
        let tree_id = self.tree_id.read(cx).text().trim().to_owned();
        let handle = self.handle.read(cx).text().trim().to_owned();
        let cwd = self.cwd.read(cx).text().trim().to_owned();
        let model = self.resolved_model(cx);
        if tree_id.is_empty() || handle.is_empty() || cwd.is_empty() {
            self.error = Some("Tree ID, Lead Handle, and Working Directory are required.".into());
            cx.invalidate();
            return;
        }

        let cli = self.selected_cli();
        let effort = EFFORTS.get(self.effort_idx).map(|(e, _)| *e);
        let mut manifest = AgentManifest::minimal(&tree_id, &handle, cli, &cwd);
        manifest.role = Some("lead".into());
        manifest.model = model;
        manifest.effort = effort;
        manifest.policy.full_permissions = self.full_permissions;
        manifest.policy.auto_approve = if self.full_permissions { false } else { self.auto_approve };
        manifest.policy.keep_going = self.keep_going;
        manifest.policy.allow_sudo = self.allow_sudo;

        self.busy = true;
        self.error = None;
        cx.invalidate();

        if let Some(conn) = self.conn.clone() {
            let messenger = cx.messenger();
            olo_kit::app_kit::pool::run(move || {
                let res = match conn.call(Request::AgentUpsert { manifest, start_now: true }) {
                    Ok(ResponseData::Agent(view)) => Ok(Box::new(view)),
                    Ok(_) => Err("Unexpected reply launching lead agent.".into()),
                    Err(e) => Err(e),
                };
                messenger.send(LaunchLeadMsg::Launched(res));
            })
            .detach();
        } else {
            let now = olo_factory_proto::now_ms();
            let view = AgentView {
                agent_id: format!("ag-{}", &olo_factory_proto::new_id()[..8]),
                handle: manifest.handle,
                tree_id: manifest.tree_id,
                parent_handle: None,
                role: Some("lead".into()),
                tags: vec!["lead".into()],
                cli,
                model: manifest.model,
                effort,
                cwd: manifest.cwd,
                provider_account: None,
                state: olo_factory_proto::AgentState::Working,
                wait_state: olo_factory_proto::WaitState::Working,
                status_note: Some("Launched from dialog".into()),
                lineage: Default::default(),
                usage: Default::default(),
                resources: Default::default(),
                lane: Default::default(),
                owner_label: Some("ben".into()),
                has_pty: true,
                pty_id: Some("pty-lead".into()),
                pid: Some(41200),
                screen_id: None,
                last_message: None,
                pinned_inbox_count: 0,
                auto_approve: self.auto_approve,
                keep_going: self.keep_going,
                full_permissions: self.full_permissions,
                allow_sudo: self.allow_sudo,
                updated_at: now,
            };
            self.message(LaunchLeadMsg::Launched(Ok(Box::new(view))), cx);
        }
    }
}

impl View for LaunchLeadDialog {
    type Message = LaunchLeadMsg;

    fn message(&mut self, msg: LaunchLeadMsg, cx: &mut Cx<Self>) {
        match msg {
            LaunchLeadMsg::SelectCli(i) => {
                self.cli_idx = i;
                self.model_idx = 0;
                cx.invalidate();
            }
            LaunchLeadMsg::SelectEffort(i) => {
                self.effort_idx = i;
                cx.invalidate();
            }
            LaunchLeadMsg::SelectModelPreset(i) => {
                self.model_idx = i;
                cx.invalidate();
            }
            LaunchLeadMsg::CycleCommonCwd => {
                let cur = self.cwd.read(cx).text().trim().to_owned();
                let next = if cur.ends_with("/shiftup") { "/home/olo-agent-factory/src/olo" } else { "/home/olo-agent-factory/src/shiftup" };
                self.cwd.update(cx, |f, cx| f.set_text(next, cx));
                cx.invalidate();
            }
            LaunchLeadMsg::ToggleFullPermissions(v) => {
                self.full_permissions = v;
                cx.invalidate();
            }
            LaunchLeadMsg::ToggleAutoApprove(v) => {
                self.auto_approve = v;
                cx.invalidate();
            }
            LaunchLeadMsg::ToggleKeepGoing(v) => {
                self.keep_going = v;
                cx.invalidate();
            }
            LaunchLeadMsg::ToggleAllowSudo(v) => {
                self.allow_sudo = v;
                cx.invalidate();
            }
            LaunchLeadMsg::Launch => self.submit(cx),
            LaunchLeadMsg::Launched(Ok(view)) => {
                self.busy = false;
                (self.on_launched)(*view);
                cx.close_window();
            }
            LaunchLeadMsg::Launched(Err(e)) => {
                self.busy = false;
                self.error = Some(e);
                cx.invalidate();
            }
            LaunchLeadMsg::Changed => {
                if self.error.is_some() {
                    self.error = None;
                    cx.invalidate();
                }
            }
            LaunchLeadMsg::Cancel => cx.close_window(),
        }
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let p = theme::palette();
        let div_x = divider_for(&["Tree ID:", "Lead Handle:", "Working Dir:", "Harness:", "Model:"]);
        let cli = self.selected_cli();
        let cli_opts: Vec<SharedString> = HARNESSES.iter().map(|(_, lbl)| SharedString::from(*lbl)).collect();
        let eff_opts: Vec<SharedString> = EFFORTS.iter().map(|(_, lbl)| SharedString::from(*lbl)).collect();
        let model_opts: Vec<SharedString> = model_presets(cli).iter().map(|(lbl, _)| SharedString::from(*lbl)).collect();

        // Box interior width at 560px dialog = 560 - 2*WINDOW_INSET(12) - 2*BBox_pad(12) = 512px.
        let inner_w = (f32::from(cx.viewport_size().width) - 2.0 * m::WINDOW_INSET - 24.0).max(400.0);
        let harness_w = (div_x + 216.0).min(inner_w - 150.0);
        let effort_w = (inner_w - harness_w - m::SPACING).max(120.0);

        let cwd_row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(m::TIGHT))
            .w_full()
            .child(div().flex_1().min_w_0().child(TextControl::new(cx, &self.cwd).label("Working Dir:").divider(div_x)))
            .child(Button::new("Choose…").height(m::CONTROL_HEIGHT).on_click(cx.msg(LaunchLeadMsg::CycleCommonCwd)));

        let mut agent_box = BBox::new("Lead Agent Configuration")
            .child(TextControl::new(cx, &self.tree_id).label("Tree ID:").divider(div_x))
            .child(TextControl::new(cx, &self.handle).label("Lead Handle:").divider(div_x))
            .child(cwd_row)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(m::SPACING))
                    .w_full()
                    .child(MenuField::new("lead-cli", cli_opts, self.cli_idx).label("Harness:").divider(div_x).width(harness_w).on_change(cx.msg_with(|i: &usize| LaunchLeadMsg::SelectCli(*i))))
                    .child(MenuField::new("lead-effort", eff_opts, self.effort_idx).label("Effort:").width(effort_w).on_change(cx.msg_with(|i: &usize| LaunchLeadMsg::SelectEffort(*i)))),
            )
            .child(MenuField::new("lead-model", model_opts, self.model_idx).label("Model:").divider(div_x).width(inner_w).on_change(cx.msg_with(|i: &usize| LaunchLeadMsg::SelectModelPreset(*i))));
        if self.is_custom_model() {
            agent_box = agent_box.child(TextControl::new(cx, &self.model).label("").divider(div_x));
        }

        let flag_note = if self.full_permissions {
            StringView::new(Self::full_perm_flag_desc(cli)).size(style::SMALL_SIZE).color(style::c(olo_theme::readable(AMBER_WARN, p.panel_background, 4.5))).wrap(true)
        } else {
            StringView::new(Self::full_perm_flag_desc(cli)).size(style::SMALL_SIZE).dim(true).wrap(true)
        };

        let perms_box = BBox::new("Permissions & Autonomous Assist")
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .w_full()
                    .child(
                        CheckBox::new("Full Permissions — skip all approval prompts", self.full_permissions)
                            .height(m::CONTROL_HEIGHT)
                            .on_toggle(cx.msg_with(|v: &bool| LaunchLeadMsg::ToggleFullPermissions(*v))),
                    )
                    .child(div().pl(px(m::MARK_SIZE + m::MARK_GAP)).child(flag_note)),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(m::SECTION))
                    .w_full()
                    .pt(px(2.0))
                    .child(
                        CheckBox::new("Auto Approve", !self.full_permissions && self.auto_approve)
                            .height(m::CONTROL_HEIGHT)
                            .enabled(!self.full_permissions)
                            .tip(if self.full_permissions { "Disabled while Full Permissions is enabled." } else { "Automatically approve safe-once prompts after a brief grace window." })
                            .on_toggle(cx.msg_with(|v: &bool| LaunchLeadMsg::ToggleAutoApprove(*v))),
                    )
                    .child(CheckBox::new("Keep It Going", self.keep_going).height(m::CONTROL_HEIGHT).on_toggle(cx.msg_with(|v: &bool| LaunchLeadMsg::ToggleKeepGoing(*v))))
                    .child(CheckBox::new("Allow Host Sudo", self.allow_sudo).height(m::CONTROL_HEIGHT).on_toggle(cx.msg_with(|v: &bool| LaunchLeadMsg::ToggleAllowSudo(*v)))),
            );

        let mut col = div().w_full().flex().flex_col().gap(px(m::SECTION)).p(px(m::WINDOW_INSET)).child(agent_box).child(perms_box);

        if let Some(err) = &self.error {
            col = col.child(inline_error(err.clone()));
        }

        let buttons = button_row()
            .child(Button::new("Cancel").on_click(cx.msg(LaunchLeadMsg::Cancel)))
            .child(Button::new(if self.busy { "Launching…" } else { "Launch Lead Agent" }).default(true).enabled(!self.busy).on_click(cx.msg(LaunchLeadMsg::Launch)));

        crate::dialog_csd_wrap("Launch Lead Agent", "launch-lead-border", col.child(buttons).into_element(), cx)
    }
}
