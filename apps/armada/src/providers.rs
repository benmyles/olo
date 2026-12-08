//! The Providers tab: how each agent program on the host signs in, and the host's Token
//! Pool.
//!
//! - **Agent Programs** is a table of the four harnesses (Claude Code, Codex,
//!   Antigravity, Pi): whether the program is on the host, what it signs in with (the
//!   Token Pool, for the two the pool serves, or its own sign-in), as whom, and how that
//!   stands. The row selected has its controls under the table, the same for every
//!   program: what it signs in with, and Sign In… for its own; and, a row under them, how
//!   Olo's skills stand where it reads them, with Install Skills (ARMADA-HOST-1 A: the
//!   daemon puts them at each agent's start; a Skills column where the table is wide).
//! - **Token Pool** is the host's own pool (Olo's `olo-pool-host`, the one Olo Rex
//!   Client puts on its hosts): how it stands, the one button that mends it (Install,
//!   Update, Start), its accounts as it says them, and Manage Token Pool…, which opens
//!   the Token Pool app's own window of that host (`olo_pool_ui::remote`: accounts
//!   added by signing in, Sync from Desktop…, Activity, Service).
//!
//! Nothing here is kept by Armada: the daemon says what the programs' sign-ins and the
//! pool say (`armada-core`'s `agy_auth` and `pool`), and the pool's program is asked how
//! it is installed over the connection's shell ([`crate::transport::HostShell`]).

use olo_pool_ui::remote::{self, PoolStands};

use super::*;

/// The four harnesses, in the order the table shows them.
pub(crate) const PROGRAMS: [CliKind; 4] = [CliKind::Claude, CliKind::Codex, CliKind::Antigravity, CliKind::Pi];

/// The width of the programs' box from which its table is wide (every column but the
/// skills', and the reasons beside the controls).
const WIDE: f32 = 620.0;

/// How the host's pool stands, for the tab: what its program said when asked, and what
/// is being done to it.
#[derive(Default)]
pub(crate) struct PoolPane {
    /// What the probe said (none: not asked yet, or being asked).
    pub stands: Option<Result<PoolStands, String>>,
    /// "Installing…", while it is.
    pub doing: Option<String>,
    /// What the last install said, when it failed.
    pub failed: Option<String>,
}

/// Olo's skills being put in for a program, or what stopped that: of the host connected to,
/// made anew at each connection, as the pool's pane is.
#[derive(Default)]
pub(crate) struct SkillsPane {
    /// The host asked, and the program whose Install Skills it is answering.
    pub doing: Option<(String, CliKind)>,
    /// The program whose skills couldn't be installed, and why, in words.
    pub failed: Option<(CliKind, String)>,
}

/// How a program's skills stand, in its row's Skills column (nothing where its daemon doesn't
/// say, or says what this build doesn't know).
fn skills_said(stand: Option<SkillsStand>) -> &'static str {
    match stand {
        Some(SkillsStand::Current) => "Up to date",
        Some(SkillsStand::Older) => "Out of date",
        Some(SkillsStand::NotInstalled) => "Not installed",
        Some(SkillsStand::Own) => "Your own",
        Some(SkillsStand::Unknown) | None => "",
    }
}

/// Why Install Skills failed, ended as the tab's other sentences are: a daemon's reason, as
/// an error's, has no stop of its own. (A daemon older than skills is never asked: it says
/// no stand, and the button stays off.)
fn skills_refusal(why: String) -> String {
    if why.trim_end().ends_with(['.', '…', '!', '?']) {
        why
    } else {
        format!("{}.", why.trim_end())
    }
}

/// Whether this computer's pool is the Token Pool app's (an Olo desktop): then a host
/// that is this computer has that pool, managed in that app.
fn desktop_pool() -> bool {
    olo_xdg::find_program("olo-pool").is_some()
}

impl ArmadaApp {
    fn active_host(&self) -> Option<&HostEntry> {
        self.config.active_host_id.as_deref().and_then(|id| self.config.hosts.iter().find(|h| h.id == id))
    }

    /// The host's pool is this computer's own Token Pool app's.
    /// The pool's button, as the tab names it (and the faults' sentences, which name it).
    pub(crate) fn pool_button(&self) -> &'static str {
        if self.pool_is_the_desktops() { "Open Token Pool" } else { "Manage Token Pool…" }
    }

    fn pool_is_the_desktops(&self) -> bool {
        self.active_host().is_some_and(HostEntry::is_local) && desktop_pool()
    }

    /// The pool's program on the host asked how it stands (nothing where the pool is the
    /// desktop app's, or no host is connected).
    pub(crate) fn probe_pool(&mut self, cx: &mut Cx<Self>) {
        let (Some(conn), Some(host_id)) = (self.conn.clone(), self.connected_host_id.clone()) else { return };
        if self.pool_is_the_desktops() {
            return;
        }
        let (shell, messenger) = (conn.shell(), cx.messenger());
        crate::transport::shell_runtime().spawn(async move {
            let stood = remote::probe(&shell).await;
            messenger.send(Msg::PoolStood(host_id, stood));
        });
    }

    pub(crate) fn providers_message(&mut self, msg: ProvidersMsg, cx: &mut Cx<Self>) {
        match msg {
            ProvidersMsg::SelectProgram => cx.invalidate(),
            ProvidersMsg::Retry => {
                self.pool_pane.stands = None;
                self.probe_pool(cx);
                cx.invalidate();
            }
            ProvidersMsg::Install => {
                let (Some(conn), Some(host_id)) = (self.conn.clone(), self.connected_host_id.clone()) else { return };
                let installed = self.pool_pane.stands.as_ref().and_then(|s| s.as_ref().ok()).is_some_and(|s| s.installed);
                self.pool_pane.doing = Some(if installed { "Updating…".into() } else { "Installing…".into() });
                self.pool_pane.failed = None;
                let (shell, messenger) = (conn.shell(), cx.messenger());
                crate::transport::shell_runtime().spawn(async move {
                    let done = remote::install(&shell).await;
                    messenger.send(Msg::PoolInstalled(host_id, done));
                });
                cx.invalidate();
            }
            ProvidersMsg::InstallSkills(cli) => {
                let (Some(conn), Some(host_id)) = (self.conn.clone(), self.connected_host_id.clone()) else { return };
                self.skills_pane = SkillsPane { doing: Some((host_id.clone(), cli)), failed: None };
                cx.work(
                    move || {
                        let done = match conn.call_reply(Request::ProviderSkillsInstall { cli }) {
                            Ok(reply) if reply.ok => Ok(match reply.data {
                                Some(ResponseData::Providers(list)) => list,
                                _ => Vec::new(),
                            }),
                            Ok(reply) => Err(skills_refusal(reply.error.unwrap_or_else(|| "the daemon didn’t say why".into()))),
                            Err(trouble) => Err(skills_refusal(trouble)),
                        };
                        (host_id, cli, done)
                    },
                    |(host_id, cli, done)| Msg::SkillsInstalled(host_id, cli, done),
                );
                cx.invalidate();
            }
            ProvidersMsg::Manage => {
                if self.pool_is_the_desktops() {
                    // (This computer's own pool has its own app: brought forward.)
                    if let Some(app) = olo_xdg::find_program("olo-pool")
                        && let Err(e) = std::process::Command::new(app).stdin(std::process::Stdio::null()).spawn()
                    {
                        self.toast = Some((format!("Token Pool couldn’t be opened: {e}"), true));
                        cx.invalidate();
                    }
                    return;
                }
                let (Some(conn), Some(host_id)) = (self.conn.clone(), self.connected_host_id.clone()) else { return };
                let messenger = std::sync::Mutex::new(cx.messenger());
                let told = host_id.clone();
                remote::open(
                    conn.shell(),
                    &host_id,
                    self.active_host_label(),
                    std::sync::Arc::new(move |stood| {
                        messenger.lock().unwrap_or_else(|e| e.into_inner()).send(Msg::PoolStood(told.clone(), stood));
                    }),
                    |task| {
                        crate::transport::shell_runtime().spawn(task);
                    },
                );
            }
        }
    }

    /// The pool's program said how it stands (`host_id`: of which host; another's, asked
    /// before the host was changed, is nothing).
    pub(crate) fn pool_stood(&mut self, host_id: String, stood: Result<PoolStands, String>, cx: &mut Cx<Self>) {
        if self.connected_host_id.as_deref() != Some(host_id.as_str()) {
            return;
        }
        let changed = self.pool_pane.stands.as_ref() != Some(&stood);
        self.pool_pane.stands = Some(stood);
        // (What the daemon says of the pool is asked again where it changed: accounts
        // added in the pool's own window, the pool installed or turned off.)
        if changed {
            self.refresh_live(cx);
        }
        cx.invalidate();
    }

    pub(crate) fn pool_installed(&mut self, host_id: String, done: Result<(), String>, cx: &mut Cx<Self>) {
        if self.connected_host_id.as_deref() != Some(host_id.as_str()) {
            return;
        }
        self.pool_pane.doing = None;
        self.pool_pane.failed = done.err();
        self.pool_pane.stands = None;
        self.probe_pool(cx);
        cx.invalidate();
    }

    /// Install Skills answered by host `host_id`: its button free again where that host asked
    /// it; and, where that is the host connected to, the programs as they now stand, or why
    /// not. (Another's, asked before the host was changed, says nothing of this one's.)
    pub(crate) fn skills_installed(&mut self, host_id: String, cli: CliKind, done: Result<Vec<ProviderConfigInfo>, String>, cx: &mut Cx<Self>) {
        if self.skills_pane.doing.as_ref().is_some_and(|(asked, _)| *asked == host_id) {
            self.skills_pane.doing = None;
        }
        if self.connected_host_id.as_deref() == Some(host_id.as_str()) {
            match done {
                Ok(list) if !list.is_empty() => self.providers = list,
                Ok(_) => {}
                Err(why) => self.skills_pane.failed = Some((cli, why)),
            }
        }
        cx.invalidate();
    }

    /// What the skills' row says of program `cli`'s, beside its button: what Olo does with
    /// them, and how a person keeps their own. Nothing where the row above has said why
    /// nothing can be done (the program isn't on the host).
    fn skills_hint(&self, cli: CliKind) -> Option<String> {
        let p = self.program(cli)?;
        if !p.cli_available {
            return None;
        }
        let said = match p.skills {
            None => {
                return Some(olo_kit::tr!(
                    "This host’s Olo Agent Armada is older: update it with {} to install skills from here.",
                    olo_kit::words::menu_path(&["Armada", "Set Up This Host Again…"])
                ));
            }
            Some(SkillsStand::NotInstalled) => "Olo installs its skills for agents at each agent’s start, or now.",
            Some(SkillsStand::Older) => "Olo updates its skills for agents at each agent’s start, or now.",
            Some(SkillsStand::Current) => "Olo keeps its skills up to date at each agent’s start. To keep one as your own, delete the “Kept up to date by Olo” line in its SKILL.md.",
            Some(SkillsStand::Own) => "Your own skills are left alone. Delete them to have Olo’s at the next agent’s start.",
            Some(SkillsStand::Unknown) => return None,
        };
        Some(olo_kit::words::tr(said).to_owned())
    }

    fn program(&self, cli: CliKind) -> Option<&ProviderConfigInfo> {
        self.providers.iter().find(|p| p.cli == cli)
    }

    /// The pool's accounts that serve `cli`'s provider.
    fn pool_accounts_for(&self, cli: CliKind) -> usize {
        let provider = match cli {
            CliKind::Claude => "claude",
            CliKind::Codex => "codex",
            _ => return 0,
        };
        self.pool.accounts.iter().filter(|a| a.provider == provider).count()
    }

    /// What a program's row says: what it signs in with, as whom, and how that stands.
    fn program_row(&self, cli: CliKind) -> (String, String, StatusMark, String) {
        let Some(p) = self.program(cli) else { return ("—".into(), String::new(), StatusMark::Off, "Not asked yet".into()) };
        // (A fault is said on its row, as the tab's badge counts it: `badges`.)
        let at_fault = self.provider_faults().iter().any(|f| f.of == crate::badges::FaultOf::Program(cli));
        if !p.cli_available {
            let mark = if at_fault { StatusMark::Warning } else { StatusMark::Off };
            return ("—".into(), String::new(), mark, "Not installed".into());
        }
        if p.use_token_pool {
            let n = self.pool_accounts_for(cli);
            let accounts = match n {
                0 => "No account".into(),
                1 => "1 account".into(),
                n => format!("{n} accounts"),
            };
            return match (at_fault, n) {
                (true, 0) => ("Token Pool".into(), accounts, StatusMark::Warning, "Add an account to the pool".into()),
                (true, _) => ("Token Pool".into(), accounts, StatusMark::Warning, "Its accounts are paused".into()),
                _ => ("Token Pool".into(), accounts, StatusMark::Healthy, "Ready".into()),
            };
        }
        if cli == CliKind::Pi {
            // (Pi has no sign-in of its own: it uses the endpoints its settings name.)
            return ("Its endpoint settings".into(), String::new(), StatusMark::Healthy, "Ready".into());
        }
        match (p.direct_signed_in, &p.direct_email) {
            (true, Some(email)) => ("Its own sign-in".into(), email.clone(), StatusMark::Healthy, "Ready".into()),
            (true, None) => ("Its own sign-in".into(), "Signed in".into(), StatusMark::Healthy, "Ready".into()),
            // (Not signed in and run by no agent: so, plainly, and no fault.)
            (false, _) if at_fault => ("Its own sign-in".into(), "Not signed in".into(), StatusMark::Warning, "Sign in needed".into()),
            (false, _) => ("Its own sign-in".into(), String::new(), StatusMark::Off, "Not signed in".into()),
        }
    }

    fn selected_program(&self) -> Option<CliKind> {
        self.program_list.state().single().and_then(|row| PROGRAMS.get(row).copied())
    }

    /// How the pool stands, said in a line; whether that is a fault; and the button that
    /// mends it, if one does.
    fn pool_line(&self) -> (String, bool, Option<&'static str>) {
        if let Some(doing) = &self.pool_pane.doing {
            return (doing.clone(), false, None);
        }
        if let Some(why) = &self.pool_pane.failed {
            return (why.clone(), true, Some("Try Again"));
        }
        // (Its accounts are counted on its heading, and said under it where there are
        // none: said here too, "no accounts yet" stood three times in the tab.)
        let serving = if self.pool.listen_addr.is_empty() { String::new() } else { format!(" · serving on {}", self.pool.listen_addr) };
        if self.pool_is_the_desktops() {
            return (format!("This computer’s Token Pool{serving}"), false, None);
        }
        match &self.pool_pane.stands {
            None => ("Asking the host…".into(), false, None),
            Some(Err(why)) => (format!("The host couldn’t be asked: {why}"), true, Some("Try Again")),
            Some(Ok(s)) if !s.installed => ("Not installed. Agents on this host use each program’s own sign-in.".into(), false, remote::carried().then_some("Install")),
            Some(Ok(s)) if !s.speaks => ("From an older Olo. Update it to manage it here: its accounts stay, and nothing it’s answering is cut.".into(), false, remote::carried().then_some("Update")),
            Some(Ok(s)) if !s.running => ("Installed, but its service isn’t running.".into(), true, Some("Start")),
            Some(Ok(s)) if s.behind(remote::carried()) => (format!("Running{serving} · an update came with this Olo"), false, Some("Update")),
            Some(Ok(s)) if s.off => ("Turned off. Every program uses its own sign-in.".into(), false, None),
            Some(Ok(_)) => (format!("Running{serving}"), false, None),
        }
    }

    pub(crate) fn build_providers_tab(&mut self, cx: &mut Cx<Self>, avail_w: f32, avail_h: f32) -> Element {
        let p = theme::palette();
        // (`avail_w` is the tab view's own width less the window's insets; its panel's
        // inset is narrower than that by 16 points, measured.)
        let inner_w = avail_w - 16.0;
        // (The selected program's fault, and the selected account's, said on the tab with
        // what mends each, under its table: in the badge's tip alone, a person on a touch
        // screen or who never rests on a tab was told nothing, and the row said "Not
        // installed" and no more. Their room is the page's, counted before what fits is
        // chosen: in a quarter of the screen, two lines more ran the pool's well over the
        // foot.)
        let faults = self.provider_faults();
        let fault_said = |of: crate::badges::FaultOf| faults.iter().find(|f| f.of == of).map(|f| f.said.clone());
        let selected = self.selected_program();
        let program_fault = selected.and_then(|cli| fault_said(crate::badges::FaultOf::Program(cli)));
        let account = self.pool_account_list.state().single().and_then(|row| self.pool.accounts.get(row)).map(|a| a.id.clone());
        let account_fault = account.and_then(|id| fault_said(crate::badges::FaultOf::Account(id)));
        let skills_fault = selected.and_then(|cli| self.skills_pane.failed.as_ref().filter(|(of, _)| *of == cli)).map(|(_, why)| olo_kit::tr!("Its skills couldn’t be installed: {}", why));
        let fault_room = |said: &Option<String>| said.as_deref().map_or(0.0, |said| said_height(said, inner_w));
        // (And the pool's line where it stands over its buttons, a row of its own: a page
        // narrower than they and it, one box under the other. Not counted, the foot ran 7
        // points under the page in a quarter of the screen.)
        let (line, fault, mend) = self.pool_line();
        let line_room = if inner_w < 480.0 { said_height(&line, inner_w) } else { 0.0 };
        // (And the skills' row under the program's controls: its button, and beside it how
        // they stand and what Olo does with them, a paragraph where a language's sentence is
        // longer than the row; where the table can't be wide, the stand alone in its two
        // words, as no column says it there and the button's grey needs its reason. Counted
        // at the page's width, as the faults are: a line spare where the boxes go side by side.)
        let doing = self.skills_pane.doing.as_ref().map(|(_, cli)| *cli);
        let (stand, on_host) = selected.and_then(|cli| self.program(cli)).map_or((None, false), |c| (c.skills, c.cli_available));
        let skills_label = if doing.is_some() && doing == selected {
            "Installing…"
        } else if stand == Some(SkillsStand::Older) {
            "Update Skills"
        } else {
            "Install Skills"
        };
        let skills_said_w = |row_w: f32| row_w - olo_kit::widgets::button_width(skills_label, false) - m::SPACING;
        let skills_hint = selected.and_then(|cli| self.skills_hint(cli));
        let skills_short = Some(skills_said(stand)).filter(|said| on_host && !said.is_empty()).map(|said| olo_kit::tr!("Skills: {}", olo_kit::words::tr(said)));
        let skills_room = match &skills_hint {
            Some(hint) if inner_w >= WIDE => (said_height(hint, skills_said_w(inner_w)) - m::TIGHT).max(m::CONTROL_HEIGHT) + m::TIGHT,
            _ => m::CONTROL_HEIGHT + m::TIGHT,
        };
        let avail_h = avail_h - fault_room(&program_fault) - fault_room(&skills_fault) - fault_room(&account_fault) - line_room - skills_room;
        // (A tile too short for both tables keeps the programs': the pool has its own window.)
        let short = avail_h < 330.0;
        // (One too short for the two boxes one under the other has them side by side
        // where it is wide, and otherwise gives up the foot (Refresh is in the Armada
        // menu) and, a third of the screen high, the pool's box too: the programs are
        // what the tab is for, and the pool has its window, in the same menu.)
        let squat = avail_h < 300.0;
        let beside = squat && inner_w >= 760.0;
        let programs_only = avail_h < 200.0 && !beside;
        let pool_w = if beside { ((inner_w - GUTTER) * 0.4).floor() } else { inner_w };
        let programs_w = if beside { inner_w - GUTTER - pool_w } else { inner_w };
        // (What a table has across for its columns: the well's own edges, and its scroll
        // bar's place.)
        let in_box = 4.0 + olo_kit::widgets::SCROLL_BAR;
        let table_w = programs_w - in_box;
        let pool_table_w = pool_w - in_box;
        let wide = programs_w >= WIDE;

        // ---- Agent Programs ----
        // (Skills, the column given up first, whole, as the table narrows: the row's own line
        // under the controls says them for the program selected.)
        let cols: Vec<Column> = if table_w >= 680.0 {
            vec![
                Column::new("Program", 140.0),
                Column::new("Signs In With", 150.0),
                Column::new("Account", (table_w - 580.0).max(90.0)),
                Column::new("Skills", 110.0),
                Column::new("Status", 180.0),
            ]
        } else if table_w >= 560.0 {
            vec![Column::new("Program", 140.0), Column::new("Signs In With", 150.0), Column::new("Account", (table_w - 470.0).max(90.0)), Column::new("Status", 180.0)]
        } else if table_w >= 400.0 {
            vec![Column::new("Program", 130.0), Column::new("Signs In With", 130.0), Column::new("Status", (table_w - 260.0).max(120.0))]
        } else {
            vec![Column::new("Program", 120.0), Column::new("Status", (table_w - 120.0).max(120.0))]
        };
        let n_cols = cols.len();
        let programs = ColumnListView::new(cx, "armada-programs", &self.program_list, cols, PROGRAMS.len(), move |this: &Self, cell: &mut Cell, g: &mut Painter| {
            let Some(&cli) = PROGRAMS.get(cell.row) else { return };
            let p = theme::palette();
            let (with, account, mark, status) = this.program_row(cli);
            let quiet = if cell.selected { cell.text_color } else { style::secondary_text(&p) };
            let status_col = n_cols - 1;
            match cell.column {
                0 => cell.text(g, this.program(cli).map_or_else(|| cli.display_name().to_owned(), |p| p.display_name.clone())),
                c if c == status_col => {
                    let row_bg = if cell.selected { p.list_selected_background } else { p.document_background };
                    let dot_x = cell.bounds.left() + px(m::CELL_INSET + 4.0);
                    paint_status_mark(g, point(dot_x, cell.bounds.center().y), 7.5, mark, row_bg);
                    let ink = if mark == StatusMark::Warning {
                        warning_ink_on(row_bg, &p)
                    } else if mark == StatusMark::Off {
                        quiet
                    } else {
                        cell.text_color
                    };
                    let left = dot_x + px(8.0);
                    style::label_fit(
                        g,
                        left,
                        cell.bounds.center().y,
                        style::Align::Left,
                        status.clone(),
                        style::PLAIN_SIZE,
                        style::ui_font(FontWeight::NORMAL),
                        ink,
                        (cell.bounds.right() - left - px(4.0)).max(px(0.0)),
                    );
                    cell.say(status);
                }
                1 => cell.text_with(g, with, style::ui_font(FontWeight::NORMAL), cell.text_color),
                2 => cell.text_with(g, account, style::ui_font(FontWeight::NORMAL), quiet),
                // (A program not on the host has no skills to speak of, as it signs in with
                // nothing: its folder's stand is the others' that read it.)
                3 => match this.program(cli) {
                    Some(p) if !p.cli_available => cell.text_with(g, "—", style::ui_font(FontWeight::NORMAL), quiet),
                    p => cell.text_with(g, olo_kit::words::tr(skills_said(p.and_then(|p| p.skills))), style::ui_font(FontWeight::NORMAL), quiet),
                },
                _ => {}
            }
        })
        .on_select(cx.msg(Msg::Providers(ProvidersMsg::SelectProgram)))
        .on_open(cx.msg_with(|row: &usize| PROGRAMS.get(*row).map_or(Msg::Providers(ProvidersMsg::SelectProgram), |cli| Msg::OpenProviderLoginDialog(*cli))));

        // (The selected program's controls: the same two for every program.)
        let chosen = selected.and_then(|cli| self.program(cli).cloned());
        let pool_serves = self.pool.running && !self.pool.accounts.is_empty();
        let can_choose = chosen.as_ref().is_some_and(|c| c.cli_available && c.supports_pool);
        let can_sign_in = chosen.as_ref().is_some_and(|c| c.cli_available && matches!(c.cli, CliKind::Claude | CliKind::Codex | CliKind::Antigravity));
        let with_idx = usize::from(!chosen.as_ref().is_some_and(|c| c.use_token_pool));
        let with_label = chosen.as_ref().map_or_else(|| "Signs in with:".to_owned(), |c| format!("{} signs in with:", c.display_name));
        let mut with_field = MenuField::new("armada-program-signs-in-with", vec![SharedString::from("Token Pool"), SharedString::from("Its own sign-in")], with_idx).enabled(can_choose);
        // (Its words before it where there is room for them and its longest choice whole:
        // "Its own sign…" in a third of the screen's width. Named for agents either way.)
        with_field = if programs_w >= 400.0 { with_field.label(with_label) } else { with_field.name(with_label) };
        if let Some(cli) = selected {
            with_field = with_field.on_change(cx.msg_with(move |i: &usize| Msg::SetProviderPool(cli, *i == 0)));
        }
        let why_not: Option<&str> = match &chosen {
            None => Some("Select a program."),
            Some(c) if !c.cli_available => Some("Install the program on the host first."),
            Some(c) if !c.supports_pool && c.cli == CliKind::Pi => Some("Pi uses the endpoints its own settings name."),
            Some(c) if !c.supports_pool => Some("The Token Pool serves Claude Code and Codex."),
            Some(c) if !c.use_token_pool && !pool_serves => Some("The Token Pool has no account to serve it with yet."),
            _ => None,
        };
        // (Said once: the fault's sentence says what mends it.)
        let why_not = why_not.filter(|_| program_fault.is_none());
        let mut controls = div().flex().flex_row().items_center().gap(px(m::SPACING)).w_full().child(with_field);
        if wide && let Some(why) = why_not {
            controls = controls.child(div().flex_1().min_w_0().child(StringView::new(why).small(true).beside(style::PLAIN_SIZE).dim(true).cut_words(true).height(m::LABEL_ROW)));
        } else {
            controls = controls.child(div().flex_1());
        }
        // (Install Skills, under them in a row of its own with its words; where that row would
        // leave the programs' list less than its two rows, folded into this one beside Sign
        // In…, its words given way as the Skills column has. Its tip says how they stand and
        // what Olo does with them in every layout: where the row is folded or narrow, the grey
        // button's reason is said whole nowhere else.)
        let least_programs = m::CONTROL_HEIGHT + m::TIGHT + olo_kit::widgets::list_height(2, m::LIST_ROW, true) + m::TIGHT + 2.0 + m::CONTROL_HEIGHT;
        let fold = squat && (!beside || avail_h < least_programs);
        let can_install = doing.is_none() && on_host && matches!(stand, Some(SkillsStand::NotInstalled | SkillsStand::Older));
        let install_tip = [skills_short.clone(), skills_hint.clone()].into_iter().flatten().collect::<Vec<_>>().join("\n");
        let install = Button::new(skills_label).enabled(can_install);
        let install = match why_not {
            _ if !install_tip.is_empty() => install.tip(install_tip),
            Some(why) => install.tip(why),
            None => install,
        };
        let install = match selected {
            Some(cli) if can_install => install.on_click(cx.msg(Msg::Providers(ProvidersMsg::InstallSkills(cli)))),
            _ => install,
        };
        let skills_row = if fold {
            controls = controls.child(install);
            None
        } else {
            let row = div().flex().flex_row().items_center().gap(px(m::SPACING)).w_full();
            let said = match if wide { skills_hint } else { skills_short } {
                Some(line) if said_height(&line, skills_said_w(programs_w)) > style::SMALL_SIZE * style::LINE_HEIGHT + m::TIGHT + 1.0 => {
                    div().flex_1().min_w_0().child(StringView::new(line).small(true).dim(true).wrap(true))
                }
                Some(line) => div().flex_1().min_w_0().child(StringView::new(line).small(true).beside(style::PLAIN_SIZE).dim(true).cut_words(true).height(m::LABEL_ROW)),
                None => div().flex_1(),
            };
            Some(row.child(said).child(install))
        };
        let sign_in = Button::new("Sign In…").enabled(can_sign_in);
        controls = controls.child(match selected {
            Some(cli) => sign_in.on_click(cx.msg(Msg::OpenProviderLoginDialog(cli))),
            None => sign_in,
        });

        // (Its list is as tall as its programs; in a tile too short for that it has the
        // room there is, two rows at the least, and scrolls.)
        // (Each part under a heading as the window's other tabs have them, a bold name
        // with its count at the right over a well: group boxes here made three kinds of
        // heading in one window. The way back to the agents is in the first.)
        // (Its faults counted by kind, the words true of each: "1 needs sign-in" was said of
        // Pi, which has none, and wasn't installed.)
        let program_faults: Vec<crate::badges::Fault> = faults.iter().filter(|f| matches!(f.of, crate::badges::FaultOf::Program(_))).cloned().collect();
        let programs_said = crate::badges::faults_counted(&program_faults, true).unwrap_or_else(|| olo_kit::words::count(PROGRAMS.len() as u64, "1 program", "{n} programs"));
        let mut programs_head = div().flex().flex_row().items_center().gap(px(m::TIGHT)).w_full().flex_shrink_0();
        if self.back_in_page() {
            programs_head = programs_head.child(ArrowButton::back("Show Agents").on_click(cx.msg(Msg::ShowSidebar)));
        }
        programs_head = programs_head.child(div().flex_1().min_w_0().child(Self::table_heading("Agent Programs", programs_said)));
        let mut programs_box = div().flex().flex_col().gap(px(m::TIGHT)).w_full().min_w_0().child(programs_head);
        programs_box = if squat {
            programs_box.flex_1().min_h_0().child(div().flex_1().min_h(px(olo_kit::widgets::list_height(2, m::LIST_ROW, true))).w_full().child(programs))
        } else {
            programs_box.flex_shrink_0().child(div().h(px(olo_kit::widgets::list_height(PROGRAMS.len(), m::LIST_ROW, true))).w_full().flex_shrink_0().child(programs))
        };
        let mut programs_box = programs_box.child(div().w_full().pt(px(2.0)).flex_shrink_0().child(controls));
        if let Some(skills_row) = skills_row {
            programs_box = programs_box.child(div().w_full().flex_shrink_0().child(skills_row));
        }
        let warning_line = |said: String| StringView::new(said).small(true).color(warning_ink_on(p.panel_background, &p)).wrap(true);
        for said in [program_fault, skills_fault].into_iter().flatten() {
            programs_box = programs_box.child(div().w_full().flex_shrink_0().child(warning_line(said)));
        }

        // ---- Token Pool ----
        let line_view = if fault { StringView::new(line).small(true).color(style::c(olo_theme::readable(p.failure, p.panel_background, 4.5))) } else { StringView::new(line).small(true).dim(true) };
        // (How it stands, beside its buttons; over them where the box is too narrow for
        // both on a line: "Running · no…" was all that was left of it.)
        // (Not in a short tile where the boxes are one under the other: a line more of the
        // pool's would take the programs' list under its two rows.)
        let stacked = pool_w < 480.0 && (beside || !squat);
        let mut pool_head = div().flex().flex_row().items_center().gap(px(m::SPACING)).w_full();
        let mut pool_said: Option<StringView> = None;
        if stacked {
            pool_head = pool_head.justify_end();
            pool_said = Some(line_view.wrap(true));
        } else {
            pool_head = pool_head.child(div().flex_1().min_w_0().child(line_view.cut_words(true).beside(style::PLAIN_SIZE).height(m::LABEL_ROW)));
        }
        if let Some(label) = mend {
            pool_head = pool_head.child(Button::new(label).default(true).on_click(cx.msg(Msg::Providers(if label == "Try Again" && self.pool_pane.failed.is_none() {
                ProvidersMsg::Retry
            } else {
                ProvidersMsg::Install
            }))));
        }
        pool_head = pool_head.child(Button::new(self.pool_button()).enabled(self.conn.is_some() && self.pool_pane.doing.is_none()).on_click(cx.msg(Msg::Providers(ProvidersMsg::Manage))));

        let pool_title = if self.pool_is_the_desktops() { "Token Pool".to_owned() } else { format!("Token Pool on {}", self.active_host_label()) };
        let pool_count = olo_kit::words::count(self.pool.accounts.len() as u64, "1 account", "{n} accounts");
        let mut pool_box = div().flex().flex_col().gap(px(m::TIGHT)).w_full().min_w_0().child(Self::table_heading(&pool_title, pool_count)).children(pool_said).child(pool_head);
        if !short {
            let acc_cols: Vec<Column> = if wide {
                vec![
                    Column::new("Account", (pool_table_w - 480.0).max(130.0)),
                    Column::new("Provider", 80.0),
                    Column::new("Status", 110.0),
                    Column::new("Quota Left", 150.0),
                    Column::new("Req/hr", 60.0).right(),
                    Column::new("Today", 80.0).right(),
                ]
            } else {
                vec![Column::new("Account", (pool_table_w - 190.0).max(80.0)), Column::new("Status", 90.0), Column::new("Quota Left", 100.0)]
            };
            let accounts = ColumnListView::new(cx, "armada-pool-accounts", &self.pool_account_list, acc_cols, self.pool.accounts.len(), move |this: &Self, cell: &mut Cell, g: &mut Painter| {
                let Some(acc) = this.pool.accounts.get(cell.row) else { return };
                let p = theme::palette();
                let row_bg = if cell.selected { p.list_selected_background } else { p.document_background };
                let quiet = if cell.selected { cell.text_color } else { style::secondary_text(&p) };
                let (status_col, quota_col) = if wide { (2, 3) } else { (1, 2) };
                match cell.column {
                    0 => match &acc.email {
                        Some(email) if wide && email != &acc.label => cell.text(g, format!("{} · {email}", acc.label)),
                        _ => cell.text(g, acc.label.clone()),
                    },
                    c if c == status_col => {
                        let (mark, said) = match acc.status.as_str() {
                            "healthy" => (StatusMark::Healthy, "Ready"),
                            "paused" => (StatusMark::Off, "Paused"),
                            "limited" => (StatusMark::Warning, "Out of quota"),
                            "signed out" => (StatusMark::Error, "Signed out"),
                            _ => (StatusMark::Off, "—"),
                        };
                        let dot_x = cell.bounds.left() + px(m::CELL_INSET + 4.0);
                        paint_status_mark(g, point(dot_x, cell.bounds.center().y), 7.5, mark, row_bg);
                        let ink = match mark {
                            StatusMark::Warning => warning_ink_on(row_bg, &p),
                            StatusMark::Error if !cell.selected => style::c(olo_theme::readable(p.failure, row_bg, 4.5)),
                            StatusMark::Off => quiet,
                            _ => cell.text_color,
                        };
                        let left = dot_x + px(8.0);
                        style::label_fit(
                            g,
                            left,
                            cell.bounds.center().y,
                            style::Align::Left,
                            said,
                            style::PLAIN_SIZE,
                            style::ui_font(FontWeight::NORMAL),
                            ink,
                            (cell.bounds.right() - left - px(4.0)).max(px(0.0)),
                        );
                        cell.say(said);
                    }
                    c if c == quota_col => {
                        let Some(pct) = acc.quota_remaining_pct.map(|q| q.clamp(0.0, 100.0)) else {
                            cell.text_with(g, "—", style::ui_font(FontWeight::NORMAL), quiet);
                            return;
                        };
                        let low = pct <= 25.0;
                        let said = format!("{pct:.0}%");
                        let ink = if low { warning_ink_on(row_bg, &p) } else { cell.text_color };
                        let num_right = cell.bounds.right() - px(m::CELL_INSET);
                        let num = style::label(g, num_right, cell.bounds.center().y, style::Align::Right, said.clone(), style::PLAIN_SIZE, style::ui_font(FontWeight::NORMAL), ink);
                        let (bar_left, bar_right) = (cell.bounds.left() + px(m::CELL_INSET), num.left() - px(6.0));
                        if bar_right - bar_left > px(18.0) {
                            let bar = Bounds::from_corners(point(bar_left, cell.bounds.center().y - px(4.0)), point(bar_right, cell.bounds.center().y + px(4.0)));
                            level_bar(g, bar, pct / 100.0, Some(if low { style::c(AMBER_WARN) } else { style::neutral_bar(&p) }), &p);
                        }
                        cell.say(said);
                    }
                    1 => cell.text_with(g, acc.provider.clone(), style::ui_font(FontWeight::NORMAL), quiet),
                    4 => cell.text(g, acc.requests_hour.to_string()),
                    5 => cell.text(g, format_tokens(acc.tokens_today)),
                    _ => {}
                }
            })
            .empty_text(if !wide {
                "No accounts yet."
            } else if self.pool_is_the_desktops() {
                "No accounts in the pool. Open Token Pool to add one."
            } else {
                "No accounts in the pool. Choose Manage Token Pool… to sign in to one."
            });
            // (No accounts: said as the window's empty lists are, not as a grey line in
            // a table of nothing.)
            let listed: Element = if self.pool.accounts.is_empty() {
                armada_empty_well_for(
                    "token-pool",
                    "No Accounts in the Pool",
                    if self.pool_is_the_desktops() {
                        "Open Token Pool to sign in to a Claude or ChatGPT account. The programs set to use the pool share it."
                    } else {
                        "Choose Manage Token Pool… to sign in to a Claude or ChatGPT account. The programs set to use the pool share it."
                    },
                    avail_h - 250.0,
                )
            } else {
                accounts.into_element()
            };
            pool_box = pool_box.flex_1().min_h_0().child(div().flex_1().min_h(px(olo_kit::widgets::list_height(2, m::LIST_ROW, true))).w_full().flex().flex_col().child(listed));
            // (The selected account's fault, said under its table as a program's is.)
            if let Some(said) = account_fault {
                pool_box = pool_box.child(div().w_full().flex_shrink_0().child(warning_line(said)));
            }
        }

        let checked = (!self.last_updated.is_empty()).then(|| format!("Updated {}", self.last_updated));
        let mut footer = div().flex().flex_row().items_center().justify_end().gap(px(m::SPACING)).w_full().flex_shrink_0();
        if let Some(checked) = checked {
            footer = footer.child(StringView::new(checked).small(true).beside(style::PLAIN_SIZE).dim(true).height(m::LABEL_ROW));
        }
        footer = footer.child(Button::new("Refresh").on_click(cx.listener(|this, _, cx| {
            this.pool_pane.stands = None;
            this.probe_pool(cx);
            this.refresh_live(cx);
        })));

        if beside {
            // (Side by side: the programs and their controls; the pool's line and its
            // window's button, the foot under them.)
            let right = div().w(px(pool_w)).flex_shrink_0().h_full().flex().flex_col().gap(px(m::SPACING)).child(pool_box.flex_shrink_0()).child(div().flex_1().min_h_0()).child(footer);
            return div().flex().flex_row().gap(px(GUTTER)).size_full().child(div().flex_1().min_w_0().h_full().flex().flex_col().child(programs_box)).child(right).into_element();
        }
        let mut page = div().flex().flex_col().gap(px(if squat { m::SPACING } else { m::SECTION })).size_full();
        page = page.child(programs_box);
        if !programs_only {
            page = page.child(if short { pool_box.flex_shrink_0() } else { pool_box });
        }
        if !squat {
            page = page.child(footer);
        }
        page.into_element()
    }
}

/// How tall a fault's sentence is on the tab, `width` across: its lines as they wrap in
/// the small font, and the gap above it (its box's).
fn said_height(said: &str, width: f32) -> f32 {
    let mut wrapper = olo_kit::text_system().line_wrapper(style::ui_font(FontWeight::NORMAL), px(style::SMALL_SIZE));
    let lines = 1 + wrapper.wrap_line(&[olo_kit::LineFragment::text(said)], px(width.max(1.0))).count();
    (lines as f32 * style::SMALL_SIZE * style::LINE_HEIGHT).ceil() + m::TIGHT
}

/// What the Providers tab's own controls say.
#[derive(Clone)]
pub(crate) enum ProvidersMsg {
    SelectProgram,
    /// The pool's program put on the host (or put again: an update, a mending).
    Install,
    /// The host asked again how its pool stands.
    Retry,
    /// The pool's own window of the host opened.
    Manage,
    /// Olo's skills put where this program reads them on the host (Install Skills).
    InstallSkills(CliKind),
}
