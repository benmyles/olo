//! AirPlay & Chromecast: the receivers on the network (an Apple TV, a
//! Mac, a Chromecast, a television with either built in), pairing with an
//! AirPlay one (the code it shows on its screen, typed here), adding a
//! Chromecast (which has no pairing), checking and forgetting one, and
//! showing this computer's display on it (Ben, 2026-11-12: "proper gui
//! integration with a preferences panel … cli alone is not enough").
//!
//! The network is asked (mDNS, `olo_airplay::receivers`) on a thread of
//! its own when the panel first shows and when Search is pressed, never
//! on a timer; pairing and checking each wait on the receiver on a thread
//! of their own, so the window never does. The pairings file and the
//! plays' folder are followed (inotify): a pairing made by `olo-airplay
//! pair`, or a showing started from a window's menu, shows here at once.
//! Windows are shown from their tab's menu and Deskbar's rows (Show on
//! TV), films from Viewer and Tracker (Play On).

use std::{
    collections::HashMap,
    sync::{Arc, OnceLock},
    time::Duration,
};

use olo_airplay::{Kind, Pairing, Receiver, Speaks, cast, kept};
use olo_kit::{
    Child, Cx, ParentElement as _, Styled as _, ViewRef, WindowCx, div, metrics as m, px,
    widgets::{Button, Column, ColumnListView, EmptyState, ListModel, StringView, TextControl, TextField, TextFieldEvent, inline_warning},
};
use olo_protocol::airplay::{self as ap, Paired, Playing, Shown};
use olo_sync::Mutex;

use crate::{Msg, PanelView, form::Ui, panel};

/// How long the network is listened to for receivers.
const LOOK: Duration = Duration::from_secs(2);
/// How long a receiver is waited for at each step of pairing.
const WAIT: Duration = Duration::from_secs(10);

#[derive(Default)]
struct Shared {
    /// The receivers that answered (None until the network was first
    /// asked), and whether it's being asked now.
    found: Option<Vec<Receiver>>,
    searching: bool,
    /// Receivers paired with or added, and what plays or shows on them.
    paired: Vec<Paired>,
    plays: Vec<Playing>,
    /// What's being done to which receiver, by its key ("Pairing…").
    doing: HashMap<String, &'static str>,
    /// A receiver showing its code, waiting for it typed here (its key
    /// and name).
    asking: Option<(String, String)>,
    /// What last happened, said (true: it went wrong).
    said: Option<(bool, String)>,
}

struct Link {
    shared: Arc<Mutex<Shared>>,
    /// The pairing begun (the receiver shows its code while it's held).
    pairing: Arc<Mutex<Option<Pairing>>>,
    proxy: olo_kit::Proxy,
}

/// The key a receiver is known by here (its id, or its name).
fn key_of(r: &Receiver) -> String {
    ap::key_of(r.speaks, &r.device_id, &r.name)
}

fn kind_said(r: &Receiver) -> &'static str {
    match r.kind {
        Kind::AppleTv => "Apple TV",
        Kind::Mac => "Mac",
        Kind::Speaker => "Speaker",
        Kind::Television => "Television",
        Kind::Chromecast => "Chromecast",
    }
}

/// Test data (the layout lint): receivers named as long as real ones,
/// one paired and showing, one paired and away, a Chromecast; never the
/// network.
fn test_shared() -> Shared {
    let at = |port: u16| std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let front = Receiver::of_a_test("Front Room", at(7000));
    let tv = Receiver { kind: Kind::Television, model: "OLED65C3PUA".into(), ..Receiver::of_a_test("Living Room LG OLED65C3PUA Television", at(7001)) };
    let old = Receiver { older: true, ..Receiver::of_a_test("Projector in the Meeting Room", at(7002)) };
    let kitchen = Receiver::of_a_test_cast("Kitchen", at(8009));
    let paired = vec![
        Paired { device_id: front.device_id.clone(), name: front.name.clone(), ..Default::default() },
        Paired { device_id: "02:00:00:00:AA:01".into(), name: "Studio Mac mini (M4 Pro, 2026)".into(), ..Default::default() },
    ];
    let plays = vec![Playing {
        pid: 1,
        receiver: front.name.clone(),
        speaks: front.speaks,
        receiver_id: front.device_id.clone(),
        title: olo_kit::words::tr("The screen").into(),
        path: None,
        state: "showing".into(),
        position: None,
        duration: None,
        rate: 1.0,
        as_of: 0,
        started: 0,
        screen: None,
        live: true,
    }];
    Shared { found: Some(vec![front, tv, old, kitchen]), paired, plays, ..Default::default() }
}

/// The panel's link to the network and the files (one for the app),
/// telling the windows through `proxy` when anything changes.
fn link(proxy: olo_kit::Proxy) -> &'static Link {
    static LINK: OnceLock<Link> = OnceLock::new();
    LINK.get_or_init(|| {
        if cfg!(test) {
            return Link { shared: Arc::new(Mutex::new(test_shared())), pairing: Arc::default(), proxy };
        }
        let shared: Arc<Mutex<Shared>> = Arc::new(Mutex::new(Shared { paired: ap::paired(), plays: ap::all(), ..Default::default() }));
        let (sh, out) = (shared.clone(), proxy.clone());
        let (pairings, plays) = (ap::pairings_path(), ap::dir());
        let watch = olo_kit::watch::watch([pairings.clone(), plays.clone()], move |changed| {
            let all = changed.is_empty();
            let mut s = sh.lock().unwrap();
            if all || changed.contains(&pairings) {
                s.paired = ap::paired();
            }
            if all || changed.iter().any(|p| p.starts_with(&plays)) {
                s.plays = ap::all();
            }
            drop(s);
            out.send(Msg::Redraw);
        });
        // (The app's for as long as it runs, as the link is.)
        std::mem::forget(watch);
        Link { shared, pairing: Arc::default(), proxy }
    })
}

/// Ask the network who's there, on a thread of its own.
fn search(link: &'static Link) {
    {
        let mut s = link.shared.lock().unwrap();
        if s.searching {
            return;
        }
        s.searching = true;
    }
    link.proxy.send(Msg::Redraw);
    let _ = std::thread::Builder::new().name("airplay-search".into()).spawn(move || {
        let found = olo_airplay::receivers(LOOK);
        let mut s = link.shared.lock().unwrap();
        s.searching = false;
        match found {
            Ok(found) => s.found = Some(found),
            Err(e) => {
                tracing::warn!("airplay: the network couldn't be asked: {e}");
                s.found.get_or_insert_with(Vec::new);
                s.said = Some((true, olo_kit::words::tr("The network couldn't be asked for receivers.").into()));
            }
        }
        drop(s);
        link.proxy.send(Msg::Redraw);
    });
}

/// Something slow done to a receiver on its own thread, said as it goes
/// (`doing`) and when it's done (an error, or `done`'s words).
fn act(link: &'static Link, key: String, doing: &'static str, f: impl FnOnce() -> Result<Option<String>, String> + Send + 'static) {
    link.shared.lock().unwrap().doing.insert(key.clone(), doing);
    link.proxy.send(Msg::Redraw);
    let _ = std::thread::Builder::new().name("airplay-act".into()).spawn(move || {
        let r = f();
        let mut s = link.shared.lock().unwrap();
        s.doing.remove(&key);
        match r {
            Ok(Some(said)) => s.said = Some((false, said)),
            Ok(None) => {}
            Err(e) => s.said = Some((true, e)),
        }
        drop(s);
        link.proxy.send(Msg::Redraw);
    });
}

/// Ask the receiver to show its code (it waits for it typed here).
fn begin_pairing(link: &'static Link, r: Receiver) {
    let Some(at) = r.at() else { return };
    let key = key_of(&r);
    link.shared.lock().unwrap().said = None;
    act(link, key.clone(), "Asking…", move || {
        let p = Pairing::begin(at, &r.device_id, &r.name, WAIT).map_err(|e| olo_kit::tr!("{} didn't start pairing: {}.", r.name, e))?;
        *link.pairing.lock().unwrap() = Some(p);
        link.shared.lock().unwrap().asking = Some((key, r.name.clone()));
        Ok(None)
    });
}

/// The code typed: paired (and kept), or why not.
fn finish_pairing(link: &'static Link, code: String) {
    let Some((key, name)) = link.shared.lock().unwrap().asking.take() else { return };
    let Some(p) = link.pairing.lock().unwrap().take() else { return };
    act(link, key, "Pairing…", move || match p.finish(code.trim()) {
        Ok(_) => Ok(Some(olo_kit::tr!("Paired with {}.", name))),
        Err(e) => Err(olo_kit::tr!("Pairing with {} didn't work: {}.", name, e)),
    });
}

/// Stop pairing: the receiver takes its code down.
fn cancel_pairing(link: &'static Link) {
    link.pairing.lock().unwrap().take();
    link.shared.lock().unwrap().asking = None;
    link.proxy.send(Msg::Redraw);
}

/// Add a Chromecast to the menus: it has no code to type, so that it
/// answers is all there is to ask.
fn add(link: &'static Link, r: Receiver) {
    let Some(at) = r.at() else { return };
    link.shared.lock().unwrap().said = None;
    act(link, key_of(&r), "Adding…", move || {
        cast::check(at, WAIT).map_err(|e| format!("{}: {e}.", r.name))?;
        kept::keep(kept::Kept { device_id: r.device_id, name: r.name.clone(), credentials: String::new(), speaks: r.speaks }).map_err(|e| olo_kit::tr!("{} couldn't be added: {}.", r.name, e))?;
        Ok(Some(olo_kit::tr!("Added {}.", r.name)))
    });
}

pub struct State {
    list: ListModel,
    /// The selected receiver's key (the list reorders).
    selected: Option<String>,
    /// The network was asked when the panel first showed.
    searched: bool,
    /// The code the receiver shows, typed.
    code: Child<TextField>,
    link: &'static Link,
}

impl State {
    pub fn new(cx: &mut Cx<PanelView>) -> State {
        let link = link(olo_kit::proxy());
        let code = crate::form::text_field(cx, |f| f);
        // Return pairs with the code.
        cx.subscribe(&code, move |v: &mut PanelView, e: &TextFieldEvent, cx| {
            if matches!(e, TextFieldEvent::Entered)
                && let panel::State::AirPlay(st) = &v.state
            {
                let typed = st.code.read(cx).text().to_owned();
                if !typed.trim().is_empty() {
                    clear(st.code.downgrade(), cx);
                    finish_pairing(link, typed);
                }
            }
        });
        State { list: ListModel::new(false), selected: None, searched: false, code, link }
    }
}

/// For the layout lint: the receiver of this name chosen.
#[cfg(test)]
pub fn choose(st: &mut State, name: &str) {
    st.selected = st.link.shared.lock().unwrap().found.iter().flatten().find(|r| r.name == name).map(key_of);
}

/// For the layout lint: as many Chromecasts more, listed first, and the
/// list at its end. (A link of its own: other windows' lists stay as
/// they are.)
#[cfg(test)]
pub fn list_more(st: &mut State, more: usize, cx: &mut WindowCx) {
    let mut shared = test_shared();
    shared.found.get_or_insert_default().splice(0..0, (0..more).map(|n| Receiver::of_a_test_cast(&format!("Classroom {n}"), std::net::SocketAddr::from(([127, 0, 0, 1], 8009)))));
    st.link = Box::leak(Box::new(Link { shared: Arc::new(Mutex::new(shared)), pairing: Arc::default(), proxy: olo_kit::proxy() }));
    st.list.scroll_to_end(cx);
}

fn clear(field: ViewRef<TextField>, cx: &mut WindowCx) {
    field.update(cx, |f, cx| f.set_text("", cx));
}

fn state_of(v: &mut PanelView) -> Option<&mut State> {
    match &mut v.state {
        panel::State::AirPlay(st) => Some(st),
        _ => None,
    }
}

/// A row of the list: a receiver that answered, or one paired with or
/// added that didn't (it's off, or on another network).
#[derive(Clone)]
struct Row {
    key: String,
    /// Its id (empty: it has none).
    id: String,
    name: String,
    speaks: Speaks,
    found: Option<Receiver>,
    /// Paired with (a Chromecast, added), as it's kept.
    kept: Option<Paired>,
    /// Another row has its name and speaks the same.
    twin: bool,
}

impl Row {
    /// Whether this is where `p` plays: by the id it says, or by its name
    /// where it says none and no other row it could be has that name. One
    /// that says an id, or the address it was reached by, isn't on a
    /// receiver that has only a name: several can be called that.
    fn has(&self, p: &Playing) -> bool {
        p.speaks == self.speaks && if p.receiver_id.is_empty() { p.receiver == self.name && !self.twin } else { p.receiver_id.eq_ignore_ascii_case(&self.id) }
    }

    /// What the list says after its name, where two have it: the end of
    /// its id (nothing for one without).
    fn ending(&self) -> String {
        ap::ending(&self.id).filter(|_| self.twin).map_or_else(String::new, |end| format!(" ({end})"))
    }

    /// The receiver, if it's one to pair with (a Chromecast, to add): it's
    /// there, it isn't kept yet, and it has the pairing for it.
    fn to_pair(&self) -> Option<&Receiver> {
        self.found.as_ref().filter(|r| self.kept.is_none() && !r.older)
    }

    /// The command that shows this computer's display on it, if it's
    /// there and has a screen: on what's kept (one added by its address
    /// is by its name alone), and of those that can be that, on this one.
    fn show_command(&self) -> Option<String> {
        let found = self.found.as_ref().filter(|f| f.shows_screens)?;
        let display = Shown::Display { name: None, title: String::new() };
        self.kept.as_ref().map(|kept| ap::show_command_by_id(&kept.key(), &found.device_id, &display))
    }
}

/// Those that answered, then those paired with or added that didn't.
fn rows(found: &[Receiver], paired: &[Paired]) -> Vec<Row> {
    let mut rows: Vec<Row> = found
        .iter()
        .map(|r| {
            // (By its id before one that's kept by its name alone.)
            let kept = paired.iter().filter(|p| p.is(r.speaks, &r.device_id, &r.name)).max_by_key(|p| !p.device_id.is_empty()).cloned();
            Row { key: key_of(r), id: r.device_id.clone(), name: r.name.clone(), speaks: r.speaks, kept, found: Some(r.clone()), twin: false }
        })
        .collect();
    for p in paired {
        if !rows.iter().any(|r| r.kept.as_ref() == Some(p)) {
            rows.push(Row { key: p.key(), id: p.device_id.clone(), name: p.name.clone(), speaks: p.speaks, kept: Some(p.clone()), found: None, twin: false });
        }
    }
    for i in 0..rows.len() {
        rows[i].twin = rows.iter().enumerate().any(|(n, r)| n != i && r.name == rows[i].name && r.speaks == rows[i].speaks);
    }
    rows
}

pub fn ui(ui: &mut Ui, st: &mut State) {
    let link = st.link;
    if !st.searched {
        st.searched = true;
        if !cfg!(test) {
            search(link);
        }
    }
    let (found, searching, paired, plays, doing, asking, said) = {
        let s = link.shared.lock().unwrap();
        (s.found.clone(), s.searching, s.paired.clone(), s.plays.clone(), s.doing.clone(), s.asking.clone(), s.said.clone())
    };
    ui.add(StringView::new(olo_kit::tr!("This computer is “{}” to receivers.", olo_airplay::our_name())).dim(true));

    let rows = rows(found.as_deref().unwrap_or_default(), &paired);
    if rows.is_empty() {
        let said = if found.is_none() || searching { "Looking for receivers…" } else { "No AirPlay receivers or Chromecasts answered on this network." };
        ui.add(div().flex_1().min_h(px(120.0)).flex().child(EmptyState::new(said).icon("airplay")));
    } else {
        let at = st.selected.as_ref().and_then(|s| rows.iter().position(|r| r.key == *s));
        {
            let mut l = st.list.state_mut();
            l.selected.clear();
            if let Some(i) = at {
                l.select(i);
            }
        }
        // (What's said of the one chosen, under the list, takes its room
        // from the list.)
        if let Some(i) = at {
            st.list.keep_in_sight(i);
        }
        let columns = vec![Column::new("Receiver", 220.0), Column::new("Type", 100.0), Column::new("Status", 120.0)];
        let keys: Vec<String> = rows.iter().map(|r| r.key.clone()).collect();
        let model = st.list.clone();
        let pick = ui.on_view(move |v, _: &(), cx| {
            let row = model.state().single();
            if let Some(st) = state_of(v) {
                st.selected = row.and_then(|i| keys.get(i).cloned());
            }
            cx.notify();
        });
        // A double click (or Return) adds a Chromecast, or pairs with one
        // not paired with (the code's field takes the keyboard as its box
        // shows).
        let open = {
            let (rows, doing, field) = (rows.clone(), doing.clone(), st.code.downgrade());
            move |row: &usize, cx: &mut WindowCx| {
                if let Some(row) = rows.get(*row)
                    && let Some(r) = row.to_pair()
                    && !doing.contains_key(&row.key)
                {
                    if r.speaks == Speaks::Cast {
                        add(link, r.clone());
                    } else {
                        field.focus(cx);
                        begin_pairing(link, r.clone());
                    }
                }
            }
        };
        let (cells, doing2, plays2, asked) = (rows.clone(), doing.clone(), plays.clone(), asking.as_ref().map(|a| a.0.clone()));
        let list = ColumnListView::new(ui.cx, "airplay-receivers", &st.list, columns, rows.len(), move |_: &PanelView, cell, g| {
            let r = &cells[cell.row];
            match cell.column {
                // (A name too long for the column is cut before its end.)
                0 => cell.text_keeping(g, &r.name, &r.ending()),
                1 => cell.text(g, r.found.as_ref().map_or(if r.speaks == Speaks::Cast { "Chromecast" } else { "" }, kind_said).to_owned()),
                _ => {
                    let on: Vec<&Playing> = plays2.iter().filter(|p| r.has(p)).collect();
                    let text = match (doing2.get(&r.key), on.first(), &r.found, r.kept.is_some()) {
                        (Some(doing), ..) => olo_kit::words::tr(doing).to_owned(),
                        _ if asked.as_deref() == Some(r.key.as_str()) => olo_kit::words::tr("Showing its code").to_owned(),
                        (None, Some(p), ..) if p.paused() => olo_kit::words::tr("Paused").to_owned(),
                        (None, Some(p), ..) if p.live => olo_kit::words::tr("Showing").to_owned(),
                        (None, Some(_), ..) => olo_kit::words::tr("Playing").to_owned(),
                        (None, None, None, _) => olo_kit::words::tr("Not found").to_owned(),
                        (None, None, Some(_), true) if r.speaks == Speaks::Cast => olo_kit::words::tr("Added to menus").to_owned(),
                        (None, None, Some(_), false) if r.speaks == Speaks::Cast => olo_kit::words::tr("Not added").to_owned(),
                        (None, None, Some(_), true) => olo_kit::words::tr("Paired").to_owned(),
                        (None, None, Some(r), false) if r.older => olo_kit::words::tr("Older AirPlay").to_owned(),
                        (None, None, Some(_), false) => olo_kit::words::tr("Not paired").to_owned(),
                    };
                    cell.text(g, text);
                }
            }
        })
        .on_select(move |_window, cx| pick(&(), cx))
        .on_open(open);
        ui.add(div().flex_1().min_h(px(120.0)).child(list));
    }

    // The receiver showing its code: the code, typed.
    if let Some((_, name)) = &asking {
        let typed = st.code.read(ui.cx).text().trim().to_owned();
        let field = st.code.downgrade();
        let code_field = &st.code;
        ui.bbox("Pairing", |ui| {
            ui.label(olo_kit::tr!("Type the code “{}” shows on its screen.", name));
            ui.add(TextControl::new(ui.cx, code_field).label("Code:").divider(72.0));
            let pair = ui.on_click_view(move |v, cx| {
                if let Some(st) = state_of(v) {
                    let typed = st.code.read(cx).text().to_owned();
                    clear(st.code.downgrade(), cx);
                    finish_pairing(link, typed);
                }
            });
            ui.add(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(m::SPACING))
                    .child(Button::new("Cancel").on_click(move |_, cx| {
                        clear(field, cx);
                        cancel_pairing(link);
                    }))
                    .child(Button::new("Pair").default(true).enabled(!typed.is_empty()).on_click(pair)),
            );
        });
    }

    // What can be done with the one chosen.
    let picked = st.selected.as_ref().and_then(|k| rows.iter().find(|r| r.key == *k)).cloned();
    // (Cast has no pairing: any device on the network can say it is this
    // one, however long ago it was added.)
    if let Some(r) = picked.as_ref().filter(|r| r.speaks == Speaks::Cast) {
        ui.add(inline_warning(olo_kit::tr!("Use “{}” only on a network you trust. Another device there could answer in its place and get what you play or show.", r.name)));
    }
    let too_old = picked.as_ref().filter(|r| r.kept.is_none() && r.found.as_ref().is_some_and(|f| f.older)).map(|r| r.name.clone());
    let mut row = div().flex().flex_row().items_center().gap(px(m::SPACING)).child(Button::new(if searching { "Searching…" } else { "Search" }).enabled(!searching).on_click(move |_, _| search(link)));
    if let Some(r) = picked {
        let busy = doing.contains_key(&r.key) || asking.is_some();
        let on: Vec<Playing> = plays.iter().filter(|p| r.has(p)).cloned().collect();
        match (&r.found, r.kept.clone()) {
            (Some(found), None) if found.speaks == Speaks::Cast => {
                let found = found.clone();
                row = row.child(Button::new("Add").default(asking.is_none()).enabled(!busy).on_click(move |_, _| add(link, found.clone())));
            }
            // (While one shows its code, its box has the buttons.)
            (Some(found), None) if asking.is_none() && r.to_pair().is_some() => {
                let (found, field) = (found.clone(), st.code.downgrade());
                row = row.child(Button::new("Pair…").default(true).enabled(!busy).on_click(move |_, cx| {
                    field.focus(cx);
                    begin_pairing(link, found.clone());
                }));
            }
            (found, Some(kept)) => {
                if !on.is_empty() {
                    row = row.child(Button::new("Stop").on_click(move |_, _| {
                        for p in &on {
                            let _ = olo_xdg::spawn_detached(&format!("olo-airplay stop --pid {}", p.pid));
                        }
                    }));
                } else if let Some(show) = r.show_command() {
                    row = row.child(Button::new("Show Display").default(true).enabled(!busy).on_click(move |_, _| {
                        if let Err(e) = olo_xdg::spawn_detached(&show) {
                            tracing::warn!("airplay: couldn't show the display: {e}");
                        }
                    }));
                }
                if let Some(f) = found.clone() {
                    let key = r.key.clone();
                    row = row.child(Button::new("Check").enabled(!busy).on_click(move |_, _| {
                        let f = f.clone();
                        link.shared.lock().unwrap().said = None;
                        act(link, key.clone(), "Checking…", move || {
                            let at = f.at().ok_or_else(|| olo_kit::tr!("{} didn't say where it is.", f.name))?;
                            if f.speaks == Speaks::Cast {
                                cast::check(at, WAIT).map_err(|e| format!("{}: {e}.", f.name))?;
                                return Ok(Some(olo_kit::tr!("{} answers.", f.name)));
                            }
                            let k = kept::of(f.speaks, &f.device_id, &f.name).ok_or_else(|| olo_kit::tr!("{} isn't paired with.", f.name))?;
                            olo_airplay::check(at, &k, WAIT).map_err(|e| format!("{}: {e}.", f.name))?;
                            Ok(Some(olo_kit::tr!("{} knows this computer.", f.name)))
                        });
                    }));
                }
                let (key, name, speaks) = (r.key.clone(), r.name.clone(), r.speaks);
                row = row.child(Button::new("Forget").enabled(!busy).on_click(move |_, _| {
                    let (kept, name) = (kept.clone(), name.clone());
                    act(link, key.clone(), "Forgetting…", move || {
                        // (One that isn't kept any more is forgotten too.)
                        kept::forget(kept.speaks, &kept.device_id, &kept.name).map_err(|e| olo_kit::tr!("{} couldn't be forgotten: {}.", name, e))?;
                        Ok(Some(match speaks {
                            Speaks::Cast => olo_kit::tr!("Forgot {}: add it again to use it.", name),
                            Speaks::AirPlay => olo_kit::tr!("Forgot {}: pair with it again to use it.", name),
                        }))
                    });
                }));
            }
            _ => {}
        }
    }
    ui.add(row);
    if let Some(name) = too_old {
        ui.note(olo_kit::tr!("{} only has an older AirPlay, which Olo can't send to.", name));
    }
    // (In as many lines as it takes: what went wrong is a sentence.)
    match said {
        Some((true, wrong)) => ui.problem_note(wrong),
        Some((false, done)) => ui.note(done),
        None => {}
    }
    ui.note("Show a window from its tab's menu (right-click its title) or its row in Deskbar: Show on TV. Play a film from Viewer or Tracker: Play On.");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pairing is offered with a receiver that's there, isn't paired with
    /// and has the pairing for it.
    #[test]
    fn who_can_be_paired_with() {
        let tv = Receiver::of_a_test("Front Room", std::net::SocketAddr::from(([127, 0, 0, 1], 7000)));
        let paired = Paired { device_id: tv.device_id.clone(), name: tv.name.clone(), speaks: tv.speaks };
        let offered = |found: &[Receiver], paired: &[Paired]| rows(found, paired)[0].to_pair().is_some();
        assert!(offered(std::slice::from_ref(&tv), &[]));
        assert!(!offered(std::slice::from_ref(&tv), std::slice::from_ref(&paired)));
        assert!(!offered(&[], &[paired]));
        assert!(!offered(&[Receiver { older: true, ..tv }], &[]));
    }

    /// Two Chromecasts of one name: each has a name of its own in the
    /// list, and what plays on one is said of that one, and stopped
    /// there, not on the other. What doesn't say which it's on is said
    /// of neither, but of one that's alone.
    #[test]
    fn what_plays_is_on_one_of_two_with_one_name() {
        let cast = |id: &str, name: &str| Paired { device_id: id.into(), name: name.into(), speaks: Speaks::Cast };
        let (one, other, den) = (cast("c4d1e07a9b3f3f2a", "Living Room"), cast("5e0c7b1281c0", "Living Room"), cast("0123abcd", "Den"));
        let there = Receiver { device_id: one.device_id.clone(), ..Receiver::of_a_test_cast("Living Room", std::net::SocketAddr::from(([127, 0, 0, 1], 8009))) };
        // (Kept by its name alone too, it's the one with its id.)
        let both = super::rows(std::slice::from_ref(&there), &[cast("", "Living Room"), one.clone()]);
        assert_eq!(both.iter().map(|r| r.kept.as_ref().unwrap().device_id.as_str()).collect::<Vec<_>>(), [one.device_id.as_str(), ""]);
        let rows = rows(&[there], &[den, other, one]);
        assert_eq!(rows.iter().map(|r| r.name.clone() + &r.ending()).collect::<Vec<_>>(), ["Living Room (3F2A)", "Den", "Living Room (81C0)"]);
        let on_any = |rows: &[Row], receiver: &str, id: &str| {
            let play = Playing { receiver: receiver.into(), receiver_id: id.into(), speaks: Speaks::Cast, ..test_shared().plays.remove(0) };
            rows.iter().map(|r| r.has(&play)).collect::<Vec<_>>()
        };
        let on = |receiver: &str, id: &str| on_any(&rows, receiver, id);
        assert_eq!(on("Living Room", "5E0C7B1281C0"), [false, false, true]);
        assert_eq!(on("Living Room", ""), [false; 3]);
        assert_eq!(on("Den", ""), [false, true, false]);
        // One reached by its address isn't the one that's kept.
        assert_eq!(on("Den", "cast:192.0.2.7"), [false; 3]);
        // Nor is it one kept by its name alone, which two at two addresses
        // would both be: only a play that says nothing else is.
        let named = super::rows(&[], &[cast("", "Den")]);
        assert_eq!(["cast:192.0.2.7", "cast:192.0.2.8", "0123abcd", ""].map(|id| on_any(&named, "Den", id)[0]), [false, false, false, true]);
        // Several that are there can be it: the display is shown on the
        // one that's chosen, by the id it announces, or as the one that
        // announces none.
        let mut there = [8009, 8010, 8011].map(|port| Receiver::of_a_test_cast("Den", ([192, 0, 2, 7], port).into()));
        there[2].device_id.clear();
        let shown = super::rows(&there, &[cast("", "Den")]).iter().map(|r| r.show_command().unwrap()).collect::<Vec<_>>();
        assert_eq!(shown, there.map(|r| format!("olo-airplay show --notify --on 'cast:Den' --id '{}'", r.device_id)));
        assert_eq!(named[0].show_command(), None);
    }
}
