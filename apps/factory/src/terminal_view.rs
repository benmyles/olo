//! Interactive `libghostty-vt` terminal canvas for `Olo Agent Factory`.
//!
//! Decodes lossless `GHOSTSNP` binary snapshots on attach and applies live
//! `PtyOutput` VT byte streams directly into an in-process `GhosttyTerminal`,
//! paints styled ANSI/truecolor cells on whole device pixels inside a BeOS
//! sunken well, and forwards keyboard/text input via `olo_kit::term_keys`.

use std::cell::Cell;
use std::rc::Rc;

use olo_kit::{
    Bounds, Cx, Element, FocusHandle, FontWeight, Hsla, InteractiveElement as _, KeyDownEvent, MouseButton, Painter, ParentElement as _, Pixels, SharedString, Styled as _, TextInput, TextRun, View,
    WindowCx, div, point, px, size, style, term_keys, theme,
};
use olo_rex_vt::{CellWide, CursorInfo, CursorStyle, GhosttyTerminal, RenderRow, RenderState, Rgb, try_decode_snapshot_prefix};

const TERM_FONT_SIZE: f32 = 12.0;
const PAD_X: f32 = 8.0;
const PAD_Y: f32 = 3.0;
const BORDER_INSET: f32 = 2.0;

/// Cell width and height in logical points at `scale`, shared identically by
/// `maybe_resize` and `paint` so the terminal grid and PTY dimensions ALWAYS
/// match the exact number of drawn rows and columns.
fn cell_metrics(scale: f32) -> (f32, f32) {
    let s = scale.max(0.5);
    let font = style::mono_font(FontWeight::NORMAL);
    let cw = f32::from(style::text_width(SharedString::from("M"), TERM_FONT_SIZE, font)).max(6.5);
    let ch = ((TERM_FONT_SIZE * style::LINE_HEIGHT) * s).round() / s;
    (cw, ch.max(10.0))
}

/// Exact visible terminal grid `(cols, rows)` that fits inside `bounds` at `scale`.
fn visible_grid(bounds: Bounds<Pixels>, scale: f32) -> (u16, u16, f32, f32) {
    let (cw, ch) = cell_metrics(scale);
    let avail_w = (f32::from(bounds.size.width) - (BORDER_INSET + PAD_X) * 2.0).max(0.0);
    let avail_h = (f32::from(bounds.size.height) - (BORDER_INSET + PAD_Y) * 2.0).max(0.0);
    let cols = ((avail_w / cw).floor() as u16).clamp(8, 300);
    let rows = ((avail_h / ch).floor() as u16).clamp(1, 120);
    (cols, rows, cw, ch)
}

pub type OnInput = Rc<dyn Fn(Vec<u8>, &mut WindowCx)>;
pub type OnResize = Rc<dyn Fn(u16, u16, &mut WindowCx)>;

/// Interactive terminal widget backed by `olo_rex_vt::GhosttyTerminal`.
pub struct TerminalView {
    term: GhosttyTerminal,
    render: RenderState,
    cached_rows: Vec<RenderRow>,
    cached_cursor: CursorInfo,
    focus: FocusHandle,
    cols: u16,
    rows: u16,
    cell_w: Cell<f32>,
    cell_h: Cell<f32>,
    generation: u64,
    read_only_fork: bool,
    on_input: Option<OnInput>,
    on_resize: Option<OnResize>,
}

impl TerminalView {
    pub fn new(on_input: Option<OnInput>, on_resize: Option<OnResize>) -> Self {
        let cols = 100;
        let rows = 30;
        let term = GhosttyTerminal::new(cols, rows).expect("create GhosttyTerminal");
        let mut render = RenderState::new().expect("create RenderState");
        let _ = render.update(&term);
        let colors = render.colors();
        let cached_rows = render.extract_rows(&colors.palette, false).unwrap_or_default();
        let cached_cursor = render.cursor();
        Self {
            term,
            render,
            cached_rows,
            cached_cursor,
            focus: FocusHandle::new(),
            cols,
            rows,
            cell_w: Cell::new(7.2),
            cell_h: Cell::new(16.0),
            generation: 1,
            read_only_fork: false,
            on_input,
            on_resize,
        }
    }

    fn refresh_cache(&mut self) {
        let _ = self.render.update(&self.term);
        let colors = self.render.colors();
        self.cached_rows = self.render.extract_rows(&colors.palette, false).unwrap_or_default();
        self.cached_cursor = self.render.cursor();
        self.generation = self.generation.wrapping_add(1);
    }

    pub fn set_read_only_fork(&mut self, read_only: bool, cx: &mut Cx<Self>) {
        if self.read_only_fork != read_only {
            self.read_only_fork = read_only;
            self.generation = self.generation.wrapping_add(1);
            cx.invalidate();
        }
    }

    /// Replace terminal contents with either a `GHOSTSNP` binary snapshot or fresh VT text.
    pub fn load_content(&mut self, data: &[u8], cx: &mut Cx<Self>) {
        if data.starts_with(b"GHOSTSNP")
            && let Ok(Some(decoded)) = try_decode_snapshot_prefix(data, true, None)
        {
            self.term = decoded.terminal;
            if decoded.consumed < data.len() {
                self.term.vt_write(&data[decoded.consumed..]);
            }
            self.refresh_cache();
            let (c, r) = self.render.size();
            if c > 0 && r > 0 {
                self.cols = c;
                self.rows = r;
            }
            cx.invalidate();
            return;
        }
        if let Ok(mut fresh) = GhosttyTerminal::new(self.cols.max(8), self.rows.max(1)) {
            fresh.vt_write(data);
            self.term = fresh;
            self.refresh_cache();
            cx.invalidate();
        }
    }

    /// Append live VT bytes from `ServerPush::PtyOutput`.
    pub fn write_vt(&mut self, bytes: &[u8], cx: &mut Cx<Self>) {
        if bytes.is_empty() {
            return;
        }
        self.term.vt_write(bytes);
        self.refresh_cache();
        cx.invalidate_at_frame();
    }

    fn send_bytes(&self, bytes: Vec<u8>, cx: &mut WindowCx) {
        if bytes.is_empty() {
            return;
        }
        if let Some(cb) = &self.on_input {
            cb(bytes, cx);
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, cx: &mut Cx<Self>) {
        let key = term_keys::Key::of(&event.keystroke);
        let modes = term_keys::Modes { app_cursor: false, kitty: self.term.kitty_keyboard_flags() != 0 };
        if let Some(bytes) = term_keys::bytes(key, modes) {
            self.send_bytes(bytes, cx);
            cx.stop_propagation();
        }
    }

    fn apply_bounds_resize(&mut self, bounds: Bounds<Pixels>, scale: f32) -> Option<(u16, u16)> {
        if f32::from(bounds.size.width) < 24.0 || f32::from(bounds.size.height) < 16.0 {
            return None;
        }
        let (new_cols, new_rows, cw, ch) = visible_grid(bounds, scale);
        self.cell_w.set(cw);
        self.cell_h.set(ch);
        if (new_cols, new_rows) != (self.cols, self.rows) {
            self.cols = new_cols;
            self.rows = new_rows;
            let _ = self.term.resize(new_cols, new_rows, cw.round() as u32, ch.round() as u32);
            self.refresh_cache();
            Some((new_cols, new_rows))
        } else {
            None
        }
    }

    fn maybe_resize(&mut self, bounds: Bounds<Pixels>, cx: &mut Cx<Self>) {
        if let Some((new_cols, new_rows)) = self.apply_bounds_resize(bounds, cx.scale_factor()) {
            cx.invalidate();
            if let Some(cb) = self.on_resize.clone() {
                cb(new_cols, new_rows, cx);
            }
        }
    }

    fn paint(&self, g: &mut Painter, b: Bounds<Pixels>, focused: bool) {
        let p = theme::palette();
        let inner = style::inset(g, b, BORDER_INSET);

        // Crisp dark terminal canvas ground (consistent high contrast in light & dark themes).
        let bg_rgb = Rgb::new(0x15, 0x1A, 0x22);
        let fg_rgb = Rgb::new(0xE6, 0xED, 0xF3);
        let bg = rgb_hsla(bg_rgb);
        style::fill_rect(g, inner, bg);

        let font = style::mono_font(FontWeight::NORMAL);
        let bold_font = style::mono_font(FontWeight::BOLD);
        let (cell_w, cell_h) = cell_metrics(g.scale_factor());
        self.cell_w.set(cell_w);
        self.cell_h.set(cell_h);

        let origin_x = inner.left() + px(PAD_X);
        let origin_y = inner.top() + px(PAD_Y);

        let rows = &self.cached_rows;
        let max_rows = (((f32::from(inner.size.height) - PAD_Y * 2.0) / cell_h).floor().max(0.0) as usize).min(rows.len());
        // If `rows.len() > max_rows` on frame 0 before `on_bounds_changed` resizes the PTY grid,
        // keep the cursor row (and latest output) in view rather than chopping off the bottom.
        let cursor = self.cached_cursor;
        let row_start = if rows.len() > max_rows && max_rows > 0 {
            let anchor_y = cursor.viewport_pos.map(|(_, y)| y as usize).or_else(|| rows.iter().rposition(|r| r.cells.iter().any(|c| c.codepoint != 0 && c.codepoint != ' ' as u32))).unwrap_or(0);
            anchor_y.saturating_add(1).saturating_sub(max_rows)
        } else {
            0
        };

        let mut line_buf = String::with_capacity(128);
        let mut runs: Vec<TextRun> = Vec::with_capacity(16);

        for (r_idx, row) in rows.iter().skip(row_start).take(max_rows).enumerate() {
            let y = origin_y + px(r_idx as f32 * cell_h);
            let center_y = y + px(cell_h / 2.0);
            line_buf.clear();
            runs.clear();

            // Find the rightmost non-blank cell so trailing empty columns aren't measured as text overflow.
            let last_non_blank = row.cells.iter().rposition(|c| (c.codepoint != 0 && c.codepoint != ' ' as u32) || c.bg.is_some() || c.style.inverse);

            let Some(last_idx) = last_non_blank else { continue };

            // Paint explicit cell backgrounds and collect contiguous text runs up to last_idx.
            let mut x_col = 0usize;
            for cell in &row.cells[..=last_idx] {
                if matches!(cell.wide, CellWide::SpacerTail | CellWide::SpacerHead) {
                    x_col += 1;
                    continue;
                }
                let span_cols = if matches!(cell.wide, CellWide::Wide) { 2 } else { 1 };
                let mut cell_fg = cell.fg.unwrap_or(fg_rgb);
                let mut cell_bg = cell.bg;
                if cell.style.inverse {
                    let old_fg = cell_fg;
                    cell_fg = cell_bg.unwrap_or(bg_rgb);
                    cell_bg = Some(old_fg);
                }
                if let Some(cbg) = cell_bg {
                    let rx = origin_x + px(x_col as f32 * cell_w);
                    let rect = Bounds::new(point(rx, y), size(px(span_cols as f32 * cell_w), px(cell_h)));
                    style::fill_rect(g, rect, rgb_hsla(cbg));
                }

                let ch = char::from_u32(cell.codepoint).filter(|&c| c != '\0').unwrap_or(' ');
                let start = line_buf.len();
                line_buf.push(ch);
                let len = line_buf.len() - start;

                let mut color = rgb_hsla(cell_fg);
                if cell.style.faint {
                    color = color.opacity(0.65);
                }
                let run_font = if cell.style.bold { bold_font.clone() } else { font.clone() };
                if let Some(last) = runs.last_mut()
                    && last.color == color
                    && last.font == run_font
                {
                    last.len += len;
                } else {
                    runs.push(TextRun { len, font: run_font, color, background_color: None, underline: None, strikethrough: None, size: None });
                }
                x_col += span_cols;
            }

            if !line_buf.trim_end().is_empty() {
                let text = SharedString::from(line_buf.clone());
                let max_w = (inner.right() - origin_x - px(PAD_X)).max(px(0.0));
                style::label_runs_fit(g, origin_x, center_y, style::Align::Left, text, TERM_FONT_SIZE, &runs, max_w);
            }
        }

        // Paint cursor.
        if cursor.visible
            && let Some((cur_x, cur_y)) = cursor.viewport_pos
            && (cur_y as usize) >= row_start
            && (cur_y as usize) < row_start + max_rows
        {
            let drawn_y = (cur_y as usize) - row_start;
            let cx_pos = origin_x + px(cur_x as f32 * cell_w);
            let cy_pos = origin_y + px(drawn_y as f32 * cell_h);
            let cursor_color = rgb_hsla(Rgb::new(0xE8, 0xC5, 0x47)).opacity(if focused { 0.85 } else { 0.45 });
            let rect = match cursor.style {
                CursorStyle::Bar => Bounds::new(point(cx_pos, cy_pos), size(px(2.0), px(cell_h))),
                CursorStyle::Underline => Bounds::new(point(cx_pos, cy_pos + px(cell_h - 2.0)), size(px(cell_w), px(2.0))),
                _ => Bounds::new(point(cx_pos, cy_pos), size(px(cell_w), px(cell_h))),
            };
            if focused {
                style::fill_rect(g, rect, cursor_color);
            } else {
                style::frame_rect(g, rect, cursor_color);
            }
        }

        // Frame the terminal in a crisp BeOS sunken well (read-only state is stated once in the alert above).
        style::sunken(g, b, &p, focused);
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
    type Message = Bounds<Pixels>;

    fn message(&mut self, bounds: Bounds<Pixels>, cx: &mut Cx<Self>) {
        self.maybe_resize(bounds, cx);
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let focus = self.focus.clone();
        let focused = self.focus.is_focused(cx);
        let on_bounds = cx.msg_with(|b: &Bounds<Pixels>| *b);
        let generation = self.generation;
        let ro = self.read_only_fork;
        div()
            .id("factory-terminal")
            .track_focus(&focus)
            .size_full()
            .on_mouse_down(MouseButton::Left, move |_, cx| {
                focus.focus(cx);
            })
            .on_key_down(cx.listener(Self::key_down))
            .on_text_input(cx.text_input())
            .child(
                cx.canvas(move |this, g, b| {
                    this.paint(g, b, focused);
                })
                .paint_key(style::key((generation, ro, focused)))
                .on_bounds_changed(on_bounds)
                .size_full(),
            )
    }
}

fn rgb_hsla(rgb: Rgb) -> Hsla {
    olo_kit::Rgba { r: f32::from(rgb.r) / 255.0, g: f32::from(rgb.g) / 255.0, b: f32::from(rgb.b) / 255.0, a: 1.0 }.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row_text(row: &RenderRow) -> String {
        row.cells
            .iter()
            .filter(|c| !matches!(c.wide, CellWide::SpacerTail | CellWide::SpacerHead))
            .map(|c| char::from_u32(c.codepoint).filter(|&ch| ch != '\0').unwrap_or(' '))
            .collect::<String>()
            .trim_end()
            .to_owned()
    }

    /// Shrinking the Agent tab terminal to horizontal-third height (fewer than 6 rows)
    /// must resize both the Ghostty grid and the PTY dimensions to the exact drawn row
    /// count and keep the cursor row and newest output in view.
    #[test]
    fn horizontal_third_resize_matches_drawn_rows_and_keeps_cursor_visible() {
        let mut tv = TerminalView::new(None, None);
        tv.term.vt_write(
            concat!(
                "Olo Agent Factory — shiftup-v2/lead\r\n",
                "-----------------------------------\r\n",
                "Verified resume: conversation 5315ec09 loaded\r\n",
                "[job] landing-gate-batch4 acquired lock\r\n",
                "[inbox] Standing approval box on b-codex-04\r\n",
                "[peer <- jato-agent] Jato 0.22.13 green\r\n",
                "\r\n",
                "Coordinating batch 4 landing checks.\r\n",
                "> "
            )
            .as_bytes(),
        );
        tv.refresh_cache();

        // Bounds fitting exactly 3 visible rows at 2x scale (~62pt tall).
        let (_, ch) = cell_metrics(2.0);
        let h_for_3_rows = (BORDER_INSET + PAD_Y) * 2.0 + ch * 3.0 + 1.0;
        let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(960.0), px(h_for_3_rows)));

        let resized = tv.apply_bounds_resize(bounds, 2.0).expect("must resize when shrunk to 3 rows");
        assert_eq!(resized.1, 3, "PTY resize row count must equal exact visible rows (3), not clamped at 6");
        assert_eq!(tv.rows, 3);
        assert_eq!(tv.cached_rows.len(), 3);

        let cur = tv.cached_cursor.viewport_pos.expect("cursor must have a viewport position");
        assert!(cur.1 < 3, "cursor row {} must be inside the 3 visible rows", cur.1);

        let visible_text: Vec<String> = tv.cached_rows.iter().map(row_text).collect();
        assert!(
            visible_text.iter().any(|l| l.contains("Coordinating batch 4")) && visible_text.iter().any(|l| l.starts_with('>')),
            "newest output and prompt must remain visible after shrink; got: {visible_text:?}"
        );
    }
}
