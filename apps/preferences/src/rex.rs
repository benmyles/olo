//! Olo Rex Client's pane: everything of the app's that is set, in one
//! place (Ben, 2026-12-01: "all the different settings etc are spread
//! out in different panels, windows, menu items etc it's crazy
//! complicated. please change it so that the only place to open
//! settings/preferences is by going to the "Olo Rex Client >
//! Preferences..." … everything should be in there organized with a left
//! sidebar"). Its sections (`panel::Panel::sections`), each a [`Page`]
//! here:
//!
//! - **General**: what the app tells the person of its agents, and
//!   typing over a slow link.
//! - **Appearance**: the terminals' text and colours, and where a
//!   window's tabs are (`term_look`; the app's Settings menu, until
//!   then). What a window shows or hides (its sidebar, its panes'
//!   headers) stays in the app's View menu.
//! - **Agents**: Keep It Going (its message, how long an agent is quiet
//!   first, how many times; the app's Agents ▸ Settings… window, until
//!   then).
//! - **Hosts**: the hosts it knows, how the connection to each stands
//!   (and Connect, Disconnect), and what the sessions of each may ask
//!   this computer to do; the local server always the first row.
//! - **Ports**, **Remote Access**, **Diagnostics**: what stands now, not
//!   what is set: the ports forwarded here and listened on, this
//!   computer's server reached from the person's other devices, and what
//!   the app and its server are. The app says them and `rex_hosts` draws
//!   them (`rex_live`); they were windows of the app's own until
//!   2026-12-02 (Ben: "all the host management etc for olo rex client
//!   should have moved under preferences too everything should be in
//!   there").
//!
//! On Hosts, beside the list, the chosen host's whole page
//! (`rex_hosts::host_page`): its own settings in the first of its tabs,
//! and for a far host everything of Olo's on it as the app says it (its
//! Rex server, Olo's integration, its files, its screens, the machine's
//! settings), which was the app's Host window; a host's Rex server, as
//! root, is a window of this pane's (`rex_server`).
//!
//! What is still the app's own, in windows it opens from that page and
//! from its Hosts menu: a host's account, and moving its sessions to
//! another host.

use std::{collections::HashSet, rc::Rc};

use olo_kit::{
    ClickEvent, IntoElement as _, ParentElement as _, SharedString, Styled as _, WindowCx, div, metrics as m, px, style, theme,
    widgets::{Button, Column, ColumnListView, ListModel, StringView},
    words,
};
use olo_protocol::{RexGrants, RexHost, RexSettings, Settings};
use serde::{Deserialize, Serialize};

use crate::{PanelView, form::Ui, panel, prefs};

/// The pane's own pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    General,
    Appearance,
    Agents,
    Hosts,
    Ports,
    Access,
    Diagnostics,
}

impl Page {
    /// Whether it shows settings (and so has Revert): not what stands
    /// now, which the app says.
    pub fn is_settings(self) -> bool {
        !matches!(self, Page::Ports | Page::Access | Page::Diagnostics)
    }
}

/// Every page of the pane, one size (nothing moves from one section to
/// the next): Hosts' list beside the chosen host's whole page, which is
/// as wide and as tall as the app's Host window was inside its insets
/// (it is drawn by the same code, to the same measure).
pub const SIZE: (u32, u32) = (WITH_HOST as u32, 734);
/// How wide a host's page is: the app's Host window's, less a window's
/// insets (the pane has its own).
const HOST: f32 = olo_rex_panels::host_panel::HOST_WIDTH - 2.0 * m::WINDOW_INSET;
/// From how wide a page a host's whole page is beside the list. In less
/// room its own settings alone are, as the pane had them before.
const WITH_HOST: f32 = 2.0 * m::WINDOW_INSET + LIST + crate::form::COLUMN_GAP + HOST;
/// The narrowest a page is laid out: Hosts' list over the chosen host's
/// settings, on a screen with less room.
pub const LEAST_WIDTH: f32 = 420.0;
/// From how wide a page Hosts has its list beside the chosen one's
/// settings.
const SIDE_BY_SIDE: f32 = 600.0;

/// What the pane keeps over a reload: the row chosen on Hosts (and, for
/// a build from before its sections, whether Hosts was showing; its
/// section is kept with every pane's, `crate::Kept`). Its fields' names
/// are its own, and no others are taken: the Power pane's kept state,
/// read from the same list, is never this.
#[derive(Clone, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Saved {
    pub rex_tab: usize,
    pub rex_selected: Selection,
}

/// `host:ID` (a host's Permissions, asked for by name): that host chosen
/// on Hosts, which is then the page to show. Any other name: not this
/// pane's own to place (a section's, by `Panel::section_called`).
///
/// `host:ID:TAB`: that host's page at the tab named (`rex`, `olo`,
/// `files`, `screens`, `tweaks`; `settings`, its own, where nothing is
/// named). `host:ID:server`: its Rex server, looked after as root, in
/// its window (`rex_server`), and `host:ID:server-update` straight to
/// the question of updating it: what the app's Manage Rex Server… opens.
/// `host:ID:account`, `host:ID:carry`, `host:ID:move`: that host's
/// account, its agent settings against this computer's, and its
/// account's move to another host, each in its window (`rex_windows`),
/// as `add-host`, `move` and `repos` are.
pub fn show(st: &mut State, name: &str) -> Option<Page> {
    // Windows of the pane's own that are of no host in particular, each
    // over Hosts: Add Host; the move under way; the repositories, and
    // their form for a new one (`repos:add`) or the one at a place in the
    // list (`repos:edit:N`).
    match name {
        "add-host" => crate::rex_windows::open_add_host(),
        "move" => crate::rex_windows::open_move(None),
        "repos" => crate::rex_windows::open_repos(),
        "repos:add" => crate::rex_windows::open_repo_form(None),
        _ => match name.strip_prefix("repos:edit:").map(str::parse::<usize>) {
            Some(Ok(at)) => crate::rex_windows::open_repo_form(Some(at)),
            Some(Err(_)) => return None,
            None => return show_host(st, name),
        },
    }
    Some(Page::Hosts)
}

fn show_host(st: &mut State, name: &str) -> Option<Page> {
    let rest = name.strip_prefix("host:")?;
    let (id, tab) = rest.split_once(':').map_or((rest, None), |(id, tab)| (id, Some(tab.trim())));
    st.selected = if id.is_empty() || id == "local" { Selection::Local } else { Selection::Host(id.to_owned()) };
    st.editing = None;
    // (Its server is looked after from the page's Rex tab: shown behind
    // the window. Its account, its agent settings and its move are
    // windows over its page too.)
    let (tab, server) = match tab {
        Some("server") => (Some("rex"), Some(false)),
        Some("server-update") => (Some("rex"), Some(true)),
        Some("backup-restore") => {
            if let Selection::Host(id) = &st.selected {
                crate::rex_windows::open_backup_restore(id);
            }
            (Some("backups"), None)
        }
        Some(window @ ("account" | "carry" | "move")) => {
            if let Selection::Host(id) = &st.selected {
                match window {
                    "account" => crate::rex_windows::open_account(id),
                    "carry" => crate::rex_windows::open_carry(id),
                    _ => crate::rex_windows::open_move(Some(id)),
                }
            }
            (None, None)
        }
        tab => (tab, None),
    };
    let tab = tab.filter(|tab| !tab.is_empty() && !tab.eq_ignore_ascii_case("settings"));
    st.live.own_tab = tab.is_none();
    st.live.tab_wanted = tab.map(str::to_owned);
    if let (Some(update), Selection::Host(id)) = (server, &st.selected) {
        crate::rex_server::open(id, update);
    }
    Some(Page::Hosts)
}

/// Put `page`'s part of `settings` back to `from` (`panel::Page::reset`):
/// what the page shows and nothing else. Hosts only by Revert, as the
/// pane opened with them: there is no list of them to go back to, and
/// Defaults emptied the person's (Opus's review, 2026-11-24). Never what
/// the app's Account window sets (the repositories, how far back sessions
/// go).
pub fn reset(page: Page, settings: &mut Settings, from: &Settings, to_defaults: bool) {
    let (r, f) = (&mut settings.rex, &from.rex);
    match page {
        Page::General => {
            (r.notify_blocked, r.notify_done, r.notify_failed, r.notify_minded_subagents) = (f.notify_blocked, f.notify_done, f.notify_failed, f.notify_minded_subagents);
            (r.show_typing_at_once, r.typing_helper) = (f.show_typing_at_once, f.typing_helper);
        }
        Page::Appearance => r.look.clone_from(&f.look),
        Page::Agents => {
            r.keep_going_says.clone_from(&f.keep_going_says);
            (r.keep_going_after_minutes, r.keep_going_in_a_row, r.keep_going_a_session, r.keep_going_every_agent) =
                (f.keep_going_after_minutes, f.keep_going_in_a_row, f.keep_going_a_session, f.keep_going_every_agent);
        }
        Page::Hosts => {
            if !to_defaults {
                r.local = f.local;
                r.hosts.clone_from(&f.hosts);
            }
        }
        // (What stands, not what is set: nothing to put back.)
        Page::Ports | Page::Access | Page::Diagnostics => {}
    }
}

#[derive(Clone, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Selection {
    #[default]
    #[serde(alias = "None")]
    Local,
    Host(String),
}

impl Selection {
    fn at(hosts: &[RexHost], row: usize) -> Self {
        if row == 0 { Self::Local } else { hosts.get(row - 1).map_or(Self::Local, |h| Self::Host(h.id.clone())) }
    }

    fn row(&self, hosts: &[RexHost]) -> Option<usize> {
        match self {
            Self::Local => Some(0),
            Self::Host(id) => hosts.iter().position(|h| h.id == *id).map(|i| i + 1),
        }
    }

    fn host_mut<'a>(&self, hosts: &'a mut [RexHost]) -> Option<&'a mut RexHost> {
        let Self::Host(id) = self else { return None };
        hosts.iter_mut().find(|h| h.id == *id)
    }

    fn grants_mut<'a>(&self, rex: &'a mut RexSettings) -> Option<&'a mut RexGrants> {
        match self {
            Self::Local => Some(&mut rex.local),
            Self::Host(id) => rex.hosts.iter_mut().find(|h| h.id == *id).map(|h| &mut h.grants),
        }
    }

    /// Keep the row in the same place chosen, or the one before it if
    /// this was the last. This computer stays even with no other hosts.
    fn remove(&mut self, hosts: &mut Vec<RexHost>) {
        if let Self::Host(id) = self
            && let Some(i) = hosts.iter().position(|h| h.id == *id)
        {
            hosts.remove(i);
            *self = Self::at(hosts, (i + 1).min(hosts.len()));
        }
    }
}

pub struct State {
    list: ListModel,
    pub selected: Selection,
    editing: Option<String>,
    focus_name: bool,
    edited_addresses: HashSet<String>,
    /// Whether Revert would change anything on Hosts, whose button is
    /// the page's own to place (`panel::render` says it at each drawing).
    pub reverts: bool,
    /// What the pages of what stands now keep (`rex_hosts`).
    pub live: crate::rex_hosts::Kept,
}

impl Default for State {
    fn default() -> Self {
        Self { list: ListModel::new(false), selected: Selection::Local, editing: None, focus_name: false, edited_addresses: HashSet::new(), reverts: false, live: Default::default() }
    }
}

fn add_host(hosts: &mut Vec<RexHost>) -> Selection {
    let id = loop {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).expect("random host id");
        let candidate = format!("{:032x}", u128::from_be_bytes(bytes));
        if !hosts.iter().any(|h| h.id == candidate) {
            break candidate;
        }
    };
    hosts.push(RexHost { id: id.clone(), label: words::tr("New host").to_owned(), ..Default::default() });
    Selection::Host(id)
}

pub fn ui(ui: &mut Ui, page: Page, st: &mut State) {
    // (What it says of each setting in the detail size, as Terminal's
    // pane: "The help text is too loud in size", Opus's look,
    // 2026-11-28.)
    ui.small_notes(true);
    if page != Page::Hosts {
        st.live.rest(ui.cx);
    }
    match page {
        // (The agents' first, what people come here for; typing, set
        // once and left, last: Opus's review, 2026-11-24.)
        Page::General => {
            notifications(ui);
            typing(ui);
        }
        Page::Appearance => crate::term_look::ui(ui, olo_protocol::REX_TEXT_SIZE, &olo_protocol::REX_TEXT_SIZES, |s| &mut s.rex.look),
        Page::Agents => keep_going(ui),
        Page::Hosts => hosts(ui, st),
        Page::Ports => crate::rex_hosts::ports(ui, st),
        Page::Access => crate::rex_hosts::access(ui, st),
        Page::Diagnostics => crate::rex_hosts::diagnostics(ui),
    }
    // (A page of settings alone asks nothing of the app: it says nothing
    // more until a page that shows what it says is in sight again.)
    if matches!(page, Page::General | Page::Appearance | Page::Agents) {
        crate::rex_live::showing(&[]);
    }
}

/// What Keep It Going's pop-ups offer: the minutes of an agent's silence
/// before it speaks, its times in a row, and its times to a session.
const GOING_MINUTES: [u32; 12] = [1, 2, 3, 4, 5, 10, 15, 20, 30, 45, 60, 120];
const GOING_ROW: [u32; 8] = [1, 2, 3, 4, 5, 6, 8, 10];
const GOING_SESSION: [u32; 9] = [5, 10, 15, 25, 40, 50, 75, 100, 200];

/// The numbers a pop-up offers, the one in force among them where it is
/// none of the usual (written into the settings by hand).
fn offered(usual: &[u32], now: u32) -> Vec<u32> {
    let mut all = usual.to_vec();
    if !all.contains(&now) {
        all.push(now);
        all.sort_unstable();
    }
    all
}

/// Keep It Going: what it says, after how long of an agent's silence,
/// how many times in a row and to a session at most, and whether it is
/// on for every agent. Each in force as it is chosen: the app follows
/// them. (Ben, 2026-12-01: its own window in the app, Agents ▸
/// Settings…, the same day it came here with the rest.)
fn keep_going(ui: &mut Ui) {
    use olo_kit::words::count;
    let rex = ui.s.rex.clone();
    let divider = crate::form::divider_for(&["Message:", "Send after:", "In a row, at most:", "In a session, at most:"]);
    ui.bbox("Keep It Going", |ui| {
        let default = olo_protocol::REX_KEEP_GOING_SAYS;
        let field = ui.field("rex-keep-going-says", &rex.keep_going_says, |f| f.hint(default).name("Message"), |s, v| s.rex.keep_going_says = v);
        let changed = rex.keep_going_says.trim() != default;
        let set_default = ui.edit_click(move |s| s.rex.keep_going_says = default.into());
        // (The field too: it keeps what's typed while it has the keyboard.)
        let use_default = move |e: &ClickEvent, cx: &mut WindowCx| {
            field.update(cx, |f, cx| f.set_text(default.to_owned(), cx));
            set_default(e, cx);
        };
        let enabled = ui.enabled();
        ui.add(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(m::SPACING))
                .child(div().flex_1().min_w_0().child(ui.control_of("rex-keep-going-says").label("Message:").divider(divider)))
                .child(Button::new("Use Default").id("rex-keep-going-default").enabled(enabled && changed).on_click(use_default)),
        );
        let minutes = |m: u32| if m.is_multiple_of(60) { count(u64::from(m / 60), "1 hour", "{n} hours") } else { count(u64::from(m), "1 minute", "{n} minutes") };
        let times = |n: u32| count(u64::from(n), "1 time", "{n} times");
        let mut menu = |id: &str, label: &'static str, values: Vec<u32>, now: u32, said: &dyn Fn(u32) -> String, set: fn(&mut RexSettings, u32)| {
            let options: Vec<SharedString> = values.iter().map(|v| said(*v).into()).collect();
            let chosen = values.iter().position(|v| *v == now).unwrap_or(0);
            ui.menu(id, options, chosen, |f| f.label(label).divider(divider), move |s, i| {
                if let Some(v) = values.get(i) {
                    set(&mut s.rex, *v);
                }
            });
        };
        menu("rex-keep-going-after", "Send after:", offered(&GOING_MINUTES, rex.keep_going_after_minutes), rex.keep_going_after_minutes, &minutes, |r, v| r.keep_going_after_minutes = v);
        menu("rex-keep-going-row", "In a row, at most:", offered(&GOING_ROW, rex.keep_going_in_a_row), rex.keep_going_in_a_row, &times, |r, v| r.keep_going_in_a_row = v);
        menu("rex-keep-going-session", "In a session, at most:", offered(&GOING_SESSION, rex.keep_going_a_session), rex.keep_going_a_session, &times, |r, v| r.keep_going_a_session = v);
        // (Under the pop-ups, beginning where they do.)
        let every = ui.collect(|ui| ui.check("On for every agent, and the agents they start", rex.keep_going_every_agent, |s, v| s.rex.keep_going_every_agent = v));
        ui.add(div().pl(px(divider)).children(every));
        ui.note(
            "Typed to a coding agent once its turn is over and its pane has been quiet that long. An agent that does no work for it is told only so many times in a row, and no agent more than so many times a session. Nothing is typed after words of your own in its field.",
        );
        ui.note("For one agent, turn it on in Olo Rex Client’s Agents menu, or in a pane’s, a tab’s or an Activity row’s menu.");
    });
}

/// Typing over a slow link.
fn typing(ui: &mut Ui) {
    ui.bbox("Typing on Hosts", |ui| {
        ui.check("Show typing immediately", ui.s.rex.show_typing_at_once, |s, v| s.rex.show_typing_at_once = v);
        ui.note("On a slow link, what you type appears at once and is checked against the host’s echo when it comes back.");
        ui.check("Use Olo’s typing helper on hosts", ui.s.rex.typing_helper, |s, v| s.rex.typing_helper = v);
        ui.note("A small program of Olo’s, put on each host by Olo Rex Client, sends what you type there in order and at once. A host’s page in Hosts says whether it has it.");
    });
}

fn notifications(ui: &mut Ui) {
    ui.bbox("Notifications", |ui| {
        ui.add(StringView::new("Tell me when an agent whose pane isn’t in front:").wrap(true));
        let triggers = ui.collect(|ui| {
            ui.check("Is waiting for me", ui.s.rex.notify_blocked, |s, v| s.rex.notify_blocked = v);
            ui.check("Has finished", ui.s.rex.notify_done, |s, v| s.rex.notify_done = v);
            ui.check("Has failed", ui.s.rex.notify_failed, |s, v| s.rex.notify_failed = v);
        });
        let any_notice = ui.s.rex.notify_blocked || ui.s.rex.notify_done || ui.s.rex.notify_failed;
        let minded = ui.collect(|ui| {
            ui.enabled_if(any_notice, |ui| {
                ui.check("Also for subagents watched by a minder", ui.s.rex.notify_minded_subagents, |s, v| s.rex.notify_minded_subagents = v);
            });
        });
        // Keep the baseline-to-baseline pitch from the event row to "Also…"
        // equal to the intro-to-event pitch (27 pt) so it continues the same
        // thought rather than sitting 3 pt looser (Opus's look, 2026-11-28).
        // (The three on one row where they fit; where they don't, one over
        // another, as the check box under them is: wrapped, "Has failed"
        // stood alone under the other two, as if one of the next group:
        // both looks, 2026-11-29.)
        let inside = ui.width() - 2.0 * m::WINDOW_INSET - 2.0 * m::BOX_INSET;
        let font = olo_kit::style::ui_font(olo_kit::FontWeight::NORMAL);
        let w = |s: &'static str, size: f32| f32::from(olo_kit::style::text_width(olo_kit::words::of_text(s), size, font.clone()));
        let row_of_three = ["Is waiting for me", "Has finished", "Has failed"].iter().map(|s| m::MARK_SIZE + m::MARK_GAP + w(s, olo_kit::style::PLAIN_SIZE)).sum::<f32>() + 4.0 * m::STACK;
        let triggers = if row_of_three <= inside {
            div().flex().flex_row().items_center().gap_x(px(2.0 * m::STACK)).children(triggers)
        } else {
            div().flex().flex_col().gap(px(m::STACK - 3.0)).children(triggers)
        };
        ui.add(div().flex().flex_col().gap(px(m::STACK - 3.0)).child(triggers).children(minded));
        // Where they look and sound as they do, and the way there: a note
        // in the detail size as the pane's others are, a stack under the
        // check boxes as its button is a control (4 points further, in the
        // panel's size, it floated 35 points under them: "The help line in
        // the Notifications group floats", Opus's look, 2026-11-28);
        // `BBox` supplies the bottom inset. Where it and its button don't
        // fit on one line, it's the box's width and the button under it, at
        // the right (beside it, a narrow window squeezed it to three lines,
        // a word alone on the last: both looks, 2026-11-29).
        const HELP: &str = "Choose how these alerts look and sound in Notifications.";
        let button = olo_kit::widgets::button_width("Open Notifications", false);
        let help = div().flex_1().min_w_0().child(StringView::new(HELP).size(olo_kit::style::DETAIL_SIZE).dim(true).wrap(true));
        let open = Button::new("Open Notifications").on_click(|_, _| prefs().open("notifications"));
        if w(HELP, olo_kit::style::DETAIL_SIZE) + m::SPACING + button <= inside {
            ui.add(div().flex().flex_row().items_center().gap(px(m::SPACING)).child(help).child(open));
        } else {
            ui.add(div().flex().flex_col().gap(px(m::TIGHT)).child(help).child(div().flex().flex_row().justify_end().child(open)));
        }
    });
}

fn hosts(ui: &mut Ui, st: &mut State) {
    let rex = &ui.s.rex;
    // Follow the ID through reorders. If a selected host goes away
    // (Undo, Defaults or an edit elsewhere), select This computer.
    let chosen = st.selected.row(&rex.hosts).unwrap_or(0);
    if chosen == 0 {
        st.selected = Selection::Local;
    }
    if st.list.state().single() != Some(chosen) {
        st.list.state_mut().select(chosen);
        st.list.reveal(ui.cx, chosen);
    }
    let host = chosen.checked_sub(1).and_then(|i| rex.hosts.get(i));
    let changed_host = st.editing.as_deref() != host.map(|h| h.id.as_str());
    if changed_host {
        ui.clear_fields();
        st.editing = host.map(|h| h.id.clone());
        // (What was said of something asked of the host before isn't
        // this one's.)
        crate::rex_live::forget(olo_rex_manage::Page::Hosts);
    }

    let wide = ui.width() >= SIDE_BY_SIDE;
    // (Room for the chosen host's whole page beside the list.)
    let whole = ui.width() >= WITH_HOST;
    // What the app is asked to say for this page: how every host's
    // connection stands, and the chosen far host's own page where there
    // is room for it.
    use olo_rex_manage::Page as Live;
    crate::rex_live::showing(if whole && host.is_some() { &[Live::Hosts, Live::Host] } else { &[Live::Hosts] });
    // (No box: the page is the hosts' alone, and a box named as its
    // section is was one more frame round them. Their edges are where the
    // other pages' boxes have theirs, so nothing moves from one section
    // to the next; and the list as tall as the page, its rows at least:
    // Opus's review, 2026-11-24.)
    let picker = ui.collect(|ui| host_picker(ui, st, host.is_some(), wide));
    let details = ui.collect(|ui| {
        fields(ui, host, st, changed_host);
        crate::rex_hosts::connection(ui, st);
        grants(ui, &st.selected, host.map(|h| if h.label.is_empty() { h.endpoint.as_str() } else { h.label.as_str() }), host.map_or(rex.local, |h| h.grants));
    });
    let picker = div().flex().flex_col().gap(px(m::STACK)).children(picker);
    if whole {
        // The list, and beside it the chosen host's page: its settings
        // here the first of its tabs. (The list's buttons and the page's
        // own, Revert, stand at the list's foot, level with the foot of
        // the host's page: `panel::render` gives this page no row of its
        // own for them, which the page has no room for on the smallest
        // screen.)
        let page = crate::rex_hosts::host_page(ui, st, host.is_some(), details);
        let row = div().flex_1().flex().flex_row().gap(px(crate::form::COLUMN_GAP));
        ui.add(row.child(picker.w(px(LIST)).flex_shrink_0()).child(div().w(px(HOST)).flex_shrink_0().flex().flex_col().child(page)));
        return;
    }
    // In less room: the host's own settings alone, and where the rest is.
    crate::rex_live::show_host(None, None);
    st.live.rest(ui.cx);
    let mut details = details;
    if host.is_some() {
        details.push(
            StringView::new("The rest of this host’s page (its Rex server, Olo’s integration, its files, screens, tweaks and backups) shows in a wider window.")
                .size(style::DETAIL_SIZE)
                .dim(true)
                .wrap(true)
                .into_any_element(),
        );
    }
    let details = div().flex().flex_col().gap(px(m::STACK)).children(details);
    if wide {
        let row = div().flex_1().flex().flex_row().gap(px(crate::form::COLUMN_GAP));
        ui.add(row.child(picker.w(px(LIST)).flex_shrink_0()).child(details.flex_1().min_w_0()));
    } else {
        // (A section down from the list's own buttons, Revert the last
        // of them: the host's settings are another group.)
        ui.add(div().flex().flex_col().gap(px(m::SECTION)).child(picker).child(details));
    }
}

/// How wide the hosts' list is beside the chosen one's settings.
const LIST: f32 = 220.0;

fn host_picker(ui: &mut Ui, st: &State, removable: bool, wide: bool) {
    host_list(ui, st, wide);
    let add = ui.on_click_view(|v, cx| {
        // (With Olo Rex Client running, its Add Host: the host is set up
        // to run Rex where it needs it, added and connected to. With
        // none, a host is added here to be filled in, and connected to
        // when the app next runs.)
        if crate::rex_live::there() {
            crate::rex_windows::open_add_host();
        } else if let panel::State::Rex(st) = &mut v.state {
            prefs().edit_as("", words::tr("Add Host"), |s| st.selected = add_host(&mut s.rex.hosts));
            st.focus_name = true;
            cx.notify();
        }
    });
    let remove = ui.on_click_view(|v, cx| {
        if let panel::State::Rex(st) = &mut v.state {
            prefs().edit_as("", words::tr("Remove Host"), |s| st.selected.remove(&mut s.rex.hosts));
            cx.notify();
        }
    });
    ui.row(|ui| {
        ui.button("Add", add);
        ui.enabled_if(removable, |ui| ui.button("Remove", remove));
    });
    // The page's Revert, which the other pages have in a row of their
    // own along the bottom: here the host's page beside the list reaches
    // the window's foot, and the row was 40 points the smallest screen
    // doesn't have. (No Defaults: the hosts have none to go back to.)
    let revert = ui.on_click_view(|v, cx| {
        let opened = v.opened.clone();
        panel::Page::Rex(Page::Hosts).reset_pressed("Revert", &opened);
        cx.notify();
    });
    let enabled = st.reverts && ui.enabled();
    ui.add(div().flex().flex_row().child(Button::new("Revert").id("rex-hosts-revert").min_width(m::BUTTON_MIN_WIDTH).enabled(enabled).on_click(revert)));
}

fn host_list(ui: &mut Ui, st: &State, wide: bool) {
    let hosts = &ui.s.rex.hosts;
    // (A host by its name alone: its address is in the field beside the
    // list, whole. In a second column here every address was cut short,
    // "ssh://dev@build.…", which read as broken: both design reviews.)
    // (Before each name, how its connection stands, as the app says it:
    // the light of its row in the app's sidebar. Grey where the app has
    // said nothing of it, and while no app runs: not connected.)
    let lights = crate::rex_hosts::lights();
    // (And the word for it, "Connected", which the row says to an agent:
    // the light alone says it only to who sees it.)
    let lit = |key: &str| lights.get(key).cloned().unwrap_or((olo_kit::widgets::Light::Off, String::new()));
    let rows: Rc<Vec<(SharedString, (olo_kit::widgets::Light, String))>> = Rc::new(
        std::iter::once((words::of_text("This computer"), lit("local")))
            .chain(hosts.iter().map(|h| {
                let name = if !h.label.is_empty() {
                    h.label.clone().into()
                } else if !h.endpoint.is_empty() {
                    h.endpoint.clone().into()
                } else {
                    words::of_text("New host")
                };
                (name, lit(&h.id))
            }))
            .collect(),
    );
    let ids: Vec<_> = hosts.iter().map(|h| h.id.clone()).collect();
    let (cells, names) = (rows.clone(), rows.clone());
    let list = ColumnListView::new(ui.cx, "rex-hosts", &st.list, vec![Column::new("Name", if wide { LIST - 42.0 } else { 216.0 })], rows.len(), move |_: &PanelView, cell, g| {
        let (name, (light, stands)) = &cells[cell.row];
        crate::rex_hosts::lit_cell(g, cell, *light, name);
        if !stands.is_empty() {
            cell.say(stands.clone());
        }
    })
    .no_header()
    .type_select(move |_, i| names[i].0.clone())
    .on_select(ui.on_view(move |v, _: &(), cx| {
        if let panel::State::Rex(st) = &mut v.state {
            st.selected = match st.list.state().single() {
                Some(0) => Selection::Local,
                Some(i) => ids.get(i - 1).map_or(Selection::Local, |id| Selection::Host(id.clone())),
                None => Selection::Local,
            };
            cx.notify();
        }
    }));
    // Whole rows inside the two-line rim, including at fractional scales:
    // beside the details as tall as the tab lets it, those rows at least;
    // above them, in a narrow window, those rows (the window there is as
    // tall as what it shows: nothing for the list to take).
    let lines = if wide { 17.0 } else { 4.0 };
    let least = px(m::LIST_ROW * lines + 2.0 * list_rim(ui));
    if wide {
        ui.add(div().flex_1().min_h(least).flex().flex_col().child(div().flex_1().min_h_0().child(list)));
    } else {
        ui.add(div().h(least).child(list));
    }
}

/// The inset from the host list’s outside edge to its first row.
fn list_rim(ui: &Ui) -> f32 {
    let scale = ui.cx.scale_factor();
    2.0 * style::line_pixels(scale) / scale
}

fn fields(ui: &mut Ui, host: Option<&RexHost>, st: &mut State, changed_host: bool) {
    const STARTUP: &str = "Connect when Olo Rex Client starts";
    // The labels' own column, so that each field begins beside its
    // label. (It was as wide as the startup choice, to have the address's
    // note beside that choice begin under the address: the fields then
    // began 170 points from "Name:". The note has a row of its own now.)
    let divider = crate::form::divider_for(&["Name:", "Address:"]);
    let remote = host.is_some();
    let record = host.map_or("local", |h| h.id.as_str());
    let name_key = format!("rex-name-{record}");
    let address_key = format!("rex-address-{record}");
    let name_value = host.map_or_else(|| words::tr("This computer"), |h| h.label.as_str());
    // (This computer's isn't a missing value: said, in the disabled field.)
    let address = host.map_or_else(|| words::tr("On this computer"), |h| h.endpoint.as_str());
    let show_hint = host.is_some_and(|h| h.endpoint.contains(char::is_whitespace) || h.endpoint.is_empty() && st.edited_addresses.contains(&h.id));

    let fields = ui.collect(|ui| {
        ui.enabled_if(remote, |ui| {
            let selected = st.selected.clone();
            let name = ui.field(
                &name_key,
                name_value,
                |f| f.name("Name"),
                move |s, text| {
                    if let Some(h) = selected.host_mut(&mut s.rex.hosts) {
                        h.label = text;
                    }
                },
            );
            ui.add(ui.control_of(&name_key).label("Name:").divider(divider));
            if std::mem::take(&mut st.focus_name) {
                ui.cx.on_next_frame(move |cx| {
                    name.focus(cx);
                    name.update(cx, |f, cx| f.select_all_text(cx));
                });
            }
            let selected = st.selected.clone();
            let address_row = ui.collect(|ui| {
                ui.text(
                    &address_key,
                    address,
                    |f| if remote { f.name("Address").hint("ssh://you@host") } else { f.name("Address") },
                    |c| c.label("Address:").divider(divider),
                    move |s, text| {
                        if let Some(h) = selected.host_mut(&mut s.rex.hosts) {
                            h.endpoint = text;
                        }
                    },
                );
            });
            // The address's note, right under its field and beginning
            // where the field does; its row is always there, so that
            // nothing below moves when it shows.
            let hint = div().pl(px(divider)).h(px(m::LABEL_ROW)).child(StringView::new("Olo Rex Client needs an address to connect.").dim(true).cut(true));
            ui.add(div().flex().flex_col().gap(px(m::TIGHT / 2.0)).children(address_row).child(if show_hint { hint } else { hint.invisible() }));
            if changed_host
                && let Some(h) = host
                && !st.edited_addresses.contains(&h.id)
            {
                let id = h.id.clone();
                ui.on_first_field_edit(&address_key, move |v| {
                    if let panel::State::Rex(st) = &mut v.state {
                        st.edited_addresses.insert(id);
                    }
                });
            }
            let startup = ui.collect(|ui| {
                let selected = st.selected.clone();
                ui.check(STARTUP, host.is_none_or(|h| h.connect_at_start), move |s, v| {
                    if let Some(h) = selected.host_mut(&mut s.rex.hosts) {
                        h.connect_at_start = v;
                    }
                });
            });
            ui.add(div().children(startup));
        });
    });
    ui.add(div().flex().flex_col().gap(px(m::TIGHT)).children(fields));
}

/// Caution triangle (12 pt) centred on the first line of the caution note,
/// sitting in the checkbox column so the warning colour stays on the mark while
/// the sentence beside it stays calm secondary text.
fn caution_mark() -> olo_kit::Element {
    let h = style::line_row(style::SMALL_SIZE);
    olo_kit::canvas(move |g, b| {
        let p = theme::palette();
        let fill_ink = style::c(olo_theme::readable(p.warning, p.panel_background, 3.0));
        let ex_ink = if p.mode == olo_theme::ThemeMode::Dark { style::c(p.document_background) } else { olo_kit::white() };
        let base = style::baseline_at(g, b.center().y, style::SMALL_SIZE);
        let cy = base - px(style::SMALL_SIZE * style::CAP_HEIGHT / 2.0) + px(1.0);
        let cx = b.left() + px(m::MARK_SIZE / 2.0);
        let mut tri = olo_kit::PathBuilder::fill();
        tri.move_to(olo_kit::point(cx, cy - px(5.2)));
        tri.line_to(olo_kit::point(cx + px(5.6), cy + px(4.6)));
        tri.line_to(olo_kit::point(cx - px(5.6), cy + px(4.6)));
        tri.close();
        if let Ok(path) = tri.build() {
            g.paint_path(path, fill_ink);
        }
        let s = g.scale_factor();
        let sw = px((style::line_pixels(s) * 1.35) / s);
        let mut bang = olo_kit::PathBuilder::stroke(sw);
        bang.move_to(olo_kit::point(cx, cy - px(2.0)));
        bang.line_to(olo_kit::point(cx, cy + px(1.2)));
        if let Ok(path) = bang.build() {
            g.paint_path(path, ex_ink);
        }
        let dot = style::snap_centred(g, olo_kit::point(cx, cy + px(2.9)), 1.4, 1.4);
        style::fill_rect(g, dot, ex_ink);
    })
    .paint_key(style::key("rex-caution-mark"))
    .w(px(m::MARK_SIZE))
    .h(px(h))
    .flex_shrink_0()
}

fn grants(ui: &mut Ui, selected: &Selection, name: Option<&str>, grants: RexGrants) {
    let local = *selected == Selection::Local;
    // (The heading names whose sessions: "Its sessions may:" pointed at
    // nothing in particular, and a note under the choices said again
    // what the heading and the ticks say. Both design reviews.)
    let heading: SharedString = match name.filter(|n| !n.trim().is_empty()) {
        _ if local => words::of_text("Sessions on this computer may:"),
        Some(name) => olo_kit::tr!("Sessions on {} may:", name).into(),
        None => words::of_text("Its sessions may:"),
    };
    ui.add(div().mt(px(m::TIGHT)).child(StringView::new(heading).height(m::LABEL_ROW)));
    let checks = ui.collect(|ui| {
        let mut check = |label, on, field: fn(&mut RexGrants) -> &mut bool| {
            let selected = selected.clone();
            ui.check(label, on, move |s, v| {
                if let Some(g) = selected.grants_mut(&mut s.rex) {
                    *field(g) = v;
                }
            });
        };
        check("Open links on this computer", grants.open_links, |g| &mut g.open_links);
        // (Into Downloads ▸ Rex ▸ the host's name, and nowhere else:
        // `olo send` there.)
        check("Send files to Downloads on this computer", grants.send_files, |g| &mut g.send_files);
        check(if local { "Reach their local servers" } else { "Reach its local servers" }, grants.forward_ports, |g| &mut g.forward_ports);
        check("Use Agent Screens", grants.agent_screens, |g| &mut g.agent_screens);
        check("Get items from Passwords", grants.passwords, |g| &mut g.passwords);
        // (Not this computer's own: they have Passwords' agent as every
        // program here has. Its room is kept at the bottom and unseen on
        // This computer, so that choosing a host moves nothing.)
        // ("to other hosts": under the host's own address, "Sign in
        // with your SSH keys" read as how Rex signs in to it.)
        if !local {
            check("Sign in to other hosts with your SSH keys", grants.ssh_keys, |g| &mut g.ssh_keys);
        }
        check("Read and set the clipboard", grants.clipboard, |g| &mut g.clipboard);
        // Last visible grant so the trust caution hangs directly underneath it.
        check("Ask to run commands on this computer", grants.run_commands, |g| &mut g.run_commands);
        if local {
            check("Sign in to other hosts with your SSH keys", false, |g| &mut g.ssh_keys);
        }
    });
    let rows = checks.len();
    let checks = checks.into_iter().enumerate().map(|(i, row)| if local && i + 1 == rows { div().invisible().child(row) } else { div().child(row) });
    ui.add(div().mt(px(m::TIGHT - m::STACK)).flex().flex_col().gap(px(m::STACK)).children(checks));
    // Caution directly under "Ask to run commands on this computer": warning
    // colour stays on the 12 pt mark in the checkbox column while the words
    // align on the label column in calm small secondary text, full column width.
    // Always shown for remote hosts (advice before ticking as well as after);
    // kept invisible on This computer so choosing a host never moves anything.
    let sensitive: Vec<&str> = [(grants.passwords, "passwords"), (grants.ssh_keys, "SSH keys"), (grants.clipboard, "clipboard"), (grants.run_commands, "commands")]
        .into_iter()
        .filter_map(|(on, w)| on.then_some(w))
        .collect();
    let words: String = match sensitive.as_slice() {
        [] | ["commands"] => "Only allow this for hosts you trust as much as this computer.".to_owned(),
        ["passwords"] => "Give your passwords only to a host you trust as much as this computer.".to_owned(),
        ["SSH keys"] => "Give your SSH keys only to a host you trust as much as this computer.".to_owned(),
        ["clipboard"] => "Give your clipboard only to a host you trust as much as this computer.".to_owned(),
        [other, "commands"] => format!("Give your {other} and command access only to a host you trust as much as this computer."),
        [a, b] => format!("Give your {a} and {b} only to a host you trust as much as this computer."),
        _ => "Give this level of access only to a host you trust as much as this computer.".to_owned(),
    };
    let caution_min_h = 2.0 * style::line_row(style::SMALL_SIZE);
    // Cancel `details`'s `m::STACK` (10 pt) flex gap down to 2 pt below the last
    // checkbox so the caution's baseline sits ~18 pt below "Ask to run commands
    // on this computer" (visibly bound to it rather than farther than sibling rows).
    let caution = div()
        .w_full()
        .mt(px(2.0 - m::STACK))
        .min_h(px(caution_min_h))
        .flex()
        .flex_row()
        .items_start()
        .gap(px(m::MARK_GAP))
        .child(caution_mark())
        .child(div().flex_1().min_w_0().child(StringView::new(words).small(true).dim(true).wrap(true)));
    ui.add(if !local { caution } else { caution.invisible() });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A host's Permissions, asked for by the host (`rex --tab host:ID`,
    /// from the app's own windows): Hosts, at that host. Any other name
    /// is a section's, and not placed here.
    #[test]
    fn a_host_asked_for_is_chosen_on_hosts() {
        let mut st = State::default();
        assert_eq!((show(&mut st, "host:far"), &st.selected), (Some(Page::Hosts), &Selection::Host("far".into())));
        assert_eq!((show(&mut st, "host:local"), &st.selected), (Some(Page::Hosts), &Selection::Local));
        assert_eq!((show(&mut st, "Agents"), &st.selected), (None, &Selection::Local));
    }

    /// Defaults and Revert put back what the section in sight shows, and
    /// nothing of another section's: Defaults on General left Keep It
    /// Going and the look alone, and never empties the hosts (nor what
    /// the app's Account window sets); Revert on Hosts puts the hosts
    /// back as the pane opened with them.
    #[test]
    fn a_page_puts_back_its_own_settings_alone() {
        let mut s = Settings::default();
        s.rex.hosts.push(RexHost { id: "a".into(), label: "A".into(), endpoint: "ssh://a".into(), ..Default::default() });
        s.rex.repos.push(olo_protocol::RexRepo { url: "u".into(), ..Default::default() });
        (s.rex.sessions_days, s.rex.notify_done, s.rex.notify_minded_subagents) = (30, false, true);
        s.rex.keep_going_says = "Go on.".into();
        s.rex.keep_going_after_minutes = 9;
        s.rex.look.text_size = 14.0;
        let fresh = Settings::default();
        let mut d = s.clone();
        reset(Page::General, &mut d, &fresh, true);
        assert!(d.rex.notify_done && !d.rex.notify_minded_subagents);
        assert_eq!((d.rex.hosts.len(), d.rex.repos.len(), d.rex.sessions_days), (1, 1, 30));
        assert_eq!((d.rex.keep_going_says.as_str(), d.rex.keep_going_after_minutes, d.rex.look.text_size), ("Go on.", 9, 14.0));
        let mut d = s.clone();
        reset(Page::Agents, &mut d, &fresh, true);
        assert_eq!((d.rex.keep_going_says.as_str(), d.rex.keep_going_after_minutes), (olo_protocol::REX_KEEP_GOING_SAYS, fresh.rex.keep_going_after_minutes));
        assert_eq!((d.rex.look.text_size, d.rex.notify_done), (14.0, false));
        let mut d = s.clone();
        reset(Page::Appearance, &mut d, &fresh, true);
        assert_eq!((d.rex.look.text_size, d.rex.keep_going_after_minutes), (0.0, 9));
        // Hosts: nothing by Defaults; by Revert, as the pane opened.
        let mut d = s.clone();
        reset(Page::Hosts, &mut d, &fresh, true);
        assert_eq!(d, s);
        reset(Page::Hosts, &mut d, &fresh, false);
        assert!(d.rex.hosts.is_empty());
        assert_eq!((d.rex.repos.len(), d.rex.sessions_days, d.rex.keep_going_after_minutes), (1, 30, 9));
    }

    #[test]
    fn kept_state_is_its_own() {
        let kept = serde_json::to_string(&Saved { rex_tab: 1, rex_selected: Selection::Host("far".into()) }).unwrap();
        assert_eq!(serde_json::from_str::<Saved>(&kept).unwrap().rex_selected, Selection::Host("far".into()));
        // Not the pane's kept state from before it had tabs (read as such,
        // by the app), nor Power's, nor a pane's section (`crate::Kept`).
        assert!(serde_json::from_str::<Saved>("\"Local\"").is_err());
        assert!(serde_json::from_str::<Saved>(r#"{"Host":"far"}"#).is_err());
        assert!(serde_json::from_str::<Saved>(r#"{"tab":1,"hardware":false,"idle_options":false}"#).is_err());
        assert!(serde_json::from_str::<crate::power::Saved>(&kept).is_err());
    }

    #[test]
    fn a_new_host_has_its_own_id_even_after_removal() {
        let mut hosts = Vec::new();
        let first = add_host(&mut hosts);
        let second = add_host(&mut hosts);
        assert_ne!(first, second);
        assert_eq!(second.row(&hosts), Some(2));
        assert_eq!(hosts[1], RexHost { id: hosts[1].id.clone(), label: words::tr("New host").to_owned(), ..Default::default() });
        hosts.clear();
        let third = add_host(&mut hosts);
        assert_ne!(first, third);
        assert_ne!(second, third);
    }

    #[test]
    fn remove_selects_the_next_host_then_the_previous_then_this_computer() {
        let mut hosts = Vec::new();
        let first = add_host(&mut hosts);
        let mut chosen = add_host(&mut hosts);
        let last = add_host(&mut hosts);
        chosen.remove(&mut hosts);
        assert_eq!(chosen, last);
        chosen.remove(&mut hosts);
        assert_eq!(chosen, first);
        chosen.remove(&mut hosts);
        assert_eq!(chosen, Selection::Local);
        assert!(hosts.is_empty());
        let saved = add_host(&mut hosts);
        chosen.remove(&mut hosts);
        assert_eq!(serde_json::from_str::<Selection>(r#""None""#).unwrap(), Selection::Local);
        assert_eq!(saved.row(&hosts), Some(1));
        assert_eq!(chosen, Selection::Local);
    }

    #[test]
    fn grants_follow_the_host_id_and_a_missing_host_cannot_edit_local_grants() {
        let mut rex = RexSettings::default();
        let first = add_host(&mut rex.hosts);
        let second = add_host(&mut rex.hosts);
        rex.hosts.swap(0, 1);
        assert_eq!(first.row(&rex.hosts), Some(2));
        first.grants_mut(&mut rex).unwrap().clipboard = true;
        assert!(!second.grants_mut(&mut rex).unwrap().clipboard);
        rex.hosts.clear();
        assert!(first.grants_mut(&mut rex).is_none());
        assert_eq!(rex.local, RexGrants::all());
    }
}
