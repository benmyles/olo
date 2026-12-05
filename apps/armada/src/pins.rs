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
//!   `chart` (lines over `labels`), `divider`, and what a person fills in and presses:
//!   `field`, `checkbox`, `select`, `button`;
//! - **the data**, which a string of the view reads with `{{path.to.value}}`: alone, the
//!   value itself (a list's items, a chart's values); among other words, its text.
//!
//! Every block is drawn with the kit's own controls, so a pin looks like the rest of Olo
//! in every look and at every scale, and is read and driven by agents as any window is.
//! A button says its `action` to the pin's owner, with what the pin's fields hold
//! (`Request::PinAction`: the daemon types it to that agent as the person's own words).
//! A block the app doesn't know is said where it would be, for its agent to see.

use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

use olo_armada_proto::PinInfo;
use olo_kit::{
    MouseDownEvent, Pixels, Point, ScrollHandle,
    widgets::{BBox, Graph, ScrollView, Series, separator},
};
use serde_json::Value;

use super::*;

/// What the tab keeps between two drawings of it: what the person has put in each pin's
/// controls, by pin and by the control's id, and each table's list.
#[derive(Default)]
pub struct PinsPane {
    fields: HashMap<(String, String), Child<TextField>>,
    checks: HashMap<(String, String), bool>,
    choices: HashMap<(String, String), usize>,
    tables: HashMap<(String, usize), ListModel>,
    scroll: ScrollHandle,
}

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
    /// A pin's button: the pin, and the action it says.
    Press(String, String),
    Remove(String),
    /// A pin's own menu, asked for over it (the right button): which pin, and where.
    Context(String, Point<Pixels>),
    Typed,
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

/// A block's property, with the data read into it where it is a string.
fn prop(block: &Value, data: &Value, key: &str) -> Value {
    match block.get(key) {
        Some(Value::String(text)) => bound(data, text),
        Some(other) => other.clone(),
        None => Value::Null,
    }
}

fn prop_text(block: &Value, data: &Value, key: &str) -> String {
    said(&prop(block, data, key))
}

fn prop_number(block: &Value, data: &Value, key: &str) -> Option<f64> {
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
            PinsMsg::Press(pin, action) => {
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
                    collect_selects(&info.view, &info.data, &mut options, 0);
                    for ((of, id), chosen) in &self.pins_pane.choices {
                        if *of == pin
                            && let Some(option) = options.get(id).and_then(|o| o.get(*chosen))
                        {
                            values.insert(id.clone(), Value::String(option.clone()));
                        }
                    }
                }
                let owner = self.pins.iter().find(|p| p.name == pin).map(|p| p.owner.clone()).unwrap_or_default();
                self.run_daemon_action(Request::PinAction { tree_id, name: pin, action, values: Value::Object(values) }, format!("Told {owner}."), cx);
            }
            PinsMsg::Context(pin, at) => {
                // (Removing a pin is in its menu: a link for it in every pin's frame was
                // a standing button on something that needs nothing done.)
                let view = cx.view_ref();
                olo_kit::menu::context_menu(cx, Menu::new("Pin").item("Remove Pin", "remove"), at, move |command, wcx| {
                    if command == "remove" {
                        view.send(wcx, Msg::Pins(PinsMsg::Remove(pin.clone())));
                    }
                });
            }
            PinsMsg::Remove(pin) => {
                let Some(tree_id) = self.active_tree.clone() else { return };
                let title = self.pins.iter().find(|p| p.name == pin).map(|p| p.title.clone()).unwrap_or_else(|| pin.clone());
                self.pins_pane.fields.retain(|(of, _), _| *of != pin);
                self.pins_pane.checks.retain(|(of, _), _| *of != pin);
                self.pins_pane.choices.retain(|(of, _), _| *of != pin);
                self.pins_pane.tables.retain(|(of, _), _| *of != pin);
                self.run_daemon_action(Request::PinRemove { tree_id, name: pin }, format!("Removed “{title}”. Its agent can pin it again."), cx);
            }
        }
    }

    /// One block of a pin's view, `width` across; `count` the blocks drawn so far.
    fn pin_block(&mut self, cx: &mut Cx<Self>, pin: &PinInfo, block: &Value, width: f32, count: &mut usize, depth: usize) -> Element {
        *count += 1;
        let data = &pin.data;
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
                let aligned = |row: olo_kit::Element| match block.get("align").and_then(Value::as_str) {
                    Some("end") => row.justify_end().items_center(),
                    Some("center") => row.justify_center().items_center(),
                    _ => row.items_end(),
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
                    let drawn = self.pin_block(cx, pin, child, each, count, depth + 1);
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
                div().h(px(height)).w_full().flex_shrink_0().child(graph).into_element()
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
                let name = pin.name.clone();
                Button::new(if label.is_empty() { action.clone() } else { label })
                    .default(prop_flag(block, "default"))
                    .enabled(self.conn.is_some())
                    .on_click(cx.msg(Msg::Pins(PinsMsg::Press(name, action))))
                    .into_element()
            }
            "" => note("(A block with no \"type\".)".into()),
            other => note(format!("(This app doesn’t know the block “{other}”.)")),
        }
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

        // The pins, each in a box under its title, in as many columns as there is room
        // for: a pin goes in the column that is shortest so far (by its blocks).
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
        let pins = self.pins.clone();
        let mut columns: Vec<(usize, Vec<Element>)> = (0..across).map(|_| (0, Vec::new())).collect();
        for pin in &pins {
            let mut count = 0usize;
            let body = self.pin_block(cx, pin, &pin.view, box_w, &mut count, 0);
            let name = pin.name.clone();
            let foot = format!("{} · {}", pin.owner, crate::board::said_when(pin.data_updated_at.max(pin.updated_at)));
            let boxed = BBox::new(pin.title.clone()).child(body).child(StringView::new(foot).small(true).dim(true).cut(true).height(m::LABEL_ROW));
            let shortest = (0..across).min_by_key(|i| columns[*i].0).unwrap_or(0);
            columns[shortest].0 += count + 3;
            columns[shortest].1.push(
                div()
                    .w_full()
                    .on_mouse_down(MouseButton::Right, cx.listener(move |this: &mut Self, e: &MouseDownEvent, cx| this.message(Msg::Pins(PinsMsg::Context(name.clone(), e.position)), cx)))
                    .child(boxed)
                    .into_element(),
            );
        }
        let mut grid = div().flex().flex_row().items_start().gap(px(gap)).w_full().p(px(within));
        for (_, boxes) in columns {
            grid = grid.child(div().flex().flex_col().gap(px(m::SPACING)).w(px(col_w)).flex_shrink_0().children(boxes));
        }
        div().size_full().flex().flex_col().gap(px(m::STACK)).child(head).child(div().flex_1().min_h_0().w_full().child(ScrollView::new(&self.pins_pane.scroll).child(grid))).into_element()
    }
}

/// A view's selects and their options, by id (what a pressed button reads a choice from).
fn collect_selects(block: &Value, data: &Value, into: &mut HashMap<String, Vec<String>>, depth: usize) {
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
}
