//! The labels of a program's fields, through AT-SPI, for filling a
//! password in: what `olo_kit::atspi` reads of a window, and more of the
//! field the keyboard is in.

use std::collections::HashMap;

use olo_kit::{
    atspi::{ACCESSIBLE, MAX_DEPTH, MAX_NODES, Ref, a11y_at, call, frames, has, property, state},
    commands::FieldLabel,
};
use olo_screen_fill_wire::Refusal;
use zbus::blocking::Connection;

pub use olo_kit::atspi::trees;

/// AT-SPI has no surface ID. The caller has already established that
/// this process has one toplevel on the screen. The compositor pins its
/// keyboard focus before this read and checks it again afterwards. Chrome
/// under Wayland does not report ACTIVE on its AT-SPI frame.
pub fn field_labels(address: &str, pid: u32, title: &str) -> Result<Vec<FieldLabel>, Refusal> {
    let c = a11y_at(address).ok_or(Refusal::AccessibilityUnavailable)?;
    let frames = frames(&c, pid).ok_or(Refusal::WindowUnidentified)?;
    let reports = frames
        .iter()
        .map(|frame| {
            let title = property::<String>(&c, frame, ACCESSIBLE, "Name")?;
            let states = call::<Vec<u32>>(&c, frame, ACCESSIBLE, "GetState", &())?;
            Some((title, states))
        })
        .collect::<Option<Vec<_>>>()
        .ok_or(Refusal::FieldReadFailed)?;
    let mut left = MAX_NODES;
    let selected = select_fill_frame(&reports, title, |index| focused_editor_under(&c, &frames[index], 0, &mut left).ok_or(Refusal::FieldReadFailed))?;
    let mut fields = Vec::new();
    field_labels_under(&c, &frames[selected], 0, &mut left, &mut fields).ok_or(Refusal::FieldReadFailed)?;
    Ok(fields)
}

fn select_fill_frame(reports: &[(String, Vec<u32>)], title: &str, mut focused_elsewhere: impl FnMut(usize) -> Result<bool, Refusal>) -> Result<usize, Refusal> {
    let mut matching = reports.iter().enumerate().filter(|(_, (name, states))| name == title && has(states, state::SHOWING));
    let (selected, _) = matching.next().ok_or(Refusal::WindowUnidentified)?;
    if matching.next().is_some() {
        return Err(Refusal::MultipleWindows);
    }
    for index in 0..reports.len() {
        if index != selected && focused_elsewhere(index)? {
            return Err(Refusal::MultipleWindows);
        }
    }
    Ok(selected)
}

fn focused_editor_under(c: &Connection, node: &Ref, depth: usize, left: &mut usize) -> Option<bool> {
    if *left == 0 || depth > MAX_DEPTH {
        return None;
    }
    *left -= 1;
    let states: Vec<u32> = call(c, node, ACCESSIBLE, "GetState", &())?;
    if has(&states, state::EDITABLE) && has(&states, state::FOCUSED) {
        return Some(true);
    }
    for child in call::<Vec<Ref>>(c, node, ACCESSIBLE, "GetChildren", &())? {
        if focused_editor_under(c, &child, depth + 1, left)? {
            return Some(true);
        }
    }
    Some(false)
}

#[test]
fn a_wayland_frame_without_active_matches_unless_another_frame_has_a_focused_editor() {
    let showing = 1 << state::SHOWING;
    let reports = [("Garden sign-in".into(), vec![showing]), ("Other frame".into(), vec![showing])];
    let find = |editable_focus: [bool; 2]| select_fill_frame(&reports, "Garden sign-in", |index| Ok(editable_focus[index]));
    assert_eq!(find([true, false]), Ok(0));
    assert_eq!(find([true, true]), Err(Refusal::MultipleWindows));
}

#[test]
fn a_guarded_fill_requires_one_showing_frame_with_the_window_title() {
    let title = "Garden sign-in";
    let showing = vec![1 << state::SHOWING];
    let find = |reports: &[(String, Vec<u32>)]| select_fill_frame(reports, title, |_| Ok(false));
    let duplicates = [(title.into(), showing.clone()), (title.into(), showing.clone())];
    assert_eq!(find(&duplicates), Err(Refusal::MultipleWindows));

    let hidden_match = [(title.into(), vec![0]), ("Other frame".into(), showing)];
    assert_eq!(find(&hidden_match), Err(Refusal::WindowUnidentified));
}

/// Chrome can name a field after an SVG's title inside its label. The
/// screen tree uses the label's own text and skips the icon. Only read
/// static text from a wrapping label on the same connection. A failed
/// read stops the probe. A label with only an icon has empty text.
fn wrapping_label(c: &Connection, node: &Ref, left: &mut usize) -> Option<Option<String>> {
    const LABELLED_BY: u32 = 2;
    let relations: Vec<(u32, Vec<Ref>)> = call(c, node, ACCESSIBLE, "GetRelationSet", &())?;
    let mut labels = relations.iter().filter(|(kind, _)| *kind == LABELLED_BY).flat_map(|(_, refs)| refs);
    let Some(label) = labels.next() else { return Some(None) };
    if labels.next().is_some() || label.0 != node.0 || call::<String>(c, label, ACCESSIBLE, "GetRoleName", &())? != "label" {
        return Some(None);
    }
    let children: Vec<Ref> = call(c, label, ACCESSIBLE, "GetChildren", &())?;
    if !children.contains(node) {
        return Some(None);
    }
    let mut words = Vec::new();
    for child in children.iter().filter(|child| *child != node) {
        *left = left.checked_sub(1)?;
        if child.0 != node.0 {
            return Some(None);
        }
        match call::<String>(c, child, ACCESSIBLE, "GetRoleName", &())?.as_str() {
            "image" | "icon" => {}
            "static" => words.push(property::<String>(c, child, ACCESSIBLE, "Name")?),
            _ => return Some(None),
        }
    }
    Some(Some(words.join(" ")))
}

/// Chrome reports both a datalist and an explicit ARIA combo box as
/// "combo box". Only the latter has xml-roles=combobox.
fn editor_role(kind: &str, tag: &str, input_type: &str, xml_roles: &str) -> Option<&'static str> {
    match kind {
        "password text" => return Some("PasswordInput"),
        "combo box" if tag == "input" && matches!(input_type, "text" | "email" | "search" | "tel" | "url") => {}
        "entry" | "text" | "text box" => {}
        _ => return None,
    }
    Some(match (tag, xml_roles.split_ascii_whitespace().next(), input_type) {
        ("input", Some("combobox"), _) if kind == "combo box" => "ComboBox",
        ("input" | "textarea", Some("textbox"), _) => "TextInput",
        ("input" | "textarea", Some("searchbox"), _) | ("input", _, "search") => "SearchInput",
        ("textarea", _, _) => "MultilineTextInput",
        _ => "TextInput",
    })
}

fn editor_name<'a>(raw: &'a str, source: &str, placeholder: &'a str, label: Option<&'a str>) -> &'a str {
    let name = label.unwrap_or(raw).trim();
    let placeholder = placeholder.trim();
    if !placeholder.is_empty() && (name.is_empty() || source == "tooltip") { placeholder } else { name }
}

#[test]
fn chrome_fields_match_the_names_and_roles_in_the_screen_tree() {
    let email = "Your work email";
    for (raw, source, label, expected) in [
        ("", "", None, email),
        ("Envelope", "related-element", Some(""), email),
        ("Enter an address", "tooltip", None, email),
        ("Envelope Address", "related-element", Some("Address"), "Address"),
        ("Work", "attribute", None, "Work"),
    ] {
        assert_eq!(editor_name(raw, source, email, label), expected, "{raw:?}");
    }
    for (kind, tag, input_type, aria, expected) in [
        ("combo box", "input", "text", "", Some("TextInput")),
        ("combo box", "input", "email", "", Some("TextInput")),
        ("combo box", "input", "text", "combobox", Some("ComboBox")),
        ("combo box", "input", "search", "", Some("SearchInput")),
        ("entry", "input", "search", "", Some("SearchInput")),
        ("entry", "input", "search", "textbox", Some("TextInput")),
        ("entry", "input", "text", "searchbox", Some("SearchInput")),
        ("entry", "textarea", "", "", Some("MultilineTextInput")),
        ("password text", "input", "password", "", Some("PasswordInput")),
        ("combo box", "input", "number", "", None),
        ("combo box", "input", "password", "", None),
        ("combo box", "other", "text", "", None),
    ] {
        assert_eq!(editor_role(kind, tag, input_type, aria), expected, "{kind} {tag} {input_type} {aria}");
    }
}

fn editor(c: &Connection, node: &Ref, focused: bool, left: &mut usize, fields: &mut Vec<FieldLabel>) -> Option<()> {
    let kind: String = call(c, node, ACCESSIBLE, "GetRoleName", &())?;
    let attrs: HashMap<String, String> = call(c, node, ACCESSIBLE, "GetAttributes", &())?;
    let attr = |key: &str| attrs.get(key).map(String::as_str).unwrap_or_default();
    let tag = attr("tag");
    let Some(role) = editor_role(&kind, tag, attr("text-input-type"), attr("xml-roles")) else { return Some(()) };
    let raw: String = property(c, node, ACCESSIBLE, "Name")?;
    let source = attr("name-from");
    let html = matches!(tag, "input" | "textarea");
    let label = if html && source == "related-element" { wrapping_label(c, node, left)? } else { None };
    let name = if html { editor_name(&raw, source, attr("placeholder"), label.as_deref()) } else { &raw };
    fields.push(FieldLabel { role: role.to_owned(), name: (!name.is_empty()).then(|| name.to_owned()), focused });
    Some(())
}

fn field_labels_under(c: &Connection, node: &Ref, depth: usize, left: &mut usize, fields: &mut Vec<FieldLabel>) -> Option<()> {
    if *left == 0 || depth > MAX_DEPTH {
        return None;
    }
    *left -= 1;
    let states: Vec<u32> = call(c, node, ACCESSIBLE, "GetState", &())?;
    if !has(&states, state::SHOWING) {
        return Some(());
    }
    if has(&states, state::EDITABLE) && has(&states, state::ENABLED) && has(&states, state::SENSITIVE) {
        editor(c, node, has(&states, state::FOCUSED), left, fields)?;
    }
    for child in call::<Vec<Ref>>(c, node, ACCESSIBLE, "GetChildren", &())? {
        field_labels_under(c, &child, depth + 1, left, fields)?;
    }
    Some(())
}
