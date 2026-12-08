//! An agent's or a terminal's terminal on the host, as Olo Agent Armada shows it: Olo's
//! own terminal pane (`olo-rex-term`, what Olo Rex Client draws a pane with; Ben,
//! 2026-12-04: "terminals on the remote host with Rex's low-latency code shared and all
//! terminal themes").
//!
//! What comes from the host (a `GHOSTSNP` snapshot on attach, then `PtyOutput`'s bytes)
//! is written to an in-process `GhosttyTerminal`, and drawn by the shared renderer: rows
//! cached between frames, box drawing on device pixels, Kitty pictures, smooth
//! scrolling through its history, in whichever of Olo's terminal themes the person
//! chose. What is typed goes to the host through the app's one writer; a letter typed
//! is drawn at once where the host's echo is slow to come back (`predict`: checked
//! against the echo when it comes, never shown where nothing echoes, as at a password).
//! Text is selected by dragging (a word by two clicks, a line by three), copied with the
//! Copy key and pasted with Paste; the wheel scrolls the history, or goes to the program
//! where it asked for the mouse or for arrows.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use olo_kit::{
    Bounds, CursorStyle, Cx, Element, FocusHandle, InteractiveElement as _, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement as _, Pixels, RenderImage,
    ScrollWheelEvent, Styled as _, TextInput, View, WindowCx, agent, div, px, style, term_keys, theme,
};
use olo_rex_term::{
    frame::Frame,
    mouse::{self, Wheel},
    predict::{self, Overlay, Predictor},
    settings::{PADDING, TermLook},
    terminal_pane::{self, Metrics, PanePaintArgs, PaneVisualState},
    themes,
};
use olo_rex_vt::{
    GhosttyTerminal, RenderState, ScreenKind, TerminalTheme,
    input::{MouseAction, MouseButton as VtButton, MouseEncoder},
    try_decode_snapshot_prefix,
};

/// The well's own border, inside which the pane is drawn.
const BORDER_INSET: f32 = 2.0;

/// What was typed, and its number among what is typed here ([`TerminalView::typing_went`]
/// and [`TerminalView::typing_answered`] are told of it by that number).
pub type OnInput = Rc<dyn Fn(Vec<u8>, u64, &mut WindowCx)>;
pub type OnResize = Rc<dyn Fn(u16, u16, &mut WindowCx)>;
/// The colours the terminal is drawn in, for the host's terminal to answer with.
pub type OnColors = Rc<dyn Fn(&TerminalTheme, &mut WindowCx)>;
/// Files for the terminal's program: dropped on it (their paths), or offered by the
/// clipboard to a paste (none: the window reads it), which the window puts on the host.
pub type OnFiles = Rc<dyn Fn(Option<Vec<std::path::PathBuf>>, &mut WindowCx)>;

/// The terminal and what is drawn of it: borrowed by a paint, which the renderer needs
/// the terminal for (its history's place, as it scrolls).
struct Drawn {
    term: GhosttyTerminal,
    render: RenderState,
    frame: Frame,
    /// What tells a program that asked for the mouse of it, and the button held.
    mouse: Option<MouseEncoder>,
    mouse_held: Option<VtButton>,
}

#[derive(Clone)]
pub enum TermMsg {
    /// The view was laid out here.
    Laid(Bounds<Pixels>),
    /// The predictions wait on time, which has come.
    Wake,
    /// What the clipboard held, to paste.
    Paste(String),
    /// A Kitty picture decoded, for the frame it was missing from.
    Picture(u64, (u32, u64), Option<Arc<RenderImage>>),
    /// A command of the terminal's own menu.
    Command(String),
}

/// Interactive terminal widget: Olo's shared terminal pane over a `GhosttyTerminal`.
pub struct TerminalView {
    drawn: RefCell<Drawn>,
    visual: PaneVisualState,
    /// What is typed here and drawn ahead of the host's echo, and what it draws now.
    predict: Predictor,
    overlay: Option<Overlay>,
    /// When the predictions next wait on time, and the timer that says so.
    wake: Option<(Instant, olo_kit::TimerId)>,
    /// The person's choices (the text's size, the theme), and the colours they give.
    look: TermLook,
    theme: Option<TerminalTheme>,
    metrics: Option<Metrics>,
    focus: FocusHandle,
    cols: u16,
    rows: u16,
    /// Where the view was last laid out, and the grid that fits it; none until it has been.
    laid: Option<Bounds<Pixels>>,
    view_grid: Option<(u16, u16)>,
    /// Since when the program has been in the middle of an update of its screen
    /// (synchronized output): the last whole frame is shown meanwhile, for a second at most.
    updating_since: Option<Instant>,
    read_only_fork: bool,
    on_input: Option<OnInput>,
    on_resize: Option<OnResize>,
    on_colors: Option<OnColors>,
    on_files: Option<OnFiles>,
    /// Whether something is selected, said as it changes, for the window's Edit menu
    /// ([`TerminalView::selection_flag`]): its Copy is on by it, read while this view is
    /// in use (a key's shortcut looked up from here).
    selected: Rc<Cell<bool>>,
    /// The key of the command key's chord last pressed here and left to the menu bar: its
    /// repeats are the chord's still, never the program's.
    command_chord: Option<String>,
}

impl TerminalView {
    pub fn new(on_input: Option<OnInput>, on_resize: Option<OnResize>) -> Self {
        let (cols, rows) = (100, 30);
        let term = GhosttyTerminal::new(cols, rows).expect("create GhosttyTerminal");
        let render = RenderState::new().expect("create RenderState");
        Self {
            drawn: RefCell::new(Drawn { term, render, frame: Frame::new(), mouse: None, mouse_held: None }),
            visual: PaneVisualState::default(),
            predict: Predictor::new(true),
            overlay: None,
            wake: None,
            look: TermLook::default(),
            theme: None,
            metrics: None,
            focus: FocusHandle::new(),
            cols,
            rows,
            laid: None,
            view_grid: None,
            updating_since: None,
            read_only_fork: false,
            on_input,
            on_resize,
            on_colors: None,
            on_files: None,
            selected: Rc::new(Cell::new(false)),
            command_chord: None,
        }
    }

    /// What is told the colours the terminal is drawn in: when another terminal is
    /// shown, and when they change.
    pub fn on_colors(&mut self, told: OnColors) {
        self.on_colors = Some(told);
    }

    /// What files pasted or dropped here are handed to (without it, only text pastes).
    pub fn on_files(&mut self, told: OnFiles) {
        self.on_files = Some(told);
    }

    /// Whether a paste here takes what the clipboard holds now: its text, or files or a
    /// picture where they are taken.
    fn can_paste(&self) -> bool {
        !self.read_only_fork && (olo_kit::clipboard::has_text() || (self.on_files.is_some() && crate::transfers::offers_files()))
    }

    /// The person's choices for their terminals (the text's size, which of Olo's themes).
    pub fn set_look(&mut self, look: TermLook, cx: &mut Cx<Self>) {
        if self.look != look {
            self.look = look;
            cx.invalidate();
        }
    }

    pub fn set_read_only_fork(&mut self, read_only: bool, cx: &mut Cx<Self>) {
        if self.read_only_fork != read_only {
            self.read_only_fork = read_only;
            cx.invalidate();
        }
    }

    /// Replace terminal contents with either a `GHOSTSNP` binary snapshot or fresh VT text.
    pub fn load_content(&mut self, data: &[u8], cx: &mut Cx<Self>) {
        let fresh = if data.starts_with(b"GHOSTSNP")
            && let Ok(Some(decoded)) = try_decode_snapshot_prefix(data, true, None)
        {
            let mut term = decoded.terminal;
            if decoded.consumed < data.len() {
                term.vt_write(&data[decoded.consumed..]);
            }
            Some(term)
        } else {
            GhosttyTerminal::new(self.cols.max(8), self.rows.max(1)).ok().map(|mut term| {
                term.vt_write(data);
                term
            })
        };
        let Some(mut term) = fresh else { return };
        // Another terminal: nothing typed into the last one is waited for here, and its
        // colours are this app's.
        self.predict = Predictor::new(true);
        self.overlay = None;
        self.updating_since = None;
        if let Some(theme) = &self.theme {
            let _ = term.apply_theme(theme);
        }
        // The grid is the view's, not the one the snapshot was made at: where they
        // differ the host's terminal is told, so the program draws for what is shown.
        // (It kept the snapshot's size: a 30-row terminal in a 27-row view showed its
        // last rows, and a shell's first prompt, on row one, not at all.)
        let (c, r) = term.size();
        let mut told = None;
        match self.view_grid {
            Some((vc, vr)) if (vc, vr) != (c, r) => {
                let (cw, ch) = self.cell_px();
                let _ = term.resize(vc, vr, u32::from(cw), u32::from(ch));
                (self.cols, self.rows) = (vc, vr);
                told = Some((vc, vr));
            }
            _ if c > 0 && r > 0 => (self.cols, self.rows) = (c, r),
            _ => {}
        }
        {
            let mut drawn = self.drawn.borrow_mut();
            drawn.term = term;
            drawn.frame = Frame::new();
            drawn.mouse_held = None;
        }
        self.selection_changed();
        // (And what is kept between frames of a terminal is this one's from here: where
        // its history stands as it scrolls, its rows as drawn. Kept from the terminal
        // shown before, a new shell's first prompt was drawn at the foot of the pane, the
        // last one's scroll under it.)
        self.visual = PaneVisualState::default();
        if let (Some((cols, rows)), Some(cb)) = (told, self.on_resize.clone()) {
            cb(cols, rows, cx);
        }
        if let (Some(theme), Some(cb)) = (self.theme.clone(), self.on_colors.clone()) {
            cb(&theme, cx);
        }
        cx.invalidate();
    }

    /// The grid that fits the view as it is laid out, for the host's terminal to be made
    /// the same; none until the view has been laid out (its first layout tells the host).
    pub fn grid(&self) -> Option<(u16, u16)> {
        self.view_grid
    }

    /// A cell's width and height in pixels, as it is drawn, for the host's terminal (what
    /// a program that draws pictures sizes them by).
    pub fn cell_px(&self) -> (u16, u16) {
        match &self.metrics {
            Some(m) => {
                let (w, h) = m.device_cell();
                (w.clamp(1, u32::from(u16::MAX)) as u16, h.clamp(1, u32::from(u16::MAX)) as u16)
            }
            None => (8, 16),
        }
    }

    /// Append live VT bytes from `ServerPush::PtyOutput`.
    pub fn write_vt(&mut self, bytes: &[u8], cx: &mut Cx<Self>) {
        if bytes.is_empty() {
            return;
        }
        self.drawn.borrow_mut().term.vt_write(bytes);
        // (What the program writes may take the selection's text away.)
        if self.selected.get() {
            self.selection_changed();
        }
        cx.invalidate_at_frame();
    }

    /// The caret's row of the frame as last captured, for predictions: none while the
    /// pane looks back at what scrolled away (nothing typed is seen go in there).
    fn caret_screen(&self) -> Option<predict::Screen> {
        let drawn = self.drawn.borrow();
        if !drawn.term.is_viewport_at_bottom() {
            return None;
        }
        predict::screen_of(&drawn.frame, drawn.term.active_screen() == ScreenKind::Alternate)
    }

    /// What is typed, to the host: told to the predictions first (a letter that can be
    /// drawn at once is), then sent, with its number.
    fn send_bytes(&mut self, bytes: Vec<u8>, cx: &mut Cx<Self>) {
        if bytes.is_empty() || self.read_only_fork {
            return;
        }
        // (Typing is at the live end: the view goes back to it.)
        {
            let mut drawn = self.drawn.borrow_mut();
            if !drawn.term.is_viewport_at_bottom() {
                let _ = drawn.term.scroll_to_bottom();
            }
        }
        let screen = self.caret_screen();
        let (seq, changed) = self.predict.typed(&bytes, screen.as_ref(), Instant::now());
        if changed {
            cx.invalidate();
        }
        if let Some(cb) = self.on_input.clone() {
            cb(bytes, seq, cx);
        }
    }

    /// What was typed up to `seq` leaves for the host now (an echo can't be back sooner
    /// than a round trip from this).
    pub fn typing_went(&mut self, seq: u64, cx: &mut Cx<Self>) {
        let now = Instant::now();
        self.predict.went(seq, now);
        self.wake_at(self.predict.stall_changes(now), cx);
    }

    /// The host has taken what was typed up to `seq`: what it then doesn't echo in time
    /// is given up.
    pub fn typing_answered(&mut self, seq: u64, cx: &mut Cx<Self>) {
        let now = Instant::now();
        let seen = self.predict.answered(seq, now);
        let (next, changed) = self.predict.tick(now);
        self.wake_at(next, cx);
        if seen || changed {
            cx.invalidate();
        }
    }

    /// The predictions are looked at again at `at` (the earlier, where one is waited for).
    fn wake_at(&mut self, at: Option<Instant>, cx: &mut Cx<Self>) {
        let Some(at) = at else { return };
        if let Some((due, timer)) = self.wake {
            if due <= at && due > Instant::now() {
                return;
            }
            cx.cancel(timer);
        }
        let timer = cx.after_do(at.saturating_duration_since(Instant::now()).max(Duration::from_millis(1)), |this: &mut Self, cx| {
            this.wake = None;
            this.message(TermMsg::Wake, cx);
        });
        self.wake = Some((at, timer));
    }

    /// A key pressed in the terminal: whose it is, as in Olo Terminal and Olo Rex Client
    /// (by the keyboard profile: Olo Agent Armada is one of Olo's terminals to the
    /// keyboard, `app_keys::OLO_TERMINALS`, so app_server brings the command key's chords
    /// here with a Shift, ⌘C as Ctrl+Shift+C, and a Control pressed as itself is the
    /// program's):
    /// 1. the command key with a key of the window's menus (Copy, Paste, New Terminal,
    ///    Close): the app's, left to the menu bar, by the menus as they are this instant,
    ///    so ⌘C with nothing selected goes on to the program, as an interrupt;
    /// 2. Shift with Page Up, Page Down, Home and End: the history;
    /// 3. the program's: the command key's as Control's (⌘R searches a shell's history
    ///    as Ctrl+R does), without the Shift the command key brings.
    ///
    /// (The terminal took ⌘C and ⌘V by the Super key, which reaches an app as the
    /// command key's Control, and Ctrl+Shift+C and V, which no profile's Copy and Paste
    /// are on a Mac: ⌘C went to the program as Ctrl+C. Ben,
    /// 2026-12-05, "super+c and super+v must work properly to copy/paste all the kb
    /// shortcuts should work the same as they do in the rex terminal and the olo
    /// terminal".)
    /// The keyboard to the terminal (once it is shown, if it isn't yet).
    pub fn take_keyboard(&self, cx: &mut Cx<Self>) {
        self.focus.focus(cx);
    }

    /// The keyboard to the terminal if nothing in the window has it (nor has asked for
    /// it) by the time it is shown: at a connection, and once a sheet is put away.
    pub fn take_keyboard_if_none(&self, cx: &mut Cx<Self>) {
        self.focus.focus_if_none(cx);
    }

    fn key_down(&mut self, event: &KeyDownEvent, cx: &mut Cx<Self>) {
        let keys = &event.keystroke;
        // A key kept down after the command key's chord it began was let go (⌘V, then V
        // held): its repeats are the chord's still, and nothing for the program.
        if event.is_held && self.command_chord.as_deref() == Some(keys.key.as_str()) {
            cx.stop_propagation();
            return;
        }
        if !event.is_held {
            self.command_chord = None;
        }
        // The command key: with a Mac's keys the right Ctrl, as app_server sends ⌘; with
        // others Ctrl itself.
        let command = keys.modifiers.control && (olo_kit::right_control_held() || !olo_kit_base::keys::command_key());
        if command && olo_kit::menu::shortcut_command(cx, keys).is_some() {
            self.command_chord = Some(keys.key.clone());
            return;
        }
        // The window's tab keys (Ctrl+Tab, Ctrl+Page Up/Down) are the window's, to go to
        // another tab; Tab alone is the program's. (Sent to the program, Ctrl+Tab never
        // reached the tabs from the terminal.)
        if olo_kit::tab_step(keys) != 0 {
            return;
        }
        if keys.modifiers.shift && !keys.modifiers.control && !keys.modifiers.alt && !keys.modifiers.platform {
            let rows = self.rows.max(1) as isize;
            let scrolled = {
                let term = &mut self.drawn.borrow_mut().term;
                match keys.key.as_str() {
                    "pageup" => Some(term.scroll_delta(-rows)),
                    "pagedown" => Some(term.scroll_delta(rows)),
                    "home" => Some(term.scroll_to_top()),
                    "end" => Some(term.scroll_to_bottom()),
                    _ => None,
                }
            };
            if scrolled.is_some() {
                cx.invalidate();
                cx.stop_propagation();
                return;
            }
        }
        let mut key = term_keys::Key::of(keys);
        if command {
            key.shift = false;
        }
        // (The cursor keys as the program asked for them: DECCKM, which vim, less and the
        // like set. Left off, their arrows were another program's.)
        let modes = {
            let drawn = self.drawn.borrow();
            term_keys::Modes { app_cursor: drawn.term.dec_mode(1), kitty: drawn.term.kitty_keyboard_flags() != 0 }
        };
        if let Some(bytes) = term_keys::bytes(key, modes) {
            self.send_bytes(bytes, cx);
            cx.stop_propagation();
        }
    }

    /// What is selected, to the clipboard.
    pub fn copy(&mut self, _cx: &mut Cx<Self>) {
        let text = self.drawn.borrow().term.selection_text().ok().flatten();
        if let Some(text) = text.filter(|t| !t.is_empty()) {
            olo_kit::clipboard::write(olo_kit::ClipboardItem::new_string(text));
        }
    }

    /// The clipboard's text, typed in (as the program asked a paste to be told: between
    /// its marks, mode 2004, so that a shell doesn't run what was pasted line by line).
    pub fn paste(&mut self, cx: &mut Cx<Self>) {
        // (Files copied, or a picture: the window's, put on the host and their paths typed.)
        if let Some(files) = self.on_files.clone().filter(|_| crate::transfers::offers_files()) {
            files(None, cx);
            return;
        }
        let to = cx.messenger();
        olo_kit::clipboard::paste_item(move |item| {
            if let Some(text) = item.and_then(|i| i.text()).filter(|t| !t.is_empty()) {
                to.send(TermMsg::Paste(text));
            }
        });
    }

    /// `text` typed in as a paste is (the paths of files put on the host).
    pub fn paste_text(&mut self, text: String, cx: &mut Cx<Self>) {
        self.message(TermMsg::Paste(text), cx);
    }

    pub fn has_selection(&self) -> bool {
        self.drawn.borrow().term.has_selection()
    }

    /// Whether something is selected, kept as it changes: for the window's menus, which
    /// can't ask this view while it is in use.
    pub fn selection_flag(&self) -> Rc<Cell<bool>> {
        self.selected.clone()
    }

    /// The selection may have changed: the flag says it as it is.
    fn selection_changed(&self) {
        self.selected.set(self.has_selection());
    }

    pub fn select_all(&mut self, cx: &mut Cx<Self>) {
        let _ = self.drawn.borrow_mut().term.select_all();
        self.selection_changed();
        cx.invalidate();
    }

    /// The cell under `at`, as the pane was last drawn.
    fn cell_at(&self, at: olo_kit::Point<Pixels>) -> Option<(u16, u16)> {
        let metrics = self.metrics.as_ref()?;
        Some(metrics.cell_at(self.visual.bounds.get(), PADDING, at, self.visual.shift.get()))
    }

    /// A press, a release or a move of the mouse told to the program, where it asked for
    /// the mouse: the bytes sent, or false.
    fn report(&mut self, action: MouseAction, button: Option<VtButton>, mods: &olo_kit::Modifiers, cell: (u16, u16), cx: &mut Cx<Self>) -> bool {
        let bytes = {
            let mut drawn = self.drawn.borrow_mut();
            let Drawn { term, mouse, mouse_held, .. } = &mut *drawn;
            let bytes = mouse::report(mouse, mouse_held, term, action, button, mouse::key_mods(mods), cell);
            // (A press that is the program's lets go of what was selected: what it shows
            // may move under it.)
            if bytes.is_some() && action == MouseAction::Press && term.has_selection() {
                let _ = term.clear_selection();
            }
            bytes
        };
        self.selection_changed();
        match bytes {
            Some(bytes) => {
                if let Some(cb) = self.on_input.clone().filter(|_| !self.read_only_fork) {
                    // (Not typing: nothing of it is predicted, and it has no number.)
                    cb(bytes, 0, cx);
                }
                cx.invalidate();
                true
            }
            None => false,
        }
    }

    fn mouse_down(&mut self, e: &MouseDownEvent, cx: &mut Cx<Self>) {
        self.focus.focus(cx);
        let Some((col, row)) = self.cell_at(e.position) else { return };
        if !e.modifiers.shift && self.report(MouseAction::Press, Some(VtButton::Left), &e.modifiers, (col, row), cx) {
            self.visual.drag_anchor.set(None);
            self.visual.reported_at.set(Some((col, row)));
            return;
        }
        {
            let mut drawn = self.drawn.borrow_mut();
            if e.click_count == 2 {
                let _ = drawn.term.select_word_at_viewport(col, u32::from(row));
                self.visual.drag_anchor.set(None);
            } else if e.click_count >= 3 {
                let _ = drawn.term.select_line_at_viewport(col, u32::from(row));
                self.visual.drag_anchor.set(None);
            } else {
                let _ = drawn.term.clear_selection();
                self.visual.drag_anchor.set(Some((col, row)));
            }
        }
        self.selection_changed();
        cx.invalidate();
    }

    /// The terminal's own menu, where the secondary button was pressed.
    fn context(&mut self, e: &MouseDownEvent, cx: &mut Cx<Self>) {
        self.focus.focus(cx);
        let menu = olo_kit::Menu::new("Terminal")
            .item("Copy", "copy")
            .enabled(self.has_selection())
            .item("Paste", "paste")
            .enabled(self.can_paste())
            .separator()
            .item("Select All", "select-all");
        let view = cx.view_ref();
        olo_kit::menu::context_menu(cx, menu, e.position, move |command, wcx| view.send(wcx, TermMsg::Command(command.to_owned())));
        cx.stop_propagation();
    }

    fn drag_move(&mut self, e: &MouseMoveEvent, cx: &mut Cx<Self>) {
        let Some(cell) = self.cell_at(e.position) else { return };
        let held = self.drawn.borrow().mouse_held;
        if held.is_some() {
            if self.visual.reported_at.get() != Some(cell) && self.report(MouseAction::Motion, held, &e.modifiers, cell, cx) {
                self.visual.reported_at.set(Some(cell));
            }
            return;
        }
        if e.pressed_button != Some(MouseButton::Left) {
            return;
        }
        let Some((from_col, from_row)) = self.visual.drag_anchor.get() else { return };
        let _ = self.drawn.borrow_mut().term.set_viewport_selection((from_col, u32::from(from_row)), (cell.0, u32::from(cell.1)), e.modifiers.alt);
        self.selection_changed();
        cx.invalidate();
    }

    fn mouse_up(&mut self, e: &MouseUpEvent, cx: &mut Cx<Self>) {
        let held = self.drawn.borrow().mouse_held;
        if held.is_some()
            && let Some(cell) = self.cell_at(e.position)
        {
            self.report(MouseAction::Release, held, &e.modifiers, cell, cx);
        }
        self.visual.drag_anchor.set(None);
    }

    fn wheel(&mut self, e: &ScrollWheelEvent, cx: &mut Cx<Self>) {
        let Some(metrics) = self.metrics.clone() else { return };
        let ch = metrics.cell.1;
        let delta = f32::from(e.delta.pixel_delta(px(ch)).y);
        // Where a local terminal sends it: the history; the program that has the mouse;
        // arrows for a pager or an editor on the alternate screen that asked for them.
        let (goes, app_cursor) = {
            let drawn = self.drawn.borrow();
            let alternate = drawn.term.active_screen() == ScreenKind::Alternate;
            (mouse::wheel_goes(drawn.term.mouse_tracking(), e.modifiers.shift, alternate, drawn.term.dec_mode(1007)), drawn.term.dec_mode(1))
        };
        if goes == Wheel::Scrollback {
            self.visual.scroll_smooth(delta, ch, &mut self.drawn.borrow_mut().term);
            cx.invalidate();
            cx.stop_propagation();
            return;
        }
        let lines = self.visual.wheel_lines(delta, ch);
        if lines == 0 {
            return;
        }
        match goes {
            Wheel::Report => {
                let Some(cell) = self.cell_at(e.position) else { return };
                let button = if lines > 0 { VtButton::Four } else { VtButton::Five };
                for _ in 0..lines.unsigned_abs() {
                    self.report(MouseAction::Press, Some(button), &e.modifiers, cell, cx);
                }
            }
            Wheel::Arrows => {
                if let Some(cb) = self.on_input.clone().filter(|_| !self.read_only_fork) {
                    cb(mouse::arrows(lines > 0, lines.unsigned_abs(), app_cursor), 0, cx);
                }
            }
            Wheel::Scrollback | Wheel::Nothing => {}
        }
        cx.stop_propagation();
    }

    /// The grid that fits where the view is laid out, at the text's size: the terminal
    /// here is made that, and the host's told.
    fn fit(&mut self, cx: &mut Cx<Self>) {
        let (Some(bounds), Some(metrics)) = (self.laid, self.metrics.clone()) else { return };
        let (w, h) = (f32::from(bounds.size.width) - 2.0 * BORDER_INSET, f32::from(bounds.size.height) - 2.0 * BORDER_INSET);
        if w < 24.0 || h < 16.0 {
            return;
        }
        let (cols, rows) = metrics.grid_size(w, h, PADDING);
        self.view_grid = Some((cols, rows));
        if (cols, rows) == (self.cols, self.rows) {
            return;
        }
        (self.cols, self.rows) = (cols, rows);
        let (cw, ch) = metrics.device_cell();
        let _ = self.drawn.borrow_mut().term.resize(cols, rows, cw, ch);
        cx.invalidate();
        if let Some(cb) = self.on_resize.clone() {
            cb(cols, rows, cx);
        }
    }

    /// Before a paint: the colours and the text's size as they are now, the frame
    /// captured, and what the predictions draw over it.
    fn prepare(&mut self, cx: &mut Cx<Self>) {
        // The colours: the person's choice of Olo's themes, for the look as it is now.
        let theme = themes::resolve_theme(&self.look, &theme::palette());
        if self.theme.as_ref() != Some(&theme) {
            let _ = self.drawn.borrow_mut().term.apply_theme(&theme);
            if let Some(cb) = self.on_colors.clone() {
                cb(&theme, cx);
            }
            self.theme = Some(theme);
        }
        // The text's size, at this screen's scale; the grid follows it.
        let scale = cx.scale_factor();
        if self.metrics.as_ref().is_none_or(|m| m.scale != scale || m.size != self.look.font_size) {
            self.metrics = Some(Metrics::from_settings(scale, &self.look));
            self.fit(cx);
        }
        // In the middle of a program's update of its screen (synchronized output, DEC
        // mode 2026) what the terminal holds is a piece of a frame: the last whole one
        // goes on being shown, for a second at most.
        let now = Instant::now();
        let held = if self.drawn.borrow().term.dec_mode(2026) {
            let since = *self.updating_since.get_or_insert(now);
            Duration::from_secs(1).checked_sub(now.saturating_duration_since(since)).filter(|left| !left.is_zero())
        } else {
            self.updating_since = None;
            None
        };
        match held {
            Some(left) => self.wake_at(Some(now + left), cx),
            None => {
                let (missing, owner) = {
                    let mut drawn = self.drawn.borrow_mut();
                    let Drawn { term, render, frame, .. } = &mut *drawn;
                    (frame.capture(render, term).unwrap_or_default(), frame.owner)
                };
                // Pictures the frame hasn't yet (a program drew one: Kitty's protocol),
                // decoded on a worker and put in when they are ready.
                for key in missing {
                    let decoded = self.drawn.borrow().term.kitty_image_rgba(key.0).filter(|d| d.generation == key.1);
                    let Some(decoded) = decoded else { continue };
                    cx.work(move || terminal_pane::rgba_to_render_image(&decoded.rgba, decoded.width, decoded.height), move |image| TermMsg::Picture(owner, key, image));
                }
            }
        }
        // What was typed here and is drawn ahead of the host's echo: shown this frame.
        self.overlay = if self.predict.wants_frames() {
            if held.is_none() {
                let screen = self.caret_screen();
                self.predict.frame(screen.as_ref(), now);
            }
            let (next, _) = self.predict.tick(now);
            let next = next.into_iter().chain(self.predict.stall_changes(now)).min();
            self.wake_at(next, cx);
            self.predict.overlay()
        } else {
            None
        };
    }
}

impl TextInput for TerminalView {
    fn insert_text(&mut self, text: &str, cx: &mut Cx<Self>) {
        self.send_bytes(text.as_bytes().to_vec(), cx);
    }

    fn set_marked_text(&mut self, _text: &str, _cx: &mut Cx<Self>) {}
    fn unmark_text(&mut self, _cx: &mut Cx<Self>) {}
    fn delete_marked_text(&mut self, _cx: &mut Cx<Self>) {}
}

impl View for TerminalView {
    type Message = TermMsg;

    fn message(&mut self, msg: TermMsg, cx: &mut Cx<Self>) {
        match msg {
            TermMsg::Laid(bounds) => {
                self.laid = Some(bounds);
                self.fit(cx);
            }
            TermMsg::Wake => {
                let (next, changed) = self.predict.tick(Instant::now());
                self.wake_at(next, cx);
                // (Drawn again all the same where a frame was being held back.)
                if changed || self.updating_since.is_some() {
                    cx.invalidate();
                }
            }
            TermMsg::Paste(text) => {
                let bracketed = self.drawn.borrow().term.bracketed_paste_mode();
                let bytes = if bracketed {
                    // (Its own end mark inside what is pasted would end the paste early.)
                    format!("\x1b[200~{}\x1b[201~", text.replace("\x1b[201~", "")).into_bytes()
                } else {
                    text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
                };
                self.send_bytes(bytes, cx);
            }
            TermMsg::Command(command) => match command.as_str() {
                "copy" => self.copy(cx),
                "paste" => self.paste(cx),
                "select-all" => self.select_all(cx),
                _ => {}
            },
            TermMsg::Picture(owner, key, image) => {
                let mut drawn = self.drawn.borrow_mut();
                if drawn.frame.owner == owner
                    && let Some(slot) = drawn.frame.textures.get_mut(&key)
                {
                    *slot = image;
                    drop(drawn);
                    cx.invalidate();
                }
            }
        }
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        self.prepare(cx);
        let focus = self.focus.clone();
        let focused = self.focus.is_focused(cx);
        let laid = cx.msg_with(|b: &Bounds<Pixels>| TermMsg::Laid(*b));
        div()
            .id("armada-terminal")
            .track_focus(&focus)
            .size_full()
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::context))
            .on_drag_move(cx.listener(Self::drag_move))
            .on_window_mouse_up(cx.listener(Self::mouse_up))
            .on_scroll_wheel(cx.listener(Self::wheel))
            .on_key_down(cx.listener(Self::key_down))
            .on_text_input(cx.text_input())
            .on_drop(cx.listener(|this: &mut Self, paths: &olo_kit::ExternalPaths, cx| {
                if let Some(files) = this.on_files.clone() {
                    files(Some(paths.paths().to_vec()), cx);
                }
            }))
            .child(
                cx.canvas(move |this, g, b| {
                    let (Some(theme), Some(metrics)) = (&this.theme, &this.metrics) else { return };
                    let inner = style::inset(g, b, BORDER_INSET);
                    {
                        let mut drawn = this.drawn.borrow_mut();
                        let Drawn { term, frame, .. } = &mut *drawn;
                        terminal_pane::paint_pane(
                            g,
                            inner,
                            PanePaintArgs {
                                term,
                                frame,
                                theme,
                                metrics,
                                focused,
                                window_active: true,
                                copy_mode: None,
                                search_matches: &[],
                                hover_link: None,
                                preedit: None,
                                predicted: this.overlay.as_ref(),
                            },
                            &this.visual,
                        );
                    }
                    g.set_cursor_style(CursorStyle::IBeam, inner);
                    // (In a sunken well, as every list and field of the window is.)
                    style::sunken(g, b, &theme::palette(), focused);
                    g.agent(agent::Node { role: "Terminal", name: Some("Terminal".into()), bounds: b, focused, enabled: true, clickable: false, ..Default::default() });
                })
                .on_bounds_changed(laid)
                .size_full(),
            )
    }
}
