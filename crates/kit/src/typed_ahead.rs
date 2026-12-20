//! A line being typed on, as a window shown on another computer needs it
//! to show letters there before this one answers
//! (`olo_interface::TypingLine`): for what draws its own text, the editor
//! and the text field.

use std::{cell::RefCell, rc::Rc, sync::Arc};

use olo_interface::{Bounds, Hsla, Painter, TypingLine, TypingSheet, TypingText, point, px, size};

use crate::{
    editor::{Align, Laid, Params, Shaper, Span, TabStops, lay_out},
    style, theme,
};

/// The caret's line: points in the window, `x` its left, and places along
/// it from there, as [`TypingText`] has them.
pub(crate) struct TypedLine {
    pub x: f32,
    pub top: f32,
    pub height: f32,
    /// The baseline, from `top`.
    pub ascent: f32,
    pub before: String,
    pub caret: f32,
    pub rest: f32,
    pub end: f32,
    pub room: f32,
    pub hint: f32,
    pub ground: Option<Hsla>,
    pub letters: Rc<Letters>,
}

/// The printable ASCII in one style, to type with.
pub(crate) struct Letters {
    span: Span,
    laid: Vec<Laid>,
    advances: Arc<[f32]>,
    /// The widest.
    width: f32,
}

impl Letters {
    fn new(sh: &dyn Shaper, span: Span) -> Letters {
        let p = Params { wrap: None, width: 0.0, first: 0.0, align: Align::Left, justify: false, tabs: TabStops::default() };
        let laid: Vec<Laid> = (b' '..=b'~').map(|b| lay_out(sh, char::from(b).encode_utf8(&mut [0; 4]), std::slice::from_ref(&span), &p)).collect();
        let advances: Arc<[f32]> = laid.iter().map(|l| l.units.iter().map(|u| u.adv).sum()).collect();
        let width = advances.iter().copied().fold(1.0, f32::max).ceil();
        Letters { span, laid, advances, width }
    }
}

/// What a sheet of letters was drawn for: the letters, the line's height
/// and baseline, the scale, and the text's and the caret's colours.
type SheetKey = (*const Letters, [u32; 3], [Hsla; 2]);

/// The letters last typed with, and their drawing.
#[derive(Default)]
pub(crate) struct Sheets {
    letters: RefCell<Option<Rc<Letters>>>,
    sheet: RefCell<Option<(SheetKey, Rc<Letters>, TypingSheet)>>,
}

impl Sheets {
    /// The letters in `span`'s style.
    pub fn letters(&self, sh: &dyn Shaper, span: Span) -> Rc<Letters> {
        let mut kept = self.letters.borrow_mut();
        match &*kept {
            Some(had) if had.span == span => had.clone(),
            _ => kept.insert(Rc::new(Letters::new(sh, span))).clone(),
        }
    }

    /// Says that letters typed go on `line`, in `ink` where their style has
    /// no colour.
    pub fn expect(&self, line: &TypedLine, ink: Hsla, g: &mut Painter) {
        let s = g.scale_factor();
        let caret = style::c(theme::palette().navigation_base);
        let caret_width = if s < 2.0 { 1.0 / s } else { 1.0 };
        let cell = size(px(line.letters.width), px(line.height));
        let key: SheetKey = (Rc::as_ptr(&line.letters), [line.height.to_bits(), line.ascent.to_bits(), s.to_bits()], [ink, caret]);
        let mut kept = self.sheet.borrow_mut();
        if !kept.as_ref().is_some_and(|(k, ..)| *k == key) {
            let sheet = g.typing_sheet(|g| {
                let x = |k: usize| px((k * 2) as f32 * line.letters.width);
                for (k, laid) in line.letters.laid.iter().enumerate() {
                    let up = laid.rows.first().map_or(0.0, |r| r.ascent);
                    laid.paint(g, point(x(k), px(line.ascent - up)), ink, (f32::MIN, f32::MAX));
                }
                style::fill_rect(g, Bounds::new(point(x(line.letters.laid.len()), px(0.0)), size(px(caret_width), cell.height)), caret);
            });
            *kept = Some((key, line.letters.clone(), sheet));
        }
        let Some((.., sheet)) = &*kept else { return };
        g.expect_typing(TypingLine {
            at: point(px(line.x), px(line.top)),
            cell,
            col: line.before.chars().count() as u32,
            cols: 65535,
            before: line.before.clone(),
            by: 0,
            at_shell: false,
            sheet: sheet.clone(),
            text: Some(TypingText {
                caret: px(line.caret),
                caret_width: px(caret_width),
                rest: px(line.rest),
                end: px(line.end),
                room: px(line.room),
                hint: px(line.hint),
                advances: line.letters.advances.clone(),
                ground: line.ground,
            }),
        });
    }
}
