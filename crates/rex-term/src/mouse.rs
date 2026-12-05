//! The mouse over a terminal: where a turn of the wheel goes, and what a program that
//! asked for the mouse is told of it. (Olo Rex Client's own until 2026-12-04, in its hub.)

use olo_rex_vt::GhosttyTerminal;
use olo_rex_vt::input::{KeyMods, MouseAction, MouseButton, MouseEncoder, MouseGeometry};

/// The size, in its own units, of a cell as the mouse encoder is told it.
const MOUSE_CELL: (u32, u32) = (10, 20);

/// Where a turn of the wheel over a pane goes, as in a local terminal
/// (Terminal's rules: `apps/terminal/src/view.rs`, `Mouse::wheel`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wheel {
    /// Its history scrolls.
    Scrollback,
    /// Its program asked for the mouse: told of each step (Shift keeps it).
    Report,
    /// The alternate screen (a pager, an editor), the program asked for
    /// arrows for the wheel (mode 1007): an arrow key a line.
    Arrows,
    /// The alternate screen, no history to scroll and nothing asked for.
    Nothing,
}

pub fn wheel_goes(tracking: bool, shift: bool, alternate: bool, alternate_scroll: bool) -> Wheel {
    let reporting = tracking && !shift;
    if !reporting && !alternate {
        Wheel::Scrollback
    } else if reporting {
        Wheel::Report
    } else if alternate_scroll {
        Wheel::Arrows
    } else {
        Wheel::Nothing
    }
}

/// `n` presses of the up or down arrow, as the program reads them (its
/// application cursor keys, mode 1, or not).
pub fn arrows(up: bool, n: u32, app_cursor: bool) -> Vec<u8> {
    let key = if up { "A" } else { "B" };
    let one = if app_cursor { format!("\x1bO{key}") } else { format!("\x1b[{key}") };
    one.repeat(n as usize).into_bytes()
}

/// The modifiers held, as a terminal's mouse report says them.
pub fn key_mods(m: &olo_kit::Modifiers) -> KeyMods {
    KeyMods((if m.shift { KeyMods::SHIFT } else { 0 }) | (if m.control { KeyMods::CTRL } else { 0 }) | (if m.alt { KeyMods::ALT } else { 0 }) | (if m.platform { KeyMods::SUPER } else { 0 }))
}

/// A press, a release or a move of the mouse over cell `(col, row)` of `terminal`, as
/// its program asked to be told of them (its terminal's modes: which events, and how
/// written): the bytes to send it, or None where it hasn't asked for the mouse, or for
/// this (a move with no button held under plain tracking). A wheel's step is a press of
/// button four or five, never held. `encoder` and `held` are the pane's own, kept
/// between calls (the encoder made at the first; the button held, if one is).
pub fn report(
    encoder: &mut Option<MouseEncoder>,
    held: &mut Option<MouseButton>,
    terminal: &GhosttyTerminal,
    action: MouseAction,
    button: Option<MouseButton>,
    mods: KeyMods,
    (col, row): (u16, u16),
) -> Option<Vec<u8>> {
    if !terminal.mouse_tracking() {
        return None;
    }
    if encoder.is_none() {
        *encoder = MouseEncoder::new().ok();
    }
    let encoder = encoder.as_mut()?;
    encoder.sync_from_terminal(terminal).ok()?;
    // (Cells of a size of their own: the cell under the pointer is the
    // drawing's to say, by its own measure; a program asking for
    // pixels, rare, gets them in proportion.)
    let (cols, rows) = terminal.size();
    let (w, h) = MOUSE_CELL;
    encoder
        .set_geometry(MouseGeometry {
            screen_width: u32::from(cols.max(1)) * w,
            screen_height: u32::from(rows.max(1)) * h,
            cell_width: w,
            cell_height: h,
            padding_top: 0,
            padding_bottom: 0,
            padding_right: 0,
            padding_left: 0,
        })
        .ok()?;
    let wheel = matches!(button, Some(MouseButton::Four | MouseButton::Five));
    if action == MouseAction::Press && !wheel {
        *held = button;
    }
    encoder.set_any_button_pressed(held.is_some()).ok()?;
    let at = (f32::from(col) * w as f32 + w as f32 / 2.0, f32::from(row) * h as f32 + h as f32 / 2.0);
    let bytes = encoder.encode(action, button, mods, at.0, at.1).ok();
    if action == MouseAction::Release {
        *held = None;
    }
    bytes.filter(|b| !b.is_empty())
}
