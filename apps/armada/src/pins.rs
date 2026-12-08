//! Agent Pins: small windows of the agents' own making, pinned in a tab (Ben, 2026-12-04:
//! "the agents themselves are able to generate custom widgets to pin e.g. a 'Standup'
//! widget or a 'Burn Down' widget … build them up from primitives/building blocks with
//! the view layer and the data json layer … like rex panes that agents create but more
//! native so they can fully customize and control the ux even making it interactive so
//! that there can be forms etc on there or buttons that when clicked get sent back to
//! the agent that owns that widget").
//!
//! A pin is two layers of JSON its agent sets with `oa pin` (`olo_armada_proto::PinInfo`):
//!
//! - **the view**, a tree of blocks, each `{"type": …}`: `column` and `row` (`children`),
//!   `heading`, `text`, `stat` (a figure under its label), `progress`, `list`, `table`,
//!   `grid` (rows of words and buttons that wrap, the kit's `WrapTable`), `chart` (lines
//!   over `labels`), `picture` and `pictures` (the pin's own, `pin_pictures`), `command`
//!   (a line to copy, never run), `divider`, and what a person fills in and presses:
//!   `field`, `checkbox`, `select`, `button`;
//! - **the data**, which a string of the view reads with `{{path.to.value}}`: alone, the
//!   value itself (a list's items, a chart's values); among other words, its text.
//!
//! Every block is drawn with the kit's own controls, so a pin looks like the rest of Olo
//! in every look and at every scale, and is read and driven by agents as any window is.
//! A button says its `action` to the pin's owner, with what the pin's fields hold
//! (`Request::PinAction`: the daemon types it to that agent as the person's own words);
//! one in a grid's row says the row's `key` too, and the row says it was pressed, its
//! buttons off, until the pin is set again.
//! A block the app doesn't know is said where it would be, for its agent to see.
//!
//! A pin sits in the tab's columns, or across the whole tab above them where its agent
//! asks (`oa pin set --wide on`) or the person chooses it (its menu's Full Width: theirs
//! wins, kept by the daemon, `Request::PinPlace`).

use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::Arc;

use olo_armada_proto::PinInfo;
use olo_kit::{
    ClipboardItem, MouseDownEvent, Pixels, Point, ScrollHandle,
    widgets::{BBox, Graph, ScrollView, Series, WrapColumn, WrapTable, separator},
};
use serde_json::Value;

use super::*;
use crate::pin_pictures::{self, Decoded, Failure, PictureWindow, PinPictures, Shown, Start};

/// What the tab keeps between two drawings of it: what the person has put in each pin's
/// controls, by pin and by the control's id, and each table's list.
#[derive(Default)]
pub struct PinsPane {
    fields: HashMap<(String, String), Child<TextField>>,
    checks: HashMap<(String, String), bool>,
    choices: HashMap<(String, String), usize>,
    tables: HashMap<(String, usize), ListModel>,
    scroll: ScrollHandle,
    /// The pins' pictures, fetched and made.
    pictures: PinPictures,
    /// Rows of grids pressed, by pin, the grid's place among the pin's grids and the row's
    /// key, until the pin is set again: this app's own, gone at its restart and unseen by
    /// another.
    pressed: HashMap<(String, usize, String), Pressed>,
    /// The grids of the pin being drawn so far: each grid's place.
    grids: usize,
    /// The connections this app has taken so far: a failure met on another is tried again.
    pub(crate) link: u64,
    /// The grid row whose cells are being drawn.
    row: Option<RowDrawn>,
    /// What is drawn came out of the pin's data, not its view: its words are as they are,
    /// never read against the data again.
    literal: bool,
    /// A command block whose Copy was just pressed, by its id: it says "Copied" a while.
    copied: Option<String>,
    /// Each command block's scroller and its longest line, by pin and place.
    commands: HashMap<(String, usize), CommandKept>,
}

/// A grid row's button pressed: its label, who is told, and the pin's stamps then (set
/// again, it is another pin's rows); `told` once the daemon has said it was.
pub(crate) struct Pressed {
    label: String,
    owner: String,
    stamps: (i64, i64),
    told: bool,
}

/// The grid row being drawn: its grid's place, its key; whether its buttons are off
/// (pressed, or its press on its way); and how many of its buttons are drawn so far (each
/// its own id).
pub(crate) struct RowDrawn {
    grid: usize,
    key: String,
    held: bool,
    buttons: usize,
}

/// A command block's: its scroller, and its longest line's width with the words it was
/// measured for (by their hash).
#[derive(Default)]
pub(crate) struct CommandKept {
    scroll: ScrollHandle,
    measured: Option<(u64, f32)>,
}

/// How long a command's Copy says "Copied".
const COPIED_FOR: std::time::Duration = std::time::Duration::from_secs(2);

impl PinsPane {
    /// The pins' text fields ([`ArmadaApp::edit_field`]).
    pub(crate) fn fields(&self) -> impl Iterator<Item = &Child<TextField>> {
        self.fields.values()
    }
}

#[derive(Clone)]
pub enum PinsMsg {
    Check(String, String, bool),
    Choose(String, String, usize),
    /// A pin's button: the pin, the action it says, the grid row it is in (its grid's
    /// place in the pin, its key), and its label.
    Press {
        pin: String,
        action: String,
        row: Option<(usize, String)>,
        label: String,
    },
    Remove(String),
    /// A pin's own menu, asked for over it (the right button): which pin, and where.
    Context(String, Point<Pixels>),
    /// Where a pin sits, the person's choice: across the whole tab, or in the columns.
    Place(String, bool),
    Typed,
    /// The daemon's answer to a grid row's press (pin, row, who is told): told, or refused
    /// in its words (none: the connection's trouble, said on the status line).
    Answered {
        pin: String,
        row: (usize, String),
        owner: String,
        told: Result<(), Option<String>>,
    },
    /// A picture's bytes came, checked (by its SHA-256), or why not.
    Fetched(String, Result<Arc<Vec<u8>>, Failure>),
    /// A picture made at a device size, or why it couldn't be.
    Made(String, (u32, u32), Result<Arc<olo_kit::RenderImage>, String>),
    /// A picture's size (by its SHA-256) has rested.
    Rested(String, (u32, u32)),
    /// A picture opened whole (by its SHA-256), titled; and its window's, decoded.
    OpenPicture(String, String),
    Opened(String, Result<Arc<Decoded>, String>),
    /// A command block's Copy: its id, and its words.
    Copy(String, String),
    CopiedEnd(String),
}

/// The value at `path` of `data` ("sprint.days.0": keys, and places in lists).
fn lookup<'a>(data: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').map(str::trim).filter(|key| !key.is_empty()).try_fold(data, |at, key| match at {
        Value::Object(map) => map.get(key),
        Value::Array(list) => key.parse::<usize>().ok().and_then(|i| list.get(i)),
        _ => None,
    })
}

/// A value as a pin writes it: text as it is, a whole number without its ".0".
fn said(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Number(n) => match n.as_f64() {
            Some(v) if v.fract() == 0.0 && v.abs() < 1e15 => format!("{v:.0}"),
            Some(v) => format!("{}", (v * 100.0).round() / 100.0),
            None => n.to_string(),
        },
        Value::Bool(yes) => if *yes { "yes" } else { "no" }.into(),
        other => other.to_string(),
    }
}

/// What a string of the view means, with `data`: `{{path}}` alone is the value there (a
/// list stays a list); among other words each `{{path}}` is that value's text. What a
/// path doesn't find is nothing.
fn bound(data: &Value, text: &str) -> Value {
    let whole = text.trim();
    if let Some(path) = whole.strip_prefix("{{").and_then(|rest| rest.strip_suffix("}}"))
        && !path.contains("{{")
    {
        return lookup(data, path).cloned().unwrap_or(Value::Null);
    }
    let mut out = String::new();
    let mut rest = text;
    while let Some(open) = rest.find("{{") {
        out.push_str(&rest[..open]);
        match rest[open + 2..].find("}}") {
            Some(close) => {
                out.push_str(&lookup(data, &rest[open + 2..open + 2 + close]).map(said).unwrap_or_default());
                rest = &rest[open + 2 + close + 2..];
            }
            None => {
                out.push_str(&rest[open..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    Value::String(out)
}

/// A value, with the data read into it where it is a string of the view (`data`); as it
/// is where it came out of the data (none).
fn bound_value(data: Option<&Value>, value: &Value) -> Value {
    match (value, data) {
        (Value::String(text), Some(data)) => bound(data, text),
        (other, _) => other.clone(),
    }
}

/// A block's property, as [`bound_value`] reads it.
fn prop(block: &Value, data: Option<&Value>, key: &str) -> Value {
    block.get(key).map_or(Value::Null, |value| bound_value(data, value))
}

fn prop_text(block: &Value, data: Option<&Value>, key: &str) -> String {
    said(&prop(block, data, key))
}

fn prop_number(block: &Value, data: Option<&Value>, key: &str) -> Option<f64> {
    match prop(block, data, key) {
        Value::Number(n) => n.as_f64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

fn prop_flag(block: &Value, key: &str) -> bool {
    block.get(key).and_then(Value::as_bool).unwrap_or(false)
}

/// How deep a view's blocks may nest, and how many a pin may have: a view from an agent
/// is drawn whatever it is.
const DEEPEST: usize = 12;
const MOST_BLOCKS: usize = 400;

/// The most lines a command shows (one longer isn't offered to copy), and the most it is
/// high, scrolled past that.
const COMMAND_LINES: usize = 500;
const COMMAND_ROWS: usize = 12;

/// Whether `c` doesn't show in a command's line as what it is: [`files::hidden`]'s (a
/// control, a mark that turns text's direction, a space of no width), and a line or
/// paragraph separator, the Arabic letter mark and a tag (U+E0000–U+E007F), which no font
/// draws.
///
/// [`files::hidden`]: olo_armada_proto::files::hidden
fn unseen(c: char) -> bool {
    olo_armada_proto::files::hidden(c) || matches!(c, '\u{2028}' | '\u{2029}' | '\u{061c}' | '\u{e0000}'..='\u{e007f}')
}

/// Whether `c` is a letter of a script written right to left. The kit draws a line's words
/// left to right, each in its own script's direction (it has no bidirectional ordering), so
/// a line that holds one doesn't read in the order it is copied.
fn right_to_left(c: char) -> bool {
    matches!(unicode_bidi::bidi_class(c), unicode_bidi::BidiClass::R | unicode_bidi::BidiClass::AL)
}

/// A command's line as it is drawn: a tab to the next eighth column, and each character
/// that doesn't show ([`unseen`]) as itself, "<U+202E>".
fn shown_line(line: &str) -> String {
    let mut out = String::new();
    let mut column = 0;
    for c in line.chars() {
        if c == '\t' {
            let to = (column / 8 + 1) * 8;
            out.extend(std::iter::repeat_n(' ', to - column));
            column = to;
        } else if unseen(c) {
            let mark = format!("<U+{:04X}>", u32::from(c));
            column += mark.chars().count();
            out.push_str(&mark);
        } else {
            out.push(c);
            column += 1;
        }
    }
    out
}

/// The widest a chart is drawn in a wide pin, in points.
const WIDE_CHART: f32 = 960.0;
/// The most a grid shows: rows, then "and N more"; columns.
const GRID_ROWS: usize = 50;
const GRID_COLUMNS: usize = 8;

/// Whether a grid's cell is its row's buttons: a button, or buttons alone.
fn is_buttons(cell: &Value) -> bool {
    let button = |b: &Value| b.get("type").and_then(Value::as_str) == Some("button");
    match cell {
        Value::Array(blocks) => !blocks.is_empty() && blocks.iter().all(button),
        other => button(other),
    }
}

/// The size of the words a grid's cell begins with, and whether they are monospaced; none
/// where it begins with anything else (a button, a picture, a chart) or holds nothing.
fn first_words(cell: &Value) -> Option<(f32, bool)> {
    match cell {
        Value::Null => None,
        Value::Array(blocks) => blocks.first().and_then(first_words),
        Value::Object(map) => match map.get("type").and_then(Value::as_str) {
            None | Some("text") => Some((if prop_flag(cell, "small") { style::SMALL_SIZE } else { style::PLAIN_SIZE }, prop_flag(cell, "mono"))),
            Some(_) => None,
        },
        _ => Some((style::PLAIN_SIZE, false)),
    }
}

/// A `pictures` block's cell in a wide pin, and the least width two of a before-and-after
/// pair stand side by side in.
const PICTURE_CELL: f32 = 320.0;
const PAIR_BESIDE: f32 = 480.0;

/// How far a field's or a pop-up's label is over it. A figure's is two points nearer:
/// its line is two points taller than a control, so the labels of a figure and a pop-up
/// side by side are level (they were 3 pixels apart).
const LABEL_OVER: f32 = 5.0;

impl ArmadaApp {
    /// The text field of a pin's `field` block is there (made the first time it is drawn,
    /// with what the block says it starts as), and kept for as long as the pin is.
    fn pin_field(&mut self, pin: &str, id: &str, hint: String, starts: String, cx: &mut Cx<Self>) -> (String, String) {
        let key = (pin.to_owned(), id.to_owned());
        if !self.pins_pane.fields.contains_key(&key) {
            let name = id.to_owned();
            let field = cx.new_view(|_| TextField::new().name(name).hint(hint).with_text(starts));
            cx.subscribe(&field, |this, event: &TextFieldEvent, cx| {
                if matches!(event, TextFieldEvent::Changed | TextFieldEvent::Typed(_)) {
                    this.message(Msg::Pins(PinsMsg::Typed), cx);
                }
            });
            self.pins_pane.fields.insert(key.clone(), field);
        }
        key
    }

    pub(crate) fn pins_message(&mut self, msg: PinsMsg, cx: &mut Cx<Self>) {
        match msg {
            PinsMsg::Typed => {}
            PinsMsg::Check(pin, id, on) => {
                self.pins_pane.checks.insert((pin, id), on);
                cx.invalidate();
            }
            PinsMsg::Choose(pin, id, chosen) => {
                self.pins_pane.choices.insert((pin, id), chosen);
                cx.invalidate();
            }
            PinsMsg::Press { pin, action, row, label } => {
                let Some(tree_id) = self.active_tree.clone() else { return };
                // What the pin's controls hold, by their ids.
                let mut values = serde_json::Map::new();
                for ((of, id), field) in &self.pins_pane.fields {
                    if *of == pin {
                        values.insert(id.clone(), Value::String(field.read(cx).text().to_owned()));
                    }
                }
                for ((of, id), on) in &self.pins_pane.checks {
                    if *of == pin {
                        values.insert(id.clone(), Value::Bool(*on));
                    }
                }
                if let Some(info) = self.pins.iter().find(|p| p.name == pin) {
                    let mut options: HashMap<String, Vec<String>> = HashMap::new();
                    collect_selects(&info.view, Some(&info.data), &mut options, 0);
                    for ((of, id), chosen) in &self.pins_pane.choices {
                        if *of == pin
                            && let Some(option) = options.get(id).and_then(|o| o.get(*chosen))
                        {
                            values.insert(id.clone(), Value::String(option.clone()));
                        }
                    }
                }
                let owner = self.pins.iter().find(|p| p.name == pin).map(|p| p.owner.clone()).unwrap_or_default();
                let Some((grid, row)) = row else {
                    self.run_daemon_action(Request::PinAction { tree_id, name: pin, action, values: Value::Object(values) }, olo_kit::tr!("Told {}.", owner), cx);
                    return;
                };
                // (Pressed again before it was drawn off, two clicks in one frame: asked once.)
                let stamps = self.pins.iter().find(|p| p.name == pin).map(|p| (p.updated_at, p.data_updated_at)).unwrap_or_default();
                let key = (pin.clone(), grid, row.clone());
                if self.pins_pane.pressed.get(&key).is_some_and(|p| p.stamps == stamps) {
                    return;
                }
                // (A row's: its buttons off while the daemon is asked, marked pressed only
                // once it says its agent was told. Refused, or never answered, it stands as
                // it was, and the person can press again.)
                let Some(conn) = self.conn.clone() else {
                    self.say(olo_kit::tr!("Not connected to olo-armadad.").to_owned(), true, cx);
                    cx.invalidate();
                    return;
                };
                values.insert("row".into(), Value::String(row.clone()));
                self.pins_pane.pressed.insert(key, Pressed { label, owner: owner.clone(), stamps, told: false });
                let (messenger, from) = (cx.messenger(), Arc::downgrade(&conn));
                let request = Request::PinAction { tree_id, name: pin.clone(), action, values: Value::Object(values) };
                cx.work(
                    move || match conn.call_reply(request) {
                        Ok(reply) if reply.ok => Ok(()),
                        Ok(reply) => Err(Some(reply.error.unwrap_or_else(|| "daemon error".into()))),
                        Err(trouble) => {
                            messenger.send(Msg::CallTrouble(from, trouble));
                            Err(None)
                        }
                    },
                    move |told| Msg::Pins(PinsMsg::Answered { pin, row: (grid, row), owner, told }),
                );
                cx.invalidate();
            }
            PinsMsg::Answered { pin, row: (grid, row), owner, told } => {
                let key = (pin, grid, row);
                match told {
                    // (Said though the pin was set again meanwhile, its row gone with it.)
                    Ok(()) => {
                        if let Some(pressed) = self.pins_pane.pressed.get_mut(&key) {
                            pressed.told = true;
                        }
                        self.say(olo_kit::tr!("Told {}.", owner), false, cx);
                    }
                    Err(why) => {
                        self.pins_pane.pressed.remove(&key);
                        if let Some(why) = why {
                            self.say(why, true, cx);
                        }
                    }
                }
                cx.invalidate();
            }
            PinsMsg::Place(pin, wide) => {
                let Some(tree_id) = self.active_tree.clone() else { return };
                let said = if wide { olo_kit::tr!("It sits across the whole tab now.") } else { olo_kit::tr!("It sits in the columns now.") };
                self.run_daemon_action(Request::PinPlace { tree_id, name: pin, wide: Some(wide) }, said.to_owned(), cx);
            }
            PinsMsg::Fetched(sha256, got) => {
                self.pins_pane.pictures.fetched(&sha256, got);
                cx.invalidate();
            }
            PinsMsg::Made(sha256, device, img) => {
                self.pins_pane.pictures.made(&sha256, device, img);
                self.make_pictures(cx);
                cx.invalidate();
            }
            PinsMsg::Rested(sha256, device) => {
                self.pins_pane.pictures.rested(&sha256, device);
                self.make_pictures(cx);
            }
            PinsMsg::OpenPicture(sha256, title) => {
                // (Decoded for its window on a worker; the window holds it while it is open.)
                if let Some(bytes) = self.pins_pane.pictures.bytes(&sha256) {
                    cx.work(move || pin_pictures::decode(&bytes).map(Arc::new), move |decoded| Msg::Pins(PinsMsg::Opened(title, decoded)));
                }
            }
            PinsMsg::Opened(title, decoded) => match decoded {
                Ok(decoded) => PictureWindow::open(decoded, title),
                Err(why) => self.say(olo_kit::tr!("This picture can’t be shown: {}.", why), true, cx),
            },
            PinsMsg::Copy(id, words) => {
                olo_kit::clipboard::write(ClipboardItem::new_string(words));
                self.pins_pane.copied = Some(id.clone());
                cx.after(COPIED_FOR, Msg::Pins(PinsMsg::CopiedEnd(id)));
                cx.invalidate();
            }
            PinsMsg::CopiedEnd(id) => {
                if self.pins_pane.copied.as_deref() == Some(id.as_str()) {
                    self.pins_pane.copied = None;
                    cx.invalidate();
                }
            }
            PinsMsg::Context(pin, at) => {
                // (Removing a pin is in its menu: a link for it in every pin's frame was
                // a standing button on something that needs nothing done. Where it sits
                // is there too, off where the daemon is older than places.)
                let view = cx.view_ref();
                let wide = self.pins.iter().find(|p| p.name == pin).is_some_and(PinInfo::is_wide);
                let places = self.status.as_ref().is_some_and(|s| s.pins >= 1);
                let mut full = Menu::new("Pin").item("Full Width", "wide").checked(wide).enabled(places);
                if !places {
                    let said = match self.host_label() {
                        Some(host) => olo_kit::tr!("Update Olo on {} to place pins.", host),
                        None => olo_kit::words::tr("Update Olo on the host to place pins.").to_owned(),
                    };
                    full = full.detail(said);
                }
                olo_kit::menu::context_menu(cx, full.separator().item("Remove Pin", "remove"), at, move |command, wcx| match command {
                    "remove" => view.send(wcx, Msg::Pins(PinsMsg::Remove(pin.clone()))),
                    "wide" => view.send(wcx, Msg::Pins(PinsMsg::Place(pin.clone(), !wide))),
                    _ => {}
                });
            }
            PinsMsg::Remove(pin) => {
                let Some(tree_id) = self.active_tree.clone() else { return };
                let title = self.pins.iter().find(|p| p.name == pin).map(|p| p.title.clone()).unwrap_or_else(|| pin.clone());
                self.pins_pane.fields.retain(|(of, _), _| *of != pin);
                self.pins_pane.checks.retain(|(of, _), _| *of != pin);
                self.pins_pane.choices.retain(|(of, _), _| *of != pin);
                self.pins_pane.tables.retain(|(of, _), _| *of != pin);
                self.pins_pane.pressed.retain(|(of, _, _), _| *of != pin);
                self.pins_pane.commands.retain(|(of, _), _| *of != pin);
                self.run_daemon_action(Request::PinRemove { tree_id, name: pin }, format!("Removed “{title}”. Its agent can pin it again."), cx);
            }
        }
    }

    /// One block of a pin's view, `width` across; `count` the blocks drawn so far.
    fn pin_block(&mut self, cx: &mut Cx<Self>, pin: &PinInfo, block: &Value, width: f32, count: &mut usize, depth: usize) -> Element {
        *count += 1;
        let data = self.binding(pin);
        let kind = block.get("type").and_then(Value::as_str).unwrap_or("");
        let note = |what: String| StringView::new(what).small(true).dim(true).wrap(true).into_element();
        if depth > DEEPEST || *count > MOST_BLOCKS {
            return note("(The rest of this pin is too deep or too long to draw.)".into());
        }
        let p = theme::palette();
        match kind {
            "column" | "row" => {
                let children: Vec<Value> = block.get("children").and_then(Value::as_array).cloned().unwrap_or_default();
                if kind == "column" || children.is_empty() {
                    let mut col = div().flex().flex_col().gap(px(m::STACK)).w_full();
                    for child in &children {
                        col = col.child(self.pin_block(cx, pin, child, width, count, depth + 1));
                    }
                    return col.into_element();
                }
                // A row: its children share it (a button, as wide as its words, and to the
                // right where the row says `"align": "end"`).
                let gap = m::SPACING;
                let is_button = |c: &Value| c.get("type").and_then(Value::as_str) == Some("button");
                let buttons = children.iter().filter(|c| is_button(c)).count();
                let others = children.len() - buttons;
                // (What its buttons take, as wide as their words.)
                let buttons_w: f32 = children
                    .iter()
                    .filter(|c| is_button(c))
                    .map(|c| (f32::from(style::text_width(SharedString::from(prop_text(c, data, "label")), style::PLAIN_SIZE, style::ui_font(FontWeight::NORMAL))) + 30.0).max(72.0))
                    .sum::<f32>()
                    + gap * (buttons.max(1) - 1) as f32;
                // (Words beside words are set at their tops: at their feet, a short one
                // beside a long one stood at the long one's last line. Beside a control,
                // at their feet, where its label ends and it begins.)
                let control = |c: &Value| matches!(c.get("type").and_then(Value::as_str), Some("button" | "field" | "checkbox" | "select"));
                let controls = children.iter().any(control);
                let aligned = |row: olo_kit::Element| match block.get("align").and_then(Value::as_str) {
                    Some("end") => row.justify_end().items_center(),
                    Some("center") => row.justify_center().items_center(),
                    _ if controls => row.items_end(),
                    _ => row.items_start(),
                };
                // (A pin too narrow for its fields beside its buttons has the buttons
                // under them: a check box ran under the button after it in a third of
                // the screen's width. Buttons too many for one line go on to the next.)
                let beside = buttons == 0 || others == 0 || width - buttons_w - gap * others as f32 >= others as f32 * 84.0;
                if !beside {
                    let each = ((width - gap * (others as f32 - 1.0)) / others as f32).max(60.0);
                    let mut fields = div().flex().flex_row().items_end().gap(px(gap)).w_full();
                    let mut pressed = aligned(div().flex().flex_row().flex_wrap().gap(px(gap)).w_full());
                    for child in &children {
                        if is_button(child) {
                            pressed = pressed.child(div().flex_shrink_0().child(self.pin_block(cx, pin, child, width, count, depth + 1)));
                        } else {
                            fields = fields.child(div().flex_1().min_w_0().child(self.pin_block(cx, pin, child, each, count, depth + 1)));
                        }
                    }
                    return div().flex().flex_col().gap(px(m::STACK)).w_full().child(fields).child(pressed).into_element();
                }
                let sharing = others.max(1) as f32;
                let each = ((width - gap * (children.len() as f32 - 1.0) - buttons_w) / sharing).max(60.0);
                let mut row = aligned(div().flex().flex_row().gap(px(gap)).w_full());
                if others == 0 {
                    row = row.flex_wrap();
                }
                for child in &children {
                    // (A button has the room its words take, kept for it above: held to
                    // the others' share, its words were cut beside room to spare.)
                    let drawn = self.pin_block(cx, pin, child, if is_button(child) { width } else { each }, count, depth + 1);
                    row = row.child(if is_button(child) { div().flex_shrink_0().child(drawn) } else { div().flex_1().min_w_0().child(drawn) });
                }
                row.into_element()
            }
            "heading" => StringView::new(prop_text(block, data, "text")).bold(true).wrap(true).into_element(),
            "text" => {
                let mut text = StringView::new(prop_text(block, data, "text"))
                    .wrap(true)
                    .small(prop_flag(block, "small"))
                    .dim(prop_flag(block, "dim"))
                    .mono(prop_flag(block, "mono"))
                    .bold(prop_flag(block, "bold"));
                text = match block.get("tone").and_then(Value::as_str) {
                    Some("warning") => text.color(warning_ink_on(p.panel_background, &p)),
                    Some("error") => text.color(style::c(olo_theme::readable(p.failure, p.panel_background, 4.5))),
                    _ => text,
                };
                text.into_element()
            }
            "stat" => {
                let unit = prop_text(block, data, "unit");
                let value = prop_text(block, data, "value");
                let figure = if unit.is_empty() { value } else { format!("{value} {unit}") };
                // (A figure too long for its share of a narrow row is set smaller before it
                // is cut: "23 poin…" in a third of the screen's width.)
                let big = style::LEAD_SIZE + 3.0;
                let fits = |size: f32| f32::from(style::text_width(SharedString::from(figure.clone()), size, style::ui_font(FontWeight::BOLD))) <= width - 2.0;
                let figure_size = if fits(big) { big } else { style::LEAD_SIZE };
                // (The figure a little under its label: set right against it, the two read
                // as one crowded thing.)
                div()
                    .flex()
                    .flex_col()
                    .gap(px(LABEL_OVER - 2.0))
                    .w_full()
                    .child(StringView::new(prop_text(block, data, "label")).small(true).dim(true).cut(true).height(m::LABEL_ROW))
                    .child(StringView::new(if figure.is_empty() { "—".to_owned() } else { figure }).bold(true).size(figure_size).cut(true).height(26.0))
                    .into_element()
            }
            "progress" => {
                let value = prop_number(block, data, "value").unwrap_or(0.0);
                let max = prop_number(block, data, "max").filter(|m| *m > 0.0).unwrap_or(100.0);
                let label = prop_text(block, data, "label");
                let figure = if block.get("max").is_some() {
                    format!("{} of {}", said(&serde_json::json!(value)), said(&serde_json::json!(max)))
                } else {
                    format!("{:.0}%", (value / max * 100.0).clamp(0.0, 100.0))
                };
                let fraction = (value / max) as f32;
                let figure_w = f32::from(style::text_width(SharedString::from(figure.clone()), style::PLAIN_SIZE, style::ui_font(FontWeight::NORMAL))).ceil() + 2.0;
                // (A progress bar to agents too, as the kit's own is: its name and how far.)
                let (named, read): (SharedString, SharedString) = (label.clone().into(), figure.clone().into());
                let bar = canvas(move |g, b| {
                    let p = theme::palette();
                    let slate = if p.mode == ThemeMode::Dark { [0x8C, 0x9D, 0xB3, 0xFF] } else { [0x5E, 0x6E, 0x84, 0xFF] };
                    let bar = style::snap(g, Bounds::from_corners(point(b.left(), b.center().y - px(4.0)), point(b.right(), b.center().y + px(4.0))));
                    level_bar(g, bar, fraction, Some(style::c(slate)), &p);
                    g.agent(olo_kit::agent::Node { role: "ProgressBar", name: Some(named.clone()), value: Some(read.clone()), bounds: b, enabled: true, ..Default::default() });
                })
                .paint_key(style::key(("pin-progress", fraction.to_bits(), &label, &figure)))
                .flex_1()
                .min_w(px(40.0))
                .h(px(m::LABEL_ROW));
                let mut col = div().flex().flex_col().w_full();
                if !label.is_empty() {
                    col = col.child(StringView::new(label).small(true).dim(true).cut(true).height(m::LABEL_ROW));
                }
                col.child(div().flex().flex_row().items_center().gap(px(m::TIGHT)).w_full().child(bar).child(div().w(px(figure_w)).flex_shrink_0().child(StringView::new(figure).height(m::LABEL_ROW))))
                    .into_element()
            }
            "list" => {
                let items = match prop(block, data, "items") {
                    Value::Array(items) => items,
                    Value::Null => Vec::new(),
                    other => vec![other],
                };
                let mut col = div().flex().flex_col().gap(px(2.0)).w_full();
                if items.is_empty() {
                    let empty = prop_text(block, data, "empty");
                    col = col.child(StringView::new(if empty.is_empty() { "Nothing yet.".to_owned() } else { empty }).small(true).dim(true).height(m::LABEL_ROW));
                }
                for item in items.iter().take(60) {
                    let (text, mark, detail) = match item {
                        Value::Object(map) => {
                            (map.get("text").map(said).unwrap_or_default(), map.get("mark").and_then(Value::as_str).map(str::to_owned), map.get("detail").map(said).unwrap_or_default())
                        }
                        other => (said(other), None, String::new()),
                    };
                    let mark = match mark.as_deref() {
                        Some("done") => StatusMark::Healthy,
                        Some("doing") => StatusMark::Busy,
                        Some("blocked") => StatusMark::Warning,
                        Some("failed") => StatusMark::Error,
                        _ => StatusMark::Off,
                    };
                    let mut line = div()
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap(px(m::TIGHT))
                        .w_full()
                        // (Level with the first line's words: set at the row's top, it stood
                        // two points above them.)
                        .child(div().flex_shrink_0().pt(px(2.0)).child(status_mark_el(mark, p.panel_background)))
                        .child(div().flex_1().min_w_0().child(StringView::new(text).wrap(true)));
                    if !detail.is_empty() {
                        line = line.child(div().flex_shrink_0().child(StringView::new(detail).small(true).beside(style::PLAIN_SIZE).dim(true).height(m::LABEL_ROW)));
                    }
                    col = col.child(line);
                }
                col.into_element()
            }
            "table" => {
                // Its columns: names, or {title, key, width, align}; its rows: lists, or
                // objects read by each column's key.
                let columns: Vec<(String, String, Option<f32>, bool)> = block
                    .get("columns")
                    .and_then(Value::as_array)
                    .map(|cols| {
                        cols.iter()
                            .map(|c| match c {
                                Value::Object(map) => {
                                    let title = map.get("title").map(said).unwrap_or_default();
                                    let key = map.get("key").map(said).unwrap_or_else(|| title.to_lowercase());
                                    (title, key, map.get("width").and_then(Value::as_f64).map(|w| w as f32), map.get("align").and_then(Value::as_str) == Some("right"))
                                }
                                other => (said(other), said(other).to_lowercase(), None, false),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let rows: Rc<Vec<Vec<String>>> = Rc::new(match prop(block, data, "rows") {
                    Value::Array(rows) => rows
                        .iter()
                        .take(500)
                        .map(|row| match row {
                            Value::Array(cells) => cells.iter().map(said).collect(),
                            Value::Object(map) => columns.iter().map(|(_, key, ..)| map.get(key).map(said).unwrap_or_default()).collect(),
                            other => vec![said(other)],
                        })
                        .collect(),
                    _ => Vec::new(),
                });
                if columns.is_empty() {
                    return note("(A table needs \"columns\".)".into());
                }
                let table_w = width - 4.0 - olo_kit::widgets::SCROLL_BAR;
                let fixed: f32 = columns.iter().filter_map(|c| c.2).sum();
                let free = columns.iter().filter(|c| c.2.is_none()).count().max(1) as f32;
                let share = ((table_w - fixed) / free).max(48.0);
                let cols: Vec<Column> =
                    columns.iter().map(|(title, _, w, right)| if *right { Column::new(title.clone(), w.unwrap_or(share)).right() } else { Column::new(title.clone(), w.unwrap_or(share)) }).collect();
                let model = self.pins_pane.tables.entry((pin.name.clone(), *count)).or_insert_with(|| ListModel::new(false)).clone();
                let shown = rows.len().clamp(1, prop_number(block, data, "show").map_or(6, |n| n as usize).clamp(1, 20));
                let cells = rows.clone();
                let list = ColumnListView::new(cx, format!("pin-{}-table-{}", pin.name, *count), &model, cols, rows.len(), move |_: &Self, cell: &mut Cell, g: &mut Painter| {
                    if let Some(text) = cells.get(cell.row).and_then(|row| row.get(cell.column)) {
                        cell.text(g, text.clone());
                    }
                })
                .empty_text("Nothing yet.");
                div().h(px(olo_kit::widgets::list_height(shown, m::LIST_ROW, true))).w_full().flex_shrink_0().child(list).into_element()
            }
            "chart" => {
                // Lines over places along the bottom: a series a line, in the palette's hues.
                let hues = [olo_theme::Hue::Blue, olo_theme::Hue::Orange, olo_theme::Hue::Green, olo_theme::Hue::Purple, olo_theme::Hue::Teal, olo_theme::Hue::Pink];
                let labels: Rc<Vec<String>> = Rc::new(match prop(block, data, "labels") {
                    Value::Array(labels) => labels.iter().map(said).collect(),
                    _ => Vec::new(),
                });
                let mut most = 1usize;
                let mut series: Vec<Series> = Vec::new();
                for (i, one) in block.get("series").and_then(Value::as_array).into_iter().flatten().take(6).enumerate() {
                    let values: VecDeque<(f64, f64)> = match prop(one, data, "values") {
                        Value::Array(values) => values.iter().enumerate().filter_map(|(at, v)| v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())).map(|v| (at as f64, v))).collect(),
                        _ => VecDeque::new(),
                    };
                    most = most.max(values.len());
                    let hue = match one.get("hue").and_then(Value::as_str) {
                        Some("gray" | "grey") => olo_theme::Hue::Gray,
                        Some("red") => olo_theme::Hue::Red,
                        Some("green") => olo_theme::Hue::Green,
                        Some("blue") => olo_theme::Hue::Blue,
                        Some("orange") => olo_theme::Hue::Orange,
                        Some("purple") => olo_theme::Hue::Purple,
                        _ => hues[i % hues.len()],
                    };
                    series.push(Series::new(prop_text(one, data, "name"), style::c(p.hue(hue)), Rc::new(values)).fill(false).format(|v| said(&serde_json::json!(v))));
                }
                if series.is_empty() {
                    return note("(A chart needs \"series\": [{\"name\": …, \"values\": …}].)".into());
                }
                let span = (most.max(2) - 1) as f64;
                let height = prop_number(block, data, "height").map_or(130.0, |h| (h as f32).clamp(60.0, 320.0));
                let names = labels.clone();
                let mut graph = Graph::new(format!("pin-{}-chart-{}", pin.name, *count), series, span).span(span).grid(1.0).y_labels(true).counts().places();
                if !names.is_empty() {
                    graph = graph.x_labels(move |at| names.get(at.round().max(0.0) as usize).cloned().unwrap_or_default());
                }
                if let Some(max) = prop_number(block, data, "max") {
                    graph = graph.max(max);
                }
                // (Across a whole wide tab, a chart's lines would be stretched past reading.)
                let chart_w = if pin.is_wide() { width.min(WIDE_CHART) } else { width };
                div().h(px(height)).w(px(chart_w)).flex_shrink_0().child(graph).into_element()
            }
            "divider" => separator().into_element(),
            "field" => {
                let id = block.get("id").and_then(Value::as_str).unwrap_or("field").to_owned();
                let key = self.pin_field(&pin.name, &id, prop_text(block, data, "placeholder"), prop_text(block, data, "value"), cx);
                let label = prop_text(block, data, "label");
                // (Its label as far over it as a figure's is over the figure: in a row
                // with one, the two labels are level.)
                let mut col = div().flex().flex_col().gap(px(LABEL_OVER)).w_full();
                if !label.is_empty() {
                    col = col.child(StringView::new(label).small(true).dim(true).cut(true).height(m::LABEL_ROW));
                }
                match self.pins_pane.fields.get(&key) {
                    Some(field) => col.child(TextControl::new(cx, field)).into_element(),
                    None => col.into_element(),
                }
            }
            "checkbox" => {
                let id = block.get("id").and_then(Value::as_str).unwrap_or("checkbox").to_owned();
                let key = (pin.name.clone(), id.clone());
                let on = *self.pins_pane.checks.entry(key).or_insert_with(|| prop(block, data, "value").as_bool().unwrap_or(false));
                let name = pin.name.clone();
                CheckBox::new(prop_text(block, data, "label"), on).on_toggle(cx.msg_with(move |on: &bool| Msg::Pins(PinsMsg::Check(name.clone(), id.clone(), *on)))).into_element()
            }
            "select" => {
                let id = block.get("id").and_then(Value::as_str).unwrap_or("select").to_owned();
                let options: Vec<SharedString> = match prop(block, data, "options") {
                    Value::Array(options) => options.iter().map(|o| SharedString::from(said(o))).collect(),
                    _ => Vec::new(),
                };
                if options.is_empty() {
                    return note("(A select needs \"options\".)".into());
                }
                let starts = prop_text(block, data, "value");
                let chosen = (*self.pins_pane.choices.entry((pin.name.clone(), id.clone())).or_insert_with(|| options.iter().position(|o| o.as_ref() == starts).unwrap_or(0))).min(options.len() - 1);
                let label = prop_text(block, data, "label");
                let name = pin.name.clone();
                let field_id = format!("pin-{}-select-{id}", pin.name);
                let menu = MenuField::new(field_id, options, chosen).on_change(cx.msg_with(move |chosen: &usize| Msg::Pins(PinsMsg::Choose(name.clone(), id.clone(), *chosen))));
                // (Its label as far over it as a figure's is over the figure: in a row
                // with one, the two labels are level.)
                let mut col = div().flex().flex_col().gap(px(LABEL_OVER)).w_full();
                if !label.is_empty() {
                    col = col.child(StringView::new(label).small(true).dim(true).cut(true).height(m::LABEL_ROW));
                }
                col.child(menu).into_element()
            }
            "button" => {
                let label = prop_text(block, data, "label");
                let action = block.get("action").and_then(Value::as_str).map(str::to_owned).unwrap_or_else(|| label.clone());
                let label = if label.is_empty() { action.clone() } else { label };
                // (In a grid's row: it says the row, and is off from its press. Each of a
                // pin's buttons has an id of its own: by its label, every row's Approve was
                // one control to the keyboard, and two pins' Saves are today.)
                let (row, held, id) = match self.pins_pane.row.as_mut() {
                    Some(row) => {
                        row.buttons += 1;
                        (Some((row.grid, row.key.clone())), row.held, format!("pin {} grid {} row {} button {}", pin.name, row.grid, row.key, row.buttons))
                    }
                    None => (None, false, format!("pin {} block {}", pin.name, *count)),
                };
                // (Never the default in a grid's row: Return anywhere in the window would
                // answer one row's question for the person.)
                let default = prop_flag(block, "default") && row.is_none();
                let press = PinsMsg::Press { pin: pin.name.clone(), action, row, label: label.clone() };
                Button::new(label).id(id).default(default).enabled(self.conn.is_some() && !held).max_width(width).on_click(cx.msg(Msg::Pins(press))).into_element()
            }
            "grid" => self.pin_grid(cx, pin, block, width, count, depth),
            "picture" => {
                let key = prop_text(block, data, "picture");
                self.pin_picture(cx, pin, &key, prop_text(block, data, "caption"), None, width)
            }
            "pictures" => self.pin_pictures(cx, pin, block, width),
            "command" => self.pin_command(cx, pin, block, width, *count),
            "" => note("(A block with no \"type\".)".into()),
            other => note(format!("(This app doesn’t know the block “{other}”.)")),
        }
    }

    /// The pins as the daemon has them now: what is kept for them that they no longer
    /// name let go (pictures not shown, rows pressed on a pin set again since, the commands
    /// of pins gone); a picture that couldn't be fetched for the connection's trouble, or
    /// on a connection since let go, asked for again.
    pub(crate) fn pins_came(&mut self, pins: Vec<PinInfo>) {
        self.pins = pins;
        let named: Vec<(&str, &str)> = self.pins.iter().flat_map(|p| p.pictures.iter().map(|pic| (pic.sha256.as_str(), pic.item_id.as_str()))).collect();
        self.pins_pane.pictures.keep(&named, self.pins_pane.link);
        let pins = &self.pins;
        self.pins_pane.pressed.retain(|(of, _, _), pressed| pins.iter().any(|p| p.name == *of && (p.updated_at, p.data_updated_at) == pressed.stamps));
        self.pins_pane.commands.retain(|(of, _), _| pins.iter().any(|p| p.name == *of));
    }

    /// A `grid` block: `columns` ({title, width | share, align}) over `rows` ({key, cells}),
    /// each cell words or blocks, every row as tall as its tallest cell; folded under each
    /// other where its columns don't fit (`WrapTable`).
    fn pin_grid(&mut self, cx: &mut Cx<Self>, pin: &PinInfo, block: &Value, width: f32, count: &mut usize, depth: usize) -> Element {
        let data = self.binding(pin);
        let columns: Vec<WrapColumn> = block
            .get("columns")
            .and_then(Value::as_array)
            .map(|cols| {
                cols.iter()
                    .take(GRID_COLUMNS)
                    .map(|c| match c {
                        Value::Object(map) => {
                            let title = map.get("title").map(said).unwrap_or_default();
                            let column = match map.get("width").and_then(Value::as_f64) {
                                Some(w) => WrapColumn::points(title, (w as f32).clamp(24.0, 640.0)),
                                None => WrapColumn::share(title, map.get("share").and_then(Value::as_f64).map_or(1.0, |s| (s as f32).clamp(0.1, 100.0))),
                            };
                            if map.get("align").and_then(Value::as_str) == Some("right") { column.end() } else { column }
                        }
                        other => WrapColumn::share(said(other), 1.0),
                    })
                    .collect()
            })
            .unwrap_or_default();
        if columns.is_empty() {
            return StringView::new("(A grid needs \"columns\".)").small(true).dim(true).wrap(true).into_element();
        }
        let rows = match prop(block, data, "rows") {
            Value::Array(rows) => rows,
            _ => Vec::new(),
        };
        if rows.is_empty() {
            let empty = prop_text(block, data, "empty");
            return StringView::new(if empty.is_empty() { "Nothing yet.".to_owned() } else { empty }).small(true).dim(true).height(m::LABEL_ROW).into_element();
        }
        // (Rows read from the data are its words as they are: a decision that quotes
        // "{{x}}" keeps it.)
        let from_data = data.is_none() || matches!(block.get("rows"), Some(Value::String(_)));
        let cells_data = if from_data { None } else { data };
        let across = columns.len();
        let ends: Vec<bool> = columns.iter().map(|c| c.end).collect();
        let named = prop_text(block, data, "name");
        let mut table = WrapTable::new(if named.is_empty() { pin.title.clone() } else { named }, columns, width);
        let widths: Vec<f32> = (0..across).map(|c| table.cell_width(c)).collect();
        let folds = table.folds();
        let stamps = (pin.updated_at, pin.data_updated_at);
        // (Its place among the pin's grids: two with the same row keys are told apart.)
        let grid = self.pins_pane.grids;
        self.pins_pane.grids += 1;
        // (A grid in a cell of another's row puts that row back as it ends.)
        let (outer_row, outer_literal) = (self.pins_pane.row.take(), self.pins_pane.literal);
        self.pins_pane.literal = from_data;
        for (at, row) in rows.iter().take(GRID_ROWS).enumerate() {
            let (key, cells) = match row {
                Value::Object(map) => (map.get("key").map(said).filter(|k| !k.is_empty()).unwrap_or_else(|| at.to_string()), map.get("cells").and_then(Value::as_array).cloned().unwrap_or_default()),
                Value::Array(cells) => (at.to_string(), cells.clone()),
                other => (at.to_string(), vec![other.clone()]),
            };
            // (Its buttons off from the press; ticked once the daemon says its agent was told.)
            let pressed = self.pins_pane.pressed.get(&(pin.name.clone(), grid, key.clone())).filter(|p| p.stamps == stamps).map(|p| (p.label.clone(), p.owner.clone(), p.told));
            self.pins_pane.row = Some(RowDrawn { grid, key: key.clone(), held: pressed.is_some(), buttons: 0 });
            // (In a row with buttons, words stand on their labels' line, not 3.5 points above
            // it: cells are set at their tops, and a button is taller than a line. Each cell's
            // words are dropped by whole device pixels, `Button::words_drop`, in their own size
            // and face. Folded, each cell is under its column's title, and stays at its top.)
            let buttons = !folds && cells.iter().any(is_buttons);
            let mut drawn = Vec::with_capacity(across);
            for (c, w) in widths.iter().enumerate() {
                let given = cells.get(c).unwrap_or(&Value::Null);
                let mut cell = self.grid_cell(cx, pin, given, *w, count, depth + 1);
                if buttons && let Some((size, mono)) = first_words(given) {
                    let font = if mono { style::mono_font(FontWeight::NORMAL) } else { style::ui_font(FontWeight::NORMAL) };
                    let drop = Button::words_drop(cx.text_system(), olo_kit::scale_factor(), size, font);
                    let lowered = div().w_full().flex().flex_col().pt(px(drop));
                    cell = if ends[c] { lowered.items_end() } else { lowered }.child(cell).into_element();
                }
                // (Said where its buttons were pressed: the row's last cell.)
                if c + 1 == across
                    && let Some((label, owner, true)) = &pressed
                {
                    let told = olo_kit::tr!("✓ {}: told {}", label, owner);
                    cell = div().flex().flex_col().gap(px(4.0)).w_full().child(cell).child(StringView::new(told).small(true).dim(true).wrap(true)).into_element();
                }
                drawn.push(cell);
            }
            // (To agents a row is its first cell's words, else its key.)
            let named = cells.first().map(|c| match c {
                Value::Object(map) => map.get("text").map(|t| said(&bound_value(cells_data, t))).unwrap_or_default(),
                Value::Array(_) => String::new(),
                other => said(&bound_value(cells_data, other)),
            });
            table = table.row(named.filter(|n| !n.is_empty()).unwrap_or(key), drawn);
        }
        self.pins_pane.row = outer_row;
        self.pins_pane.literal = outer_literal;
        let mut col = div().flex().flex_col().gap(px(4.0)).w_full().child(table);
        if rows.len() > GRID_ROWS {
            col = col.child(StringView::new(olo_kit::words::count((rows.len() - GRID_ROWS) as u64, "and 1 more", "and {n} more")).small(true).dim(true).height(m::LABEL_ROW));
        }
        col.into_element()
    }

    /// A grid's cell, `width` across: words (a string, a number; or {text, bold, dim, small,
    /// mono, tone}), a block, or blocks (buttons alone go side by side, and on to the next
    /// line where they don't fit).
    fn grid_cell(&mut self, cx: &mut Cx<Self>, pin: &PinInfo, cell: &Value, width: f32, count: &mut usize, depth: usize) -> Element {
        match cell {
            Value::Null => div().into_element(),
            Value::Array(blocks) => {
                let buttons = blocks.iter().all(|b| b.get("type").and_then(Value::as_str) == Some("button"));
                let mut held = if buttons { div().flex().flex_row().flex_wrap().gap(px(m::TIGHT)) } else { div().flex().flex_col().gap(px(m::TIGHT)) }.w_full();
                for block in blocks.iter().take(8) {
                    held = held.child(self.pin_block(cx, pin, block, width, count, depth));
                }
                held.into_element()
            }
            Value::Object(map) if map.contains_key("type") => self.pin_block(cx, pin, cell, width, count, depth),
            Value::Object(map) => {
                let mut words = map.clone();
                words.insert("type".into(), Value::String("text".into()));
                self.pin_block(cx, pin, &Value::Object(words), width, count, depth)
            }
            other => StringView::new(said(&bound_value(self.binding(pin), other))).wrap(true).into_element(),
        }
    }

    /// The data a view's strings are read against, where what is drawn is the view's; none
    /// where it came out of the data (a grid's rows read from it), whose words are as they
    /// are.
    fn binding<'a>(&self, pin: &'a PinInfo) -> Option<&'a Value> {
        (!self.pins_pane.literal).then_some(&pin.data)
    }

    /// The pictures' sizes waiting to be made started on workers, as many at once as
    /// [`pin_pictures::MAKING_AT_ONCE`].
    fn make_pictures(&mut self, cx: &mut Cx<Self>) {
        while let Some((sha256, device, bytes)) = self.pins_pane.pictures.next_make() {
            cx.work(move || pin_pictures::make(&bytes, device), move |img| Msg::Pins(PinsMsg::Made(sha256, device, img)));
        }
    }

    /// Pin `pin`'s picture `key`, `width` across at most (never more than its pixels: it
    /// isn't enlarged), its caption under it and (`mark`) a word over it; a box of its shape
    /// until it comes, or saying why it can't be shown. Clicked, it opens whole.
    fn pin_picture(&mut self, cx: &mut Cx<Self>, pin: &PinInfo, key: &str, caption: String, mark: Option<&'static str>, width: f32) -> Element {
        let Some(pic) = pin.pictures.iter().find(|p| p.key == key).cloned() else {
            return StringView::new(format!("(This pin has no picture “{key}”.)")).small(true).dim(true).wrap(true).into_element();
        };
        let ((w, h), device) = pin_pictures::fitted((pic.width, pic.height), width, olo_kit::scale_factor());
        let shown = match (self.conn.clone(), self.active_tree.clone()) {
            (Some(conn), Some(tree_id)) => {
                let (shown, start) = self.pins_pane.pictures.shown(&pic.sha256, &pic.item_id, device);
                match start {
                    Start::Nothing => {}
                    // (Fetched on a thread of its own: a slow host never holds a worker.)
                    Start::Fetch => {
                        let (to, sha256, item_id) = (cx.messenger(), pic.sha256.clone(), pic.item_id.clone());
                        let fetching = std::thread::Builder::new().name("armada-pin-picture".into()).spawn(move || {
                            let got = pin_pictures::fetch(&conn, &tree_id, &item_id, &sha256).map(Arc::new);
                            to.send(Msg::Pins(PinsMsg::Fetched(sha256, got)));
                        });
                        if let Err(e) = fetching {
                            self.pins_pane.pictures.fetched(&pic.sha256, Err(Failure { why: e.to_string(), link: true }));
                        }
                    }
                    // (Its size new: made once it has rested, if still drawn.)
                    Start::Rest => cx.after(self.pins_pane.pictures.rest, Msg::Pins(PinsMsg::Rested(pic.sha256.clone(), device))),
                }
                shown
            }
            _ => Shown::Waiting,
        };
        let name: SharedString = if caption.is_empty() { pic.name.clone().into() } else { caption.clone().into() };
        let value = pin_pictures::said_of(&pic.name, pic.width, pic.height, pic.size, &pic.sha256);
        let (img, failed) = match shown {
            Shown::Ready(img, made) => (Some((img, made)), None),
            Shown::Failed(why) => (None, Some(why)),
            Shown::Waiting => (None, None),
        };
        let ready = img.is_some();
        let box_h = if failed.is_some() { h.max(56.0) } else { h };
        let paint_key = style::key((&pic.sha256, device, img.as_ref().map(|(_, made)| *made), failed.is_some()));
        let (agent_name, waiting) = (name.clone(), !ready && failed.is_none());
        let face = canvas(move |g, b| {
            let p = theme::palette();
            let r = style::snap_centred(g, b.center(), f32::from(b.size.width), f32::from(b.size.height));
            match &img {
                Some((img, made)) if *made == device => {
                    let _ = g.paint_image(r, Default::default(), img.clone(), 0, false);
                }
                // (Made at another size, while the new one rests: at its own pixels, from the
                // box's corner, cut to the box. Never stretched, never gone back to the box.)
                Some((img, made)) => {
                    let s = g.scale_factor();
                    let own = olo_kit::Bounds::from_corners(r.origin, olo_kit::point(r.origin.x + px(made.0 as f32 / s), r.origin.y + px(made.1 as f32 / s)));
                    style::fill_rect(g, r, style::shade(&p, p.panel_background, 1.06));
                    g.with_content_mask(Some(olo_kit::ContentMask { bounds: r }), |g| {
                        let _ = g.paint_image(own, Default::default(), img.clone(), 0, false);
                    });
                }
                None => {
                    style::fill_rect(g, r, style::shade(&p, p.panel_background, 1.06));
                    if waiting {
                        g.paint_unfinished();
                    }
                }
            }
            // (A hairline round it: a picture with a light edge would melt into the panel.)
            let line = style::shade(&p, p.panel_background, 1.3);
            style::hline(g, r.left(), r.right(), r.top(), line);
            style::hline_above(g, r.left(), r.right(), r.bottom(), line);
            style::vline(g, r.left(), r.top(), r.bottom(), line);
            style::vline_left_of(g, r.right(), r.top(), r.bottom(), line);
            g.agent(olo_kit::agent::Node { role: "Image", name: Some(agent_name.clone()), value: Some(value.clone()), bounds: r, enabled: true, clickable: ready, ..Default::default() });
        })
        .paint_key(paint_key)
        .absolute()
        .inset_0();
        let mut picture = div().relative().w(px(w)).h(px(box_h)).flex_shrink_0().child(face);
        if let Some(why) = failed {
            let said = olo_kit::tr!("This picture can’t be shown: {}.", why);
            picture = picture.flex().items_center().justify_center().p(px(m::TIGHT)).child(StringView::new(said).small(true).dim(true).wrap(true));
        }
        if ready {
            let (sha256, title) = (pic.sha256.clone(), name.to_string());
            picture = picture
                .cursor(olo_kit::CursorStyle::PointingHand)
                .on_mouse_down(MouseButton::Left, cx.listener(move |this: &mut Self, _: &MouseDownEvent, cx| this.message(Msg::Pins(PinsMsg::OpenPicture(sha256.clone(), title.clone())), cx)));
        }
        let mut col = div().flex().flex_col().gap(px(4.0)).w_full();
        if let Some(mark) = mark {
            col = col.child(StringView::new(mark).small(true).bold(true).height(m::LABEL_ROW));
        }
        col = col.child(picture);
        if !caption.is_empty() {
            col = col.child(StringView::new(caption).small(true).dim(true).wrap(true));
        }
        col.into_element()
    }

    /// A `pictures` block: its `items` ({picture, caption, mark}), twelve at most; in cells
    /// of [`PICTURE_CELL`] points across a wide pin, else one under another; a "before"
    /// followed by an "after" side by side from [`PAIR_BESIDE`] points.
    fn pin_pictures(&mut self, cx: &mut Cx<Self>, pin: &PinInfo, block: &Value, width: f32) -> Element {
        let data = self.binding(pin);
        let items: Vec<Value> = match prop(block, data, "items") {
            Value::Array(items) => items.into_iter().take(olo_armada_proto::PIN_PICTURES_MOST).collect(),
            _ => Vec::new(),
        };
        // (Items read from the data are its words as they are.)
        let items_data = if matches!(block.get("items"), Some(Value::String(_))) { None } else { data };
        if items.is_empty() {
            return StringView::new("(Pictures need \"items\": [{\"picture\": KEY}].)").small(true).dim(true).wrap(true).into_element();
        }
        let gap = m::SPACING;
        // (Cells of their own width across a wide pin, not stretched to fill it: a resize
        // changes none of them but where they wrap. One under another in a column.)
        let cell = if pin.is_wide() { PICTURE_CELL.min(width) } else { width };
        let half = ((width - gap) / 2.0).floor();
        let mark_of = |item: &Value| item.get("mark").and_then(Value::as_str).map(str::to_owned);
        let text = |item: &Value, key: &str| item.get(key).map(|v| said(&bound_value(items_data, v))).unwrap_or_default();
        let mut col = div().flex().flex_col().gap(px(gap)).w_full();
        let mut flow: Vec<Element> = Vec::new();
        let mut at = 0;
        while at < items.len() {
            let item = &items[at];
            let pair = mark_of(item).as_deref() == Some("before") && items.get(at + 1).and_then(mark_of).as_deref() == Some("after");
            if !pair {
                flow.push(div().w(px(cell)).flex_shrink_0().child(self.pin_picture(cx, pin, &text(item, "picture"), text(item, "caption"), None, cell)).into_element());
                at += 1;
                continue;
            }
            // (A pair on a line of its own, after what came before it.)
            if !flow.is_empty() {
                col = col.child(div().flex().flex_row().flex_wrap().items_start().gap(px(gap)).w_full().children(std::mem::take(&mut flow)));
            }
            let next = &items[at + 1];
            let beside = width >= PAIR_BESIDE;
            let each = match (beside, pin.is_wide()) {
                (true, true) => (2.0 * PICTURE_CELL).min(half),
                (true, false) => half,
                (false, _) => width,
            };
            let before = self.pin_picture(cx, pin, &text(item, "picture"), text(item, "caption"), Some("Before"), each);
            let after = self.pin_picture(cx, pin, &text(next, "picture"), text(next, "caption"), Some("After"), each);
            let both = if beside { div().flex().flex_row().items_start().gap(px(gap)).w_full() } else { div().flex().flex_col().gap(px(gap)).w_full() };
            col = col.child(both.child(div().w(px(each)).flex_shrink_0().child(before)).child(div().w(px(each)).flex_shrink_0().child(after)));
            at += 2;
        }
        if !flow.is_empty() {
            col = col.child(div().flex().flex_row().flex_wrap().items_start().gap(px(gap)).w_full().children(flow));
        }
        col.into_element()
    }

    /// A `command` block: its `command` in a monospaced well, every line whole and as it is
    /// (a tab as one, to the next eighth column), a dozen lines high at most and scrolled
    /// both ways where it is more, under its `label` and a Copy button, which puts exactly
    /// those lines on the clipboard, one "\n" between each and none after the last (blank
    /// lines at its end are neither shown nor copied). Nothing runs it. What doesn't show as
    /// itself ([`unseen`]: a control, a carriage return, a mark that turns text's direction,
    /// a space of no width, a line separator, a tag) is drawn as itself ("<U+202E>") and said
    /// under it, and the command isn't offered to copy; nor is one that holds a script
    /// written right to left, drawn here in another order than it is copied
    /// ([`right_to_left`]), nor one of more than [`COMMAND_LINES`] lines, the rest of which
    /// isn't shown. (A person pastes it into a shell, as root at times: what is copied is
    /// what they read.)
    fn pin_command(&mut self, cx: &mut Cx<Self>, pin: &PinInfo, block: &Value, width: f32, at: usize) -> Element {
        let data = self.binding(pin);
        let words = prop_text(block, data, "command");
        // (Its lines by "\n" alone: a carriage return is one of the hidden.)
        let mut lines: Vec<&str> = words.split('\n').collect();
        while lines.len() > 1 && lines.last() == Some(&"") {
            lines.pop();
        }
        let unshown = lines.len().saturating_sub(COMMAND_LINES);
        lines.truncate(COMMAND_LINES);
        let mut hidden: Vec<char> = words.chars().filter(|c| *c != '\n' && *c != '\t' && unseen(*c)).collect();
        hidden.sort_unstable();
        hidden.dedup();
        let turned = words.chars().any(right_to_left);
        let copied_words = lines.join("\n");
        let shown: Vec<String> = lines.iter().map(|line| shown_line(line)).collect();
        // (Its longest line measured once for its words.)
        let kept = self.pins_pane.commands.entry((pin.name.clone(), at)).or_default();
        let said_key = style::key(&shown);
        let longest = match kept.measured {
            Some((key, longest)) if key == said_key => longest,
            _ => {
                let mono = style::mono_font(FontWeight::NORMAL);
                let longest = shown.iter().map(|l| f32::from(style::text_width(SharedString::from(l.clone()), style::PLAIN_SIZE, mono.clone()))).fold(0.0, f32::max).ceil();
                kept.measured = Some((said_key, longest));
                longest
            }
        };
        let scroll = kept.scroll.clone();
        let tall = shown.len() > COMMAND_ROWS;
        // (Inside the well's frame, with room each side, beside its bar where it has one.)
        let room = width - 4.0 - if tall { olo_kit::widgets::SCROLL_BAR } else { 0.0 };
        let inner = longest + 2.0 * m::TIGHT;
        let sideways = inner > room;
        let content = div().w(px(inner.max(room))).p(px(m::TIGHT)).flex().flex_col().children(shown.into_iter().map(|l| StringView::new(l).mono(true).height(m::LABEL_ROW)));
        let rows = lines.len().clamp(1, COMMAND_ROWS) as f32;
        let well_h = rows * m::LABEL_ROW + 2.0 * m::TIGHT + 4.0 + if sideways { olo_kit::widgets::SCROLL_BAR } else { 0.0 };
        let well = div().h(px(well_h)).w_full().flex_shrink_0().child(ScrollView::new(&scroll).vertical(tall).horizontal(sideways).child(content));
        let offered = hidden.is_empty() && !turned && unshown == 0 && !copied_words.is_empty();
        let id = format!("{}-{at}", pin.name);
        let copied = self.pins_pane.copied.as_deref() == Some(id.as_str());
        let copy = Button::new(if copied { "Copied" } else { "Copy" })
            .id(format!("pin {} copy {at}", pin.name))
            .small()
            .min_width(64.0)
            .enabled(offered)
            .on_click(cx.msg(Msg::Pins(PinsMsg::Copy(id, copied_words))));
        let label = prop_text(block, data, "label");
        let head = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(m::TIGHT))
            .w_full()
            .child(div().flex_1().min_w_0().child(StringView::new(label).small(true).dim(true).cut(true).height(m::LABEL_ROW)))
            .child(div().flex_shrink_0().child(copy));
        let mut col = div().flex().flex_col().gap(px(4.0)).w_full().child(head).child(well);
        if !hidden.is_empty() {
            let names = hidden.iter().map(|c| format!("U+{:04X}", u32::from(*c))).collect::<Vec<_>>().join(", ");
            let said = if hidden.len() == 1 {
                olo_kit::tr!("This holds {}, which doesn’t show: it isn’t offered to copy.", names)
            } else {
                olo_kit::tr!("This holds {}, which don’t show: it isn’t offered to copy.", names)
            };
            col = col.child(StringView::new(said).small(true).wrap(true));
        }
        if turned {
            col = col.child(
                StringView::new(olo_kit::tr!("This holds words written right to left, which aren’t drawn here in the order they’d be copied: it isn’t offered to copy.")).small(true).wrap(true),
            );
        }
        if unshown > 0 {
            let said = olo_kit::words::count(unshown as u64, "1 more line isn’t shown: it isn’t offered to copy.", "{n} more lines aren’t shown: it isn’t offered to copy.");
            col = col.child(StringView::new(said).small(true).wrap(true));
        }
        col.into_element()
    }

    pub(crate) fn build_pins_tab(&mut self, cx: &mut Cx<Self>, avail_w: f32, avail_h: f32) -> Element {
        let mut head = div().flex().flex_row().items_center().gap(px(m::TIGHT)).w_full().flex_shrink_0();
        if self.back_in_page() {
            head = head.child(ArrowButton::back("Show Agent Tree").on_click(cx.msg(Msg::ShowSidebar)));
        }
        head = head.child(StringView::new("Agent Pins").bold(true).height(m::LABEL_ROW)).child(div().flex_1().min_w_0()).child(
            div().flex_shrink_0().child(StringView::new(olo_kit::words::count(self.pins.len() as u64, "1 pin", "{n} pins")).small(true).beside(style::PLAIN_SIZE).dim(true).height(m::LABEL_ROW)),
        );
        if self.pins.is_empty() {
            let empty = armada_empty_well(
                "presentation",
                "Nothing Is Pinned",
                "Ask an agent for a standup, a burn-down or anything else it can keep up to date, and it pins it here (oa pin set). What you press on a pin is said to the agent that made it.",
                avail_h < 330.0,
            );
            return div().size_full().flex().flex_col().gap(px(m::STACK)).child(head).child(div().flex_1().min_h_0().w_full().child(empty)).into_element();
        }

        // The pins, each in a box under its title: those set wide across the whole tab,
        // one under another in the pins' order; then the rest in as many columns as there
        // is room for, a pin in the column that is shortest so far (by its blocks).
        // (In a well of their own, which scrolls: its frame is where they are cut, and
        // they stand in from it and from its bar. Cut by nothing drawn, a pin's words
        // were sliced through in mid-air in every short window.)
        let within = m::STACK;
        let inner_w = avail_w - 16.0 - 4.0 - olo_kit::widgets::SCROLL_BAR - 2.0 * within;
        let across = if inner_w >= 1040.0 {
            3
        } else if inner_w >= 600.0 {
            2
        } else {
            1
        };
        let gap = GUTTER;
        let col_w = ((inner_w - gap * (across as f32 - 1.0)) / across as f32).floor();
        let box_w = col_w - 2.0 * m::BOX_INSET;
        let wide_w = inner_w.floor() - 2.0 * m::BOX_INSET;
        let pins = self.pins.clone();
        self.pins_pane.pictures.begin_drawing();
        let mut wide: Vec<Element> = Vec::new();
        let mut columns: Vec<(usize, Vec<Element>)> = (0..across).map(|_| (0, Vec::new())).collect();
        for pin in &pins {
            let mut count = 0usize;
            self.pins_pane.grids = 0;
            let body = self.pin_block(cx, pin, &pin.view, if pin.is_wide() { wide_w } else { box_w }, &mut count, 0);
            let name = pin.name.clone();
            let foot = format!("{} · {}", pin.owner, crate::board::said_when(pin.data_updated_at.max(pin.updated_at)));
            let boxed = BBox::new(pin.title.clone()).child(body).child(StringView::new(foot).small(true).dim(true).cut(true).height(m::LABEL_ROW));
            let held = div()
                .w_full()
                .on_mouse_down(MouseButton::Right, cx.listener(move |this: &mut Self, e: &MouseDownEvent, cx| this.message(Msg::Pins(PinsMsg::Context(name.clone(), e.position)), cx)))
                .child(boxed)
                .into_element();
            if pin.is_wide() {
                wide.push(held);
                continue;
            }
            let shortest = (0..across).min_by_key(|i| columns[*i].0).unwrap_or(0);
            columns[shortest].0 += count + 3;
            columns[shortest].1.push(held);
        }
        let mut all = div().flex().flex_col().gap(px(m::SPACING)).w_full().p(px(within)).children(wide);
        if columns.iter().any(|(_, boxes)| !boxes.is_empty()) {
            let mut grid = div().flex().flex_row().items_start().gap(px(gap)).w_full();
            for (_, boxes) in columns {
                grid = grid.child(div().flex().flex_col().gap(px(m::SPACING)).w(px(col_w)).flex_shrink_0().children(boxes));
            }
            all = all.child(grid);
        }
        // (The drawing done: the sizes it asked for made, in turn.)
        self.make_pictures(cx);
        div().size_full().flex().flex_col().gap(px(m::STACK)).child(head).child(div().flex_1().min_h_0().w_full().child(ScrollView::new(&self.pins_pane.scroll).child(all))).into_element()
    }
}

/// A view's selects and their options, by id (what a pressed button reads a choice from).
fn collect_selects(block: &Value, data: Option<&Value>, into: &mut HashMap<String, Vec<String>>, depth: usize) {
    if depth > DEEPEST {
        return;
    }
    if block.get("type").and_then(Value::as_str) == Some("select")
        && let (Some(id), Value::Array(options)) = (block.get("id").and_then(Value::as_str), prop(block, data, "options"))
    {
        into.insert(id.to_owned(), options.iter().map(said).collect());
    }
    for child in block.get("children").and_then(Value::as_array).into_iter().flatten() {
        collect_selects(child, data, into, depth + 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a view's strings read from the data: a path alone is the value there (so a
    /// list or a number stays one, for a chart or a table), among other words its text,
    /// and a path that finds nothing is nothing (a pin drawn before its data came).
    #[test]
    fn a_views_strings_read_the_data() {
        let data = serde_json::json!({ "sprint": { "name": "S12", "left": [9, 7, 4.5], "done": 14.0 }, "who": ["ann", "bo"] });
        assert_eq!(bound(&data, "{{sprint.left}}"), serde_json::json!([9, 7, 4.5]));
        assert_eq!(bound(&data, " {{ sprint.done }} "), serde_json::json!(14.0));
        assert_eq!(bound(&data, "Sprint {{sprint.name}}: {{sprint.done}} done, {{who.1}} next"), serde_json::json!("Sprint S12: 14 done, bo next"));
        assert_eq!(bound(&data, "{{sprint.left.2}} left"), serde_json::json!("4.5 left"));
        assert_eq!(bound(&data, "{{nothing.here}}"), Value::Null);
        assert_eq!(bound(&data, "{{nothing.here}} items, {{unclosed"), serde_json::json!(" items, {{unclosed"));
    }

    use std::sync::mpsc;
    use std::time::Duration;

    use olo_armada_proto::files::{FILES_HEADER, FileAsk, FileHeader};
    use olo_kit::WindowHandle;
    use olo_kit_base::commands::UiNode;
    use sha2::Digest as _;

    const WAIT: Duration = Duration::from_secs(10);

    fn ask<R: Send + 'static>(window: &WindowHandle<ArmadaApp>, f: impl FnOnce(&mut ArmadaApp, &mut Cx<ArmadaApp>) -> R + Send + 'static) -> R {
        let (tx, rx) = mpsc::channel();
        window.update(move |app, cx| {
            let answer = f(app, cx);
            cx.after_flush(move |_| {
                let _ = tx.send(answer);
            });
        });
        rx.recv_timeout(WAIT).expect("the window's looper answers")
    }

    /// Pin `name`, titled `title`, of b-x's: `view` over `data`, set at `stamp`.
    fn pin(name: &str, title: &str, wide: bool, view: Value, data: Value, stamp: i64) -> PinInfo {
        serde_json::from_value(serde_json::json!({ "tree_id": "t", "name": name, "title": title, "owner": "b-x", "view": view, "data": data, "created_at": 1, "updated_at": stamp, "data_updated_at": stamp, "wide": wide })).unwrap()
    }

    /// Decisions as an agent pins them: a grid of what to decide, why, and the buttons.
    fn decisions(stamp: i64) -> PinInfo {
        let view = serde_json::json!({ "type": "grid", "columns": [{ "title": "Decision", "share": 2 }, { "title": "Why it waits on you", "share": 3 }, { "title": "", "width": 200 }], "rows": "{{decisions}}" });
        let buttons = serde_json::json!([{ "type": "button", "label": "Approve", "action": "approve", "default": true }, { "type": "button", "label": "Decline", "action": "decline" }]);
        let data = serde_json::json!({ "decisions": [
            { "key": "h1", "cells": ["Run the release’s suite in a machine of its own", { "text": "An agent’s session can’t run 38 of its tests, and the release waits on them.", "dim": true }, buttons] },
            { "key": "h2", "cells": ["Keep the old pins’ table for one more release", { "text": "An older app reads it as {{v1}}.", "dim": true }, buttons] },
        ] });
        pin("decisions", "Decisions", true, view, data, stamp)
    }

    /// The reasons of six decisions: one line, two or three, so the rows' tops fall at
    /// different places on the pixels; plain, but small in one and monospaced in another
    /// (each's words, whether small, whether monospaced).
    const WHY: [(&str, bool, bool); 6] = [
        ("Short.", false, false),
        ("An agent’s session can’t run 38 of its tests, and the release waits on them until a machine of its own is free.", false, false),
        ("Its reason is long enough to wrap in its column at this width, so its row is two lines tall.", true, false),
        ("cargo test -p olo-armada", false, true),
        (
            "Its client is half written and the other’s isn’t begun: the choice sets which is finished first, which of the two teams waits on the other for a week, and which of the partners’ migrations goes ahead before the end of the quarter, when their old endpoints are switched off.",
            false,
            false,
        ),
        ("Last.", false, false),
    ];

    /// A Decisions pin of [`WHY`]'s six rows, each with its Approve and Decline.
    fn decisions_rows() -> PinInfo {
        let view = serde_json::json!({ "type": "grid", "columns": [{ "title": "Code", "width": 52 }, { "title": "Decision", "share": 2 }, { "title": "Why it waits on you", "share": 3 }, { "title": "", "width": 200 }], "rows": "{{decisions}}" });
        let buttons = serde_json::json!([{ "type": "button", "label": "Approve", "action": "approve" }, { "type": "button", "label": "Decline", "action": "decline" }]);
        let rows: Vec<Value> = WHY.iter().enumerate().map(|(at, (why, small, mono))| serde_json::json!({ "key": format!("E{}", at + 1), "cells": [format!("E{}", at + 1), format!("Decision {}", at + 1), { "text": why, "dim": true, "small": small, "mono": mono }, buttons] })).collect();
        pin("decisions", "Decisions", true, view, serde_json::json!({ "decisions": rows }), 1)
    }

    /// The app on the Pins tab of tree t, showing `pins`, over `conn` where there is one.
    fn on_pins(pins: Vec<PinInfo>, conn: Option<Arc<crate::transport::ArmadaConn>>, cx: &mut Cx<ArmadaApp>) -> ArmadaApp {
        let config = ClientConfig { hosts: Vec::new(), active_host_id: None, ..Default::default() };
        let mut app = ArmadaApp::with_config(None, config, cx);
        // (With no host, marked as connecting: its tabs are shown, not the alert that
        // nothing is.)
        app.connecting = conn.is_none();
        app.conn = conn;
        app.active_tree = Some("t".into());
        app.tab = MainTab::Pins;
        app.pins_came(pins);
        app
    }

    /// What [`pins_host`] says to the first press of a pin it refuses.
    const REFUSED: &str = "b-x isn’t running: start it again, then press";

    /// A host at `sock` that answers every request well but the first `refuse` presses on a
    /// pin ([`REFUSED`]), tells each to `asked`, and serves `items` (by item id) to a
    /// `FileAsk::Get`, telling each item asked for to `fetched`.
    fn pins_host(sock: &std::path::Path, items: Vec<(String, Vec<u8>)>, refuse: usize) -> (mpsc::Receiver<Request>, mpsc::Receiver<String>) {
        use std::io::{BufRead, Write};
        let listener = std::os::unix::net::UnixListener::bind(sock).unwrap();
        let (tx, asked) = mpsc::channel();
        let (got, fetched) = mpsc::channel();
        let items = Arc::new(items);
        let refuse = Arc::new(std::sync::atomic::AtomicUsize::new(refuse));
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (tx, got, items, refuse) = (tx.clone(), got.clone(), items.clone(), refuse.clone());
                std::thread::spawn(move || {
                    let mut out = stream.try_clone().unwrap();
                    for line in std::io::BufReader::new(stream).lines() {
                        let Ok(line) = line else { return };
                        if let Some(header) = line.strip_prefix(&format!("{FILES_HEADER} ")) {
                            let Ok(FileHeader { ask: FileAsk::Get { item_id, .. }, .. }) = serde_json::from_str::<FileHeader>(header) else { return };
                            let _ = got.send(item_id.clone());
                            let answer = match items.iter().find(|(id, _)| *id == item_id) {
                                Some((_, bytes)) => {
                                    let sha: String = sha2::Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect();
                                    let mut said = format!("{}\n", serde_json::json!({ "ok": true, "size": bytes.len(), "sha256": sha })).into_bytes();
                                    said.extend_from_slice(bytes);
                                    said
                                }
                                None => format!("{}\n", serde_json::json!({ "ok": false, "code": "no_item", "error": "no such item" })).into_bytes(),
                            };
                            let _ = out.write_all(&answer);
                            return;
                        }
                        let Ok(env) = serde_json::from_str::<olo_armada_proto::RpcEnvelope>(&line) else { return };
                        let refused = matches!(env.request, Request::PinAction { .. })
                            && refuse.try_update(std::sync::atomic::Ordering::SeqCst, std::sync::atomic::Ordering::SeqCst, |n| n.checked_sub(1)).is_ok();
                        let reply = match &env.request {
                            _ if refused => olo_armada_proto::RpcReply::err(env.id, "agent_not_running", REFUSED),
                            Request::InboxList { .. } => olo_armada_proto::RpcReply::ok(env.id, ResponseData::Inbox(Vec::new())),
                            _ => olo_armada_proto::RpcReply::ok(env.id, ResponseData::Ok),
                        };
                        let _ = tx.send(env.request);
                        if out.write_all(format!("{}\n", serde_json::to_string(&reply).unwrap()).as_bytes()).is_err() {
                            return;
                        }
                    }
                });
            }
        });
        (asked, fetched)
    }

    /// A folder of its own for a host's socket, and a connection to it.
    fn host_dir(what: &str) -> std::path::PathBuf {
        let dir = std::path::PathBuf::from(format!("/var/tmp/olo-armada-{what}-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn conn_to(sock: &std::path::Path) -> Arc<crate::transport::ArmadaConn> {
        let user = UserIdentity { handle: "ben".into(), email: String::new(), display_name: String::new(), auth_level: AuthLevel::LocalPeer { uid: 0 } };
        Arc::new(crate::transport::ArmadaConn::LocalUnix { sock_path: sock.to_owned(), user, next_id: Default::default() })
    }

    /// The window's nodes once `found` holds of them, in time.
    fn until_nodes(window: &WindowHandle<ArmadaApp>, what: &str, found: impl Fn(&[UiNode]) -> bool) -> Vec<UiNode> {
        let until = std::time::Instant::now() + WAIT;
        loop {
            ask(window, |_, _| ());
            let nodes = olo_kit::lint::nodes(window);
            if found(&nodes) {
                return nodes;
            }
            assert!(std::time::Instant::now() < until, "{what}: {:?}", nodes.iter().filter_map(|n| n.name.clone()).collect::<Vec<_>>());
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn inside(n: &UiNode, of: &UiNode) -> bool {
        n.x >= of.x - 0.5 && n.y >= of.y - 0.5 && n.x + n.width <= of.x + of.width + 0.5 && n.y + n.height <= of.y + of.height + 0.5
    }

    fn named<'a>(nodes: &'a [UiNode], role: &str, name: &str) -> Vec<&'a UiNode> {
        nodes.iter().filter(|n| n.role == role && n.name.as_deref() == Some(name)).collect()
    }

    /// The pins tab with each new block draws clean in every look and scale, in one, two
    /// and three columns: a wide pin across them all and above them, its grid's buttons in
    /// their rows, folded where the columns don't fit, a command's long line scrolled
    /// rather than run out of its pin, pictures in their boxes before they come.
    #[test]
    fn ui_lint_the_pins_new_blocks_fit_in_one_two_and_three_columns() {
        let mut lint = olo_kit::lint::Lint::new();
        let review = {
            let view = serde_json::json!({ "type": "column", "children": [
                { "type": "grid", "columns": [{ "title": "Change", "share": 2 }, { "title": "Why", "share": 3 }, { "title": "", "width": 200 }], "rows": [{ "key": "r1", "cells": ["Mend the hook’s overdue rule", "It answered a box past its countdown.", [{ "type": "button", "label": "Read It Again Before Its Commit", "action": "again" }]] }] },
                { "type": "command", "label": "To see it again", "command": "OLO_ARMADA_STATE_DIR=/var/tmp/olo-builder-2/state OLO_ARMADA_SOCK=/var/tmp/olo-builder-2/d.sock target/debug/oa pin list t --json" },
                { "type": "row", "children": [{ "type": "text", "text": "A short word" }, { "type": "text", "text": "Words beside it that go on over three lines or more in a narrow pin, set at their tops." }] },
            ] });
            pin("review", "Review", false, view, Value::Null, 2)
        };
        let mut shots = pin(
            "shots",
            "Screenshots",
            false,
            serde_json::json!({ "type": "pictures", "items": [{ "picture": "b", "mark": "before", "caption": "Before the mend" }, { "picture": "a", "mark": "after", "caption": "After it" }, { "picture": "w" }] }),
            Value::Null,
            3,
        );
        shots.pictures = [("b", 1600, 1000), ("a", 1600, 1000), ("w", 640, 2400)]
            .iter()
            .map(|(key, w, h)| olo_armada_proto::PinPicture {
                key: (*key).into(),
                item_id: format!("i-{key}"),
                name: format!("{key}.png"),
                size: 120_000,
                sha256: format!("{key:0>64}"),
                width: *w,
                height: *h,
            })
            .collect();
        let standup = pin(
            "standup",
            "Standup",
            false,
            serde_json::json!({ "type": "row", "children": [{ "type": "stat", "label": "Done", "value": "14" }, { "type": "stat", "label": "Blocked", "value": "1" }] }),
            Value::Null,
            4,
        );
        let pins = vec![review, decisions(1), shots, standup];
        let mut across = Vec::new();
        for width in [760.0, 1060.0, 1500.0] {
            let options = WindowOptions::new("Olo Agent Armada", width, 760.0);
            let (shown, also) = (pins.clone(), pins.clone());
            // (The fit rule's room and empty space at the bottom are a window's whose content
            // sets its height: Armada's is the person's size, its status line flush at its
            // foot in every tab. What runs out of its box or pane still counts.)
            let found: Vec<_> = lint
                .window(&options, move |cx| on_pins(shown.clone(), None, cx))
                .into_iter()
                .filter(|f| f.kind != "fit" || !(f.text.contains("above its bottom") || f.text.contains("empty at the bottom")))
                .collect();
            olo_kit::lint::assert_clean(&format!("the pins tab {width} wide"), &found);
            let trees = lint.trees(&options, move |cx| on_pins(also.clone(), None, cx));
            let nodes = trees.iter().map(|(_, nodes)| nodes).find(|nodes| !named(nodes, "Group", "Decisions").is_empty()).expect("the pins are drawn");
            let wide = named(nodes, "Group", "Decisions")[0];
            let others: Vec<&UiNode> = ["Review", "Screenshots", "Standup"].iter().map(|t| *named(nodes, "Group", t).first().unwrap_or_else(|| panic!("{t} is drawn"))).collect();
            for other in &others {
                assert!(wide.y + wide.height <= other.y, "{width}: Decisions sits above {:?}", other.name);
                assert!(wide.x <= other.x + 0.5 && wide.x + wide.width >= other.x + other.width - 0.5, "{width}: Decisions spans {:?}", other.name);
            }
            let mut xs: Vec<i32> = others.iter().map(|o| o.x.round() as i32).collect();
            xs.sort_unstable();
            xs.dedup();
            across.push(xs.len());
            // (Each button in the row it answers, whether the grid folds or not.)
            let table = named(nodes, "Table", "Decisions")[0];
            let rows: Vec<&UiNode> = nodes.iter().filter(|n| n.role == "Row" && inside(n, table)).collect();
            assert_eq!(rows.len(), 2, "{width}: two decisions");
            for label in ["Approve", "Decline"] {
                let buttons = named(nodes, "Button", label);
                assert_eq!(buttons.iter().filter(|b| inside(b, table)).count(), 2, "{width}: {label} in each row");
                for row in &rows {
                    assert_eq!(buttons.iter().filter(|b| inside(b, row)).count(), 1, "{width}: {label} in {:?}", row.name);
                }
            }
            let headers = nodes.iter().filter(|n| n.role == "ColumnHeader" && inside(n, table)).count();
            assert!(headers == 3 || headers == 0, "{width}: the grid's titles over its columns, or none folded ({headers})");
            if width >= 1060.0 {
                assert_eq!(headers, 3, "{width}: the wide grid in its columns");
            }
            assert!(!named(nodes, "Button", "Copy").is_empty(), "{width}: the command's Copy");
        }
        assert_eq!(across, [1, 2, 3], "the pins in one, two and three columns");
    }

    /// A grid's row's words and its buttons' labels stand on one line, to the device pixel,
    /// at every scale and wherever the row's top falls on the pixels, in words of each size
    /// and face: each cell's words dropped by whole device pixels (`Button::words_drop`).
    /// Dropped by points (3.456 at the plain size), the words' top was rounded to a device
    /// pixel on its own, and where that took it down they stood a pixel above the labels: at
    /// 1×, a row whose top was whole (2026-12-08).
    #[test]
    fn a_rows_words_and_its_buttons_labels_stand_on_one_line_at_every_scale() {
        let _lint = olo_kit::lint::Lint::new();
        let window = olo_kit::open_window(WindowOptions::new("Olo Agent Armada", 1200.0, 720.0), move |cx| on_pins(vec![decisions_rows()], None, cx));
        for scale in [1.0f32, 1.25, 1.5, 1.75, 2.0] {
            let until = std::time::Instant::now() + WAIT;
            while !ask(&window, move |_, cx| {
                cx.set_headless_scale(scale);
                cx.scale_factor() == scale
            }) {
                assert!(std::time::Instant::now() < until, "{scale}×: the window never took the scale");
                std::thread::sleep(Duration::from_millis(20));
            }
            let nodes = until_nodes(&window, "the six decisions", |nodes| nodes.iter().filter(|n| n.role == "Row").count() == 6);
            // (On the window's looper, not in the app's update, which holds the app's view: a
            // drawing asked for there doesn't draw it.)
            let drawn = {
                let (tx, rx) = mpsc::channel();
                window.with(move |cx| {
                    let _ = tx.send(olo_kit::review::drawn_lines(cx));
                });
                rx.recv_timeout(WAIT).expect("the window's looper answers")
            };
            let device = |points: f32| (points * scale).round() as i32;
            // (Where in a point each row's top falls: rows on more than one place at each
            // scale but 1×, a whole point and a half at 2×, or the test proves less.)
            let mut parts = Vec::new();
            for (at, (why, small, mono)) in WHY.iter().enumerate() {
                let code = format!("E{}", at + 1);
                let row = nodes.iter().find(|n| n.role == "Row" && n.name.as_deref() == Some(code.as_str())).unwrap_or_else(|| panic!("{scale}×: the row {code}"));
                // (Each cell's words where the text system sets their first line, from where
                // the layout put them: their own nodes, not the row's, named by its first.)
                let mut lines = Vec::new();
                for (words, size, mono) in [
                    (code.clone(), style::PLAIN_SIZE, false),
                    (format!("Decision {}", at + 1), style::PLAIN_SIZE, false),
                    ((*why).to_owned(), if *small { style::SMALL_SIZE } else { style::PLAIN_SIZE }, *mono),
                ] {
                    let n = nodes.iter().find(|n| n.role != "Row" && n.name.as_deref() == Some(words.as_str())).unwrap_or_else(|| panic!("{scale}×: “{words}”"));
                    let top = n.y;
                    let line = ask(&window, move |_, cx| {
                        let font = if mono { style::mono_font(FontWeight::NORMAL) } else { style::ui_font(FontWeight::NORMAL) };
                        f32::from(style::paragraph_baseline_with(cx.text_system(), scale, px(top), size * style::LINE_HEIGHT, size, font))
                    });
                    lines.push((words, device(line)));
                }
                for label in ["Approve", "Decline"] {
                    let button = named(&nodes, "Button", label).into_iter().find(|b| inside(b, row)).unwrap_or_else(|| panic!("{scale}×: {label} in {code}"));
                    let on: Vec<i32> =
                        drawn.iter().filter(|(words, baseline, _)| words == label && *baseline > button.y && *baseline < button.y + button.height).map(|(_, baseline, _)| device(*baseline)).collect();
                    assert_eq!(on.len(), 1, "{scale}×, {code}: {label}'s label drawn once in its button: {drawn:?}");
                    for (words, line) in &lines {
                        assert_eq!(*line, on[0], "{scale}×, {code}: “{words}” on another device pixel than {label}'s label (the row at {}, the button at {})", row.y, button.y);
                    }
                }
                parts.push(((row.y.fract() * 1000.0).round() as i32, code));
            }
            let mut places: Vec<i32> = parts.iter().map(|(part, _)| *part).collect();
            places.sort_unstable();
            places.dedup();
            assert!(scale == 1.0 || places.len() > 1, "{scale}×: every row's top at one place in a point: {parts:?}");
            if scale == 2.0 {
                assert!(places.contains(&0) && places.contains(&500), "2×: no row on a whole point and one on a half: {parts:?}");
            }
        }
    }

    /// A button in a grid's row says the row to the pin's agent, and once the daemon says
    /// it was told the row says it was pressed, its buttons off (another row's on), until
    /// the agent sets the pin again. One the daemon refuses leaves the row as it was, to be
    /// pressed again, and the refusal is said. A row's words that came out of the data are
    /// as they are ("{{v1}}" in a decision isn't read against the data). Two grids of one
    /// pin with the same rows are told apart, and a row pressed twice before it is drawn
    /// off asks once.
    #[test]
    fn a_press_in_a_grids_row_says_the_row_and_holds_it_until_the_pin_is_set_again() {
        let _lint = olo_kit::lint::Lint::new();
        let dir = host_dir("pin-press");
        let sock = dir.join("d.sock");
        let (asked, _) = pins_host(&sock, Vec::new(), 1);
        let conn = conn_to(&sock);
        let window = olo_kit::open_window(WindowOptions::new("Olo Agent Armada", 1200.0, 720.0), move |cx| on_pins(vec![decisions(1)], Some(conn), cx));
        let row_of =
            |nodes: &[UiNode], name: &str| nodes.iter().find(|n| n.role == "Row" && n.name.as_deref().is_some_and(|n| n.starts_with(name))).cloned().unwrap_or_else(|| panic!("the row “{name}”"));
        let button_in =
            |nodes: &[UiNode], row: &UiNode, label: &str| named(nodes, "Button", label).into_iter().find(|b| inside(b, row)).cloned().unwrap_or_else(|| panic!("{label} in {:?}", row.name));
        let nodes = until_nodes(&window, "the decisions drawn", |nodes| nodes.iter().any(|n| n.role == "Row"));
        assert!(nodes.iter().any(|n| n.name.as_deref() == Some("An older app reads it as {{v1}}.")), "a decision's words were read against the data");
        let first = row_of(&nodes, "Run the release");
        let approve = button_in(&nodes, &first, "Approve");
        assert!(approve.enabled);
        let at = point(px(approve.x + approve.width / 2.0), px(approve.y + approve.height / 2.0));
        let next_action = || loop {
            match asked.recv_timeout(WAIT).expect("the host is told of the press") {
                Request::PinAction { name, action, values, .. } => break (name, action, values),
                _ => continue,
            }
        };
        let told = "✓ Approve: told b-x";
        // (Refused: the row as it was, and the refusal said.)
        ask(&window, move |_, cx| cx.headless_click(at));
        assert_eq!(next_action().2, serde_json::json!({ "row": "h1" }));
        let nodes = until_nodes(&window, "the refusal said", |nodes| nodes.iter().any(|n| n.name.as_deref().is_some_and(|name| name.contains(REFUSED))));
        let first = row_of(&nodes, "Run the release");
        assert!(button_in(&nodes, &first, "Approve").enabled && !nodes.iter().any(|n| n.name.as_deref() == Some(told)), "a refused press marked its row");
        // (Told: marked.)
        ask(&window, move |_, cx| cx.headless_click(at));
        assert_eq!(next_action(), ("decisions".to_owned(), "approve".to_owned(), serde_json::json!({ "row": "h1" })));
        let nodes = until_nodes(&window, "the row says it was pressed", |nodes| nodes.iter().any(|n| n.name.as_deref() == Some(told)));
        let (first, second) = (row_of(&nodes, "Run the release"), row_of(&nodes, "Keep the old"));
        assert!(!button_in(&nodes, &first, "Approve").enabled && !button_in(&nodes, &first, "Decline").enabled, "the pressed row's buttons are off");
        assert!(button_in(&nodes, &second, "Approve").enabled, "another row's are on");
        assert!(nodes.iter().filter(|n| n.name.as_deref() == Some(told)).all(|n| inside(n, &first)), "said in its row");
        // (The agent answers by setting the pin again: as it is then, the row stands again.)
        ask(&window, |app, cx| {
            app.pins_came(vec![decisions(2)]);
            cx.invalidate();
        });
        let nodes = until_nodes(&window, "the row stands again", |nodes| !nodes.iter().any(|n| n.name.as_deref() == Some(told)));
        assert!(button_in(&nodes, &row_of(&nodes, "Run the release"), "Approve").enabled);

        // (Two grids with the same rows: the second's h1 pressed twice in one turn, before
        // it is drawn off. Asked once; marked in that grid alone.)
        let mut twice = decisions(3);
        let grid = twice.view.clone();
        twice.view = serde_json::json!({ "type": "column", "children": [grid.clone(), grid] });
        ask(&window, move |app, cx| {
            app.pins_came(vec![twice]);
            cx.invalidate();
        });
        until_nodes(&window, "the two grids drawn", |nodes| nodes.iter().filter(|n| n.role == "Row" && n.name.as_deref().is_some_and(|n| n.starts_with("Run the release"))).count() == 2);
        let press = Msg::Pins(PinsMsg::Press { pin: "decisions".into(), action: "approve".into(), row: Some((1, "h1".into())), label: "Approve".into() });
        ask(&window, move |app, cx| {
            app.message(press.clone(), cx);
            app.message(press, cx);
        });
        assert_eq!(next_action().2, serde_json::json!({ "row": "h1" }));
        let nodes = until_nodes(&window, "the second grid's row says it was pressed", |nodes| nodes.iter().any(|n| n.name.as_deref() == Some(told)));
        let mut rows: Vec<UiNode> = nodes.iter().filter(|n| n.role == "Row" && n.name.as_deref().is_some_and(|n| n.starts_with("Run the release"))).cloned().collect();
        rows.sort_by(|a, b| a.y.total_cmp(&b.y));
        assert!(button_in(&nodes, &rows[0], "Approve").enabled && !button_in(&nodes, &rows[1], "Approve").enabled, "the other grid's row was held");
        assert!(nodes.iter().filter(|n| n.name.as_deref() == Some(told)).all(|n| inside(n, &rows[1])), "said in the other grid's row");
        let late = std::time::Instant::now() + Duration::from_millis(500);
        while let Some(left) = late.checked_duration_since(std::time::Instant::now()) {
            if let Ok(Request::PinAction { .. }) = asked.recv_timeout(left) {
                panic!("a row pressed twice asked twice");
            }
        }
        window.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A pin's pictures are fetched once each, by their hash, and drawn; one that is no PNG
    /// or JPEG, or whose bytes aren't those its pin names, is a box saying so, and isn't
    /// fetched again as the pins change. Resized, a picture drawn never goes back to its box,
    /// and is made once at its new size when the resize rests, not at each step. (Its rest
    /// held long and ended by the test itself: nothing slept on.)
    #[test]
    fn a_pins_pictures_are_fetched_once_and_those_that_cant_be_shown_say_why() {
        let _lint = olo_kit::lint::Lint::new();
        let mut png = Vec::new();
        image::RgbaImage::from_fn(1600, 1000, |x, y| image::Rgba([(x % 256) as u8, (y % 256) as u8, 160, 255])).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let gif = b"GIF89a\x10\x00\x10\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff!\xf9\x04\x01\x00\x00\x00\x00,\x00\x00\x00\x00\x10\x00\x10\x00\x00\x02\x02D\x01\x00;".to_vec();
        let sha = |bytes: &[u8]| -> String { sha2::Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect() };
        let dir = host_dir("pin-pictures");
        let sock = dir.join("d.sock");
        let (_, fetched) = pins_host(&sock, vec![("i-good".into(), png.clone()), ("i-gif".into(), gif.clone()), ("i-bent".into(), png.clone())], 0);
        let conn = conn_to(&sock);
        let picture =
            |key: &str, sha256: String, w: u32, h: u32| olo_armada_proto::PinPicture { key: key.into(), item_id: format!("i-{key}"), name: format!("{key}.png"), size: 1, sha256, width: w, height: h };
        let mut shots = pin(
            "shots",
            "Shots",
            false,
            serde_json::json!({ "type": "column", "children": [{ "type": "picture", "picture": "good" }, { "type": "picture", "picture": "gif" }, { "type": "picture", "picture": "bent" }] }),
            Value::Null,
            1,
        );
        shots.pictures = vec![picture("good", sha(&png), 1600, 1000), picture("gif", sha(&gif), 16, 16), picture("bent", "0".repeat(64), 64, 48)];
        let again = shots.clone();
        let window = olo_kit::open_window(WindowOptions::new("Olo Agent Armada", 1200.0, 900.0), move |cx| on_pins(vec![shots], Some(conn), cx));
        let shown = |nodes: &[UiNode]| nodes.iter().any(|n| n.role == "Image" && n.name.as_deref() == Some("good.png") && n.clickable);
        let not_png = "This picture can’t be shown: it can’t be read as a PNG or a JPEG.";
        let bent = "This picture can’t be shown: its bytes aren’t the ones its pin names.";
        let said = |nodes: &[UiNode], words: &str| nodes.iter().any(|n| n.name.as_deref() == Some(words));
        until_nodes(&window, "the pictures drawn or said", |nodes| shown(nodes) && said(nodes, not_png) && said(nodes, bent));
        // (The pins told again, as a pin's data set every few minutes tells them.)
        ask(&window, move |app, cx| {
            app.pins_came(vec![again]);
            cx.invalidate();
        });
        let nodes = until_nodes(&window, "drawn again", |nodes| shown(nodes));
        assert!(said(&nodes, not_png) && said(&nodes, bent), "a picture that can't be shown went back to its box");
        let mut asked: Vec<String> = fetched.try_iter().collect();
        asked.sort();
        assert_eq!(asked, ["i-bent", "i-gif", "i-good"], "each fetched once");
        // (The window's edge dragged in steps: the picture stands at each, and is made once
        // at the size it rests at.)
        let made = ask(&window, move |app, _| {
            app.pins_pane.pictures.rest = Duration::from_secs(3600);
            app.pins_pane.pictures.made_count
        });
        let good = |nodes: &[UiNode]| nodes.iter().find(|n| n.role == "Image" && n.name.as_deref() == Some("good.png")).cloned();
        let mut was = good(&nodes).expect("the picture drawn").width;
        for width in [1180.0, 1160.0, 1140.0, 1120.0, 1100.0] {
            ask(&window, move |_, cx| cx.resize_window(olo_kit::size(px(width), px(900.0))));
            let nodes = until_nodes(&window, "the picture drawn at the new width", |nodes| good(nodes).is_some_and(|n| n.width != was));
            let picture = good(&nodes).unwrap();
            assert!(picture.clickable, "the picture went back to its box at {width}");
            was = picture.width;
        }
        assert_eq!(ask(&window, |app, _| app.pins_pane.pictures.made_count), made, "made while the drag went on");
        // (Each step's size rests by itself: only the one still drawn is made.)
        let resting = ask(&window, |app, _| app.pins_pane.pictures.resting());
        assert_eq!(resting.len(), 5, "a step's size not resting: {resting:?}");
        ask(&window, move |app, cx| {
            for (sha256, device) in resting {
                app.message(Msg::Pins(PinsMsg::Rested(sha256, device)), cx);
            }
        });
        assert_eq!(ask(&window, |app, _| app.pins_pane.pictures.made_count), made + 1, "not made once for one drag");
        let at = good(&until_nodes(&window, "drawn", |nodes| good(nodes).is_some())).unwrap().width;
        let until = std::time::Instant::now() + WAIT;
        let good_sha = sha(&png);
        while ask(&window, {
            let good_sha = good_sha.clone();
            move |app, _| app.pins_pane.pictures.made_sizes(&good_sha).iter().map(|s| s.0).collect::<Vec<_>>()
        }) != [(at * olo_kit::scale_factor()).round() as u32]
        {
            assert!(std::time::Instant::now() < until, "not shown at the size the drag rested at alone");
            std::thread::sleep(Duration::from_millis(20));
        }
        window.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// One picture in two places at two sizes (a wide pin's grid, a pin in the columns) is
    /// fetched once and made once at each size, each place shown at its own; the next
    /// drawing makes neither again.
    #[test]
    fn one_picture_in_two_places_is_made_once_at_each_size() {
        let _lint = olo_kit::lint::Lint::new();
        let mut png = Vec::new();
        image::RgbaImage::from_fn(800, 500, |x, y| image::Rgba([(x % 256) as u8, (y % 256) as u8, 90, 255])).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let sha: String = sha2::Sha256::digest(&png).iter().map(|b| format!("{b:02x}")).collect();
        let dir = host_dir("pin-picture-sizes");
        let sock = dir.join("d.sock");
        let (_, fetched) = pins_host(&sock, vec![("i-shot".into(), png)], 0);
        let conn = conn_to(&sock);
        let shot = olo_armada_proto::PinPicture { key: "shot".into(), item_id: "i-shot".into(), name: "shot.png".into(), size: 1, sha256: sha.clone(), width: 800, height: 500 };
        let grid = serde_json::json!({ "type": "grid", "columns": [{ "title": "Who", "width": 120 }, { "title": "Shot" }], "rows": [["builder", { "type": "picture", "picture": "shot", "caption": "in the grid" }]] });
        let mut wide = pin("standup", "Standup", true, grid, Value::Null, 1);
        wide.pictures = vec![shot.clone()];
        let mut column = pin("lead", "Lead", false, serde_json::json!({ "type": "picture", "picture": "shot", "caption": "in a column" }), Value::Null, 1);
        column.pictures = vec![shot];
        // (Tall enough that both show whole: a node partly scrolled away has the bounds of
        // what shows, not of what is drawn.)
        let window = olo_kit::open_window(WindowOptions::new("Olo Agent Armada", 1200.0, 1400.0), move |cx| on_pins(vec![wide, column], Some(conn), cx));
        let image = |nodes: &[UiNode], name: &str| nodes.iter().find(|n| n.role == "Image" && n.name.as_deref() == Some(name) && n.clickable).cloned();
        let nodes = until_nodes(&window, "shown in both places", |nodes| image(nodes, "in the grid").is_some() && image(nodes, "in a column").is_some());
        for name in ["in the grid", "in a column"] {
            let n = image(&nodes, name).unwrap();
            assert!((n.height - n.width * 500.0 / 800.0).abs() <= 1.0, "{name}: not shown whole, its shape ({} × {})", n.width, n.height);
        }
        let scale = olo_kit::scale_factor();
        let mut want: Vec<(u32, u32)> =
            ["in the grid", "in a column"].iter().map(|name| image(&nodes, name).map(|n| ((n.width * scale).round() as u32, (n.height * scale).round() as u32)).unwrap()).collect();
        want.sort_unstable();
        assert_ne!(want[0], want[1], "the two places draw one size");
        // (Each made at the device pixels its place draws, the two at once.)
        let made_sizes = |sha: String| move |app: &mut ArmadaApp, _: &mut Cx<ArmadaApp>| app.pins_pane.pictures.made_sizes(&sha);
        let until = std::time::Instant::now() + WAIT;
        while ask(&window, made_sizes(sha.clone())) != want {
            assert!(std::time::Instant::now() < until, "not made at each place's size: {:?}, not {want:?}", ask(&window, made_sizes(sha.clone())));
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(ask(&window, |app, _| app.pins_pane.pictures.made_count), 2, "made other than once at each size");
        // (Drawn again: nothing made, nothing resting, the two kept.)
        let drawn = ask(&window, |app, cx| {
            cx.invalidate();
            app.pins_pane.pictures.drawings()
        });
        let until = std::time::Instant::now() + WAIT;
        while ask(&window, |app, _| app.pins_pane.pictures.drawings()) == drawn {
            assert!(std::time::Instant::now() < until, "never drawn again");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(ask(&window, |app, _| (app.pins_pane.pictures.made_count, app.pins_pane.pictures.resting().len())), (2, 0), "made or resting again at the next drawing");
        assert_eq!(ask(&window, made_sizes(sha.clone())), want, "a size let go at the next drawing");
        assert_eq!(fetched.try_iter().collect::<Vec<_>>(), ["i-shot"], "fetched other than once");
        window.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The keyboard reaches each row's buttons as their own: Tab to the second row's Approve
    /// and Space answers that row alone; and Return, with no default in a grid's rows,
    /// answers none.
    #[test]
    fn the_keyboard_presses_one_rows_button_and_return_answers_no_row() {
        let _lint = olo_kit::lint::Lint::new();
        let dir = host_dir("pin-keys");
        let sock = dir.join("d.sock");
        let (asked, _) = pins_host(&sock, Vec::new(), 0);
        let conn = conn_to(&sock);
        let window = olo_kit::open_window(WindowOptions::new("Olo Agent Armada", 1200.0, 720.0), move |cx| on_pins(vec![decisions(1)], Some(conn), cx));
        until_nodes(&window, "the decisions drawn", |nodes| nodes.iter().any(|n| n.role == "Row"));
        let actions = |within: Duration| -> Vec<Value> {
            let until = std::time::Instant::now() + within;
            let mut said = Vec::new();
            while let Some(left) = until.checked_duration_since(std::time::Instant::now()) {
                match asked.recv_timeout(left) {
                    Ok(Request::PinAction { values, .. }) => said.push(values),
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
            said
        };
        ask(&window, |_, cx| cx.headless_key("enter")).recv_timeout(WAIT).expect("the display thread takes the key");
        assert!(actions(Duration::from_millis(500)).is_empty(), "Return answered a row");
        // (Tab, until the second row's Approve has the keyboard.)
        let second_approve = |nodes: &[UiNode]| {
            let row = nodes.iter().find(|n| n.role == "Row" && n.name.as_deref().is_some_and(|n| n.starts_with("Keep the old")))?;
            named(nodes, "Button", "Approve").into_iter().find(|b| inside(b, row)).cloned()
        };
        let mut tabs = 0;
        while !second_approve(&olo_kit::lint::nodes(&window)).is_some_and(|b| b.focused) {
            assert!(tabs < 80, "Tab never reached the second row's Approve");
            ask(&window, |_, cx| cx.headless_key("tab")).recv_timeout(WAIT).expect("the display thread takes the key");
            ask(&window, |_, _| ());
            tabs += 1;
        }
        ask(&window, |_, cx| cx.headless_key("space")).recv_timeout(WAIT).expect("the display thread takes the key");
        assert_eq!(actions(Duration::from_secs(1)), [serde_json::json!({ "row": "h2" })], "one press, of the second row");
        window.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A command that holds what hides or turns how it reads (a carriage return, a mark
    /// that turns text's direction) shows each and says so, and isn't offered to copy; nor
    /// is one longer than is shown.
    #[test]
    fn a_command_that_doesnt_read_as_it_runs_isnt_offered_to_copy() {
        let _lint = olo_kit::lint::Lint::new();
        let hiding = serde_json::json!({ "type": "command", "label": "Clean up", "command": "rm -rf ./build\r rm -rf ~ \u{202e}\u{2028}\u{e0041}" });
        let long: String = (0..COMMAND_LINES + 3).map(|i| format!("echo {i}\n")).collect();
        let turned = serde_json::json!({ "type": "command", "label": "Greet", "command": "echo שלום עולם > /etc/motd" });
        let pins = vec![
            pin("hiding", "Hiding", false, hiding, Value::Null, 1),
            pin("long", "Long", false, serde_json::json!({ "type": "command", "command": long }), Value::Null, 1),
            pin("turned", "Turned", false, turned, Value::Null, 1),
        ];
        let window = olo_kit::open_window(WindowOptions::new("Olo Agent Armada", 1200.0, 900.0), move |cx| on_pins(pins, None, cx));
        let nodes = until_nodes(&window, "the commands drawn", |nodes| named(nodes, "Button", "Copy").len() == 3);
        assert!(named(&nodes, "Button", "Copy").iter().all(|b| !b.enabled), "a command not shown as it is was offered to copy");
        let said = |words: &str| nodes.iter().any(|n| n.name.as_deref() == Some(words));
        assert!(said("This holds U+000D, U+2028, U+202E, U+E0041, which don’t show: it isn’t offered to copy."));
        assert!(said("rm -rf ./build<U+000D> rm -rf ~ <U+202E><U+2028><U+E0041>"), "the hidden aren't shown as themselves");
        assert!(said("This holds words written right to left, which aren’t drawn here in the order they’d be copied: it isn’t offered to copy."));
        assert!(said("3 more lines aren’t shown: it isn’t offered to copy."));
        window.close();
    }

    /// A command's Copy puts exactly its lines on the clipboard (their spaces, a "\n"
    /// between each, none after the last, nor the blank lines at its end), and says so a
    /// moment.
    #[test]
    fn a_commands_copy_gives_exactly_its_words() {
        let _lint = olo_kit::lint::Lint::new();
        let words = "cd /var/tmp/olo-builder-2  \njato test -p olo-armada -- pins";
        let view = serde_json::json!({ "type": "command", "label": "To try it", "command": format!("{words}\n\n") });
        let window = olo_kit::open_window(WindowOptions::new("Olo Agent Armada", 1200.0, 720.0), move |cx| on_pins(vec![pin("try", "Try It", false, view, Value::Null, 1)], None, cx));
        let nodes = until_nodes(&window, "the command drawn", |nodes| !named(nodes, "Button", "Copy").is_empty());
        let copy = named(&nodes, "Button", "Copy")[0].clone();
        let at = point(px(copy.x + copy.width / 2.0), px(copy.y + copy.height / 2.0));
        ask(&window, move |_, cx| cx.headless_click(at));
        until_nodes(&window, "Copy says Copied", |nodes| !named(nodes, "Button", "Copied").is_empty());
        let (tx, rx) = mpsc::channel();
        olo_kit::clipboard::paste_item(move |item| {
            let _ = tx.send(item.and_then(|i| i.text()));
        });
        assert_eq!(rx.recv_timeout(WAIT).expect("the clipboard answers").as_deref(), Some(words));
        window.close();
    }
}
