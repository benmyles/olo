//! Rex: all it does that isn't how its window looks (that is its own
//! Settings menu's, as Terminal's): in two tabs, General (its
//! notifications, what Keep It Going says, typing over a slow link) and
//! Hosts (the hosts it knows, and what the sessions of each may ask this
//! computer to do; the local server always the first row). Rex's Settings
//! menu's typing items and its "Olo Rex Client Settings…" lead here (Ben,
//! 2026-11-24: "all the different rex prefs and settings and stuff has
//! got really confusing and disorganized").

use std::{collections::HashSet, rc::Rc};

use olo_kit::{
    ParentElement as _, SharedString, Styled as _, div, metrics as m, px, style, theme,
    widgets::{Button, Column, ColumnListView, ListModel, StringView, TabView},
    words,
};
use olo_protocol::{RexGrants, RexHost, RexSettings};
use serde::{Deserialize, Serialize};

use crate::{PanelView, form::Ui, panel, prefs};

/// What the pane keeps over a reload: its tab, and the row chosen on
/// Hosts. (Its fields' names are its own, and no others are taken: the
/// Power pane's kept state, read from the same list, is never this.)
#[derive(Clone, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Saved {
    pub rex_tab: usize,
    pub rex_selected: Selection,
}

/// The tabs, in order.
const TABS: [&str; 2] = ["General", "Hosts"];

/// Opens on tab `name` (General, Hosts), or on Hosts with host `ID`
/// chosen for `host:ID` (a Host window's Permissions…).
pub fn show_tab(st: &mut State, name: &str) {
    if let Some(id) = name.strip_prefix("host:") {
        st.tab = 1;
        st.selected = if id.is_empty() || id == "local" { Selection::Local } else { Selection::Host(id.to_owned()) };
        st.editing = None;
    } else if let Some(i) = TABS.iter().position(|t| t.eq_ignore_ascii_case(name)) {
        st.tab = i;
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
    /// The tab shown: General, Hosts.
    pub tab: usize,
    list: ListModel,
    pub selected: Selection,
    editing: Option<String>,
    focus_name: bool,
    edited_addresses: HashSet<String>,
}

impl Default for State {
    fn default() -> Self {
        Self { tab: 0, list: ListModel::new(false), selected: Selection::Local, editing: None, focus_name: false, edited_addresses: HashSet::new() }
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

pub fn ui(ui: &mut Ui, st: &mut State) {
    // (What it says of each setting in the detail size, as Terminal's
    // pane, whose Keep It Going this one's is beside: "The help text is
    // too loud in size", Opus's look, 2026-11-28.)
    ui.small_notes(true);
    let items = ui.collect(|ui| match st.tab {
        // (The agents' two first, what people come here for; typing, set
        // once and left, last: Opus's review, 2026-11-24.)
        0 => {
            notifications(ui);
            keep_going(ui);
            typing(ui);
        }
        _ => hosts(ui, st),
    });
    let pick = ui.on_view(|v, i: &usize, cx| {
        if let panel::State::Rex(st) = &mut v.state {
            st.tab = *i;
        }
        cx.notify();
    });
    let tabs: Vec<SharedString> = TABS.into_iter().map(SharedString::from).collect();
    ui.add(div().flex_1().flex().flex_col().child(TabView::new("rex-tabs", tabs, st.tab).grows().on_select(pick).child(div().flex_1().flex().flex_col().gap(px(m::SPACING)).children(items))));
}

/// Typing over a slow link (Rex's Settings menu had these two, as items).
fn typing(ui: &mut Ui) {
    ui.bbox("Typing on Hosts", |ui| {
        ui.check("Show typing immediately", ui.s.rex.show_typing_at_once, |s, v| s.rex.show_typing_at_once = v);
        ui.note("On a slow link, what you type appears at once and is checked against the host’s echo when it comes back.");
        ui.check("Use Olo’s typing helper on hosts", ui.s.rex.typing_helper, |s, v| s.rex.typing_helper = v);
        ui.note("A small program of Olo’s, put on each host by Olo Rex Client, sends what you type there in order and at once. A host’s own window says whether it has it.");
    });
}

/// What Keep It Going types to a coding agent that has stopped, as
/// Preferences ▸ Terminal has Terminal's.
fn keep_going(ui: &mut Ui) {
    ui.bbox("Keep It Going", |ui| {
        let says = ui.s.rex.keep_going_says.clone();
        let default = olo_protocol::REX_KEEP_GOING_SAYS;
        let field = ui.field("rex-keep-going-says", &says, |f| f.hint(default).name("Keep It Going says"), |s, v| s.rex.keep_going_says = v);
        let changed = says != default;
        let set_default = ui.edit_click(move |s| s.rex.keep_going_says = default.into());
        // (The field too: it keeps what's typed while it has the keyboard.)
        let shown = field;
        let use_default = move |e: &olo_kit::ClickEvent, cx: &mut olo_kit::WindowCx| {
            shown.update(cx, |f, cx| f.set_text(default.to_owned(), cx));
            set_default(e, cx);
        };
        let enabled = ui.enabled();
        // (No label: the box says what it is. "Keep It Going" three times
        // over, its box, the field's label and its note, pushed the field to
        // an edge nothing else had: Opus's review, 2026-11-24.)
        ui.add(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(m::SPACING))
                .child(div().flex_1().min_w_0().child(ui.control_of("rex-keep-going-says")))
                .child(Button::new("Use Default").id("rex-keep-going-default").enabled(enabled && changed).on_click(use_default)),
        );
        ui.note("Typed to the coding agent in a pane once its turn is over and the pane has been quiet two minutes, at most once an hour. Turned on in the Agents menu, or a pane’s or tab’s menu.");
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
        let inside = f32::from(ui.cx.viewport_size().width) - 4.0 * m::WINDOW_INSET - 2.0 * m::BOX_INSET;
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
    }

    let wide = f32::from(ui.cx.viewport_size().width) >= 720.0;
    // (No box: the tab is the hosts' alone, and a box named as the tab is
    // was a third frame round them. Their edges are where General's boxes
    // have theirs, so nothing moves from one tab to the other; and the
    // list as tall as the tab, its rows at least: Opus's review,
    // 2026-11-24.)
    let picker = ui.collect(|ui| host_picker(ui, st, host.is_some(), wide));
    let details = ui.collect(|ui| {
        fields(ui, host, st, changed_host);
        grants(ui, &st.selected, host.map(|h| if h.label.is_empty() { h.endpoint.as_str() } else { h.label.as_str() }), host.map_or(rex.local, |h| h.grants));
    });
    let picker = div().flex().flex_col().gap(px(m::STACK)).children(picker);
    let details = div().flex().flex_col().gap(px(m::STACK)).children(details);
    // (As far in from the tab's frame as General's boxes are: a box's inset
    // more on each side, with no box round it, the tab's contents jumped
    // inward on the way from General. QA 011.)
    if wide {
        ui.add(div().flex_1().flex().flex_row().gap(px(m::SECTION)).pt(px(m::BOX_INSET)).child(picker.w(px(240.0)).flex_shrink_0()).child(details.flex_1().min_w_0()));
    } else {
        ui.add(div().flex().flex_col().gap(px(m::STACK)).pt(px(m::BOX_INSET)).child(picker).child(details));
    }
}

fn host_picker(ui: &mut Ui, st: &State, removable: bool, wide: bool) {
    host_list(ui, st, wide);
    let add = ui.on_click_view(|v, cx| {
        if let panel::State::Rex(st) = &mut v.state {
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
}

fn host_list(ui: &mut Ui, st: &State, wide: bool) {
    let hosts = &ui.s.rex.hosts;
    // (A host by its name alone: its address is in the field beside the
    // list, whole. In a second column here every address was cut short,
    // "ssh://dev@build.…", which read as broken: both design reviews.)
    let rows: Rc<Vec<(SharedString, SharedString)>> = Rc::new(
        std::iter::once((words::of_text("This computer"), "".into()))
            .chain(hosts.iter().map(|h| {
                let name = if !h.label.is_empty() {
                    h.label.clone().into()
                } else if !h.endpoint.is_empty() {
                    h.endpoint.clone().into()
                } else {
                    words::of_text("New host")
                };
                (name, h.endpoint.clone().into())
            }))
            .collect(),
    );
    let ids: Vec<_> = hosts.iter().map(|h| h.id.clone()).collect();
    let (cells, names) = (rows.clone(), rows.clone());
    let list = ColumnListView::new(ui.cx, "rex-hosts", &st.list, vec![Column::new("Name", if wide { 198.0 } else { 216.0 })], rows.len(), move |_: &PanelView, cell, g| {
        cell.text(g, cells[cell.row].0.clone());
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

    #[test]
    fn a_tab_by_name_or_a_host() {
        let mut st = State::default();
        show_tab(&mut st, "hosts");
        assert_eq!((st.tab, &st.selected), (1, &Selection::Local));
        show_tab(&mut st, "General");
        assert_eq!(st.tab, 0);
        // (A Host window's Permissions…: on Hosts, at that host.)
        show_tab(&mut st, "host:far");
        assert_eq!((st.tab, &st.selected), (1, &Selection::Host("far".into())));
        show_tab(&mut st, "host:local");
        assert_eq!((st.tab, &st.selected), (1, &Selection::Local));
        // (A name it doesn't have changes nothing.)
        show_tab(&mut st, "Agents");
        assert_eq!(st.tab, 1);
    }

    #[test]
    fn kept_state_is_its_own() {
        let kept = serde_json::to_string(&Saved { rex_tab: 1, rex_selected: Selection::Host("far".into()) }).unwrap();
        assert_eq!(serde_json::from_str::<Saved>(&kept).unwrap().rex_selected, Selection::Host("far".into()));
        // Not the pane's kept state from before it had tabs (read as such,
        // by the app), nor Power's.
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
