//! BStatusBar: a label and a trailing note over a sunken bar filled to a
//! fraction; [`level_bar`] is the bar alone (a list cell's). Where how
//! far along isn't known (something asked of another machine, and waited
//! for), the bar is [`StatusBar::busy`]: a barber's pole, its diagonal
//! stripes moved along by the app while it waits.

use olo_interface::{Bounds, Element, FontWeight, Hsla, IntoElement, Painter, PathBuilder, Pixels, SharedString, Styled as _, agent, canvas, point, px};
use olo_kit_base::metrics as m;

use crate::{style, theme};

pub struct StatusBar {
    fraction: f32,
    label: Option<SharedString>,
    trailing: Option<SharedString>,
    color: Option<Hsla>,
    height: f32,
    /// Busy, and where its block is along its run.
    busy: Option<f32>,
}

/// How much of a busy bar its block takes ([`busy_span`]).
const BUSY_BLOCK: f32 = 0.25;

/// The room between a status bar's line of words and its bar: the bar's
/// top [`BASELINE_TO_BAR`] under the words' baseline, so the words are
/// the bar's, nearer it than the bar over them in a column of bars (a
/// window's 12-point gap puts that 16 points over their capitals). At
/// 12 points under the baseline, the words stood halfway between their
/// bar and the one over it, of neither ("Put 6pt between a label's
/// baseline and the top of its bar. Put 16pt between the bottom of a bar
/// and the cap top of the next label": Opus's look, 2026-11-29).
pub const STATUS_GAP: f32 = 2.0;

/// How far under its words' baseline a status bar's bar begins
/// ([`STATUS_GAP`] is the room that leaves under their row).
pub const BASELINE_TO_BAR: f32 = 6.0;

impl StatusBar {
    pub fn new(fraction: f32) -> StatusBar {
        StatusBar { fraction, label: None, trailing: None, color: None, height: 14.0, busy: None }
    }

    /// A bar for work whose end isn't known: a barber's pole, diagonal
    /// stripes of its colour from end to end ([`busy_bar`]), moved a
    /// stripe along each turn of `phase`. The app moves it while it
    /// waits, by a timer of its own a few times a second (`cx.every`,
    /// cancelled when the wait ends): nothing is drawn between its
    /// ticks, and nothing at all once it is over. The bar a stage of
    /// work has before its steps are counted, in the place its filled bar
    /// takes after.
    pub fn busy(phase: f32) -> StatusBar {
        StatusBar { busy: Some(phase), ..StatusBar::new(0.0) }
    }

    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(crate::words::of(label));
        self
    }

    /// A note at the right ("3 of 7").
    pub fn trailing(mut self, text: impl Into<SharedString>) -> Self {
        self.trailing = Some(crate::words::of(text));
        self
    }

    /// The fill's colour (else the palette's status bar colour).
    pub fn color(mut self, color: Hsla) -> Self {
        self.color = Some(color);
        self
    }

    pub fn bar_height(mut self, h: f32) -> Self {
        self.height = h;
        self
    }
}

impl IntoElement for StatusBar {
    fn into_element(self) -> Element {
        let top = if self.label.is_some() || self.trailing.is_some() { m::LABEL_ROW + STATUS_GAP } else { 0.0 };
        let key = style::key((&self.label, &self.trailing, self.fraction.to_bits(), self.busy.map(f32::to_bits), style::ink_key(self.color)));
        let (label, trailing, fraction, color, busy) = (self.label, self.trailing, self.fraction, self.color, self.busy);
        canvas(move |g, b| {
            let p = theme::palette();
            let ink = style::c(p.panel_text);
            let font = style::ui_font(FontWeight::NORMAL);
            let y = b.top() + px(m::LABEL_ROW / 2.0);
            // The note whole; the label cut short ("…", its whole in a
            // tip) to the room it leaves: a name that changes as work goes
            // on never runs into it, nor makes the bar's box wider.
            let room = match &trailing {
                Some(t) => style::label(g, b.right(), y, style::Align::Right, t.clone(), style::PLAIN_SIZE, font.clone(), ink).left() - px(m::SPACING),
                None => b.right(),
            };
            if let Some(l) = &label {
                style::label_fit(g, b.left(), y, style::Align::Left, l.clone(), style::PLAIN_SIZE, font.clone(), ink, room - b.left());
            }
            let bar = Bounds::from_corners(point(b.left(), b.top() + px(top)), b.bottom_right());
            let value: SharedString = match busy {
                Some(phase) => {
                    busy_bar(g, bar, phase, color, &p);
                    crate::words::tr("busy").into()
                }
                None => {
                    level_bar(g, bar, fraction, color, &p);
                    format!("{:.0}%", fraction.clamp(0.0, 1.0) * 100.0).into()
                }
            };
            g.agent(agent::Node { role: "ProgressBar", name: label.clone(), value: Some(value), bounds: b, enabled: true, ..Default::default() });
        })
        .paint_key(key)
        .w_full()
        .h(px(top + self.height))
        .flex_shrink_0()
    }
}

/// Where a busy bar's block is, as a part of the bar's length (its left
/// and its right), at `phase` of its run: there and back, a whole number
/// a turn. (What the bar drew before its stripes; kept for what moves a
/// thing of its own along a bar so.)
pub fn busy_span(phase: f32) -> (f32, f32) {
    let turn = phase.rem_euclid(1.0);
    let along = 1.0 - (2.0 * turn - 1.0).abs();
    let left = along * (1.0 - BUSY_BLOCK);
    (left, left + BUSY_BLOCK)
}

/// A busy bar's stripes: this far apart, each half of it, along the bar.
const STRIPE_PERIOD: f32 = 12.0;

/// A busy bar alone ([`StatusBar::busy`]): its well filled from end to
/// end with diagonal stripes of its colour on a paler one, a barber's
/// pole, moved one stripe along each turn of `phase`. A block going
/// there and back read in a still picture as a bar a quarter filled
/// ("the block from 67 % to 92 % looks like a broken, partly filled bar.
/// A barber pole (diagonal stripes across the full width) reads as
/// 'working' even in a still": Opus 5.5's look at Rex's Move window,
/// 2026-11-25); BeOS's barber pole is the same idea.
pub fn busy_bar(g: &mut Painter, bar: Bounds<Pixels>, phase: f32, fill: Option<Hsla>, p: &olo_theme::Palette) {
    let fill = fill.unwrap_or(style::c(p.status_bar));
    // (Its stripes inside the well's inner lines on all four sides, as a
    // well is framed: run over the bottom and right ones, as a fill that
    // ends short of the right needs to be, they met the rim there with no
    // line of the well's own, top and left framed and bottom and right
    // not: Opus's and Neon's looks, 2026-11-29.)
    let inner = trough(g, bar, p);
    barber_pole(g, inner, phase, fill, p);
}

/// Diagonal stripes of `fill` across `r` on a softer ground of it, a
/// stripe along each turn of `phase`, with the fill's gloss along the top:
/// by day the fill at 60 % on white, by night the fill a third of the way
/// to the track's dark (`stripe_ground`). (On a ground half white, the
/// stripes were the loudest thing in the window, louder than its default
/// button and its error; by night, bright blue on navy near the track's
/// own, hazard tape: Opus's looks, 2026-11-29.)
pub fn barber_pole(g: &mut Painter, r: Bounds<Pixels>, phase: f32, fill: Hsla, p: &olo_theme::Palette) {
    if r.size.width <= px(0.0) || r.size.height <= px(0.0) {
        return;
    }
    style::fill_rect(g, r, stripe_ground(fill, p));
    // (Each stripe leans right, as tall as the bar is wide across it;
    // drawn from a stripe's width before the bar to one after.)
    let h = f32::from(r.size.height);
    let shift = phase.rem_euclid(1.0) * STRIPE_PERIOD;
    let mut path = PathBuilder::fill();
    let mut x = f32::from(r.left()) - h - STRIPE_PERIOD + shift;
    while x < f32::from(r.right()) {
        let (bottom, top) = (r.bottom(), r.top());
        path.add_polygon(&[point(px(x), bottom), point(px(x + STRIPE_PERIOD / 2.0), bottom), point(px(x + STRIPE_PERIOD / 2.0 + h), top), point(px(x + h), top)], true);
        x += STRIPE_PERIOD;
    }
    if let Ok(path) = path.build() {
        g.with_content_mask(Some(olo_interface::ContentMask { bounds: r }), |g| g.paint_path(path, fill));
    }
    style::hline(g, r.left(), r.right(), r.top(), style::c(p.gloss));
}

/// The ground between a busy bar's stripes of `fill`: by day the fill 40 %
/// of the way to white (the fill at 60 %), by night 35 % of the way to the
/// track's own dark ([`trough`]'s ground), a mid blue, as soft beside the
/// stripes as by day.
pub(crate) fn stripe_ground(fill: Hsla, p: &olo_theme::Palette) -> Hsla {
    let rgb = olo_interface::Rgba::from(fill);
    let (to, k) = if p.mode == olo_theme::ThemeMode::Dark { (olo_interface::Rgba::from(style::c(track_ground(p))), 0.35) } else { (olo_interface::Rgba { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }, 0.4) };
    olo_interface::Rgba { r: rgb.r + (to.r - rgb.r) * k, g: rgb.g + (to.g - rgb.g) * k, b: rgb.b + (to.b - rgb.b) * k, a: 1.0 }.into()
}

/// A dark look's track: the well's ground, darker than the panel.
fn track_ground(p: &olo_theme::Palette) -> olo_theme::Rgba {
    olo_theme::mix(p.panel_background, olo_theme::BLACK, 0.35)
}

/// The bar alone: a sunken well filled to `fraction` (with `fill`, or the
/// palette's status bar colour), glossed along the top. What's filled.
pub fn level_bar(g: &mut Painter, bar: Bounds<Pixels>, fraction: f32, fill: Option<Hsla>, p: &olo_theme::Palette) -> Bounds<Pixels> {
    let inner = trough(g, bar, p);
    let fill = fill.unwrap_or(style::c(p.status_bar));
    let f = fraction.clamp(0.0, 1.0);
    let right = style::snap_coord(g, inner.left() + inner.size.width * f);
    let done = filled_part(g, bar, inner, right);
    if done.size.width > px(0.0) {
        // Darker towards the bottom: its sRGB values times 0.8.
        let rgb = olo_interface::Rgba::from(fill);
        let lower: Hsla = olo_interface::Rgba { r: rgb.r * 0.8, g: rgb.g * 0.8, b: rgb.b * 0.8, a: 1.0 }.into();
        style::vgradient(g, done, fill, lower);
        style::hline(g, done.left(), done.right(), done.top(), style::c(p.gloss));
    }
    done
}

/// A level bar's well filling `bar`: in a light look the well every field
/// and list sits in (`style::sunken`: in one bevel, its light lines
/// against a white ground, the light look's was a white field with a
/// rule along its top only; Opus's look at Rex's Quick Look,
/// 2026-11-24). In a dark one a light rim all round and a shade along the
/// inside of its top and left over a ground darker than the panel, as a
/// dark look's check box well is: its near-black bevel was no edge on a
/// dark panel, and its ground the panel's own, so the empty part "reads
/// like an L-shaped bottom-right underline rather than an enclosed 8 pt
/// sunken well" (Gemini 4 Neon's look at the kit's bar, 2026-11-25).
/// Returns its inside, within its lines.
fn trough(g: &mut Painter, bar: Bounds<Pixels>, p: &olo_theme::Palette) -> Bounds<Pixels> {
    let inner = style::inset(g, bar, 2.0);
    if p.mode == olo_theme::ThemeMode::Dark {
        let ground = track_ground(p);
        style::fill_rect(g, style::inset(g, bar, 1.0), style::c(ground));
        style::frame_rect(g, bar, style::well_rim(p, 1.6));
        // (Its shade on the top and left only: the bottom and right
        // inside lines are its ground, so a fill meeting them makes no
        // step.)
        let lined = style::inset(g, bar, 1.0);
        let shade = style::c(olo_theme::mix(ground, olo_theme::BLACK, 0.45));
        style::hline(g, lined.left(), lined.right(), lined.top(), shade);
        style::vline(g, lined.left(), lined.top(), lined.bottom(), shade);
    } else {
        style::fill_rect(g, inner, style::c(p.document_background));
        style::sunken(g, bar, p, false);
    }
    inner
}

/// What a fill to `right` covers of the well filling `bar` (`inner` its
/// inside): from the inside's left and top down over the well's inner
/// bottom line, and over its inner right line where it runs to the end,
/// so the fill meets the well's outer lines with no line of the well's
/// own between ("the blue fill covers the thin grey inner bottom border …
/// producing a subtle ~1px visual step right where the blue fill meets
/// the white track": Gemini 4 Neon, 2026-11-25).
fn filled_part(g: &Painter, bar: Bounds<Pixels>, inner: Bounds<Pixels>, right: Pixels) -> Bounds<Pixels> {
    let lined = style::inset(g, bar, 1.0);
    let right = if right >= inner.right() { lined.right() } else { right };
    Bounds::from_corners(inner.origin, point(right.max(inner.left()), lined.bottom()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A busy bar's block goes from the bar's left to its right and
    /// back in a turn, a quarter of the bar long, never past either end.
    /// A status bar's bar begins [`BASELINE_TO_BAR`] under its words'
    /// baseline, to the half point its row and gap are laid out on (Opus's
    /// look, 2026-11-29: 6 points under the baseline, not 12).
    #[test]
    fn the_bar_is_under_its_words() {
        let baseline = m::LABEL_ROW / 2.0 + style::PLAIN_SIZE * style::CAP_HEIGHT / 2.0;
        let bar_top = m::LABEL_ROW + STATUS_GAP;
        assert!((bar_top - baseline - BASELINE_TO_BAR).abs() <= 0.5, "{}", bar_top - baseline);
    }

    /// A busy bar's ground between its stripes: by day the fill at 60 % on
    /// white, by night the fill 35 % of the way to the track's dark, a mid
    /// blue (Opus's look, 2026-11-29: by night it was the fill 40 % to
    /// black, near the track's own navy, hazard tape).
    #[test]
    fn the_busy_grounds_are_soft_by_day_and_night() {
        let fill = style::c([0x2f, 0x6f, 0xd8, 0xff]);
        let near = |a: Hsla, b: olo_interface::Rgba| {
            let a = olo_interface::Rgba::from(a);
            (a.r - b.r).abs() < 0.01 && (a.g - b.g).abs() < 0.01 && (a.b - b.b).abs() < 0.01
        };
        let f = olo_interface::Rgba::from(fill);
        let dark = olo_theme::Palette::dark();
        let track = olo_interface::Rgba::from(style::c(track_ground(&dark)));
        let k = 0.35;
        assert!(near(stripe_ground(fill, &dark), olo_interface::Rgba { r: f.r + (track.r - f.r) * k, g: f.g + (track.g - f.g) * k, b: f.b + (track.b - f.b) * k, a: 1.0 }), "by night");
        let light = olo_theme::Palette::light();
        assert!(near(stripe_ground(fill, &light), olo_interface::Rgba { r: f.r + (1.0 - f.r) * 0.4, g: f.g + (1.0 - f.g) * 0.4, b: f.b + (1.0 - f.b) * 0.4, a: 1.0 }), "by day");
    }

    #[test]
    fn a_busy_block_goes_there_and_back() {
        let close = |a: (f32, f32), b: (f32, f32)| (a.0 - b.0).abs() < 1e-5 && (a.1 - b.1).abs() < 1e-5;
        assert!(close(busy_span(0.0), (0.0, 0.25)));
        assert!(close(busy_span(0.25), (0.375, 0.625)));
        assert!(close(busy_span(0.5), (0.75, 1.0)));
        assert!(close(busy_span(0.75), (0.375, 0.625)));
        assert!(close(busy_span(1.0), (0.0, 0.25)));
        assert!(close(busy_span(7.5), (0.75, 1.0)));
        assert!(close(busy_span(-0.25), busy_span(0.75)));
        for k in 0..400 {
            let (from, to) = busy_span(k as f32 * 0.013);
            assert!(from >= 0.0 && to <= 1.0 + 1e-5 && (to - from - 0.25).abs() < 1e-5, "{from} to {to}");
        }
    }
}
