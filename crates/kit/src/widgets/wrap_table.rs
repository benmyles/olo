//! WrapTable: a few rows of mixed things a person reads and acts on (an agent's decisions:
//! words over several lines, a figure, buttons), each row as tall as its tallest cell, its
//! cells set at their tops. Not a list to scroll, sort or choose in: that is
//! [`super::ColumnListView`], whose look it has (its sunken well, its header of titles),
//! with a hairline between rows. Its columns are a width of their own in points or a share
//! of what is left; narrower than they need (a shared one [`SHARE_LEAST`]), it folds:
//! each row its cells one under another, each under its column's title, across the whole
//! width; a cell with nothing in it ([`WrapTable::row_of`]'s `None`) is left out there,
//! title and all, as it is empty in the table.
//!
//! Its cells are made by the app for the width each is given ([`WrapTable::cell_width`]),
//! as everything in a kit window is laid out for a width it knows: words wrap to it, and a
//! button is held to it.

use olo_interface::{Bounds, Element, FontWeight, IntoElement, ParentElement as _, Pixels, SharedString, Styled as _, canvas, div, point, px};
use olo_kit_base::metrics as m;

use super::list::HEADER_HEIGHT;
use super::views::StringView;
use crate::{agent, style, theme};

/// The least a shared column is, in points, before the table folds.
pub const SHARE_LEAST: f32 = 96.0;
/// Its sunken frame's two lines.
const EDGE: f32 = 2.0;
/// Above and below a row's cells.
const ROW_PAD: f32 = m::TIGHT;

/// How wide a column is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ColumnWidth {
    /// So many points, its cells' insets in them.
    Points(f32),
    /// Its share of what the columns of points leave.
    Share(f32),
}

/// A column of a [`WrapTable`].
#[derive(Clone, Debug)]
pub struct WrapColumn {
    pub title: SharedString,
    pub width: ColumnWidth,
    /// Its title set against its right edge, and its cells (figures).
    pub end: bool,
}

impl WrapColumn {
    /// A column `points` wide, titled `title` as given (an app's own words go through
    /// `tr!` first; an agent's are shown as they come).
    pub fn points(title: impl Into<SharedString>, points: f32) -> Self {
        WrapColumn { title: title.into(), width: ColumnWidth::Points(points.max(2.0 * m::CELL_INSET)), end: false }
    }

    /// A column of `share` of the width the columns of points leave.
    pub fn share(title: impl Into<SharedString>, share: f32) -> Self {
        WrapColumn { title: title.into(), width: ColumnWidth::Share(share.max(0.1)), end: false }
    }

    /// Its title and its cells set against its right edge.
    pub fn end(mut self) -> Self {
        self.end = true;
        self
    }
}

/// See the module.
pub struct WrapTable {
    name: SharedString,
    columns: Vec<WrapColumn>,
    rows: Vec<(SharedString, Vec<Option<Element>>)>,
    width: f32,
}

impl WrapTable {
    /// A table `width` points wide, its frame in that, named `name` to agents.
    pub fn new(name: impl Into<SharedString>, columns: Vec<WrapColumn>, width: f32) -> Self {
        WrapTable { name: name.into(), columns, rows: Vec::new(), width }
    }

    /// Each column's width in whole points, its cells' insets in it; none where the table
    /// folds (its columns of points more than its width, or a shared one under
    /// [`SHARE_LEAST`]). The last shared column (the last, where none is) takes what the
    /// others leave, so the column lines fall on whole points at every scale.
    pub fn widths(&self) -> Option<Vec<f32>> {
        let inner = (self.width - 2.0 * EDGE).floor();
        let fixed: f32 = self.columns.iter().map(|c| if let ColumnWidth::Points(p) = c.width { p.round() } else { 0.0 }).sum();
        let shares: f32 = self.columns.iter().map(|c| if let ColumnWidth::Share(s) = c.width { s } else { 0.0 }).sum();
        let left = inner - fixed;
        if self.columns.is_empty() || left < 0.0 {
            return None;
        }
        let rest = self.columns.iter().rposition(|c| matches!(c.width, ColumnWidth::Share(_))).unwrap_or(self.columns.len() - 1);
        let mut widths = Vec::with_capacity(self.columns.len());
        for c in &self.columns {
            widths.push(match c.width {
                ColumnWidth::Points(p) => p.round(),
                ColumnWidth::Share(s) => (left * s / shares).floor(),
            });
        }
        widths[rest] += inner - widths.iter().sum::<f32>();
        self.columns.iter().zip(&widths).all(|(c, w)| !matches!(c.width, ColumnWidth::Share(_)) || *w >= SHARE_LEAST).then_some(widths)
    }

    /// Whether it folds at its width.
    pub fn folds(&self) -> bool {
        self.widths().is_none()
    }

    /// The width the content of a cell of column `column` is given: its column's less its
    /// insets; the table's less its frame and insets, folded.
    pub fn cell_width(&self, column: usize) -> f32 {
        let w = match self.widths() {
            Some(widths) => widths.get(column).copied().unwrap_or(0.0),
            None => (self.width - 2.0 * EDGE).floor(),
        };
        (w - 2.0 * m::CELL_INSET).max(0.0)
    }

    /// A row, named `name` to agents: its cells, one a column in order, each made for its
    /// [`WrapTable::cell_width`] (a row short of cells leaves the rest empty).
    pub fn row(self, name: impl Into<SharedString>, cells: Vec<Element>) -> Self {
        self.row_of(name, cells.into_iter().map(Some).collect())
    }

    /// [`WrapTable::row`], `None` a cell with nothing in it: empty in the table and, folded,
    /// left out with its column's title (a title over nothing read as a cell lost).
    pub fn row_of(mut self, name: impl Into<SharedString>, cells: Vec<Option<Element>>) -> Self {
        self.rows.push((name.into(), cells));
        self
    }
}

impl IntoElement for WrapTable {
    fn into_element(self) -> Element {
        let widths = self.widths();
        let name = self.name.clone();
        // (Its well and frame as the list's; its rows on a grid of their own.)
        let well = canvas(move |g, b| {
            let p = theme::palette();
            crate::review::own_grid(g, b);
            style::fill_rect(g, style::inset(g, b, 2.0), style::c(p.list_background));
            style::sunken(g, b, &p, false);
            g.agent(agent::Node { role: "Table", name: Some(name.clone()), bounds: b, enabled: true, ..Default::default() });
        })
        .paint_key(style::key(&self.name))
        .absolute()
        .inset_0();
        let mut body = div().flex().flex_col().w_full();
        match &widths {
            Some(widths) => {
                body = body.child(header(&self.columns, widths));
                for (at, (row_name, cells)) in self.rows.into_iter().enumerate() {
                    let mut row = div().relative().flex().flex_row().items_start().w_full().child(row_mark(row_name, at > 0));
                    let mut cells = cells.into_iter();
                    for (column, w) in self.columns.iter().zip(widths) {
                        let mut cell = div().w(px(*w)).flex_shrink_0().min_w_0().px(px(m::CELL_INSET)).py(px(ROW_PAD)).flex().flex_col();
                        if column.end {
                            cell = cell.items_end();
                        }
                        row = row.child(cell.children(cells.next().flatten()));
                    }
                    body = body.child(row);
                }
            }
            None => {
                for (at, (row_name, cells)) in self.rows.into_iter().enumerate() {
                    let mut row = div().relative().flex().flex_col().gap(px(m::TIGHT)).w_full().px(px(m::CELL_INSET)).py(px(ROW_PAD)).child(row_mark(row_name, at > 0));
                    for (column, cell) in self.columns.iter().zip(cells).filter_map(|(column, cell)| Some((column, cell?))) {
                        let mut pair = div().flex().flex_col().w_full();
                        if !column.title.is_empty() {
                            pair = pair.child(StringView::new(column.title.clone()).small(true).dim(true).cut(true).height(m::LABEL_ROW));
                        }
                        row = row.child(pair.child(cell));
                    }
                    body = body.child(row);
                }
            }
        }
        div().relative().w(px(self.width)).p(px(EDGE)).child(well).child(body).into_element()
    }
}

/// The titles over its columns, as the list's header draws them (with nothing to sort or
/// drag), each to agents a column's header.
fn header(columns: &[WrapColumn], widths: &[f32]) -> Element {
    let titles: Vec<(SharedString, bool)> = columns.iter().map(|c| (c.title.clone(), c.end)).collect();
    let widths = widths.to_vec();
    let key = style::key((&titles, widths.iter().map(|w| w.to_bits()).collect::<Vec<_>>()));
    canvas(move |g, b| {
        let p = theme::palette();
        let bg = p.panel_background;
        style::vgradient(g, b, style::tint(bg, 0.8), style::shade(&p, bg, 1.04));
        style::hline_above(g, b.left(), b.right(), b.bottom(), style::shade(&p, bg, 1.45));
        let last = widths.len().saturating_sub(1);
        let mut x = b.left();
        for (at, ((title, end), w)) in titles.iter().zip(&widths).enumerate() {
            let x1 = if at == last { b.right() } else { x + px(*w) };
            let r = Bounds::from_corners(point(x, b.top()), point(x1, b.bottom() - px(1.0)));
            // (Light leading edge, dark trailing edge, as the list's titles.)
            style::vline(g, r.left(), r.top(), r.bottom(), style::c(p.shine));
            if at != last {
                style::vline_left_of(g, r.right(), r.top() + px(2.0), r.bottom() - px(2.0), style::shade(&p, bg, 1.3));
            }
            let inset = px(m::CELL_INSET);
            let (tx, align) = if *end { (r.right() - inset, style::Align::Right) } else { (r.left() + inset, style::Align::Left) };
            style::label_fit(g, tx, r.center().y, align, title.clone(), style::PLAIN_SIZE, style::ui_font(FontWeight::NORMAL), style::c(p.panel_text), r.size.width - inset * 2.0);
            g.agent(agent::Node { role: "ColumnHeader", name: Some(title.clone()), bounds: r, enabled: true, ..Default::default() });
            x = x1;
        }
    })
    .paint_key(key)
    .w_full()
    .h(px(HEADER_HEIGHT))
    .flex_shrink_0()
}

/// Behind a row: a hairline over it where a row is above (`line`), and the row to agents.
fn row_mark(name: SharedString, line: bool) -> Element {
    let key = style::key((&name, line));
    canvas(move |g, b: Bounds<Pixels>| {
        if line {
            let p = theme::palette();
            style::hline(g, b.left(), b.right(), b.top(), style::shade(&p, p.list_background, 1.12));
        }
        g.agent(agent::Node { role: "Row", name: Some(name.clone()), bounds: b, enabled: true, ..Default::default() });
    })
    .paint_key(key)
    .absolute()
    .inset_0()
}
