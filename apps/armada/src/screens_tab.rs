//! The Agent Screens tab: the host's real screens (`screens_host.rs`), listed as the host
//! tells of them and shown by the pane Agent Screens and Olo Rex Client show a screen
//! with (`olo_screen_pane::ScreenPane`: live, with Take Control; its history; its stats).
//!
//! Where the host has no Olo for screens yet the tab says so and sets it up (the helper's
//! `screen install`: Olo's release under the account, some 600 MB to fetch), saying each
//! step as it goes; where the host lacks what a screen needs to draw, it says what, in
//! the helper's own words.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use olo_rex_link::screen_wire::{FollowEvent, HostScreen, HostScreenState, HostScreenStatus};
use olo_screen_pane::{PaneCapabilities, PasswordsMode, ScreenId, ScreenInfo, ScreenPane, ScreenState, StreamOpener as _, StreamScreenSource, Tab};

use olo_kit::Point;

use super::*;
use crate::screens_host::{ArmadaScreens, HelperSays};

/// Where the app stands with the helper on the host.
#[derive(Default)]
enum Helper {
    #[default]
    NotAsked,
    Putting,
    Ready(HelperSays),
    Failed(String),
}

/// Olo being put on the host for its screens: the step it is at, in words, how far along
/// that step is where the host says, and what went wrong on the way.
struct Install {
    doing: String,
    fraction: Option<f32>,
    /// What the host said last that is no step of its own (Chrome's fetch says its own).
    detail: String,
    errors: Vec<String>,
    stop: Arc<AtomicBool>,
    /// What moves the bar of a step whose end isn't known, and where it is.
    tick: Option<olo_kit::TimerId>,
    phase: f32,
}

impl Install {
    /// A line of the helper's `screen install`: a step and how far along it is
    /// (`{"doing": …, "fraction": …}`), something that failed (`{"error": …}`), the
    /// release put (`{"installed": …}`), the host's state at the end (not said: the
    /// host's telling says it), or a line of a program it runs.
    fn said(&mut self, line: &str) {
        let Ok(said) = serde_json::from_str::<serde_json::Value>(line) else {
            self.detail = line.chars().filter(|c| !c.is_control()).take(120).collect();
            return;
        };
        if let Some(doing) = said.get("doing").and_then(|v| v.as_str()) {
            let step = match doing {
                "downloading" => "Fetching Olo’s release",
                "unpacking" => "Unpacking it",
                "installing" => "Putting it under the account",
                "chrome" => "Fetching Chrome",
                "emoji font" => "Fetching a font with emoji",
                other => other,
            };
            if self.doing != step {
                self.detail.clear();
            }
            self.doing = step.to_owned();
            self.fraction = said.get("fraction").and_then(|v| v.as_f64()).map(|f| f as f32);
        } else if let Some(error) = said.get("error").and_then(|v| v.as_str()) {
            self.errors.push(error.to_owned());
        } else if let Some(version) = said.get("installed").and_then(|v| v.as_str()) {
            self.doing = format!("Olo {version} is on the host");
            self.fraction = Some(1.0);
            self.detail.clear();
        }
    }
}

pub struct ScreensPane {
    /// The host all of this is of (its id among the app's hosts).
    host: Option<String>,
    helper: Helper,
    opener: Option<Arc<ArmadaScreens>>,
    /// What the host says of its Olo for screens; none until it has said.
    status: Option<HostScreenStatus>,
    screens: Vec<HostScreen>,
    list: ListModel,
    pane: Option<Child<ScreenPane>>,
    /// The screen the pane shows: its name, and when it was started.
    shown: Option<(String, Option<u64>)>,
    install: Option<Install>,
    failed: Option<String>,
    /// What is being asked of the host just now ("Starting…").
    busy: Option<String>,
    /// A screen to select once the host has told of it (one chosen on the Fleet).
    want: Option<String>,
    /// The host's telling being followed, and which one it is (an earlier one's last
    /// words are not this one's).
    following: Option<Arc<crate::screens_host::Following>>,
    telling: u64,
}

impl Drop for ScreensPane {
    fn drop(&mut self) {
        if let Some(following) = &self.following {
            following.stop();
        }
    }
}

impl Default for ScreensPane {
    fn default() -> Self {
        ScreensPane {
            host: None,
            helper: Helper::NotAsked,
            opener: None,
            status: None,
            screens: Vec::new(),
            list: ListModel::new(false),
            pane: None,
            shown: None,
            install: None,
            failed: None,
            busy: None,
            want: None,
            following: None,
            telling: 0,
        }
    }
}

#[derive(Clone)]
pub enum ScreensMsg {
    /// The helper was put on the host (or not), and what it can do.
    HelperPut(String, Result<HelperSays, String>),
    Told(String, u64, Box<FollowEvent>),
    TellingEnded(String, u64),
    Selected,
    SetUp,
    SetUpSaid(String, String),
    SetUpEnded(String, Result<(), String>),
    SetUpTick,
    StopSetUp,
    TryAgain,
    New,
    /// A row's menu asked for: the row, and where.
    Context(usize, Point<Pixels>),
    /// The selected screen given to an agent, or to nobody.
    GiveTo(Option<String>),
    DeleteShown,
    Ran(String, Result<(), String>),
    NameTyped,
}

impl ScreensPane {
    /// The screen selected in the list, by name.
    pub fn selected_name(&self) -> Option<String> {
        let row = self.list.state().single()?;
        self.screens.get(row).map(|s| s.name.clone())
    }

    /// The host was connected to again: what was asked over the old connection is asked
    /// again over the new one (the helper, its telling, the pane's streams).
    pub fn reconnected(&mut self) {
        if let Some(following) = self.following.take() {
            following.stop();
        }
        self.telling += 1;
        self.helper = Helper::NotAsked;
        self.opener = None;
        self.shown = None;
        self.failed = None;
        self.busy = None;
    }

    /// The screen `name` is the one selected: now, or once the host has told of it.
    pub fn select_named(&mut self, name: &str) {
        match self.screens.iter().position(|s| s.name == name) {
            Some(row) => self.list.state_mut().select(row),
            None => self.want = Some(name.to_owned()),
        }
    }
}

impl ArmadaApp {
    /// The host's screens are asked for, once a host: the helper put there, then its
    /// telling followed. Called when the tab shows, and when a host is connected to.
    pub(crate) fn screens_begin(&mut self, cx: &mut Cx<Self>) {
        let (Some(conn), Some(host_id)) = (self.conn.clone(), self.connected_host_id.clone()) else { return };
        if self.screens_pane.host.as_deref() != Some(host_id.as_str()) {
            // (Another host's: its telling stopped, and a count no earlier telling had.)
            let telling = self.screens_pane.telling + 1;
            self.screens_pane = ScreensPane::default();
            self.screens_pane.host = Some(host_id.clone());
            self.screens_pane.telling = telling;
        }
        if !matches!(self.screens_pane.helper, Helper::NotAsked) {
            return;
        }
        self.screens_pane.helper = Helper::Putting;
        let shell = conn.shell();
        let opener = Arc::new(ArmadaScreens::new(shell.clone()));
        self.screens_pane.opener = Some(opener.clone());
        cx.work(
            move || {
                crate::screens_host::put_helper(&shell)?;
                crate::screens_host::protocol(&opener)
            },
            move |put| Msg::Screens(ScreensMsg::HelperPut(host_id.clone(), put)),
        );
    }

    /// The host's telling of its screens, followed on a thread of its own until it ends
    /// or is stopped (a telling before it is stopped first: one at a time).
    fn screens_follow(&mut self, cx: &mut Cx<Self>) {
        let (Some(conn), Some(host_id)) = (self.conn.clone(), self.screens_pane.host.clone()) else { return };
        if let Some(before) = self.screens_pane.following.take() {
            before.stop();
        }
        self.screens_pane.telling += 1;
        let telling = self.screens_pane.telling;
        let following = Arc::new(crate::screens_host::Following::default());
        self.screens_pane.following = Some(following.clone());
        let shell = conn.shell();
        let messenger = cx.messenger();
        let spawned = std::thread::Builder::new().name("armada-screens-follow".into()).spawn(move || {
            let tell = messenger.clone();
            let of = host_id.clone();
            crate::screens_host::follow(&shell, &following, move |event| {
                tell.send(Msg::Screens(ScreensMsg::Told(of.clone(), telling, Box::new(event))));
                true
            });
            let _ = messenger.send(Msg::Screens(ScreensMsg::TellingEnded(host_id, telling)));
        });
        if let Err(e) = spawned {
            self.screens_pane.following = None;
            self.screens_pane.helper = Helper::Failed(format!("No thread to follow the host’s screens: {e}"));
        }
    }

    fn screens_caps(&self) -> PaneCapabilities {
        let says = match &self.screens_pane.helper {
            Helper::Ready(says) => says.clone(),
            _ => HelperSays::default(),
        };
        let has = |names: &[&str]| says.capabilities.iter().any(|c| names.contains(&c.as_str()));
        let can_control = has(&["control-lock"]);
        PaneCapabilities {
            can_move_windows: false,
            can_airplay: false,
            can_control,
            control_disabled_reason: (!can_control).then(|| "Set up Agent Screens on this host again to take control.".into()),
            can_export_discontiguous: has(&["discontiguous_part", "discontiguous-part"]),
            explicit_control_ack: has(&["control-ack", "control_ack"]),
            warning_status: has(&["warning-status", "warning_status"]),
            history_frame_error: has(&["history-frame-error", "history_frame_error"]),
            history_snapshot_done: has(&["history-snapshot-done", "history_snapshot_done"]),
            stop_expected_started: has(&["stop-expected-started", "stop_expected_started"]),
            stop_expected: has(&["stop-expected", "stop_expected"]),
            clear_expected: has(&["clear-expected", "clear_expected"]),
            delete_expected: has(&["delete-expected", "delete_expected"]),
            host_disconnected: self.conn.is_none(),
            show_location: true,
            passwords: PasswordsMode::Unavailable("A host’s screens get their passwords from the tree’s vault: share one with the agent in the Vault tab.".into()),
        }
    }

    fn screen_info(&self, screen: &HostScreen) -> ScreenInfo {
        let host_id = self.screens_pane.host.clone().unwrap_or_default();
        ScreenInfo {
            id: ScreenId::host(host_id, self.active_host_label(), screen.name.clone()),
            title: screen.title.clone(),
            state: match screen.state {
                HostScreenState::Running => ScreenState::Running,
                HostScreenState::Stopped => ScreenState::Stopped,
                HostScreenState::Archived => ScreenState::Archived,
            },
            size: (screen.width > 0 && screen.height > 0).then_some((screen.width as i32, screen.height as i32)),
            scale: screen.scale,
            sound: screen.sound,
            started_ms: screen.started.map(|s| s.saturating_mul(1000)),
            last_used_ms: screen.last_used,
            disconnected_at_ms: None,
            actions: screen.actions,
            controlled: screen.controlled,
            capabilities: self.screens_caps(),
        }
    }

    /// The pane shows the screen selected: given its source when that is another screen
    /// (or the same started again), told what changed of it otherwise.
    fn screens_show_selected(&mut self, cx: &mut Cx<Self>) {
        let selected = self.screens_pane.selected_name().and_then(|name| self.screens_pane.screens.iter().find(|s| s.name == name).cloned());
        let Some(opener) = self.screens_pane.opener.clone() else { return };
        if self.screens_pane.pane.is_none() {
            let pane = cx.new_view(|cx| ScreenPane::new(Tab::Live, cx));
            self.screens_pane.pane = Some(pane);
        }
        let Some(pane) = &self.screens_pane.pane else { return };
        match selected {
            None => {
                if self.screens_pane.shown.take().is_some() {
                    pane.update(cx, |p, cx| p.set_source(None, cx));
                }
            }
            Some(screen) => {
                let info = self.screen_info(&screen);
                let key = (screen.name.clone(), screen.started);
                if self.screens_pane.shown.as_ref() != Some(&key) {
                    let source: Arc<dyn olo_screen_pane::ScreenSource> = Arc::new(StreamScreenSource::new(info, opener));
                    pane.update(cx, |p, cx| p.set_source(Some(source), cx));
                    self.screens_pane.shown = Some(key);
                } else {
                    pane.update(cx, |p, cx| p.update_info(info, cx));
                }
            }
        }
    }

    /// A command of the helper's on the host's screens (`start NAME`, `stop NAME`), on a
    /// worker; what it answered comes back as `Ran`.
    fn screens_run(&mut self, doing: &str, args: Vec<String>, cx: &mut Cx<Self>) {
        let Some(opener) = self.screens_pane.opener.clone() else { return };
        self.screens_pane.busy = Some(doing.to_owned());
        self.screens_pane.failed = None;
        let doing = doing.to_owned();
        cx.work(
            move || match opener.run_command(&args, Arc::new(AtomicBool::new(false))) {
                Ok(out) if out.success() => Ok(()),
                Ok(out) => Err(out.error_words()),
                Err(why) => Err(why),
            },
            move |ran| Msg::Screens(ScreensMsg::Ran(doing.clone(), ran)),
        );
        cx.invalidate();
    }

    /// A stopped screen and what it kept, to the Trash of the account on the host.
    pub(crate) fn screens_delete(&mut self, name: String, cx: &mut Cx<Self>) {
        self.screens_run("Deleting", vec!["delete".into(), name], cx);
    }

    pub(crate) fn screens_message(&mut self, msg: ScreensMsg, cx: &mut Cx<Self>) {
        let of_this_host = |pane: &ScreensPane, host: &str| pane.host.as_deref() == Some(host);
        match msg {
            ScreensMsg::HelperPut(host, put) => {
                if !of_this_host(&self.screens_pane, &host) {
                    return;
                }
                match put {
                    Ok(says) => {
                        self.screens_pane.helper = Helper::Ready(says);
                        self.screens_follow(cx);
                    }
                    Err(why) => self.screens_pane.helper = Helper::Failed(why),
                }
                cx.invalidate();
            }
            ScreensMsg::Told(host, telling, event) => {
                if !of_this_host(&self.screens_pane, &host) || telling != self.screens_pane.telling {
                    return;
                }
                let before = self.screens_pane.selected_name();
                let pane = &mut self.screens_pane;
                // (One asked for from elsewhere, if it is among them now.)
                let wanted = pane.want.clone();
                match *event {
                    FollowEvent::Snapshot { status, screens, .. } => {
                        pane.status = Some(status);
                        pane.screens = screens.into_iter().filter(|s| s.state != HostScreenState::Archived).collect();
                    }
                    FollowEvent::Screen { screen } => {
                        pane.screens.retain(|s| s.name != screen.name);
                        if screen.state != HostScreenState::Archived {
                            pane.screens.push(*screen);
                        }
                    }
                    FollowEvent::LastUsed { name, last_used, actions } => {
                        if let Some(screen) = pane.screens.iter_mut().find(|s| s.name == name) {
                            screen.last_used = Some(last_used);
                            if actions.is_some() {
                                screen.actions = actions;
                            }
                        }
                    }
                    FollowEvent::Gone { name } => pane.screens.retain(|s| s.name != name),
                    FollowEvent::Status { status } => pane.status = Some(status),
                }
                // (Running first, then by name in natural order, screen-2 before screen-10;
                // the selection stays on its screen.)
                pane.screens.sort_by(|a, b| (a.state != HostScreenState::Running).cmp(&(b.state != HostScreenState::Running)).then_with(|| olo_kit_base::files::natural_cmp(&a.name, &b.name)));
                let wanted_row = wanted.and_then(|name| pane.screens.iter().position(|s| s.name == name));
                if wanted_row.is_some() {
                    pane.want = None;
                }
                let row = wanted_row.or_else(|| before.and_then(|name| pane.screens.iter().position(|s| s.name == name))).or(if pane.screens.is_empty() { None } else { Some(0) });
                let mut state = pane.list.state_mut();
                match row {
                    Some(row) => state.select(row),
                    None => {
                        state.selected.clear();
                        state.anchor = None;
                        state.cursor = None;
                    }
                }
                drop(state);
                self.screens_show_selected(cx);
                cx.invalidate();
            }
            ScreensMsg::TellingEnded(host, telling) => {
                if telling != self.screens_pane.telling {
                    return;
                }
                // (The connection went, and it is asked again once the host is connected to
                // again; or the helper there ended, which is said, with Try Again: never
                // asked again by itself, which would be asking for as long as it fails.)
                if of_this_host(&self.screens_pane, &host) && matches!(self.screens_pane.helper, Helper::Ready(_)) {
                    self.screens_pane.helper = if self.conn.is_some() { Helper::Failed("The host stopped telling of its screens.".into()) } else { Helper::NotAsked };
                    cx.invalidate();
                }
            }
            ScreensMsg::Selected => {
                self.screens_show_selected(cx);
                cx.invalidate();
            }
            ScreensMsg::TryAgain => {
                self.screens_pane.reconnected();
                self.screens_begin(cx);
                cx.invalidate();
            }
            ScreensMsg::SetUp => {
                let (Some(conn), Some(host_id)) = (self.conn.clone(), self.screens_pane.host.clone()) else { return };
                if self.screens_pane.install.is_some() {
                    return;
                }
                let stop = Arc::new(AtomicBool::new(false));
                // (The bar of a step with no end known is moved four times a second, for as
                // long as the setting up goes on and no longer.)
                let tick = cx.every(std::time::Duration::from_millis(250), || Msg::Screens(ScreensMsg::SetUpTick));
                self.screens_pane.install =
                    Some(Install { doing: "Asking for Olo’s latest release".into(), fraction: None, detail: String::new(), errors: Vec::new(), stop: stop.clone(), tick: Some(tick), phase: 0.0 });
                self.screens_pane.failed = None;
                let shell = conn.shell();
                let messenger = cx.messenger();
                let spawned = std::thread::Builder::new().name("armada-screens-install".into()).spawn(move || {
                    let (say, of) = (messenger.clone(), host_id.clone());
                    let ended = crate::screens_host::run_saying(
                        &shell,
                        &["install"],
                        move |line| {
                            say.send(Msg::Screens(ScreensMsg::SetUpSaid(of.clone(), line.to_owned())));
                        },
                        &stop,
                    );
                    let _ = messenger.send(Msg::Screens(ScreensMsg::SetUpEnded(host_id, ended)));
                });
                if let Err(e) = spawned {
                    if let Some(tick) = self.screens_pane.install.take().and_then(|i| i.tick) {
                        cx.cancel(tick);
                    }
                    self.screens_pane.failed = Some(e.to_string());
                }
                cx.invalidate();
            }
            ScreensMsg::SetUpTick => {
                if let Some(install) = &mut self.screens_pane.install
                    && install.fraction.is_none()
                {
                    install.phase += 0.25;
                    cx.invalidate();
                }
            }
            ScreensMsg::SetUpSaid(host, line) => {
                if of_this_host(&self.screens_pane, &host)
                    && let Some(install) = &mut self.screens_pane.install
                {
                    install.said(&line);
                    cx.invalidate();
                }
            }
            ScreensMsg::SetUpEnded(host, ended) => {
                if of_this_host(&self.screens_pane, &host) {
                    let install = self.screens_pane.install.take();
                    if let Some(tick) = install.as_ref().and_then(|i| i.tick) {
                        cx.cancel(tick);
                    }
                    // (What went wrong, in the host's own words: each thing it said failed,
                    // else how the command ended.)
                    let errors = install.map(|i| i.errors).unwrap_or_default();
                    self.screens_pane.failed = match (ended, errors.is_empty()) {
                        (_, false) => Some(errors.join(" ")),
                        (Err(why), true) => Some(serde_json::from_str::<serde_json::Value>(&why).ok().and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_owned)).unwrap_or(why)),
                        (Ok(()), true) => None,
                    };
                    // (And the host is asked how it stands now: what it lacked may be there.)
                    if matches!(self.screens_pane.helper, Helper::Ready(_)) {
                        self.screens_follow(cx);
                    }
                    cx.invalidate();
                }
            }
            ScreensMsg::StopSetUp => {
                if let Some(install) = &self.screens_pane.install {
                    install.stop.store(true, Ordering::Release);
                }
            }
            ScreensMsg::NameTyped => cx.invalidate(),
            ScreensMsg::New => {
                let typed = self.screen_name_field.read(cx).text().trim().to_owned();
                // (A name the host's files take: letters, digits, '-' and '_'.)
                let name: String = typed.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c.to_ascii_lowercase() } else { '-' }).collect();
                if name.trim_matches('-').is_empty() {
                    return;
                }
                self.screen_name_field.update(cx, |f, cx| f.set_text("", cx));
                // (By the daemon, which keeps whose a screen is: this one nobody's, until
                // it is given to an agent from its row's menu. A session takes a few
                // seconds to come up: said while it does, and why not if it doesn't.)
                let Some(conn) = self.conn.clone() else { return };
                self.screens_pane.busy = Some("Starting".into());
                self.screens_pane.failed = None;
                self.screens_pane.want = Some(name.clone());
                let tree = self.active_tree.clone();
                let messenger = cx.messenger();
                cx.work(
                    move || {
                        conn.call(Request::ScreenCreate { name, width: 1280, height: 800, assign_agent: None, initial_command: None })?;
                        if let Ok(snap) = fetch_snapshot(&conn, tree) {
                            messenger.send(Msg::Refreshed(Ok(Box::new(snap))));
                        }
                        Ok(())
                    },
                    |ran| Msg::Screens(ScreensMsg::Ran("Starting".into(), ran)),
                );
                cx.invalidate();
            }
            ScreensMsg::Context(row, at) => {
                let Some(screen) = self.screens_pane.screens.get(row).cloned() else { return };
                self.screens_pane.list.state_mut().select(row);
                self.screens_show_selected(cx);
                let whose = self.screens.iter().find(|s| s.screen_id == screen.name).and_then(|s| s.assigned_agent.clone());
                let mut menu = Menu::new("Screen");
                for agent in self.agents.iter().filter(|a| a.role.as_deref() != Some("terminal")) {
                    let handle = agent.handle.clone();
                    menu = menu.item(format!("Give to {handle}"), format!("give:{handle}")).checked(whose.as_deref() == Some(handle.as_str()));
                }
                menu = menu.item("Nobody’s", "give-nobody").checked(whose.is_none()).separator().item("Delete Screen…", "delete").enabled(screen.state != HostScreenState::Running);
                let view = cx.view_ref();
                olo_kit::menu::context_menu(cx, menu, at, move |command, wcx| match command {
                    "delete" => view.send(wcx, Msg::Screens(ScreensMsg::DeleteShown)),
                    "give-nobody" => view.send(wcx, Msg::Screens(ScreensMsg::GiveTo(None))),
                    other => {
                        if let Some(handle) = other.strip_prefix("give:") {
                            view.send(wcx, Msg::Screens(ScreensMsg::GiveTo(Some(handle.to_owned()))));
                        }
                    }
                });
                cx.invalidate();
            }
            ScreensMsg::GiveTo(agent) => {
                let Some(name) = self.screens_pane.selected_name() else { return };
                let said = match &agent {
                    Some(agent) => format!("“{name}” is {agent}’s: what is shared with it from the vault can be typed into it."),
                    None => format!("“{name}” is nobody’s."),
                };
                self.run_daemon_action(Request::ScreenAssign { screen_id: name, agent_handle: agent }, said, cx);
            }
            ScreensMsg::DeleteShown => {
                if let Some(name) = self.screens_pane.selected_name() {
                    self.sheet = InlineSheet::None;
                    self.pending_confirm = Some(ConfirmAction::DeleteScreen { name });
                    cx.invalidate();
                }
            }
            ScreensMsg::Ran(doing, ran) => {
                self.screens_pane.busy = None;
                if let Err(why) = ran {
                    self.screens_pane.failed = Some(format!("{doing} the screen didn’t work: {}", why.trim()));
                }
                cx.invalidate();
            }
        }
    }

    pub(crate) fn build_screens_tab(&mut self, cx: &mut Cx<Self>, avail_w: f32, avail_h: f32) -> Element {
        self.screens_begin(cx);
        let host = self.active_host_label();
        let running = self.screens_pane.screens.iter().filter(|s| s.state == HostScreenState::Running).count();
        let mut head = div().flex().flex_row().items_center().gap(px(m::TIGHT)).w_full().flex_shrink_0();
        if self.back_in_page() {
            head = head.child(ArrowButton::back("Show Agent Tree").on_click(cx.msg(Msg::ShowSidebar)));
        }
        head = head.child(StringView::new(format!("Screens on {host}")).bold(true).cut(true).height(m::LABEL_ROW)).child(div().flex_1().min_w_0());
        // (Counted once the host can draw them: a host that isn't set up may still tell
        // of screens another Olo left, and "5 running" over "aren't set up" was both.)
        let ready = matches!(self.screens_pane.helper, Helper::Ready(_)) && self.screens_pane.status.as_ref().is_some_and(|s| s.installed.is_some() && s.not_set_up_reason.is_none());
        if ready && !self.screens_pane.screens.is_empty() {
            let count = format!("{running} running · {}", olo_kit::words::count(self.screens_pane.screens.len() as u64, "1 screen", "{n} screens"));
            head = head.child(div().flex_shrink_0().child(StringView::new(count).small(true).beside(style::PLAIN_SIZE).dim(true).height(m::LABEL_ROW)));
        }
        // (A third of the screen high: what stands in the screens' place has the page to
        // itself, the heading over it gone unless the way back is in it.)
        let squat = avail_h < 200.0;
        let headless = squat && !self.back_in_page();
        let page = move |head: Element, body: Element| {
            let mut page = div().size_full().flex().flex_col().gap(px(m::STACK));
            if !headless {
                page = page.child(head);
            }
            // (A column, so that a well in it fills it: one as tall as its own words had
            // its button on its foot's edge.)
            page.child(div().flex_1().min_h_0().w_full().flex().flex_col().child(body))
        };
        let compact = avail_h < 330.0;
        // (An alert in the page: a third of the way down it, or at its top in a squat one.)
        let placed = move |alert: Element, widest: f32| {
            let mut col = div().size_full().flex().flex_col().items_center();
            if !squat {
                col = col.child(div().flex_1());
            }
            col.child(div().w_full().max_w(px(if squat { 760.0 } else { widest })).child(alert)).child(div().flex_1()).child(div().flex_1()).into_element()
        };

        // Not there yet: the helper, or Olo itself.
        match &self.screens_pane.helper {
            Helper::NotAsked | Helper::Putting => {
                return page(head, armada_empty_well("agent-screens", "Looking at the Host’s Screens", "Olo’s helper for hosts is being put there, under the account the daemon runs as.", compact))
                    .into_element();
            }
            Helper::Failed(why) => {
                let alert = beos_alert_card(
                    "screens-helper-failed",
                    "stop",
                    theme::palette().failure,
                    format!("{host}’s Screens Can’t Be Reached"),
                    vec![StringView::new(why.clone()).small(true).dim(true).wrap(true).into_element()],
                    button_row().child(Button::new("Try Again").default(true).on_click(cx.msg(Msg::Screens(ScreensMsg::TryAgain)))).into_element(),
                );
                return page(head, placed(alert, 520.0)).into_element();
            }
            Helper::Ready(_) => {}
        }
        if self.screens_pane.status.is_none() {
            return page(head, armada_empty_well("agent-screens", "Looking at the Host’s Screens", "Asking the host what screens it has.", compact)).into_element();
        }
        if !ready {
            let status = self.screens_pane.status.clone().unwrap_or_default();
            let failed = self.screens_pane.failed.as_deref().map(failure_said);
            let failed_line = |why: &String| {
                StringView::new(why.clone()).small(true).wrap(true).color(style::c(olo_theme::readable(theme::palette().failure, theme::palette().panel_background, 4.5))).into_element()
            };
            // Being set up, or not yet: said in the screens' own place, as any empty
            // list of the window's is, with what mends it under the words. (They were
            // alerts in a frame of the selection's blue, a colour with another meaning.)
            if let Some(install) = self.screens_pane.install.as_ref() {
                let slate = crate::host_wizard::neutral_bar_color();
                let bar = match install.fraction {
                    Some(fraction) => olo_kit::widgets::StatusBar::new(fraction).trailing(format!("{:.0}%", fraction.clamp(0.0, 1.0) * 100.0)),
                    None => olo_kit::widgets::StatusBar::busy(install.phase),
                };
                let mut more: Vec<Element> = vec![div().w_full().child(bar.label(install.doing.clone()).color(slate)).into_element()];
                if !install.detail.is_empty() {
                    more.push(div().w_full().child(StringView::new(install.detail.clone()).small(true).dim(true).cut(true).height(m::LABEL_ROW)).into_element());
                }
                more.push(Button::new("Stop").on_click(cx.msg(Msg::Screens(ScreensMsg::StopSetUp))).into_element());
                let well = armada_empty_well_with(
                    "agent-screens",
                    &format!("Setting Up Agent Screens on {host}…"),
                    if squat {
                        "Olo is put under the account’s home on the host, and nowhere else."
                    } else {
                        "Olo is put under the account’s home on the host and nowhere else. About 600 MB is fetched: a few minutes."
                    },
                    compact,
                    420.0,
                    more,
                );
                return page(head, well).into_element();
            }
            let Some(version) = status.installed.clone() else {
                let mut more: Vec<Element> = Vec::new();
                if let Some(why) = &failed {
                    more.push(failed_line(why));
                }
                more.push(Button::new("Set Up Agent Screens").default(true).on_click(cx.msg(Msg::Screens(ScreensMsg::SetUp))).into_element());
                let well = armada_empty_well_with(
                    "agent-screens",
                    &format!("Agent Screens Aren’t Set Up on {host}"),
                    // (In fewer words where the page is a third of the screen high.)
                    if squat {
                        "A screen is an Olo desktop of an agent’s own on the host, with Chrome. Setting it up fetches Olo there (about 600 MB)."
                    } else {
                        "A screen is a whole Olo desktop of an agent’s own on the host, with Chrome ready: what it uses a browser or a graphical app on, and what you watch it do. Setting it up fetches Olo (about 600 MB) under the account the daemon runs as, and touches nothing else."
                    },
                    compact,
                    420.0,
                    more,
                );
                return page(head, well).into_element();
            };
            // Olo is there and the host can't draw with it: something is wrong, said as
            // an alert, with what mends it.
            // (The helper's own words of what is lacking, as a sentence.)
            let why = status.not_set_up_reason.clone().unwrap_or_default();
            let mut letters = why.chars();
            let why: String = letters.next().map(|first| first.to_uppercase().chain(letters).collect()).unwrap_or_default();
            let why = if why.ends_with('.') || why.is_empty() { why } else { format!("{why}.") };
            let mut body: Vec<Element> = vec![
                StringView::new(format!("Olo {version} is there. {}", failure_said(&why))).small(true).dim(true).wrap(true).into_element(),
                StringView::new("Setting the host up again installs what is missing (it asks for an administrator’s sign-in there). If you install it yourself, choose Check Again.")
                    .small(true)
                    .dim(true)
                    .wrap(true)
                    .into_element(),
            ];
            if let Some(why) = &failed {
                body.push(failed_line(why));
            }
            // (Check Again sets Olo up again: nothing is fetched that is there, Chrome is
            // tried again, and the host says how it stands.)
            let actions = button_row()
                .child(Button::new("Check Again").on_click(cx.msg(Msg::Screens(ScreensMsg::SetUp))))
                .child(Button::new("Set Up Host Again…").default(true).on_click(cx.msg(Msg::UpdateHost)));
            let alert = beos_alert_card("screens-not-set-up", "warning", AMBER_WARN, format!("{host} Can’t Draw a Screen Yet"), body, actions.into_element());
            return page(head, placed(alert, 560.0)).into_element();
        }

        // The screens, and the one selected.
        let side_by_side = avail_w >= 620.0;
        let list_w = if side_by_side { 216.0 } else { avail_w - 16.0 };
        let name_w = list_w - 4.0 - olo_kit::widgets::SCROLL_BAR;
        let cols = vec![Column::new("Screen", name_w)];
        let list = ColumnListView::new(cx, "armada-screens", &self.screens_pane.list, cols, self.screens_pane.screens.len(), move |this: &Self, cell: &mut Cell, g: &mut Painter| {
            let Some(screen) = this.screens_pane.screens.get(cell.row) else { return };
            let p = theme::palette();
            let row_bg = if cell.selected { p.list_selected_background } else { p.document_background };
            let quiet = if cell.selected { cell.text_color } else { style::secondary_text(&p) };
            let left = cell.bounds.left() + px(m::CELL_INSET);
            let line = cell.bounds.size.height / 2.0;
            let mark = if screen.state == HostScreenState::Running { StatusMark::Healthy } else { StatusMark::Off };
            paint_status_mark(g, point(left + px(4.0), cell.bounds.top() + line / 2.0 + px(2.0)), 7.5, mark, row_bg);
            let width = cell.bounds.size.width - px(2.0 * m::CELL_INSET + 14.0);
            let name = screen.title.clone().unwrap_or_else(|| screen.name.clone());
            style::label_fit(
                g,
                left + px(14.0),
                cell.bounds.top() + line / 2.0 + px(2.0),
                style::Align::Left,
                name.clone(),
                style::PLAIN_SIZE,
                style::ui_font(FontWeight::NORMAL),
                cell.text_color,
                width,
            );
            // (Under it: whose it is, and its size while it runs.)
            let whose = this.screens.iter().find(|s| s.screen_id == screen.name).and_then(|s| s.assigned_agent.clone());
            let mut under: Vec<String> = Vec::new();
            if let Some(agent) = whose {
                under.push(agent);
            }
            under.push(if screen.state == HostScreenState::Running { format!("{} × {}", screen.width, screen.height) } else { "stopped".to_owned() });
            if screen.controlled {
                under.push("you control it".into());
            }
            let under = under.join(" · ");
            style::label_fit(g, left + px(14.0), cell.bounds.top() + line * 1.5 - px(2.0), style::Align::Left, under.clone(), style::SMALL_SIZE, style::ui_font(FontWeight::NORMAL), quiet, width);
            cell.say(format!("{name} ({under})"));
        })
        .no_header()
        .row_height(2.0 * m::LIST_ROW - 4.0)
        .empty_text("No screens yet.")
        .on_select(cx.msg(Msg::Screens(ScreensMsg::Selected)))
        .on_context(cx.msg_with(|(row, at): &(usize, Point<Pixels>)| Msg::Screens(ScreensMsg::Context(*row, *at))));

        let selected = self.screens_pane.selected_name().and_then(|name| self.screens_pane.screens.iter().find(|s| s.name == name).cloned());
        let pane_w = if side_by_side { avail_w - 16.0 - list_w - GUTTER } else { avail_w - 16.0 };
        // (Under the heading and over the foot; in a squat tile it has the page, both gone.)
        let pane_h = if headless { (avail_h - 8.0).max(100.0) } else { (avail_h - m::LABEL_ROW - m::CONTROL_HEIGHT - 2.0 * m::STACK - 16.0).max(120.0) };
        let shown: Element = match (&self.screens_pane.pane, &selected) {
            (Some(pane), Some(_)) => {
                pane.update(cx, |p, cx| p.set_size(pane_w, pane_h, cx));
                pane.element()
            }
            _ => armada_empty_well(
                "agent-screens",
                "No Screen Selected",
                "An agent starts a screen when it needs a graphical app or a browser (olo-screen start), and it shows here. You can start one too, below.",
                compact,
            ),
        };
        // (A well fills what it is given where that is a column's share.)
        let filled = |inner: Element| div().flex().flex_col().size_full().child(div().flex_1().min_h_0().w_full().child(inner)).into_element();
        let body: Element = if self.screens_pane.screens.is_empty() {
            // No screens at all: one thing said, in the middle, not an empty list beside
            // an empty pane.
            filled(armada_empty_well(
                "agent-screens",
                "No Screens Yet",
                "An agent starts a screen when it needs a graphical app or a browser (olo-screen start), and you watch it here, live, and can take it over. Name one below to start it yourself.",
                compact,
            ))
        } else if side_by_side {
            div()
                .flex()
                .flex_row()
                .gap(px(GUTTER))
                .size_full()
                .child(div().w(px(list_w)).flex_shrink_0().h_full().child(list))
                .child(div().flex_1().min_w_0().h_full().child(filled(shown)))
                .into_element()
        } else if self.screens_pane.screens.len() <= 1 && selected.is_some() {
            shown
        } else {
            div()
                .flex()
                .flex_col()
                .gap(px(m::SPACING))
                .size_full()
                .child(div().w_full().h(px(olo_kit::widgets::list_height(2, 2.0 * m::LIST_ROW - 4.0, false))).flex_shrink_0().child(list))
                .child(div().flex_1().min_h_0().w_full().child(shown))
                .into_element()
        };

        // The footer: a screen started by name; a shared password typed into the selected
        // one; a stopped one deleted. (Starting, stopping, renaming and taking control of
        // the selected screen are the pane's own, in its header.)
        let typed = !self.screen_name_field.read(cx).text().trim().is_empty();
        let idle = self.screens_pane.busy.is_none() && self.conn.is_some();
        let is_running = selected.as_ref().is_some_and(|s| s.state == HostScreenState::Running);
        let kept = self.current_screen();
        let can_fill = is_running && kept.as_ref().is_some_and(|s| !self.vault_items_for_screen(s).is_empty());
        let confirming = matches!(self.pending_confirm, Some(ConfirmAction::DeleteScreen { .. }));
        let long = avail_w >= 600.0;
        let mut footer = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(m::TIGHT))
            .w_full()
            .flex_shrink_0()
            .child(div().w(px(if long { 170.0 } else { 104.0 })).flex_shrink_0().child(TextControl::new(cx, &self.screen_name_field)))
            .child(Button::new("New Screen").enabled(typed && idle).on_click(cx.msg(Msg::Screens(ScreensMsg::New))));
        // (Each button whole or not there: "Fill…" and "Delete…" had lost their nouns in
        // a narrow window. A screen is deleted from its row's menu too.)
        if avail_w >= 460.0 {
            let mut fill = Button::new("Fill Password…").enabled(can_fill && idle && self.sheet == InlineSheet::None).on_click(cx.msg(Msg::OpenSheet(InlineSheet::FillScreenVault)));
            if !can_fill && is_running {
                fill = fill.tip(match kept.as_ref().and_then(|s| s.assigned_agent.clone()) {
                    Some(agent) => format!("Nothing in the vault is shared with {agent}."),
                    None => "Give the screen to an agent first (its row’s menu): what is shared with that agent can be typed into it.".to_owned(),
                });
            }
            footer = footer.child(fill);
        }
        if avail_w >= 600.0 {
            footer = footer.child(Button::new("Delete Screen…").enabled(selected.is_some() && !is_running && idle && !confirming).on_click(cx.msg(Msg::Screens(ScreensMsg::DeleteShown))));
        }
        footer = footer.child(div().flex_1().min_w_0());
        let said = match (&self.screens_pane.busy, &self.screens_pane.failed) {
            (Some(doing), _) => Some((format!("{doing}…"), false)),
            (None, Some(why)) => Some((failure_said(why), true)),
            _ => None,
        };
        if let Some((said, failed)) = said {
            let p = theme::palette();
            let mut line = StringView::new(said).small(true).beside(style::PLAIN_SIZE).cut(true).height(m::LABEL_ROW);
            line = if failed { line.color(style::c(olo_theme::readable(p.failure, p.panel_background, 4.5))) } else { line.dim(true) };
            footer = footer.child(div().flex_shrink().min_w_0().child(line));
        }
        let mut page = page(head, body);
        if self.sheet == InlineSheet::FillScreenVault
            && let Some(screen) = &kept
        {
            let p = theme::palette();
            page = page.child(self.build_fill_screen_vault_sheet(cx, &p, screen));
        }
        if let Some(alert) = self.build_confirm_alert_for_tab(MainTab::Screens, cx) {
            page = page.child(alert);
        }
        // (The foot gives way in a squat tile, unless it has something to say: a screen
        // is started from a taller window, or by its agent.)
        if headless && self.screens_pane.busy.is_none() && self.screens_pane.failed.is_none() {
            return page.into_element();
        }
        page.child(footer).into_element()
    }
}

/// What the host's helper said went wrong, in a window's words: its marks for a
/// terminal taken out (backticks, a typewriter's apostrophe), and what it says of
/// Chrome said for someone who never ran its command ("Chrome wasn't put here
/// (olo-chrome --olo-install: exit status: 127); Olo is, and `olo screen install` again
/// tries Chrome again" stood in the window as it came).
fn failure_said(why: &str) -> String {
    let plain = why.replace('`', "").replace('\'', "’");
    if plain.contains("Chrome wasn’t put here") {
        let status = plain.split("exit status: ").nth(1).and_then(|rest| rest.split(|c: char| !c.is_ascii_digit()).next()).filter(|n| !n.is_empty());
        return match status {
            // (The loader's status: Olo's launcher for Chrome couldn't start there, for
            // want of a library. An older helper says it so.)
            Some("127") => "Chrome couldn’t be put on the host yet: its installer can’t start there until the host has the libraries Olo’s programs need. Check Again puts it.".to_owned(),
            Some(n) => format!("Chrome couldn’t be put on the host (its installer ended with status {n}). Screens work without it."),
            None if plain.contains("couldn’t start") => {
                "Chrome couldn’t be put on the host yet: its installer can’t start there until the host has the libraries Olo’s programs need. Check Again puts it.".to_owned()
            }
            None => "Chrome couldn’t be put on the host. Screens work without it.".to_owned(),
        };
    }
    plain
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The setting up is said from the lines the host's helper writes (`olo-rex-link
    /// screen install`, as `crates/rex-link/src/screens.rs` writes them): each step with
    /// how far along it is, what failed kept for the end, and the host's long last line
    /// (its whole state) not taken for a step. (The first cut read keys the helper never
    /// writes, and would have shown its JSON.)
    #[test]
    fn the_setting_up_is_said_from_what_the_helper_writes() {
        let mut install = Install { doing: String::new(), fraction: None, detail: String::new(), errors: Vec::new(), stop: Arc::new(AtomicBool::new(false)), tick: None, phase: 0.0 };
        install.said(r#"{"doing":"downloading","fraction":0.412}"#);
        assert_eq!((install.doing.as_str(), install.fraction), ("Fetching Olo’s release", Some(0.412)));
        install.said(r#"{"installed":"0.9.141","changed":212}"#);
        assert_eq!((install.doing.as_str(), install.fraction), ("Olo 0.9.141 is on the host", Some(1.0)));
        install.said(r#"{"doing":"chrome"}"#);
        assert_eq!((install.doing.as_str(), install.fraction), ("Fetching Chrome", None));
        install.said("Fetching google-chrome-stable_current_x86_64.rpm");
        assert_eq!(install.detail, "Fetching google-chrome-stable_current_x86_64.rpm");
        install.said(r#"{"error":"a font with emoji wasn't put here (timed out)"}"#);
        install.said(r#"{"installed":"0.9.141","prefix":"/home/a/.local/share/olo/desktop","missing":[],"older":{},"software_drawing":true,"running":[]}"#);
        assert_eq!(install.errors, ["a font with emoji wasn't put here (timed out)"]);
        assert_eq!(install.doing, "Olo 0.9.141 is on the host");
    }
}
