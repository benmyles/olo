//! A pin's view read with its data, as every app draws it and as the daemon says what was
//! cut of it: the binding of a view's strings to the data (`{{path}}`), and the caps each
//! block keeps (how many of a list's items, how long a text or a label, what doesn't show
//! as itself). One copy, so the app's drawing and the daemon's words agree
//! ([`cut_by_caps`]: `PinLooked::caps`, said with or without an app connected).

use serde_json::Value;

/// How deep a view's blocks may nest, and how many a pin may have: a view from an agent
/// is drawn whatever it is.
pub const DEEPEST: usize = 12;
pub const MOST_BLOCKS: usize = 400;
/// The most items a `list` shows: the rest are said ("and 14 more").
pub const MOST_LIST_ITEMS: usize = 60;
/// The most characters a `text` shows, and a label, a heading, a list item's text or
/// detail, a stat's figure: the rest cut, with "…".
pub const MOST_TEXT: usize = 4000;
pub const MOST_LABEL: usize = 200;
pub const MOST_ITEM: usize = 500;
/// The most points a chart's series has: the rest aren't drawn.
pub const MOST_POINTS: usize = 1000;
/// The most rows a `facts` block shows: the rest are said ("and 14 more").
pub const MOST_FACTS: usize = 50;
/// The most `section` folds a pin keeps (`PinInfo::folds`, by the sections' ids): a fold
/// past them is refused in words.
pub const MOST_SECTION_FOLDS: usize = 64;

/// Whether `id` is an id a pin's block may have (a `section`'s, a field's): letters,
/// digits, '-', '_' and '.', at most 64 of them, as a pin's name is.
pub fn is_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// The ids of a view's `section` blocks, as they are drawn (to [`MOST_BLOCKS`], [`DEEPEST`]):
/// what a section's fold may name. Literal ids alone, never read from the data, so a fold
/// stays with its section as the data changes.
pub fn section_ids(view: &Value) -> Vec<String> {
    fn walk(block: &Value, depth: usize, n: &mut usize, ids: &mut Vec<String>) {
        if depth > DEEPEST || *n >= MOST_BLOCKS {
            return;
        }
        *n += 1;
        if kind_of(block) == "section"
            && let Some(id) = block.get("id").and_then(Value::as_str).filter(|id| is_id(id) && !id.contains("{{"))
            && !ids.iter().any(|i| i == id)
        {
            ids.push(id.to_owned());
        }
        for child in block.get("children").and_then(Value::as_array).into_iter().flatten() {
            walk(child, depth + 1, n, ids);
        }
    }
    let mut ids = Vec::new();
    walk(view, 0, &mut 0, &mut ids);
    ids
}

/// The `section` block of `view` whose id is `id`, where it has one.
pub fn section_of<'a>(view: &'a Value, id: &str) -> Option<&'a Value> {
    fn walk<'a>(block: &'a Value, id: &str, depth: usize) -> Option<&'a Value> {
        if depth > DEEPEST {
            return None;
        }
        if kind_of(block) == "section" && block.get("id").and_then(Value::as_str) == Some(id) {
            return Some(block);
        }
        block.get("children").and_then(Value::as_array).into_iter().flatten().find_map(|child| walk(child, id, depth + 1))
    }
    walk(view, id, 0)
}

/// A block's items (`list`'s, `steps`'): a list, or one value as a list of one, or none.
pub fn items_of(block: &Value, data: Option<&Value>, key: &str) -> Vec<Value> {
    match prop(block, data, key) {
        Value::Array(items) => items,
        Value::Null => Vec::new(),
        other => vec![other],
    }
}

/// A `facts` block's rows, each its key and its value in words: a list of `{key, value}`
/// in its own order, or an object, its keys in alphabetical order (the host keeps no
/// other: its JSON's objects are sorted).
pub fn facts_of(block: &Value, data: Option<&Value>) -> Vec<(String, String)> {
    match prop(block, data, "rows") {
        Value::Array(rows) => rows
            .iter()
            .map(|row| match row {
                Value::Object(map) => (map.get("key").map(said).unwrap_or_default(), map.get("value").map(said).unwrap_or_default()),
                Value::Array(pair) => (pair.first().map(said).unwrap_or_default(), pair.get(1).map(said).unwrap_or_default()),
                other => (String::new(), said(other)),
            })
            .collect(),
        Value::Object(map) => {
            let mut rows: Vec<(String, String)> = map.iter().map(|(k, v)| (k.clone(), said(v))).collect();
            rows.sort_by(|a, b| a.0.cmp(&b.0));
            rows
        }
        _ => Vec::new(),
    }
}

/// The value at `path` of `data` ("sprint.days.0": keys, and places in lists).
pub fn lookup<'a>(data: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').map(str::trim).filter(|key| !key.is_empty()).try_fold(data, |at, key| match at {
        Value::Object(map) => map.get(key),
        Value::Array(list) => key.parse::<usize>().ok().and_then(|i| list.get(i)),
        _ => None,
    })
}

/// A value as a pin writes it: text as it is, a whole number without its ".0".
pub fn said(value: &Value) -> String {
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
pub fn bound(data: &Value, text: &str) -> Value {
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
pub fn bound_value(data: Option<&Value>, value: &Value) -> Value {
    match (value, data) {
        (Value::String(text), Some(data)) => bound(data, text),
        (other, _) => other.clone(),
    }
}

/// A block's property, as [`bound_value`] reads it.
pub fn prop(block: &Value, data: Option<&Value>, key: &str) -> Value {
    block.get(key).map_or(Value::Null, |value| bound_value(data, value))
}

pub fn prop_text(block: &Value, data: Option<&Value>, key: &str) -> String {
    said(&prop(block, data, key))
}

pub fn prop_number(block: &Value, data: Option<&Value>, key: &str) -> Option<f64> {
    match prop(block, data, key) {
        Value::Number(n) => n.as_f64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

pub fn prop_flag(block: &Value, key: &str) -> bool {
    block.get(key).and_then(Value::as_bool).unwrap_or(false)
}

/// Whether `c` doesn't show as what it is: [`crate::files::hidden`]'s (a control, a mark
/// that turns text's direction, a space of no width), and a line or paragraph separator,
/// the Arabic letter mark and a tag (U+E0000–U+E007F), which no font draws.
pub fn unseen(c: char) -> bool {
    crate::files::hidden(c) || matches!(c, '\u{2028}' | '\u{2029}' | '\u{061c}' | '\u{e0000}'..='\u{e007f}')
}

/// Words as a block shows them: what doesn't show as itself ([`unseen`]) taken out (a
/// line's end and a tab kept where `lines`), then cut to `most` characters with "…".
/// Also how many were taken out, and how many cut.
pub fn shown(text: &str, most: usize, lines: bool) -> (String, usize, usize) {
    let mut out = String::with_capacity(text.len().min(most * 4));
    let (mut hidden, mut count, mut cut) = (0usize, 0usize, 0usize);
    for c in text.chars() {
        if unseen(c) && !(lines && matches!(c, '\n' | '\t')) {
            hidden += 1;
            continue;
        }
        if count < most {
            out.push(c);
            count += 1;
        } else {
            cut += 1;
        }
    }
    if cut > 0 {
        out.pop();
        out.push('…');
        cut += 1;
    }
    (out, hidden, cut)
}

/// The blocks a view has, counted as the app draws them (to [`MOST_BLOCKS`], [`DEEPEST`]):
/// what places a pin in a column, the same whether it is folded or open.
pub fn blocks_in(view: &Value) -> usize {
    fn count(block: &Value, depth: usize, n: &mut usize) {
        if depth > DEEPEST || *n >= MOST_BLOCKS {
            return;
        }
        *n += 1;
        for child in block.get("children").and_then(Value::as_array).into_iter().flatten() {
            count(child, depth + 1, n);
        }
    }
    let mut n = 0;
    count(view, 0, &mut n);
    n
}

/// What of a pin every app leaves out by its caps, each in words: a list's items past
/// [`MOST_LIST_ITEMS`], text past its most, what doesn't show as itself (a control, a mark
/// that turns text's direction), blocks past [`MOST_BLOCKS`] or nested past [`DEEPEST`].
/// What a layout cuts (a width too narrow) is the app's to say, as it draws it.
pub fn cut_by_caps(view: &Value, data: &Value) -> Vec<String> {
    let mut said = Vec::new();
    let mut count = 0usize;
    walk(view, Some(data), 0, &mut count, &mut said);
    said
}

fn kind_of(block: &Value) -> &str {
    block.get("type").and_then(Value::as_str).unwrap_or("")
}

/// A block's name in words: its type, and its label or text where it has one ("stat
/// “Velocity”"); else its place among the pin's blocks ("row 4").
pub fn named(block: &Value, data: Option<&Value>, at: usize) -> String {
    let kind = kind_of(block);
    let label = ["label", "text", "title"].iter().map(|k| prop_text(block, data, k)).find(|t| !t.is_empty()).map(|t| shown(&t, 40, false).0);
    match label {
        Some(label) => format!("{kind} “{label}”"),
        None => format!("{kind} {at}"),
    }
}

fn walk(block: &Value, data: Option<&Value>, depth: usize, count: &mut usize, said: &mut Vec<String>) {
    *count += 1;
    if depth > DEEPEST || *count > MOST_BLOCKS {
        if *count == MOST_BLOCKS + 1 || depth == DEEPEST + 1 {
            said.push(format!("blocks past {MOST_BLOCKS}, or nested deeper than {DEEPEST}, aren’t drawn: the pin says “The rest of this pin is too deep or too long to draw.”"));
        }
        return;
    }
    let at = *count;
    let text = |key: &str, most: usize, lines: bool, said: &mut Vec<String>| {
        let words = prop_text(block, data, key);
        let (_, hidden, cut) = shown(&words, most, lines);
        if hidden > 0 {
            let which = if hidden == 1 { "1 character that doesn’t show as itself".to_owned() } else { format!("{hidden} characters that don’t show as themselves") };
            said.push(format!("{}: {which} (a control, a mark that turns text’s direction) taken out of its {key}", named(block, data, at)));
        }
        if cut > 0 {
            said.push(format!("{}: its {key} is {} characters, cut at {most}", named(block, data, at), words.chars().count() - hidden));
        }
    };
    let some = |n: usize, one: &str, many: &str| if n == 1 { one.to_owned() } else { many.replace("{n}", &n.to_string()) };
    // (Words of a block's items or rows, each cut at `most`: how many had characters taken
    // out, how many were cut, said once for the block.)
    let words_said = |words: &mut dyn Iterator<Item = (String, usize)>, of: &str, said: &mut Vec<String>| {
        let (mut hidden, mut cut) = (0usize, 0usize);
        for (w, most) in words {
            let (_, h, c) = shown(&w, most, false);
            hidden += h;
            cut += usize::from(c > 0);
        }
        if hidden > 0 {
            said.push(format!("{}: {} taken out of its {of}", named(block, data, at), some(hidden, "1 character that doesn’t show as itself", "{n} characters that don’t show as themselves")));
        }
        if cut > 0 {
            said.push(format!("{}: {cut} of its {of}’ words are longer than they show, and cut", named(block, data, at)));
        }
    };
    match kind_of(block) {
        "column" | "row" | "section" => {
            if kind_of(block) == "section" {
                text("title", MOST_LABEL, false, said);
                text("count", MOST_LABEL, false, said);
            }
            for child in block.get("children").and_then(Value::as_array).into_iter().flatten() {
                walk(child, data, depth + 1, count, said);
            }
        }
        "callout" => {
            text("title", MOST_LABEL, false, said);
            text("text", MOST_TEXT, true, said);
        }
        "time" => text("label", MOST_LABEL, false, said),
        "steps" => {
            let items = items_of(block, data, "items");
            if items.len() > MOST_LIST_ITEMS {
                said.push(format!("{}: {} steps, the first {MOST_LIST_ITEMS} shown (and “and {} more” under them)", named(block, data, at), items.len(), items.len() - MOST_LIST_ITEMS));
            }
            let mut words = items.iter().take(MOST_LIST_ITEMS).flat_map(|item| match item {
                Value::Object(map) => ["text", "detail", "who"].iter().map(|k| (map.get(*k).map(said_of).unwrap_or_default(), if *k == "who" { MOST_LABEL } else { MOST_ITEM })).collect::<Vec<_>>(),
                other => vec![(said_of(other), MOST_ITEM)],
            });
            words_said(&mut words, "steps", said);
        }
        "facts" => {
            let rows = facts_of(block, data);
            if rows.len() > MOST_FACTS {
                said.push(format!("{}: {} rows, the first {MOST_FACTS} shown (and “and {} more” under them)", named(block, data, at), rows.len(), rows.len() - MOST_FACTS));
            }
            let mut words = rows.into_iter().take(MOST_FACTS).flat_map(|(k, v)| [(k, MOST_LABEL), (v, MOST_ITEM)]);
            words_said(&mut words, "rows", said);
        }
        "heading" => text("text", MOST_LABEL, false, said),
        "text" => text("text", MOST_TEXT, true, said),
        "stat" => {
            text("label", MOST_LABEL, false, said);
            text("value", MOST_LABEL, false, said);
        }
        "progress" | "field" | "checkbox" | "select" | "button" => text("label", MOST_LABEL, false, said),
        // (An item ticked: its words as a list's item's, its detail under them.)
        "tick" => {
            text("label", MOST_ITEM, false, said);
            text("detail", MOST_ITEM, false, said);
        }
        "list" => {
            let items = match prop(block, data, "items") {
                Value::Array(items) => items,
                Value::Null => Vec::new(),
                other => vec![other],
            };
            if items.len() > MOST_LIST_ITEMS {
                said.push(format!("{}: {} items, the first {MOST_LIST_ITEMS} shown (and “and {} more” under them)", named(block, data, at), items.len(), items.len() - MOST_LIST_ITEMS));
            }
            let (mut hidden, mut cut) = (0usize, 0usize);
            for item in items.iter().take(MOST_LIST_ITEMS) {
                for words in match item {
                    Value::Object(map) => vec![map.get("text").map(said_of).unwrap_or_default(), map.get("detail").map(said_of).unwrap_or_default()],
                    other => vec![said_of(other)],
                } {
                    let (_, h, c) = shown(&words, MOST_ITEM, false);
                    hidden += h;
                    cut += usize::from(c > 0);
                }
            }
            if hidden > 0 {
                let which = if hidden == 1 { "1 character that doesn’t show as itself".to_owned() } else { format!("{hidden} characters that don’t show as themselves") };
                said.push(format!("{}: {which} taken out of its items", named(block, data, at)));
            }
            if cut > 0 {
                said.push(format!("{}: {cut} of its items’ words are longer than {MOST_ITEM} characters, and cut there", named(block, data, at)));
            }
        }
        "chart" => {
            for one in block.get("series").and_then(Value::as_array).into_iter().flatten() {
                if let Value::Array(values) = prop(one, data, "values")
                    && values.len() > MOST_POINTS
                {
                    said.push(format!("{}: series “{}” has {} points, the first {MOST_POINTS} drawn", named(block, data, at), shown(&prop_text(one, data, "name"), 40, false).0, values.len()));
                }
            }
        }
        _ => {}
    }
}

fn said_of(value: &Value) -> String {
    said(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// What a view's strings read from the data: a path alone is the value there (so a
    /// list or a number stays one, for a chart or a table), among other words its text,
    /// and a path that finds nothing is nothing (a pin drawn before its data came).
    #[test]
    fn a_views_strings_read_the_data() {
        let data = json!({ "sprint": { "name": "S12", "left": [9, 7, 4.5], "done": 14.0 }, "who": ["ann", "bo"] });
        assert_eq!(bound(&data, "{{sprint.left}}"), json!([9, 7, 4.5]));
        assert_eq!(bound(&data, " {{ sprint.done }} "), json!(14.0));
        assert_eq!(bound(&data, "Sprint {{sprint.name}}: {{sprint.done}} done, {{who.1}} next"), json!("Sprint S12: 14 done, bo next"));
        assert_eq!(bound(&data, "{{sprint.left.2}} left"), json!("4.5 left"));
        assert_eq!(bound(&data, "{{nothing.here}}"), Value::Null);
        assert_eq!(bound(&data, "{{nothing.here}} items, {{unclosed"), json!(" items, {{unclosed"));
    }

    /// What the caps cut is said, and nothing of a pin they leave whole: a list of 74 items,
    /// a text of 5,000 characters with a mark that turns text's direction in it, a stat whose
    /// figure is bound from the data. (The daemon says these to the agent with no app
    /// connected; a wrong count there misleads it about its own pin.)
    #[test]
    fn what_the_caps_cut_is_said_and_nothing_else() {
        let view = json!({ "type": "column", "children": [
            { "type": "list", "title": "Done", "items": "{{done}}" },
            { "type": "text", "text": "{{notes}}" },
            { "type": "stat", "label": "Velocity", "value": "{{v}}" },
        ]});
        let data = json!({ "done": (0..74).map(|n| format!("item {n}")).collect::<Vec<_>>(), "notes": format!("a\u{202e}{}", "x".repeat(5000)), "v": 23 });
        let said = cut_by_caps(&view, &data);
        assert_eq!(said.len(), 3, "{said:#?}");
        assert!(said[0].contains("74 items, the first 60 shown"), "{said:#?}");
        assert!(said[1].contains("1 character that doesn’t show as itself"), "{said:#?}");
        assert!(said[2].contains("is 5001 characters, cut at 4000"), "{said:#?}");
        assert!(cut_by_caps(&view, &json!({ "done": ["one"], "notes": "short", "v": 1 })).is_empty());
    }

    /// What the caps cut of the new blocks is said, a section's children read as a column's:
    /// a steps block of 74 (60 shown), facts of 55 rows (50 shown) inside a section, a
    /// step's words past their most; nothing of a pin within them. (The daemon says these to
    /// the agent with no app connected: missed, it believes every step is shown.)
    #[test]
    fn what_the_caps_cut_of_steps_and_facts_is_said() {
        let view = json!({ "type": "column", "children": [
            { "type": "steps", "items": "{{steps}}" },
            { "type": "section", "id": "env", "title": "Where it runs", "children": [{ "type": "facts", "rows": "{{facts}}" }] },
        ]});
        let steps: Vec<Value> = (0..74).map(|n| json!({ "text": if n == 3 { "x".repeat(600) } else { format!("Step {n}") }, "state": "done" })).collect();
        let facts = Value::Object((0..55).map(|n| (format!("key {n:02}"), json!(n))).collect());
        let said = cut_by_caps(&view, &json!({ "steps": steps, "facts": facts }));
        assert_eq!(said.len(), 3, "{said:#?}");
        assert!(said[0].contains("74 steps, the first 60 shown"), "{said:#?}");
        assert!(said[1].contains("1 of its steps’ words are longer than they show"), "{said:#?}");
        assert!(said[2].contains("55 rows, the first 50 shown"), "{said:#?}");
        assert!(cut_by_caps(&view, &json!({ "steps": [{ "text": "One", "state": "doing" }], "facts": { "b": 2, "a": 1 } })).is_empty());
        assert_eq!(facts_of(&json!({ "rows": { "b": 2, "a": 1 } }), None), [("a".to_owned(), "1".to_owned()), ("b".to_owned(), "2".to_owned())]);
    }
}
