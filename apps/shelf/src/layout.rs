//! Where everything in the Shelf goes: the panel, its icons and the
//! separators, at rest, magnified under the pointer and slid away. Pure
//! geometry in points, so the drawing and the pointer's hit testing work
//! from the same numbers. It is worked out as if the Shelf were along the
//! bottom (x along the edge, y toward it) and turned onto a side edge's
//! surface after ([`Turn`]).
//!
//! Magnification follows macOS's: each icon grows by how near its place
//! at rest is to the pointer (a cosine bump a few icons wide), and the
//! icons are laid out again at their new sizes so that the point under
//! the pointer stays under it. The sizes come from where the icons are
//! at rest, never from where the magnified ones are, so the icons don't
//! chase the pointer.

use crate::file::Edge;

/// The panel's corners.
pub const RADIUS: f32 = 8.0;
/// From the panel's sides to the first and last icon.
pub const PAD_X: f32 = 6.0;
/// From the panel's top to the icons at rest.
pub const PAD_TOP: f32 = 6.0;
/// Under the icons: the running dot and its room.
pub const DOT_ROOM: f32 = 10.0;
/// The running dot's width.
pub const DOT: f32 = 4.0;
/// Between two icons: the kit's least room between two controls.
pub const GAP: f32 = olo_kit::metrics::TIGHT;
/// A separator's cell: between the kept apps and the others, and before
/// the folders and the Trash.
pub const SEP: f32 = 13.0;
/// The panel's distance from the screen's edge.
pub const FLOAT: f32 = 4.0;
/// Room kept between the panel and the windows beside it.
pub const ABOVE: f32 = 4.0;
/// Room left at the ends of the screen's edge.
pub const MARGIN: f32 = 8.0;
/// The smallest an icon is made to fit a crowded Shelf.
pub const LEAST: f32 = 24.0;
/// How far from the pointer an icon still grows, in icons' widths.
pub const REACH: f32 = 3.0;
/// Magnified icons are drawn at sizes this many points apart: each
/// size is a bitmap made for it, kept for as long as the Shelf runs.
pub const MAG_STEP: f32 = 2.0;

/// The layout along the bottom, turned onto the surface of the Shelf's
/// edge: on the left, the bottom's y runs leftward to the screen's edge
/// and its x down the screen; on the right, rightward.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Turn {
    pub edge: Edge,
    /// The surface's depth: its height along the bottom, its width on a
    /// side.
    pub depth: f32,
}

impl Turn {
    /// A rectangle (left, top, width, height) laid out along the bottom,
    /// on the surface.
    pub fn rect(&self, [x, y, w, h]: [f32; 4]) -> [f32; 4] {
        match self.edge {
            Edge::Bottom => [x, y, w, h],
            Edge::Left => [self.depth - (y + h), x, h, w],
            Edge::Right => [y, x, h, w],
        }
    }

    /// A point laid out along the bottom, on the surface.
    pub fn point(&self, x: f32, y: f32) -> (f32, f32) {
        let [sx, sy, ..] = self.rect([x, y, 0.0, 0.0]);
        (sx, sy)
    }

    /// A point on the surface, as the layout along the bottom has it.
    pub fn back(&self, sx: f32, sy: f32) -> (f32, f32) {
        match self.edge {
            Edge::Bottom => (sx, sy),
            Edge::Left => (sy, self.depth - sx),
            Edge::Right => (sy, sx),
        }
    }

    /// The surface's size for a Shelf `along` points long.
    pub fn size(&self, along: f32) -> (f32, f32) {
        if self.edge.side() { (self.depth, along) } else { (along, self.depth) }
    }
}

/// The panel's height for icons `size` points square.
pub fn panel_height(size: f32) -> f32 {
    PAD_TOP + size + DOT_ROOM
}

/// The room along its edge the Shelf keeps from windows when it doesn't
/// hide.
pub fn zone(size: f32) -> f32 {
    FLOAT + panel_height(size) + ABOVE
}

/// The surface's depth: the panel and the room magnified icons rise into,
/// with the kit's window inset above the largest of them. That room is
/// transparent and lets the pointer through. The layout review still
/// measures from the surface's edge, and an icon closer to it is too
/// near the window's edge.
pub fn surface_height(size: f32, magnified: Option<f32>) -> f32 {
    FLOAT + panel_height(size) + magnified.filter(|m| *m > size).map_or(0.0, |m| m - size + olo_kit::metrics::WINDOW_INSET - PAD_TOP)
}

/// How far the Shelf slides toward its edge to hide.
pub fn hide_distance(size: f32) -> f32 {
    FLOAT + panel_height(size) + 2.0
}

/// What the panel holds, along its edge.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Cell {
    Icon,
    Separator,
    /// An empty place an icon is about to go (a drag over the Shelf).
    Gap,
    /// Half an icon's cell: a small spacer, or the place one is about
    /// to go. It grows with the icons beside it, by half as much.
    Narrow,
}

/// One cell laid out: its kind, and its icon's place (a separator's or
/// a gap's whole cell).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placed {
    pub cell: Cell,
    /// Its left edge and width, and its icon's size (0 for a separator).
    pub x: f32,
    pub w: f32,
    pub size: f32,
}

impl Placed {
    /// The icon's square: centred in its cell, its bottom on `baseline`
    /// (a narrow cell's is as tall, and its cell's width less the gap).
    pub fn icon(&self, baseline: f32) -> [f32; 4] {
        let w = if self.cell == Cell::Narrow { self.w - GAP } else { self.size };
        let left = self.x + (self.w - w) / 2.0;
        [left, baseline - self.size, w, self.size]
    }

    pub fn centre(&self) -> f32 {
        self.x + self.w / 2.0
    }
}

/// The Shelf laid out.
#[derive(Clone, Debug, PartialEq)]
pub struct Laid {
    pub cells: Vec<Placed>,
    /// The panel: left, top, width, height.
    pub panel: [f32; 4],
    /// Where the icons' bottoms are.
    pub baseline: f32,
    /// The icons' size at rest (after fitting the screen).
    pub size: f32,
}

impl Laid {
    /// What can be clicked: the panel, the magnified icons over it and
    /// the strip under it down to the screen's edge (so the pointer
    /// pushed against the edge is still on the Shelf).
    pub fn reach(&self, height: f32) -> [f32; 4] {
        let top = self.cells.iter().filter(|c| matches!(c.cell, Cell::Icon | Cell::Narrow)).map(|c| self.baseline - c.size).fold(self.panel[1], f32::min);
        [self.panel[0], top, self.panel[2], height - top]
    }

    /// The cell at `x` along the edge (a separator or a gap too), going
    /// by the cells' edges: what the pointer is over along the panel.
    /// None on the panel's ends, past the first and last cells.
    pub fn at(&self, x: f32) -> Option<usize> {
        self.cells.iter().position(|c| x >= c.x && x < c.x + c.w)
    }
}

/// What the layout is made from.
#[derive(Clone, Debug, PartialEq)]
pub struct Shape {
    pub cells: Vec<Cell>,
    /// The icons' size the person chose.
    pub size: f32,
    /// The size an icon grows to under the pointer (None: magnification
    /// off).
    pub magnified: Option<f32>,
    /// The surface's length along its edge (`width`) and its depth
    /// (`height`), as if along the bottom.
    pub width: f32,
    pub height: f32,
}

/// A cell's width at rest, for icons `size` points square.
fn rest_width(cell: Cell, size: f32) -> f32 {
    match cell {
        Cell::Icon | Cell::Gap => size + GAP,
        Cell::Narrow => (size + GAP) / 2.0,
        Cell::Separator => SEP,
    }
}

/// How many icons' cells a cell is.
fn units(cell: Cell) -> f32 {
    match cell {
        Cell::Icon | Cell::Gap => 1.0,
        Cell::Narrow => 0.5,
        Cell::Separator => 0.0,
    }
}

/// The panel's width at rest for these cells and icons.
fn panel_width(cells: &[Cell], size: f32) -> f32 {
    2.0 * (PAD_X - GAP / 2.0) + cells.iter().map(|c| rest_width(*c, size)).sum::<f32>()
}

/// The icons' size: the person's, or smaller (down to [`LEAST`], in
/// whole points) if that many don't fit across the screen.
pub fn fitted_size(cells: &[Cell], size: f32, width: f32) -> f32 {
    let room = width - 2.0 * MARGIN;
    if panel_width(cells, size) <= room {
        return size;
    }
    let icons: f32 = cells.iter().map(|c| units(*c)).sum();
    let seps = cells.iter().filter(|c| **c == Cell::Separator).count() as f32;
    if icons == 0.0 {
        return size;
    }
    let fits = (room - seps * SEP - 2.0 * (PAD_X - GAP / 2.0)) / icons - GAP;
    fits.floor().clamp(LEAST, size)
}

/// How much an icon whose cell's middle is `d` points from the pointer
/// grows (0 to 1), for icons `size` points square.
fn bump(d: f32, size: f32) -> f32 {
    let reach = REACH * (size + GAP);
    if d >= reach { 0.0 } else { (1.0 + (std::f32::consts::PI * d / reach).cos()) / 2.0 }
}

/// A magnified icon's size, to its step: drawn from a bitmap made for
/// exactly that size, a few of them per icon. It rounds down to a step,
/// so the picture is never wider than its cell and magnified neighbours
/// keep the gap between cells. Rounded to the nearest step, two
/// neighbours came 5 points apart.
pub fn stepped(size: f32, rest: f32) -> f32 {
    if size <= rest { rest } else { rest + ((size - rest) / MAG_STEP).floor() * MAG_STEP }
}

/// The Shelf laid out with the pointer at `pointer` (how far along the
/// edge it is), magnified by `amount` (0: at rest, 1: fully), slid
/// toward the edge by `slide` points.
pub fn lay_out(shape: &Shape, pointer: Option<f32>, amount: f32, slide: f32) -> Laid {
    let size = fitted_size(&shape.cells, shape.size, shape.width);
    let panel_h = panel_height(size);
    let panel_bottom = shape.height - FLOAT + slide;
    let panel_top = panel_bottom - panel_h;
    let baseline = panel_top + PAD_TOP + size;
    let rest_w = panel_width(&shape.cells, size);
    let left = ((shape.width - rest_w) / 2.0).round();
    let first_x = left + PAD_X - GAP / 2.0;
    // At rest: each cell where it is with nothing magnified.
    let mut rest = Vec::with_capacity(shape.cells.len());
    let mut x = first_x;
    for c in &shape.cells {
        let w = rest_width(*c, size);
        rest.push(Placed { cell: *c, x, w, size: if *c == Cell::Separator { 0.0 } else { size } });
        x += w;
    }
    let (Some(p), Some(m)) = (pointer, shape.magnified.filter(|m| *m > size && amount > 0.0)) else {
        return Laid { cells: rest, panel: [left, panel_top, rest_w, panel_h], baseline, size };
    };
    if rest.is_empty() {
        return Laid { cells: rest, panel: [left, panel_top, rest_w, panel_h], baseline, size };
    }
    // Each icon's size from how near its place at rest is to the pointer:
    // its cell grows smoothly, its picture by steps (`stepped`), centred
    // in it.
    let mut raw: Vec<f32> = rest
        .iter()
        .map(|c| match c.cell {
            Cell::Icon | Cell::Narrow => size + amount * (m - size) * bump((p - c.centre()).abs(), size),
            Cell::Gap => size,
            Cell::Separator => 0.0,
        })
        .collect();
    // A Shelf nearly as wide as the screen grows only into the room it
    // has: its icons would otherwise run off the screen's sides.
    let grows: f32 = raw.iter().zip(&rest).map(|(r, c)| units(c.cell) * (r - size)).sum();
    let room = (shape.width - 2.0 * MARGIN - rest_w).max(0.0);
    if grows > room {
        let k = room / grows;
        for (r, c) in raw.iter_mut().zip(&rest) {
            if matches!(c.cell, Cell::Icon | Cell::Narrow) {
                *r = size + (*r - size) * k;
            }
        }
    }
    let grown: Vec<f32> = raw.iter().zip(&rest).map(|(r, c)| if c.cell == Cell::Icon { stepped(*r, size) } else { *r }).collect();
    let widths: Vec<f32> = rest.iter().zip(&raw).map(|(c, r)| rest_width(c.cell, *r)).collect();
    // The cell the pointer is in at rest, and how far along it: that
    // point stays under the pointer as the cells grow round it.
    let end = x;
    let along = p.clamp(first_x, end - 0.001);
    let k = rest.iter().position(|c| along >= c.x && along < c.x + c.w).unwrap_or(rest.len() - 1);
    let t = (along - rest[k].x) / rest[k].w;
    let mut xs = vec![0.0; rest.len()];
    xs[k] = along - t * widths[k];
    for i in (0..k).rev() {
        xs[i] = xs[i + 1] - widths[i];
    }
    for i in k + 1..rest.len() {
        xs[i] = xs[i - 1] + widths[i - 1];
    }
    // Kept on the screen: a Shelf magnified at its end can't run off it.
    let (lo, hi) = (xs[0] - (PAD_X - GAP / 2.0), xs[rest.len() - 1] + widths[rest.len() - 1] + (PAD_X - GAP / 2.0));
    let shift = if hi - lo > shape.width - 2.0 * MARGIN {
        (shape.width - (hi - lo)) / 2.0 - lo
    } else if lo < MARGIN {
        MARGIN - lo
    } else if hi > shape.width - MARGIN {
        shape.width - MARGIN - hi
    } else {
        0.0
    };
    let cells: Vec<Placed> = rest.iter().enumerate().map(|(i, c)| Placed { cell: c.cell, x: xs[i] + shift, w: widths[i], size: grown[i] }).collect();
    Laid { cells, panel: [lo + shift, panel_top, hi - lo, panel_h], baseline, size }
}

/// The cell the pointer at `pointer` is on, magnified by `amount` and
/// slid by `slide`, and where that cell's icon is when the pointer is on
/// its middle: where its tip goes. A magnified icon moves under the
/// pointer as the pointer crosses it. A tip placed for the point where
/// the pointer came onto the icon was 9 to 13 points off it once the
/// pointer reached the middle. Laid out for the
/// middle, the tip is centred where the pointer rests and stays put as
/// the pointer moves along the icon.
pub fn tip_spot(shape: &Shape, pointer: f32, amount: f32, slide: f32) -> Option<(usize, [f32; 4])> {
    let i = lay_out(shape, Some(pointer), amount, slide).at(pointer)?;
    let middle = lay_out(shape, None, 0.0, slide).cells[i].centre();
    let still = lay_out(shape, Some(middle), amount, slide);
    Some((i, still.cells[i].icon(still.baseline)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On a side edge, the surface's rectangles and the pointer come back
    /// to the same place in the layout: a click on an icon of a Shelf on
    /// the left or the right lands on that icon, and the panel sits
    /// against the screen's edge.
    #[test]
    fn turns_onto_the_sides() {
        let s = shape(9, 800.0, Some(80.0));
        let laid = lay_out(&s, None, 0.0, 0.0);
        for edge in [Edge::Left, Edge::Right] {
            let turn = Turn { edge, depth: s.height };
            let [x, y, w, h] = turn.rect(laid.panel);
            assert_eq!((w, h), (laid.panel[3], laid.panel[2]), "{edge:?}");
            // (Against the edge: FLOAT from the screen's side.)
            let gap = if edge == Edge::Left { x } else { s.height - (x + w) };
            assert!((gap - FLOAT).abs() < 0.01, "{edge:?}: {gap}");
            for (i, c) in laid.cells.iter().enumerate().filter(|(_, c)| c.cell == Cell::Icon) {
                let [ix, iy, iw, ih] = turn.rect(c.icon(laid.baseline));
                let (along, toward) = turn.back(ix + iw / 2.0, iy + ih / 2.0);
                assert_eq!(laid.at(along), Some(i), "{edge:?}");
                assert!((toward - (laid.baseline - c.size / 2.0)).abs() < 0.01, "{edge:?}");
                assert!(y <= iy && iy + ih <= y + h, "{edge:?}: icon {i} off the panel");
            }
        }
    }

    fn shape(icons: usize, width: f32, magnified: Option<f32>) -> Shape {
        let mut cells = vec![Cell::Icon; icons];
        if icons > 3 {
            cells.insert(3, Cell::Separator);
        }
        Shape { cells, size: 48.0, magnified, width, height: surface_height(48.0, magnified) }
    }

    /// A crowded Shelf shrinks its icons to fit the smallest screen, and
    /// magnified at either end it stays on the screen: icons running
    /// off the edge can't be clicked.
    #[test]
    fn stays_on_the_screen() {
        let s = shape(40, 1280.0, Some(80.0));
        let rest = lay_out(&s, None, 0.0, 0.0);
        assert!(rest.size < 48.0 && rest.size >= LEAST, "fitted to {}", rest.size);
        assert!(rest.panel[0] >= MARGIN - 0.5 && rest.panel[0] + rest.panel[2] <= 1280.0 - MARGIN + 0.5, "{:?}", rest.panel);
        for p in [0.0, rest.panel[0] + 5.0, 640.0, rest.panel[0] + rest.panel[2] - 5.0, 1280.0] {
            let l = lay_out(&s, Some(p), 1.0, 0.0);
            let [x, _, w, _] = l.reach(s.height);
            assert!(x >= 0.0 && x + w <= 1280.0, "magnified at {p}: {x} + {w}");
        }
    }

    /// Two small spacers take an icon's room, at rest and when the Shelf
    /// shrinks its icons to fit the screen; magnified at either end, a
    /// crowded Shelf with them stays on the screen.
    #[test]
    fn small_spacers_take_half_an_icons_room() {
        let with = |icons: usize, narrow: usize| {
            let mut cells = vec![Cell::Icon; icons];
            cells.splice(1..1, vec![Cell::Narrow; narrow]);
            Shape { cells, size: 48.0, magnified: Some(80.0), width: 1280.0, height: surface_height(48.0, Some(80.0)) }
        };
        let width = |s: &Shape| lay_out(s, None, 0.0, 0.0).panel[2];
        assert_eq!(width(&with(2, 2)), width(&with(3, 0)));
        let crowded = with(30, 20);
        assert_eq!(fitted_size(&crowded.cells, 48.0, 1280.0), fitted_size(&with(40, 0).cells, 48.0, 1280.0));
        for p in [0.0, 640.0, 1280.0] {
            let [x, _, w, _] = lay_out(&crowded, Some(p), 1.0, 0.0).reach(crowded.height);
            assert!(x >= 0.0 && x + w <= 1280.0, "magnified at {p}: {x} + {w}");
        }
        // A small spacer's outline is inside its cell, and magnified
        // under the pointer it can still be clicked.
        let laid = lay_out(&with(2, 1), None, 0.0, 0.0);
        let n = laid.cells[1];
        let [ox, _, ow, _] = n.icon(laid.baseline);
        assert!(ox > n.x && ox + ow < n.x + n.w, "{n:?}: {ox} + {ow}");
        let s = with(2, 1);
        let grown = lay_out(&s, Some(n.centre()), 1.0, 0.0);
        let [_, oy, _, _] = grown.cells[1].icon(grown.baseline);
        assert!(grown.reach(s.height)[1] <= oy, "its top is outside what takes the pointer");
    }

    /// An icon's tip goes over the icon as it is with the pointer on its
    /// middle, wherever the pointer came onto it: placed for where the
    /// pointer came in, the tip sat 9 to 13 points to one side of the
    /// magnified icon once the pointer reached its middle.
    #[test]
    fn a_tip_is_centred_on_its_icon_wherever_the_pointer_came_in() {
        let s = shape(7, 1280.0, Some(80.0));
        let c = lay_out(&s, None, 0.0, 0.0).cells[1];
        let spots: Vec<(usize, [f32; 4])> = [c.x + 1.0, c.centre(), c.x + c.w - 1.0].iter().map(|p| tip_spot(&s, *p, 1.0, 0.0).expect("on an icon")).collect();
        let drawn = lay_out(&s, Some(c.centre()), 1.0, 0.0);
        let icon = drawn.cells[1].icon(drawn.baseline);
        assert!(icon[2] > 48.0, "magnified under the pointer");
        for (i, at) in &spots {
            assert_eq!((*i, *at), (1, icon), "the tip over the icon as drawn with the pointer on its middle");
        }
    }

    /// Moving the pointer along the Shelf grows and shrinks the icons
    /// smoothly: no icon jumps from one place to another between two
    /// moves a point apart (the Shelf would shake under the pointer), and
    /// the icon under the pointer is the largest.
    #[test]
    fn magnifies_smoothly() {
        let s = shape(9, 1920.0, Some(80.0));
        let rest = lay_out(&s, None, 0.0, 0.0);
        let (from, to) = (rest.panel[0], rest.panel[0] + rest.panel[2]);
        let mut last: Option<Laid> = None;
        let mut p = from;
        while p < to {
            let l = lay_out(&s, Some(p), 1.0, 0.0);
            if let Some(last) = &last {
                for (a, b) in last.cells.iter().zip(&l.cells) {
                    assert!((a.x - b.x).abs() < 6.0, "a cell jumped {} at {p}", (a.x - b.x).abs());
                }
            }
            if let Some(i) = l.at(p).filter(|i| l.cells[*i].cell == Cell::Icon) {
                let biggest = l.cells.iter().map(|c| c.size).fold(0.0, f32::max);
                assert_eq!(l.cells[i].size, biggest, "under the pointer at {p}");
            }
            last = Some(l);
            p += 1.0;
        }
    }
}
