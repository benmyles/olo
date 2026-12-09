//! The Agent Screens tab: the host's real screens (`screens_host.rs`), listed as the host
//! tells of them and shown by the pane Agent Screens and Olo Rex Client show a screen
//! with (`olo_screen_pane::ScreenPane`: live, with Take Control; its history; its stats).
//!
//! Where the host has no Olo for screens yet the tab says so and sets it up (the helper's
//! `screen install`: Olo's release under the account, some 600 MB to fetch), saying each
//! step as it goes; where the host lacks what a screen needs to draw, it says what, in
//! the helper's own words.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use olo_rex_link::screen_wire::{FollowEvent, HostScreen, HostScreenState, HostScreenStatus};
use olo_screen_pane::{HostProtocolCache, PaneCapabilities, PasswordsMode, Remedy, ScreenId, ScreenInfo, ScreenPane, ScreenState, StreamOpener as _, StreamScreenSource, Tab};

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
                "downloading" => olo_kit::words::tr("Fetching Olo’s release"),
                "unpacking" => olo_kit::words::tr("Unpacking it"),
                "installing" => olo_kit::words::tr("Putting it under the account"),
                "chrome" => olo_kit::words::tr("Fetching Chrome"),
                "emoji font" => olo_kit::words::tr("Fetching a font with emoji"),
                // (A newer helper's own step, in its words.)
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
            self.doing = olo_kit::tr!("Olo {} is on the host", version);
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
    /// The account's screens, as the host tells of them.
    account: Vec<HostScreen>,
    /// Those and the agents' (each in its sandbox, as the daemon lists them), in the
    /// list's order: what the list shows.
    screens: Vec<HostScreen>,
    list: ListModel,
    pane: Option<Child<ScreenPane>>,
    /// The screen the pane shows: its name, and when it was started; and its source.
    shown: Option<(String, Option<u64>)>,
    shown_source: Option<Arc<StreamScreenSource>>,
    /// What the host's helper can do, one answer for all its screens (the account's and
    /// the agents'), renewed whenever that may have changed: the helper put, the set-up
    /// ended, Olo put there by anyone, the host connected to again; and asked again by a
    /// screen before an action is refused for want of it. (Each screen kept what the app
    /// knew as it was shown: one shown before the set-up was refused its Stop for good.)
    caps: Arc<HostProtocolCache>,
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
    /// Each agent's screens as the helper in its sandbox tells of them, through the
    /// daemon's relay (its last use, what was done on it, who has control, as the
    /// account's are told): followed while the daemon lists screens of that agent's run
    /// (the key), and what was told kept by each screen's `NAME@RUN`. Without it the
    /// pane took an agent's screen to have done nothing, and every Stop was refused.
    agent_follows: BTreeMap<String, Arc<crate::screens_host::Following>>,
    agent_told: BTreeMap<String, HostScreen>,
}

impl Drop for ScreensPane {
    fn drop(&mut self) {
        if let Some(following) = &self.following {
            following.stop();
        }
        for following in self.agent_follows.values() {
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
            account: Vec::new(),
            screens: Vec::new(),
            list: ListModel::new(false),
            pane: None,
            shown: None,
            shown_source: None,
            caps: Arc::new(HostProtocolCache::new()),
            install: None,
            failed: None,
            busy: None,
            want: None,
            following: None,
            telling: 0,
            agent_follows: BTreeMap::new(),
            agent_told: BTreeMap::new(),
        }
    }
}

#[derive(Clone)]
pub enum ScreensMsg {
    /// The helper was put on the host (or not), and what it can do.
    HelperPut(String, Result<HelperSays, String>),
    Told(String, u64, Box<FollowEvent>),
    TellingEnded(String, u64),
    /// What the helper in an agent's sandbox told of its screens: the host, the run.
    AgentTold(String, String, Box<FollowEvent>),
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
    DeleteShown,
    Ran(String, Result<(), String>),
    NameTyped,
}

impl ScreensPane {
    /// The tab's main control: the screens' list.
    pub(crate) fn main_list(&self) -> &ListModel {
        &self.list
    }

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
        for following in std::mem::take(&mut self.agent_follows).into_values() {
            following.stop();
        }
        self.agent_told.clear();
        self.telling += 1;
        self.helper = Helper::NotAsked;
        self.opener = None;
        self.shown = None;
        self.shown_source = None;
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
            crate::screens_host::follow(&shell, &following, None, move |event| {
                tell.send(Msg::Screens(ScreensMsg::Told(of.clone(), telling, Box::new(event))));
                true
            });
            let _ = messenger.send(Msg::Screens(ScreensMsg::TellingEnded(host_id, telling)));
        });
        if let Err(e) = spawned {
            self.screens_pane.following = None;
            self.screens_pane.helper = Helper::Failed(olo_kit::tr!("No thread to follow the host’s screens: {}", e));
        }
    }

    /// What the host's helper can do, asked again (on a worker): its answer comes back as
    /// `HelperPut`, into the host's one answer and the screen shown. Where the helper isn't
    /// there to ask (it couldn't be put, or the host was connected to again), it is put
    /// and asked from the start; while it is being put, that answer is awaited.
    fn screens_ask_again(&mut self, cx: &mut Cx<Self>) {
        match (&self.screens_pane.helper, self.screens_pane.opener.clone(), self.screens_pane.host.clone()) {
            (Helper::Ready(_), Some(opener), Some(host_id)) => {
                cx.work(move || crate::screens_host::protocol(&opener), move |says| Msg::Screens(ScreensMsg::HelperPut(host_id.clone(), says)));
            }
            (Helper::Putting, ..) => {}
            _ => {
                self.screens_pane.helper = Helper::NotAsked;
                self.screens_begin(cx);
            }
        }
    }

    /// Each agent's screens followed in its sandbox while the daemon lists any of its run's
    /// (one telling a run, through the relay); a run no longer listed is let go of, and
    /// what it told with it. A telling that ends isn't asked again till its run comes back
    /// or the host is connected to again: never asked again and again while it fails.
    fn screens_follow_agents(&mut self, cx: &mut Cx<Self>) {
        let (Some(conn), Some(host_id)) = (self.conn.clone(), self.screens_pane.host.clone()) else { return };
        if !matches!(self.screens_pane.helper, Helper::Ready(_)) {
            return;
        }
        let runs: BTreeSet<String> = self.screens.iter().filter(|s| s.runtime.is_some()).filter_map(|s| crate::screens_host::agent_screen(&s.screen_id).map(|(_, run)| run.to_owned())).collect();
        let pane = &mut self.screens_pane;
        pane.agent_follows.retain(|run, following| {
            let listed = runs.contains(run);
            if !listed {
                following.stop();
            }
            listed
        });
        pane.agent_told.retain(|id, _| crate::screens_host::agent_screen(id).is_some_and(|(_, run)| runs.contains(run)));
        for run in runs {
            if pane.agent_follows.contains_key(&run) {
                continue;
            }
            let following = Arc::new(crate::screens_host::Following::default());
            let (shell, messenger, of, run_of) = (conn.shell(), cx.messenger(), host_id.clone(), run.clone());
            let held = following.clone();
            let spawned = std::thread::Builder::new().name("armada-agent-screens-follow".into()).spawn(move || {
                let told_of = run_of.clone();
                crate::screens_host::follow(&shell, &held, Some(&run_of), move |event| {
                    messenger.send(Msg::Screens(ScreensMsg::AgentTold(of.clone(), told_of.clone(), Box::new(event))));
                    true
                });
            });
            if spawned.is_ok() {
                pane.agent_follows.insert(run, following);
            }
        }
    }

    fn screens_caps(&self) -> PaneCapabilities {
        let says = match &self.screens_pane.helper {
            Helper::Ready(says) => says.clone(),
            _ => HelperSays::default(),
        };
        // (The host's one answer, all of it: a screen may have asked it again since the
        // app did, and Take Control read from the app's own copy could disagree with what
        // Stop had just done.)
        let host = self.screens_pane.caps.get().unwrap_or(says.host);
        let can_control = host.control_lock;
        PaneCapabilities {
            can_move_windows: false,
            can_airplay: false,
            can_control,
            control_disabled_reason: (!can_control).then(|| Remedy::SetUpAgentScreens.say(&self.active_host_label(), olo_screen_pane::Refusal::TakeControl)),
            can_export_discontiguous: host.discontiguous_part,
            explicit_control_ack: host.control_ack,
            warning_status: host.warning_status,
            history_frame_error: host.history_frame_error,
            history_snapshot_done: host.history_snapshot_done,
            stop_expected_started: host.stop_expected_started,
            stop_expected: host.stop_expected,
            clear_expected: host.clear_expected,
            delete_expected: host.delete_expected,
            host_disconnected: self.conn.is_none(),
            show_location: true,
            passwords: PasswordsMode::Elsewhere {
                title: olo_kit::words::tr("Passwords Come from the Vault").into(),
                detail: crate::vault_tab::VaultReach::of(&self.vault).screens().into(),
            },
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
            owner: self.screens.iter().find(|s| s.screen_id == screen.name).and_then(|s| s.assigned_agent.clone()),
            capabilities: self.screens_caps(),
        }
    }

    /// The pane shows the screen selected: given its source when that is another screen
    /// (or the same started again), told what changed of it otherwise.
    fn screens_show_selected(&mut self, cx: &mut Cx<Self>) {
        let selected = self.screens_pane.selected_name().and_then(|name| self.screens_pane.screens.iter().find(|s| s.name == name).cloned());
        // (Fill Password…'s sheet types into the screen it was opened for: another selected in
        // its place, by a person or as the first's run ended, puts it away.)
        if self.screen_fill.as_ref().is_some_and(|(id, _)| selected.as_ref().is_none_or(|s| s.name != *id)) {
            self.close_fill_sheet();
        }
        let Some(opener) = self.screens_pane.opener.clone() else { return };
        // (No screen is shown before the host's helper is there and has said what it can
        // do: one shown meanwhile was given no capability at all, and kept none.)
        if !matches!(self.screens_pane.helper, Helper::Ready(_)) {
            return;
        }
        if self.screens_pane.pane.is_none() {
            let pane = cx.new_view(|cx| ScreenPane::new(Tab::Live, cx));
            self.screens_pane.pane = Some(pane);
        }
        let Some(pane) = &self.screens_pane.pane else { return };
        match selected {
            None => {
                if self.screens_pane.shown.take().is_some() {
                    self.screens_pane.shown_source = None;
                    pane.update(cx, |p, cx| p.set_source(None, cx));
                }
            }
            Some(screen) => {
                let info = self.screen_info(&screen);
                let key = (screen.name.clone(), screen.started);
                if self.screens_pane.shown.as_ref() != Some(&key) {
                    let source = Arc::new(StreamScreenSource::with_host_cache(info, opener, self.screens_pane.caps.clone()).with_remedy(Remedy::SetUpAgentScreens));
                    let shown: Arc<dyn olo_screen_pane::ScreenSource> = source.clone();
                    pane.update(cx, |p, cx| p.set_source(Some(shown), cx));
                    self.screens_pane.shown = Some(key);
                    self.screens_pane.shown_source = Some(source);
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

    /// The list again, of the account's screens and the agents' (an agent's, as the daemon
    /// lists it, named `NAME@RUN`: started in its sandbox, by it or for it). Running first,
    /// then by name in natural order (screen-2 before screen-10); the selection stays on
    /// its screen, or goes to one asked for from elsewhere once it is listed.
    pub(crate) fn screens_listed(&mut self, cx: &mut Cx<Self>) {
        let before = self.screens_pane.selected_name();
        self.screens_follow_agents(cx);
        let told = &self.screens_pane.agent_told;
        let agents: Vec<HostScreen> = self
            .screens
            .iter()
            .filter(|s| s.runtime.is_some())
            .map(|s| {
                let told = told.get(&s.screen_id);
                HostScreen {
                    name: s.screen_id.clone(),
                    title: Some(s.name.clone()),
                    state: if s.running { HostScreenState::Running } else { HostScreenState::Stopped },
                    width: s.width,
                    height: s.height,
                    scale: f64::from(s.scale_pct.max(100)) / 100.0,
                    sound: told.is_some_and(|t| t.sound),
                    pid: None,
                    started: (s.created_at > 0).then_some((s.created_at / 1000) as u64),
                    last_used: told.and_then(|t| t.last_used),
                    actions: told.and_then(|t| t.actions),
                    controlled: told.is_some_and(|t| t.controlled),
                    owner: told.and_then(|t| t.owner.clone()),
                    started_by: told.and_then(|t| t.started_by.clone()),
                }
            })
            .collect();
        let pane = &mut self.screens_pane;
        pane.screens = pane.account.iter().cloned().chain(agents).collect();
        pane.screens.sort_by(|a, b| (a.state != HostScreenState::Running).cmp(&(b.state != HostScreenState::Running)).then_with(|| olo_kit_base::files::natural_cmp(&a.name, &b.name)));
        let wanted_row = pane.want.clone().and_then(|name| pane.screens.iter().position(|s| s.name == name));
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

    pub(crate) fn screens_message(&mut self, msg: ScreensMsg, cx: &mut Cx<Self>) {
        let of_this_host = |pane: &ScreensPane, host: &str| pane.host.as_deref() == Some(host);
        match msg {
            ScreensMsg::HelperPut(host, put) => {
                if !of_this_host(&self.screens_pane, &host) {
                    return;
                }
                match put {
                    Ok(says) => {
                        // (Into the host's one answer, and the screen shown told in place:
                        // its streams and Take Control kept.)
                        self.screens_pane.caps.set_probed_caps(says.host.clone());
                        if let Some(source) = &self.screens_pane.shown_source {
                            source.set_probed_caps(says.host.clone());
                        }
                        self.screens_pane.helper = Helper::Ready(says);
                        self.screens_follow(cx);
                        self.screens_listed(cx);
                    }
                    Err(why) => self.screens_pane.helper = Helper::Failed(why),
                }
                cx.invalidate();
            }
            ScreensMsg::Told(host, telling, event) => {
                if !of_this_host(&self.screens_pane, &host) || telling != self.screens_pane.telling {
                    return;
                }
                let pane = &mut self.screens_pane;
                // (Olo put on the host or taken away, by the tab's set-up or anyone's: what
                // its helper can do follows it, so it is asked again. The set-up's own
                // end asks for itself.)
                let installed_before = pane.status.as_ref().map(|s| s.installed.clone());
                match *event {
                    FollowEvent::Snapshot { status, screens, .. } => {
                        pane.status = Some(status);
                        pane.account = screens.into_iter().filter(|s| s.state != HostScreenState::Archived).collect();
                    }
                    FollowEvent::Screen { screen } => {
                        pane.account.retain(|s| s.name != screen.name);
                        if screen.state != HostScreenState::Archived {
                            pane.account.push(*screen);
                        }
                    }
                    FollowEvent::LastUsed { name, last_used, actions } => {
                        if let Some(screen) = pane.account.iter_mut().find(|s| s.name == name) {
                            screen.last_used = Some(last_used);
                            if actions.is_some() {
                                screen.actions = actions;
                            }
                        }
                    }
                    FollowEvent::Gone { name } => pane.account.retain(|s| s.name != name),
                    FollowEvent::Status { status } => pane.status = Some(status),
                }
                let installed_now = pane.status.as_ref().map(|s| s.installed.clone());
                if installed_before.is_some() && installed_now != installed_before && pane.install.is_none() {
                    self.screens_ask_again(cx);
                }
                self.screens_listed(cx);
            }
            ScreensMsg::AgentTold(host, run, event) => {
                if !of_this_host(&self.screens_pane, &host) || !self.screens_pane.agent_follows.contains_key(&run) {
                    return;
                }
                let told = &mut self.screens_pane.agent_told;
                let id = |name: &str| format!("{name}@{run}");
                match *event {
                    FollowEvent::Snapshot { screens, .. } => {
                        told.retain(|key, _| crate::screens_host::agent_screen(key).is_none_or(|(_, of)| of != run));
                        told.extend(screens.into_iter().filter(|s| s.state != HostScreenState::Archived).map(|s| (id(&s.name), s)));
                    }
                    FollowEvent::Screen { screen } => {
                        if screen.state == HostScreenState::Archived {
                            told.remove(&id(&screen.name));
                        } else {
                            told.insert(id(&screen.name), *screen);
                        }
                    }
                    FollowEvent::LastUsed { name, last_used, actions } => {
                        if let Some(screen) = told.get_mut(&id(&name)) {
                            screen.last_used = Some(last_used);
                            if actions.is_some() {
                                screen.actions = actions;
                            }
                        }
                    }
                    FollowEvent::Gone { name } => {
                        told.remove(&id(&name));
                    }
                    FollowEvent::Status { .. } => return,
                }
                self.screens_listed(cx);
            }
            ScreensMsg::TellingEnded(host, telling) => {
                if telling != self.screens_pane.telling {
                    return;
                }
                // (The connection went, and it is asked again once the host is connected to
                // again; or the helper there ended, which is said, with Try Again: never
                // asked again by itself, which would be asking for as long as it fails.)
                if of_this_host(&self.screens_pane, &host) && matches!(self.screens_pane.helper, Helper::Ready(_)) {
                    self.screens_pane.helper = if self.conn.is_some() { Helper::Failed(olo_kit::words::tr("The host stopped telling of its screens.").into()) } else { Helper::NotAsked };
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
                    Some(Install { doing: olo_kit::words::tr("Asking for Olo’s latest release").into(), fraction: None, detail: String::new(), errors: Vec::new(), stop: stop.clone(), tick: Some(tick), phase: 0.0 });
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
                    // (And the host is asked how it stands now, however the set-up ended:
                    // what it lacked may be there, and what its helper can do follows what
                    // was put (stopping a screen, taking control need Olo's release there).)
                    self.screens_ask_again(cx);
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
                let asked = Some(self.pushed.count());
                let messenger = cx.messenger();
                let from = std::sync::Arc::downgrade(&conn);
                cx.work(
                    move || {
                        conn.call(Request::ScreenCreate { name, width: 1280, height: 800, assign_agent: None, initial_command: None })?;
                        if let Ok(snap) = fetch_snapshot(&conn, tree, asked) {
                            messenger.send(Msg::Refreshed(from, Ok(Box::new(snap))));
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
                // (A screen is its agent's from when it starts, in the agent's sandbox: none is
                // given to an agent afterwards, which would let it out. Ben, 2026-12-06.)
                let menu = Menu::new("Screen").item("Delete Screen…", "delete").enabled(screen.state != HostScreenState::Running);
                let view = cx.view_ref();
                olo_kit::menu::context_menu(cx, menu, at, move |command, wcx| {
                    if command == "delete" {
                        view.send(wcx, Msg::Screens(ScreensMsg::DeleteShown));
                    }
                });
                cx.invalidate();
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
                    self.screens_pane.failed = Some(run_failed(&doing, why.trim()));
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
            head = head.child(ArrowButton::back("Show Agents").on_click(cx.msg(Msg::ShowSidebar)));
        }
        head = head.child(StringView::new(olo_kit::tr!("Screens on {}", host)).bold(true).cut(true).height(m::LABEL_ROW)).child(div().flex_1().min_w_0());
        // (Counted once the host can draw them: a host that isn't set up may still tell
        // of screens another Olo left, and "5 running" over "aren't set up" was both.)
        let ready = matches!(self.screens_pane.helper, Helper::Ready(_)) && self.screens_pane.status.as_ref().is_some_and(|s| s.installed.is_some() && s.not_set_up_reason.is_none());
        if ready && !self.screens_pane.screens.is_empty() {
            let count = format!("{} · {}", olo_kit::words::count(running as u64, "1 running", "{n} running"), olo_kit::words::count(self.screens_pane.screens.len() as u64, "1 screen", "{n} screens"));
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
                    olo_kit::tr!("{}’s Screens Can’t Be Reached", host),
                    vec![StringView::new(why.clone()).small(true).dim(true).wrap(true).into_element()],
                    button_row().child(Button::new("Try Again").default(self.page_default()).on_click(cx.msg(Msg::Screens(ScreensMsg::TryAgain)))).into_element(),
                );
                return page(head, placed(alert, 520.0)).into_element();
            }
            Helper::Ready(_) => {}
        }
        if self.screens_pane.status.is_none() {
            return page(head, armada_empty_well("agent-screens", "Looking at the Host’s Screens", "Asking the host what screens it has.", compact)).into_element();
        }
        // (Set up again from the list, below, the setting up is said in its place too.)
        if !ready || self.screens_pane.install.is_some() {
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
                    olo_kit::tr!("Setting Up Agent Screens on {}…", host),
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
                more.push(Button::new("Set Up Agent Screens").default(self.page_default()).on_click(cx.msg(Msg::Screens(ScreensMsg::SetUp))).into_element());
                let well = armada_empty_well_with(
                    "agent-screens",
                    olo_kit::tr!("Agent Screens Aren’t Set Up on {}", host),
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
                StringView::new(olo_kit::tr!("Olo {} is there. {}", version, failure_said(&why))).small(true).dim(true).wrap(true).into_element(),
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
                .child(Button::new("Set Up Host Again…").default(self.page_default()).on_click(cx.msg(Msg::UpdateHost)));
            let alert = beos_alert_card("screens-not-set-up", "warning", WARNING_AMBER, olo_kit::tr!("{} Can’t Draw a Screen Yet", host), body, actions.into_element());
            return page(head, placed(alert, 560.0)).into_element();
        }

        // The screens, and the one selected.
        // (The page's own width: what the tabs' panel takes off, none where they are folded.
        // By the width it is told, folded, the list beside the screen and the footer's parts
        // came 16 points of page later than unfolded, found-6.)
        let page_w = avail_w - self.page_insets();
        let side_by_side = page_w >= 604.0;
        let list_w = if side_by_side { 216.0 } else { page_w };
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
            under.push(if screen.state == HostScreenState::Running { format!("{} × {}", screen.width, screen.height) } else { olo_kit::words::tr("stopped").to_owned() });
            if screen.controlled {
                under.push(olo_kit::words::tr("you control it").into());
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
        let filling_on = if self.sheet == InlineSheet::FillScreenVault { self.current_screen() } else { None };
        let filling = filling_on.is_some();
        // (The foot gives way in a squat tile, and while the sheet is open, unless it has
        // something to say: what the sheet does is the sheet's, and a screen is started once
        // it's put away. Kept, the sheet ran into it beside the screen in a short window.)
        let footless = (headless || filling) && self.screens_pane.busy.is_none() && self.screens_pane.failed.is_none();
        let foot = if footless { 0.0 } else { m::CONTROL_HEIGHT + m::STACK };
        // (Under the heading and over the foot; in a squat tile it has the page, both gone.
        // Over Fill Password…'s sheet where that is under it, so the pane plans its chrome
        // for the room it has: told more, it kept its header and tabs and the screen had a
        // strip.)
        // (In a squat tile too: there, given the page whole, a screen under the sheet was
        // weighed by room the sheet took, and won where beside it was larger.)
        let pane_h_over = |under: f32, floor: f32| if headless { (avail_h - 8.0 - foot - under).max(floor.min(100.0)) } else { (avail_h - m::LABEL_ROW - m::STACK - 16.0 - foot - under).max(floor) };
        let beside_w = |column: f32| page_w - column - GUTTER;
        // Fill Password…'s sheet in the list's place beside the screen where the list would
        // be; elsewhere beside it or under it, whichever leaves the screen drawn larger, the
        // pane showing it alone where it is cramped meanwhile (the sheet names it). Under
        // it, the sheet's height is what it says, measured: assumed, a third line of it ran
        // the page over its foot. (Under it in a quarter of the smallest screen, the screen
        // was a strip 6 points high; by a fixed width for beside, a tab 480 wide had it under,
        // 60 high, where beside it was twice that.)
        // (Measured once, it wraps what the sheet says; not where the sheet is beside anyway.)
        let sheet_under_h = if side_by_side { None } else { filling_on.as_ref().map(|screen| self.fill_sheet_height(screen, page_w)) };
        let beside = side_by_side
            || filling_on.as_ref().zip(sheet_under_h).is_some_and(|(screen, sheet_h)| {
                let (sw, sh) = if screen.width > 0 && screen.height > 0 { (screen.width as f32, screen.height as f32) } else { (1280.0, 800.0) };
                // (Weighed by the room it has, none if none: with its floor, a stacked screen
                // given no room won over one beside.)
                let under = olo_screen_pane::fit_scale_in(page_w, pane_h_over(sheet_h + m::STACK, 0.0), true, sw, sh).unwrap_or(0.0);
                let by = beside_w(FILL_SHEET_W);
                by >= 120.0 && olo_screen_pane::fit_scale_in(by, pane_h_over(0.0, 120.0), true, sw, sh).unwrap_or(0.0) > under
            });
        let stacked = filling && !beside;
        let pane_w = if beside { beside_w(if filling { FILL_SHEET_W } else { list_w }) } else { page_w };
        let sheet_h = if stacked { sheet_under_h.unwrap_or(0.0) } else { 0.0 };
        let pane_h = if stacked { pane_h_over(sheet_h + m::STACK, 48.0) } else { pane_h_over(0.0, 120.0) };
        let shown: Element = match (&self.screens_pane.pane, &selected) {
            (Some(pane), Some(_)) => {
                pane.update(cx, |p, cx| {
                    p.set_size(pane_w, pane_h, cx);
                    p.set_live_only_when_cramped(filling, cx);
                });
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
        // Fill Password…'s sheet, open, where the list was: beside the screen it types into,
        // or over it, the list given way. (Under both, in a window a quarter of the smallest
        // screen, it pressed that screen to a strip 13 points high.)
        let kept = self.current_screen();
        let mut fill_sheet = match (&self.sheet, &kept) {
            (InlineSheet::FillScreenVault, Some(screen)) => Some(self.build_fill_screen_vault_sheet(cx, &theme::palette(), screen, beside)),
            _ => None,
        };
        let body: Element = if self.screens_pane.screens.is_empty() {
            // No screens at all: one thing said, in the middle, not an empty list beside
            // an empty pane.
            filled(armada_empty_well(
                "agent-screens",
                "No Screens Yet",
                "An agent starts a screen when it needs a graphical app or a browser (olo-screen start), and you watch it here, live, and can take it over. Name one below to start it yourself.",
                compact,
            ))
        } else if beside {
            let left: Element = match fill_sheet.take() {
                Some(sheet) => div().w(px(FILL_SHEET_W)).flex_shrink_0().h_full().child(sheet).into_element(),
                None => div().w(px(list_w)).flex_shrink_0().h_full().child(list).into_element(),
            };
            div().flex().flex_row().gap(px(GUTTER)).size_full().child(left).child(div().flex_1().min_w_0().h_full().child(filled(shown))).into_element()
        } else if (self.screens_pane.screens.len() <= 1 && selected.is_some()) || fill_sheet.is_some() {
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
        // (Another tree's agent's screen, or one whose tree a daemon from before didn't say:
        // what it may type is the daemon's to say, in the sheet; the selected tree's vault
        // says nothing of it.)
        let can_fill = !footless
            && is_running
            && kept.as_ref().is_some_and(|s| if s.tree_id.is_some() && self.screen_in_active_tree(s) { !self.vault_items_for_screen(s).is_empty() } else { s.assigned_agent.is_some() });
        let confirming = matches!(self.pending_confirm, Some(ConfirmAction::DeleteScreen { .. }));
        let long = page_w >= 584.0;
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
        if page_w >= 444.0 {
            let mut fill = Button::new("Fill Password…").enabled(can_fill && idle && self.sheet == InlineSheet::None).on_click(cx.msg(Msg::OpenSheet(InlineSheet::FillScreenVault)));
            if !can_fill && is_running {
                fill = fill.tip(if kept.as_ref().is_some_and(|s| s.assigned_agent.is_some()) {
                    crate::vault_tab::VaultReach::of(&self.vault).nothing_to_fill()
                } else {
                    "Only an agent’s own screens are filled from the Vault: this one is the account’s."
                });
            }
            footer = footer.child(fill);
        }
        if page_w >= 584.0 {
            footer = footer.child(Button::new("Delete Screen…").enabled(selected.is_some() && !is_running && idle && !confirming).on_click(cx.msg(Msg::Screens(ScreensMsg::DeleteShown))));
        }
        footer = footer.child(div().flex_1().min_w_0());
        let said = match (&self.screens_pane.busy, &self.screens_pane.failed) {
            (Some(doing), _) => Some((doing_said(doing).to_owned(), false)),
            (None, Some(why)) => Some((failure_said(why), true)),
            _ => None,
        };
        if let Some((said, failed)) = said {
            let p = theme::palette();
            let mut line = StringView::new(said).small(true).beside(style::PLAIN_SIZE).cut(true).height(m::LABEL_ROW);
            line = if failed { line.color(style::c(olo_theme::readable(p.failure, p.panel_background, 4.5))) } else { line.dim(true) };
            footer = footer.child(div().flex_shrink().min_w_0().child(line));
        }
        // (Olo on the host is older than its screens need, so a Stop or Take Control is
        // refused in words that name this: what mends it, where they name it. Not on a host
        // not connected; while it is being set up, that is said in the list's place.)
        let caps = self.screens_caps();
        if self.conn.is_some() && !(caps.can_control && caps.stop_expected) {
            footer = footer.child(Button::new("Set Up Again").enabled(idle).on_click(cx.msg(Msg::Screens(ScreensMsg::SetUp))));
        }
        let mut page = page(head, body);
        if let Some(sheet) = fill_sheet {
            page = page.child(sheet);
        }
        if let Some(alert) = self.build_confirm_alert_for_tab(MainTab::Screens, cx) {
            page = page.child(alert);
        }
        // (A screen is started from a taller window, or by its agent.)
        if footless {
            return page.into_element();
        }
        page.child(footer).into_element()
    }
}

/// The width of Fill Password…'s sheet in the list's place, beside the screen.
const FILL_SHEET_W: f32 = 260.0;

/// What the footer says while a screen's command runs (`Starting`, `Deleting`: the
/// command's own name for it), and when it failed: whole sentences, each language's own.
fn doing_said(doing: &str) -> &'static str {
    if doing == "Deleting" { olo_kit::words::tr("Deleting…") } else { olo_kit::words::tr("Starting…") }
}

fn run_failed(doing: &str, why: &str) -> String {
    if doing == "Deleting" { olo_kit::tr!("Deleting the screen didn’t work: {}", why) } else { olo_kit::tr!("Starting the screen didn’t work: {}", why) }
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
            Some("127") => olo_kit::words::tr("Chrome couldn’t be put on the host yet: its installer can’t start there until the host has the libraries Olo’s programs need. Check Again puts it.").to_owned(),
            Some(n) => olo_kit::tr!("Chrome couldn’t be put on the host (its installer ended with status {}). Screens work without it.", n),
            None if plain.contains("couldn’t start") => {
                olo_kit::words::tr("Chrome couldn’t be put on the host yet: its installer can’t start there until the host has the libraries Olo’s programs need. Check Again puts it.").to_owned()
            }
            None => olo_kit::words::tr("Chrome couldn’t be put on the host. Screens work without it.").to_owned(),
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

    /// A screen of the host's, stopped: what the pane needs to draw its head.
    struct Stopped(ScreenId);

    impl olo_screen_pane::ScreenSource for Stopped {
        fn id(&self) -> &ScreenId {
            &self.0
        }
        fn info(&self) -> ScreenInfo {
            ScreenInfo {
                id: self.0.clone(),
                title: None,
                state: ScreenState::Stopped,
                size: None,
                scale: 1.0,
                sound: false,
                started_ms: None,
                last_used_ms: None,
                disconnected_at_ms: None,
                actions: None,
                controlled: false,
                owner: None,
                capabilities: PaneCapabilities::local(&self.0.name),
            }
        }
        fn watch_live(&self, _: Vec<u64>, _: Box<dyn Fn(olo_screen_pane::LiveEvent) + Send + Sync>) -> Box<dyn olo_screen_pane::LiveHandle> {
            Box::new(olo_screen_pane::NoopHandle)
        }
        fn set_controlled(&self, _: bool) -> Result<(), String> {
            Ok(())
        }
        fn send_input(&self, _: Vec<olo_protocol::SyntheticEvent>) {}
        fn join_clipboard(&self) -> Option<Box<dyn Send>> {
            None
        }
        fn follow_history(&self, _: Box<dyn Fn(olo_screen_pane::HistoryEvent) + Send + Sync>) -> Box<dyn olo_screen_pane::HistoryHandle> {
            Box::new(olo_screen_pane::NoopHandle)
        }
        fn frame_at(&self, _: u64) -> Result<Option<(u64, olo_screen_pane::Frame)>, String> {
            Ok(None)
        }
        fn export_video(&self, _: Option<&[usize]>, _: usize, _: &std::path::Path, _: &mut dyn FnMut(f32) -> bool) -> Result<olo_screen_pane::export::Made, String> {
            Err("not in this test".into())
        }
        fn start(&self) -> Result<ScreenInfo, String> {
            Ok(self.info())
        }
        fn stop(&self) -> Result<(), String> {
            Ok(())
        }
        fn clear_history(&self) -> Result<(), String> {
            Ok(())
        }
        fn rename(&self, _: Option<&str>) -> Result<(), String> {
            Ok(())
        }
    }

    /// A screen is told the page's own width, its tabs folded into their pop-up or not: at
    /// a page 466 points wide, folded, its head is one row, Start Screen beside its name, as
    /// it is at 584 unfolded. (Fault: folded, no panel is round the page and it is told its
    /// own width, but the panel's 16 points were taken off it all the same: the screen was
    /// told 450, under the 460 where its head's buttons go to a row of their own, and the
    /// screen under them was weighed and drawn for 16 points less than it had: builder-6,
    /// folded-width.)
    #[test]
    fn a_screen_is_told_the_pages_width_folded_or_not() {
        use crate::projects::test_host::{ask, drawn_at};
        let _lint = olo_kit::lint::Lint::new();
        let config = crate::config::ClientConfig { hosts: Vec::new(), active_host_id: None, ..Default::default() };
        let window = olo_kit::open_window(olo_kit::WindowOptions::new("Olo Agent Armada", 640.0, 680.0), move |cx| ArmadaApp::with_config(None, config, cx));
        let screen: HostScreen = serde_json::from_value(serde_json::json!({ "name": "web", "state": "stopped", "width": 1280, "height": 800, "scale": 1.0 })).unwrap();
        ask(&window, move |app, cx| {
            app.connecting = true;
            app.active_tree = Some("t".into());
            app.tab = MainTab::Screens;
            app.screens_pane.helper = Helper::Ready(HelperSays::default());
            app.screens_pane.status = Some(HostScreenStatus { installed: Some("0.1.0".into()), ..Default::default() });
            app.screens_pane.account = vec![screen.clone()];
            app.screens_pane.screens = vec![screen];
            app.screens_pane.list.state_mut().select(0);
            let pane = cx.new_view(|cx| ScreenPane::new(Tab::Live, cx));
            let source: Arc<dyn olo_screen_pane::ScreenSource> = Arc::new(Stopped(ScreenId::local("web")));
            pane.update(cx, |p, cx| p.set_source(Some(source), cx));
            app.screens_pane.pane = Some(pane);
            cx.invalidate();
        });
        // (Whether the tabs are folded, and how far under the screen's name, on its head,
        // Start Screen stands: centre to centre.)
        let start_under = |width: f32| {
            let found = |nodes: &[olo_kit_base::commands::UiNode]| nodes.iter().any(|n| n.role == "Heading" && n.name.as_deref() == Some("web")) && nodes.iter().any(|n| n.role == "Button" && n.name.as_deref() == Some("Start Screen"));
            let (nodes, folded) = drawn_at(&window, width, found);
            let middle = |role: &str, name: &str| nodes.iter().find(|n| n.role == role && n.name.as_deref() == Some(name)).map(|n| n.y + n.height / 2.0).unwrap();
            (folded, middle("Button", "Start Screen") - middle("Heading", "web"))
        };
        let ((open, unfolded), (shut, folded)) = (start_under(640.0), start_under(490.0));
        assert!(shut && !open, "the tabs folded at 490 ({shut}) and not at 640 ({open})");
        assert!((folded - unfolded).abs() < 1.0, "Start Screen stands {folded} points under the screen's name folded, {unfolded} unfolded");
        window.close();
    }

    /// The Screens tab's parts come by the page's own width, its tabs folded into their
    /// pop-up or not: each at the width of page it comes at unfolded, folded too. Fill
    /// Password… from 444; Delete Screen… from 584; the list beside the screen, not over it,
    /// from 604. In Russian, whose tabs fold in a page as wide as the last of them: run alone,
    /// in a process of its own. (Fault: folded, the page was told its own width and each came
    /// by that less the panel's 16 points it hasn't, 16 points of page later than unfolded:
    /// found-6.)
    #[test]
    fn the_screens_parts_come_at_the_pages_width_folded_or_not() {
        use crate::projects::test_host::{alone_in, ask, folded_shows};
        if !alone_in("ru", "screens_tab::tests::the_screens_parts_come_at_the_pages_width_folded_or_not") {
            return;
        }
        let _lint = olo_kit::lint::Lint::new();
        let config = crate::config::ClientConfig { hosts: Vec::new(), active_host_id: None, ..Default::default() };
        let window = olo_kit::open_window(olo_kit::WindowOptions::new("Olo Agent Armada", 640.0, 680.0), move |cx| ArmadaApp::with_config(None, config, cx));
        let screen: HostScreen = serde_json::from_value(serde_json::json!({ "name": "web", "state": "stopped", "width": 1280, "height": 800, "scale": 1.0 })).unwrap();
        ask(&window, move |app, cx| {
            app.connecting = true;
            app.active_tree = Some("t".into());
            app.tab = MainTab::Screens;
            app.screens_pane.helper = Helper::Ready(HelperSays::default());
            app.screens_pane.status = Some(HostScreenStatus { installed: Some("0.1.0".into()), ..Default::default() });
            app.screens_pane.account = vec![screen.clone()];
            app.screens_pane.screens = vec![screen];
            app.screens_pane.list.state_mut().select(0);
            let pane = cx.new_view(|cx| ScreenPane::new(Tab::Live, cx));
            let source: Arc<dyn olo_screen_pane::ScreenSource> = Arc::new(Stopped(ScreenId::local("web")));
            pane.update(cx, |p, cx| p.set_source(Some(source), cx));
            app.screens_pane.pane = Some(pane);
            cx.invalidate();
        });
        let button = |name: &'static str| move |nodes: &[olo_kit_base::commands::UiNode]| nodes.iter().any(|n| n.role == "Button" && n.name.as_deref() == Some(olo_kit::words::tr(name)));
        let (fill, delete) = (button("Fill Password…"), button("Delete Screen…"));
        // (Beside, the list is its own 216 points, and the screen's name right of it.)
        let beside = |nodes: &[olo_kit_base::commands::UiNode]| {
            let row = nodes.iter().find(|n| n.role == "Row" && n.name.as_deref().is_some_and(|name| name.starts_with("web")));
            let name = nodes.iter().find(|n| n.role == "Heading" && n.name.as_deref() == Some("web"));
            row.zip(name).is_some_and(|(row, name)| row.width < 216.0 && name.x >= row.x + row.width)
        };
        folded_shows(&window, 680.0, &[(448.0, "Fill Password…", &fill), (588.0, "Delete Screen…", &delete), (608.0, "the list beside the screen", &beside)]);
        window.close();
    }
}
