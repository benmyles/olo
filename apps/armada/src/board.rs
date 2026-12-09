//! Status (the Status Board until ARMADA-HOST-8 B): what a tree is doing, four ways (Ben,
//! 2026-12-04: "we should support list view, board view (aka kanban), and factory view";
//! the app was Agent Factory then, and the third is the fleet at sea, `fleet.rs`; the
//! fourth, its jobs, is ARMADA-HOST-8 B's, `jobs_view.rs`).
//!
//! - **List**: every entry of the board in one table, in the sections' own order (what
//!   waits on the person first, then what is blocked, what is being done, what is next).
//! - **Board**: a column a section. An entry is moved by dragging it to another column,
//!   or from its menu.
//! - **Fleet**: the agents, terminals and screens as ships, and what passes between them.
//! - **Jobs**: the project's jobs, one of them and its output, and the host's slots and
//!   locks.
//!
//! Everything here is the kit's own: tables in sunken wells, headings on the panel. (It
//! was white rounded cards with pills in them. Ben: "what even are these white cards?")

use olo_kit::{
    MouseMoveEvent, MouseUpEvent, Point,
    widgets::{Segment, SegmentedControl, segmented_width},
};

use super::*;

/// The tab's views, in the order the saved state keeps them by.
const VIEWS: [&str; 4] = ["List", "Board", "Fleet", "Jobs"];

/// The board's sections in the order they are always shown: what waits on the person,
/// what is blocked, what is being done, what comes next.
pub(crate) const SECTIONS: [BoardSection; 4] = [BoardSection::DecisionsForOwner, BoardSection::BlockedOn, BoardSection::Doing, BoardSection::Next];

/// A section's name where there is little room (a column's heading, a table's cell).
fn short_label(section: BoardSection) -> &'static str {
    match section {
        BoardSection::DecisionsForOwner => "Decisions",
        BoardSection::BlockedOn => "Blocked",
        BoardSection::Doing => "Doing",
        BoardSection::Next => "Next",
    }
}

/// Between the parts of the board's line in the tab's head.
const BOARD_LINE_GAP: f32 = 4.0;
/// The amber mark before what waits on the person ([`status_mark_el`]).
const BOARD_MARK: f32 = 8.0;

/// A part of the board's line in the tab's head.
enum BoardLineWord {
    /// Small and dim: how many items, how many blocked.
    Quiet(String),
    /// What waits on the person: the amber mark, then its words in ink.
    Waits(String),
}

/// The board's line of the parts given, each parted from the next by a dot.
fn board_line_words(items: Option<String>, waits: Option<String>, stuck: Option<String>) -> Vec<BoardLineWord> {
    let mut words = Vec::new();
    let after_waits = waits.is_some();
    if let Some(items) = items {
        words.push(BoardLineWord::Quiet(if after_waits || stuck.is_some() { format!("{items} ·") } else { items }));
    }
    if let Some(waits) = waits {
        words.push(BoardLineWord::Waits(waits));
    }
    if let Some(stuck) = stuck {
        words.push(BoardLineWord::Quiet(if after_waits { format!("· {stuck}") } else { stuck }));
    }
    words
}

/// How wide the board's line of `words` is drawn.
fn board_line_width(words: &[BoardLineWord]) -> f32 {
    let text = |t: &str| f32::from(style::text_width(t.to_owned(), style::SMALL_SIZE, style::ui_font(FontWeight::NORMAL))).ceil();
    // (Each child of the line and the gaps between them: what waits is two, the mark and its words.)
    let children: Vec<f32> = words
        .iter()
        .flat_map(|word| match word {
            BoardLineWord::Quiet(t) => vec![text(t)],
            BoardLineWord::Waits(t) => vec![BOARD_MARK, text(t)],
        })
        .collect();
    children.iter().sum::<f32>() + BOARD_LINE_GAP * children.len().saturating_sub(1) as f32
}

/// Which of the four the tab shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BoardView {
    #[default]
    List,
    Board,
    Fleet,
    /// The project's jobs, and one of them ([`crate::jobs_view`]).
    Jobs,
}

impl BoardView {
    pub fn index(self) -> usize {
        self as usize
    }

    pub fn from_index(i: usize) -> BoardView {
        [BoardView::List, BoardView::Board, BoardView::Fleet, BoardView::Jobs].get(i).copied().unwrap_or_default()
    }
}

/// What the tab keeps between two drawings of it.
pub struct BoardPane {
    pub view: BoardView,
    /// The list view's table of every entry.
    list: ListModel,
    /// The board view's columns, as [`SECTIONS`] has them.
    columns: [ListModel; 4],
    /// The entry being dragged to another column (its id), and where the pointer is.
    drag: Option<(String, Point<Pixels>)>,
    /// The fleet view's own ([`crate::fleet`]).
    pub fleet: crate::fleet::Fleet,
}

impl BoardPane {
    /// The tab's main control, where it has one: the List view's table.
    pub(crate) fn main_list(&self) -> Option<&ListModel> {
        (self.view == BoardView::List).then_some(&self.list)
    }
}

impl Default for BoardPane {
    fn default() -> Self {
        BoardPane {
            view: BoardView::default(),
            list: ListModel::new(false),
            columns: std::array::from_fn(|_| ListModel::new(false)),
            drag: None,
            fleet: Default::default(),
        }
    }
}

#[derive(Clone)]
pub enum BoardMsg {
    View(usize),
    /// The list view's selection changed.
    Selected,
    /// A column's selection changed (the board view).
    SelectedIn(usize),
    /// An entry's menu, at the pointer: a row of the list view (`None`) or of a column.
    Context(Option<usize>, usize, Point<Pixels>),
    /// The selected entry to another section.
    MoveTo(BoardSection),
    /// A row of a column is being dragged.
    Drag(usize, usize),
    DragMoved(Point<Pixels>),
    Dropped(Point<Pixels>),
    Fleet(crate::fleet::FleetMsg),
}

impl ArmadaApp {
    /// The board's entries as the list view has them: by section, the latest first in each.
    fn board_rows(&self) -> Vec<&BoardEntry> {
        let mut rows: Vec<&BoardEntry> = self.board.iter().collect();
        rows.sort_by_key(|e| (SECTIONS.iter().position(|s| *s == e.section).unwrap_or(SECTIONS.len()), std::cmp::Reverse(e.updated_at)));
        rows
    }

    /// A section's entries as its column has them.
    fn board_column(&self, section: BoardSection) -> Vec<&BoardEntry> {
        let mut rows: Vec<&BoardEntry> = self.board.iter().filter(|e| e.section == section).collect();
        rows.sort_by_key(|e| std::cmp::Reverse(e.updated_at));
        rows
    }

    fn selected_board_item(&self) -> Option<&BoardEntry> {
        let id = self.selected_board_entry.as_deref()?;
        self.board.iter().find(|e| e.id == id)
    }

    /// The tables' selections are made to say what is selected (one entry, by its id).
    fn sync_board_selection(&self) {
        let selected = self.selected_board_entry.as_deref();
        let at = |rows: &[&BoardEntry]| selected.and_then(|id| rows.iter().position(|e| e.id == id));
        let set = |model: &ListModel, row: Option<usize>| {
            let mut state = model.state_mut();
            if state.single() != row || state.selected.len() > 1 {
                match row {
                    Some(row) => state.select(row),
                    None => {
                        state.selected.clear();
                        state.anchor = None;
                        state.cursor = None;
                    }
                }
            }
        };
        set(&self.board_pane.list, at(&self.board_rows()));
        for (i, section) in SECTIONS.iter().enumerate() {
            set(&self.board_pane.columns[i], at(&self.board_column(*section)));
        }
    }

    pub(crate) fn board_message(&mut self, msg: BoardMsg, cx: &mut Cx<Self>) {
        match msg {
            BoardMsg::View(i) => {
                self.board_pane.view = BoardView::from_index(i);
                self.board_pane.drag = None;
                cx.invalidate();
            }
            BoardMsg::Selected => {
                let row = self.board_pane.list.state().single();
                self.selected_board_entry = row.and_then(|r| self.board_rows().get(r).map(|e| e.id.clone()));
                cx.invalidate();
            }
            BoardMsg::SelectedIn(col) => {
                let row = self.board_pane.columns[col].state().single();
                if let Some(id) = row.and_then(|r| self.board_column(SECTIONS[col]).get(r).map(|e| e.id.clone())) {
                    self.selected_board_entry = Some(id);
                }
                cx.invalidate();
            }
            BoardMsg::Context(col, row, at) => {
                let entry = match col {
                    Some(col) => self.board_column(SECTIONS[col]).get(row).map(|e| (e.id.clone(), e.section)),
                    None => self.board_rows().get(row).map(|e| (e.id.clone(), e.section)),
                };
                let Some((id, section)) = entry else { return };
                self.selected_board_entry = Some(id);
                let mut menu = Menu::new("Entry");
                for to in SECTIONS.iter().filter(|s| **s != section) {
                    menu = menu.item(format!("Move to {}", short_label(*to)), format!("move:{}", to.as_str()));
                }
                menu = menu.separator().item("Complete Item", "resolve");
                let view = cx.view_ref();
                olo_kit::menu::context_menu(cx, menu, at, move |command, wcx| match command.strip_prefix("move:").and_then(BoardSection::parse) {
                    Some(to) => view.send(wcx, Msg::Board(BoardMsg::MoveTo(to))),
                    None if command == "resolve" => view.send(wcx, Msg::CompleteSelectedBoardEntry),
                    None => {}
                });
                cx.invalidate();
            }
            BoardMsg::MoveTo(section) => {
                let Some(entry) = self.selected_board_item().filter(|e| e.section != section).cloned() else { return };
                let Some(tree_id) = self.active_tree.clone() else { return };
                self.run_daemon_action(Request::BoardMove { tree_id, entry_id: entry.id, section, owner: None }, "", cx);
            }
            BoardMsg::Drag(col, row) => {
                if let Some(id) = self.board_column(SECTIONS[col]).get(row).map(|e| e.id.clone()) {
                    self.selected_board_entry = Some(id.clone());
                    self.board_pane.drag = Some((id, cx.mouse_position()));
                    cx.invalidate();
                }
            }
            BoardMsg::DragMoved(at) => {
                if let Some((_, was)) = &mut self.board_pane.drag {
                    *was = at;
                    cx.invalidate();
                }
            }
            BoardMsg::Dropped(at) => {
                let Some((id, _)) = self.board_pane.drag.take() else { return };
                for model in &self.board_pane.columns {
                    model.mark_drop(None);
                }
                let over = (0..SECTIONS.len()).find(|col| self.board_pane.columns[*col].row_under(at).is_some());
                if let Some(section) = over.map(|col| SECTIONS[col])
                    && self.board.iter().any(|e| e.id == id && e.section != section)
                    && let Some(tree_id) = self.active_tree.clone()
                {
                    self.run_daemon_action(Request::BoardMove { tree_id, entry_id: id, section, owner: None }, "", cx);
                }
                cx.invalidate();
            }
            BoardMsg::Fleet(msg) => self.fleet_message(msg, cx),
        }
    }

    pub(crate) fn build_board_tab(&mut self, cx: &mut Cx<Self>, avail_w: f32, avail_h: f32) -> Element {
        self.sync_board_selection();
        let view = self.board_pane.view;
        let blocked = self.board.iter().filter(|e| e.section == BoardSection::BlockedOn).count();
        let waiting = self.board.iter().filter(|e| e.section == BoardSection::DecisionsForOwner).count();

        // The tab's head: which view, and the board in a line.
        // (In a tile a third of the screen high the foot's controls are in the head, after
        // the views: a row more for what the board holds. The board in a line gives way to
        // them: each table's heading has its count.)
        let one_row = avail_h < 200.0 && avail_w >= 700.0 && matches!(view, BoardView::List | BoardView::Board);
        let mut head = div().flex().flex_row().items_center().gap(px(m::SPACING)).w_full().flex_shrink_0();
        if self.back_in_page() {
            head = head.child(ArrowButton::back("Show Agents").on_click(cx.msg(Msg::ShowSidebar)));
        }
        head = head.child(SegmentedControl::new("board-view", VIEWS, view.index()).on_choose(cx.msg_with(|i: &usize| Msg::Board(BoardMsg::View(*i)))));
        if one_row {
            head = head.child(div().w(px(m::SPACING)).flex_shrink_0()).child(div().flex_1().min_w_0().child(self.build_board_footer(cx, avail_w - 230.0)));
        } else {
            head = head.child(div().flex_1().min_w_0());
            // (The board in a line, in the room the views leave, the gaps either side of
            // the room between them too: a part that doesn't fit gives way whole, never a
            // word cut. The count of items goes first (the Items heading says it again),
            // then what is blocked; what waits on the person stays to the last. Shown
            // whatever the width, "· 1 blocked" ran past the window's edge in a vertical
            // third. Folded, a page is told its own width: no panel's insets in it.)
            let insets = if self.tabs_folded { 0.0 } else { PAGE_INSETS };
            let room = avail_w - insets - segmented_width(&VIEWS.map(Segment::new)) - 2.0 * m::SPACING - if self.back_in_page() { m::CONTROL_HEIGHT + m::SPACING } else { 0.0 };
            let items = olo_kit::words::count(self.board.len() as u64, "1 item", "{n} items");
            let waits = (waiting > 0).then(|| olo_kit::words::count(waiting as u64, "1 decision for you", "{n} decisions for you"));
            let stuck = (blocked > 0).then(|| olo_kit::words::count(blocked as u64, "1 blocked", "{n} blocked"));
            let mut tries = vec![(Some(items), waits.clone(), stuck.clone())];
            if waits.is_some() || stuck.is_some() {
                tries.push((None, waits.clone(), stuck.clone()));
            }
            if waits.is_some() && stuck.is_some() {
                tries.push((None, waits, None));
            }
            let fits = tries.into_iter().map(|(items, waits, stuck)| board_line_words(items, waits, stuck)).find(|words| board_line_width(words) <= room);
            if let Some(words) = fits {
                // (What waits on the person, in ink and with the amber mark: the most
                // important words in the tab were small grey ones in its corner.)
                let quiet = |text: String| div().flex_shrink_0().child(StringView::new(text).small(true).beside(style::PLAIN_SIZE).dim(true).height(m::LABEL_ROW));
                let mut line = div().flex().flex_row().items_center().gap(px(BOARD_LINE_GAP)).flex_shrink_0();
                for word in words {
                    line = match word {
                        BoardLineWord::Quiet(text) => line.child(quiet(text)),
                        BoardLineWord::Waits(text) => line
                            .child(status_mark_el(StatusMark::Warning, theme::palette().panel_background))
                            .child(div().flex_shrink_0().child(StringView::new(text).small(true).beside(style::PLAIN_SIZE).height(m::LABEL_ROW))),
                    };
                }
                head = head.child(line);
            }
        }

        let body = match view {
            BoardView::List => self.build_board_list(cx, avail_w, avail_h),
            BoardView::Board => self.build_board_columns(cx, avail_w),
            BoardView::Fleet => self.build_fleet_view(cx, avail_w, avail_h),
            BoardView::Jobs => self.build_jobs_view(cx, avail_w, avail_h - m::CONTROL_HEIGHT - m::STACK),
        };
        if view != BoardView::Jobs {
            self.jobs_pane.let_go();
        }

        let mut page = div().relative().size_full().flex().flex_col().gap(px(m::STACK)).child(head).child(div().flex_1().min_h_0().w_full().child(body));
        if matches!(view, BoardView::List | BoardView::Board) && !one_row {
            page = page.child(self.build_board_footer(cx, avail_w));
        }
        if let Some(confirm) = self.build_confirm_alert_for_tab(MainTab::Board, cx) {
            page = page.child(confirm);
        }

        // While an entry is dragged: its words follow the pointer, the column under it is
        // outlined, and letting go there moves it.
        if let Some((id, at)) = self.board_pane.drag.clone() {
            let from = self.board.iter().find(|e| e.id == id).map(|e| e.section);
            for (col, model) in self.board_pane.columns.iter().enumerate() {
                let here = model.row_under(at).is_some() && from != Some(SECTIONS[col]);
                model.mark_drop(here.then_some(None));
            }
            let text: SharedString = self.board.iter().find(|e| e.id == id).map(|e| e.text.clone()).unwrap_or_default().into();
            let chip = canvas(move |g, _| {
                let p = theme::palette();
                let font = style::ui_font(FontWeight::NORMAL);
                let w = f32::from(style::text_width(text.clone(), style::PLAIN_SIZE, font.clone())).min(260.0) + 16.0;
                let r = style::snap(g, Bounds { origin: point(at.x + px(12.0), at.y + px(6.0)), size: size(px(w), px(m::LIST_ROW)) });
                g.paint_quad(fill(r, style::c(p.list_selected_background).opacity(0.92)));
                style::label_fit(g, r.left() + px(8.0), r.center().y, style::Align::Left, text.clone(), style::PLAIN_SIZE, font, style::c(p.list_selected_item_text), r.size.width - px(16.0));
            })
            .absolute()
            .left(px(0.0))
            .top(px(0.0))
            .size_full();
            page = page
                .child(chip)
                .on_drag_move(cx.listener(|this: &mut Self, e: &MouseMoveEvent, cx| this.message(Msg::Board(BoardMsg::DragMoved(e.position)), cx)))
                .on_window_mouse_up(cx.listener(|this: &mut Self, e: &MouseUpEvent, cx| this.message(Msg::Board(BoardMsg::Dropped(e.position)), cx)));
        }
        page.into_element()
    }

    /// The footer the list and the board share: an entry added, the selected one done with.
    fn build_board_footer(&mut self, cx: &mut Cx<Self>, avail_w: f32) -> Element {
        let has_text = !self.board_field.read(cx).text().trim().is_empty();
        let selected = self.selected_board_item().map(|e| e.section);
        let _ = avail_w;
        let sections: Vec<SharedString> = SECTIONS.iter().map(|s| SharedString::from(short_label(*s))).collect();
        let chosen = SECTIONS.iter().position(|s| *s == board_section(self.board_section_idx)).unwrap_or(2);
        let mut row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(m::TIGHT))
            .w_full()
            .flex_shrink_0()
            .child(MenuField::new("board-sec", sections, chosen).on_change(cx.msg_with(|i: &usize| Msg::SelectBoardSection(section_index(SECTIONS[(*i).min(3)])))))
            .child(div().flex_1().min_w(px(90.0)).child(TextControl::new(cx, &self.board_field)))
            .child(Button::new("Add Item").enabled(has_text && self.conn.is_some()).on_click(cx.msg(Msg::AddBoardEntry)));
        if avail_w >= 470.0 {
            row = row.child(Button::new("Complete Item").enabled(selected.is_some() && self.pending_confirm.is_none()).on_click(cx.msg(Msg::CompleteSelectedBoardEntry)));
        }
        if avail_w >= 640.0 {
            row = row
                .child(div().w(px(m::SPACING)).flex_shrink_0())
                .child(StringView::new(format!("Updated {}", self.last_updated)).small(true).beside(style::PLAIN_SIZE).dim(true).height(m::LABEL_ROW))
                .child(Button::new("Refresh").on_click(cx.listener(|this, _, cx| this.refresh_live(cx))));
        }
        row.into_element()
    }

    /// A heading over a table, with what there is of it at the right ("3 running"), set
    /// against the row's right edge in the room the title leaves: as wide as its words in
    /// whole points and put there, it ended past the page's edge at 1.5×, by half a device
    /// pixel less what the rounding up had spare ("0 accounts", 2026-12-09). Cut, its whole
    /// in a tip, where that room is short. (Its title as given: a literal is said in the
    /// person's language, as a copy of it wasn't.)
    pub(crate) fn table_heading(title: impl Into<SharedString>, count: String) -> Element {
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(m::SPACING))
            .w_full()
            .flex_shrink_0()
            .child(StringView::new(title).bold(true).height(m::LABEL_ROW))
            .child(div().flex_1().min_w_0().child(StringView::new(count).small(true).beside(style::PLAIN_SIZE).dim(true).cut(true).right(true).height(m::LABEL_ROW)))
            .into_element()
    }

    /// The list view: the board in one table, filling the view. (The project's jobs, and
    /// the host's slots and locks, are the Jobs view's.)
    fn build_board_list(&mut self, cx: &mut Cx<Self>, avail_w: f32, avail_h: f32) -> Element {
        // The board.
        let table_w = avail_w - 16.0 - 4.0 - olo_kit::widgets::SCROLL_BAR;
        let wide = table_w >= 460.0;
        let cols = if wide {
            vec![Column::new("Item", (table_w - 268.0).max(122.0)), Column::new("Section", 96.0), Column::new("Owner", 84.0), Column::new("Updated", 88.0).right()]
        } else if table_w >= 300.0 {
            vec![Column::new("Item", (table_w - 180.0).max(120.0)), Column::new("Section", 90.0), Column::new("Owner", 90.0)]
        } else {
            vec![Column::new("Item", (table_w - 84.0).max(100.0)), Column::new("Section", 84.0)]
        };
        let n_cols = cols.len();
        let rows = self.board.len();
        let table = ColumnListView::new(cx, "board-list", &self.board_pane.list, cols, rows, move |this: &Self, cell: &mut Cell, g: &mut Painter| {
            let rows = this.board_rows();
            let Some(entry) = rows.get(cell.row) else { return };
            let p = theme::palette();
            let row_bg = if cell.selected { p.list_selected_background } else { p.document_background };
            let quiet = if cell.selected { cell.text_color } else { style::secondary_text(&p) };
            match cell.column {
                0 => cell.text(g, entry.text.clone()),
                1 => paint_section(cell, g, entry.section, row_bg, &p, false),
                2 if n_cols >= 3 => cell.text_with(g, entry.owner.clone().unwrap_or_else(|| "—".into()), style::ui_font(FontWeight::NORMAL), quiet),
                _ => cell.text_with(g, said_when(entry.updated_at), style::ui_font(FontWeight::NORMAL), quiet),
            }
        })
        .type_select(|this: &Self, row| this.board_rows().get(row).map(|e| SharedString::from(e.text.clone())).unwrap_or_default())
        .on_select(cx.msg(Msg::Board(BoardMsg::Selected)))
        .on_context(cx.msg_with(|(row, at): &(usize, Point<Pixels>)| Msg::Board(BoardMsg::Context(None, *row, *at))));

        let board: Element = if rows == 0 {
            armada_empty_well_for("armada-board", "Nothing on the Board", "Agents put what they are doing, what is next and what they wait on here, and so can you: type an item below.", avail_h)
        } else {
            table.into_element()
        };
        let board_col = div()
            .flex()
            .flex_col()
            .gap(px(m::TIGHT))
            .h_full()
            .min_w_0()
            // ("Items": named "Board", it stood beside a view called Board.)
            .child(Self::table_heading("Items", olo_kit::words::count(rows as u64, "1 item", "{n} items")))
            .child(div().flex_1().min_h_0().w_full().child(board));
        board_col.w_full().into_element()
    }

    /// The board view: a column a section, side by side (two rows of two where the tab is
    /// narrow), each a list of its entries: what it is, and under it whose and since when.
    fn build_board_columns(&mut self, cx: &mut Cx<Self>, avail_w: f32) -> Element {
        let inner_w = avail_w - 16.0;
        let across = if inner_w >= 620.0 {
            4
        } else if inner_w >= 300.0 {
            2
        } else {
            1
        };
        // (The window's gutter between columns, however many: 12 points between four
        // read as a tighter rhythm than every other pair of columns in the window.)
        let gap = GUTTER;
        let col_w = ((inner_w - gap * (across as f32 - 1.0)) / across as f32).floor();
        // (A card: two lines of what it is, one of whose it is, and room around them.)
        let row_h = 58.0;
        let dragging = self.board_pane.drag.is_some();

        let mut columns: Vec<Element> = Vec::with_capacity(4);
        for (col, section) in SECTIONS.iter().copied().enumerate() {
            let rows = self.board_column(section).len();
            let cols = vec![Column::new(short_label(section), col_w - 4.0 - olo_kit::widgets::SCROLL_BAR)];
            let list = ColumnListView::new(cx, format!("board-col-{}", section.as_str()), &self.board_pane.columns[col], cols, rows, move |this: &Self, cell: &mut Cell, g: &mut Painter| {
                let rows = this.board_column(section);
                let Some(entry) = rows.get(cell.row) else { return };
                let p = theme::palette();
                let quiet = if cell.selected { cell.text_color } else { style::secondary_text(&p) };
                let left = cell.bounds.left() + px(m::CELL_INSET);
                let width = cell.bounds.size.width - px(2.0 * m::CELL_INSET);
                // A card: what it is on two lines where one cuts it, then whose it is and
                // since when; a hair's line under it, where another card follows.
                let font = style::ui_font(FontWeight::NORMAL);
                let (first, second) = crate::fleet::two_lines(&entry.text, f32::from(width), style::PLAIN_SIZE, &font);
                let top = cell.bounds.top() + px(4.0);
                style::label_fit(g, left, top + px(8.0), style::Align::Left, first, style::PLAIN_SIZE, font.clone(), cell.text_color, width);
                let mut next = top + px(8.0 + 16.0);
                if let Some(second) = second {
                    style::label_fit(g, left, next, style::Align::Left, second, style::PLAIN_SIZE, font.clone(), cell.text_color, width);
                    next += px(16.0);
                }
                // (Whose it is, then who changed it last where a person did, by their mark and
                // name, and since when: "b-api · ⓢ Sam · 14:02". The mark's tip says how the
                // host knew them. Short of room, the time goes first, then the mark (the name
                // said in words): whole parts, never a name cut while the time is shown. Read
                // whole, however narrow.)
                let when = said_when(entry.updated_at);
                let y = next - px(1.0);
                let someone = entry.updated_by_person.filter(|p| *p).map(|_| this.people.named(&entry.updated_by, entry.updated_by_known));
                let said = |t: &str| f32::from(style::text_width(t.to_owned(), style::SMALL_SIZE, font.clone()));
                let parts = |parts: &[&str]| parts.iter().filter(|p| !p.is_empty()).copied().collect::<Vec<&str>>().join(" · ");
                let owner = entry.owner.as_deref().unwrap_or_default();
                let name = someone.as_ref().map(|s| s.name.to_string()).unwrap_or_default();
                let under = parts(&[owner, &name, &when]);
                let mark = olo_kit::person::MARK_ROW;
                let whose = (!owner.is_empty()).then(|| format!("{owner} ·"));
                let beside = someone.as_ref().and_then(|_| {
                    let room = f32::from(width) - whose.as_deref().map_or(0.0, |w| said(w) + m::TIGHT) - mark - m::TIGHT;
                    let full = parts(&[&name, &when]);
                    if said(&full) <= room { Some(full) } else { (said(&name) <= room).then(|| name.clone()) }
                });
                match (&someone, beside) {
                    (Some(someone), Some(beside)) => {
                        let mut x = left;
                        if let Some(whose) = whose {
                            x = style::label(g, x, y, style::Align::Left, whose, style::SMALL_SIZE, font.clone(), quiet).right() + px(m::TIGHT);
                        }
                        let ground = if cell.selected { p.list_selected_background } else { p.document_background };
                        olo_kit::person::mark(g, point(x + px(mark / 2.0), y), mark, someone, ground);
                        let at = x + px(mark + m::TIGHT);
                        style::label_fit(g, at, y, style::Align::Left, beside, style::SMALL_SIZE, font, quiet, (left + width - at).max(px(0.0)));
                    }
                    _ => {
                        let short = parts(&[owner, &name]);
                        let line = if someone.is_none() || said(&under) <= f32::from(width) { under.clone() } else { short };
                        style::label_fit(g, left, y, style::Align::Left, line, style::SMALL_SIZE, font, quiet, width);
                    }
                }
                if cell.row + 1 < rows.len() && !cell.selected {
                    let hair = style::c(olo_theme::mix(p.document_text, p.document_background, 0.88));
                    style::hline(g, cell.bounds.left() + px(m::CELL_INSET), cell.bounds.right() - px(m::CELL_INSET), cell.bounds.bottom() - px(1.0), hair);
                }
                cell.say(format!("{} ({under})", entry.text));
            })
            .no_header()
            .row_height(row_h)
            .empty_text(if dragging { "Drop here" } else { "Nothing here" })
            .type_select(move |this: &Self, row| this.board_column(section).get(row).map(|e| SharedString::from(e.text.clone())).unwrap_or_default())
            .on_select(cx.msg(Msg::Board(BoardMsg::SelectedIn(col))))
            .on_drag(cx.msg_with(move |row: &usize| Msg::Board(BoardMsg::Drag(col, *row))))
            .on_context(cx.msg_with(move |(row, at): &(usize, Point<Pixels>)| Msg::Board(BoardMsg::Context(Some(col), *row, *at))));

            // (A heading in one style for all four: what waits on the person and what is
            // blocked are told by a mark beside the name, where there is anything in them.)
            let mark = match section {
                BoardSection::DecisionsForOwner | BoardSection::BlockedOn if rows > 0 => Some(StatusMark::Warning),
                _ => None,
            };
            let mut title = div().flex().flex_row().items_center().gap(px(m::TIGHT)).min_w_0();
            if let Some(mark) = mark {
                title = title.child(status_mark_el(mark, theme::palette().panel_background));
            }
            title = title.child(StringView::new(short_label(section)).bold(true).height(m::LABEL_ROW));
            let heading = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(m::TIGHT))
                .w_full()
                .flex_shrink_0()
                .child(title)
                .child(div().flex_1().min_w_0())
                .child(StringView::new(rows.to_string()).small(true).beside(style::PLAIN_SIZE).dim(true).height(m::LABEL_ROW));
            columns.push(div().flex().flex_col().gap(px(m::TIGHT)).w(px(col_w)).flex_shrink_0().h_full().min_h_0().child(heading).child(div().flex_1().min_h_0().w_full().child(list)).into_element());
        }

        match across {
            4 => div().flex().flex_row().gap(px(gap)).size_full().children(columns).into_element(),
            2 => {
                let mut columns = columns.into_iter();
                let mut rows = div().flex().flex_col().gap(px(m::SPACING)).size_full();
                for _ in 0..2 {
                    rows = rows.child(div().flex().flex_row().gap(px(gap)).w_full().flex_1().min_h_0().children(columns.by_ref().take(2)));
                }
                rows.into_element()
            }
            // (Too narrow for columns: the sections one under another, each as tall as the rest.)
            _ => div().flex().flex_col().gap(px(m::TIGHT)).size_full().children(columns.into_iter().map(|c| div().w_full().flex_1().min_h_0().child(c))).into_element(),
        }
    }
}

/// The neutral colour of a meter (what is held of a slot): slate, never a status colour.
pub(crate) fn meter_slate(p: &olo_theme::Palette) -> Rgba {
    if p.mode == ThemeMode::Dark { [0x8C, 0x9D, 0xB3, 0xFF] } else { [0x5E, 0x6E, 0x84, 0xFF] }
}

/// The section the footer's popup has chosen (kept as the daemon's own order of them).
fn board_section(index: usize) -> BoardSection {
    [BoardSection::Doing, BoardSection::Next, BoardSection::BlockedOn, BoardSection::DecisionsForOwner].get(index).copied().unwrap_or(BoardSection::Doing)
}

fn section_index(section: BoardSection) -> usize {
    [BoardSection::Doing, BoardSection::Next, BoardSection::BlockedOn, BoardSection::DecisionsForOwner].iter().position(|s| *s == section).unwrap_or(0)
}

/// A cell that says a state with its mark before it.
pub(crate) fn paint_marked(cell: &mut Cell, g: &mut Painter, mark: StatusMark, said: &str, p: &olo_theme::Palette) {
    let row_bg = if cell.selected { p.list_selected_background } else { p.document_background };
    let dot_x = cell.bounds.left() + px(m::CELL_INSET + 4.0);
    paint_status_mark(g, point(dot_x, cell.bounds.center().y), 7.5, mark, row_bg);
    let ink = match mark {
        StatusMark::Warning => warning_ink_on(row_bg, p),
        StatusMark::Error if !cell.selected => style::c(olo_theme::readable(p.failure, row_bg, 4.5)),
        StatusMark::Off if !cell.selected => style::secondary_text(p),
        _ => cell.text_color,
    };
    let left = dot_x + px(8.0);
    style::label_fit(
        g,
        left,
        cell.bounds.center().y,
        style::Align::Left,
        said.to_owned(),
        style::PLAIN_SIZE,
        style::ui_font(FontWeight::NORMAL),
        ink,
        (cell.bounds.right() - left - px(4.0)).max(px(0.0)),
    );
    cell.say(said.to_owned());
}

/// A section in a table's cell: its name, marked where it is one that waits on somebody.
fn paint_section(cell: &mut Cell, g: &mut Painter, section: BoardSection, row_bg: Rgba, p: &olo_theme::Palette, long: bool) {
    // (One name a section, in every view: "Decisions for Owner" on the board and
    // "Decisions" in the list were two names for one thing.)
    let _ = long;
    let said = short_label(section);
    match section {
        // (The amber mark, and the name in ordinary ink as the board's headings have
        // it: a section is a place, not a warning's words.)
        BoardSection::DecisionsForOwner | BoardSection::BlockedOn => {
            let dot_x = cell.bounds.left() + px(m::CELL_INSET + 4.0);
            paint_status_mark(g, point(dot_x, cell.bounds.center().y), 7.5, StatusMark::Warning, row_bg);
            let left = dot_x + px(8.0);
            style::label_fit(
                g,
                left,
                cell.bounds.center().y,
                style::Align::Left,
                said,
                style::PLAIN_SIZE,
                style::ui_font(FontWeight::NORMAL),
                cell.text_color,
                (cell.bounds.right() - left - px(4.0)).max(px(0.0)),
            );
            cell.say(said);
        }
        _ => {
            let quiet = if cell.selected { cell.text_color } else { style::secondary_text(p) };
            // (In line with the marked ones' words.)
            let left = cell.bounds.left() + px(m::CELL_INSET + 12.0);
            style::label_fit(
                g,
                left,
                cell.bounds.center().y,
                style::Align::Left,
                said,
                style::PLAIN_SIZE,
                style::ui_font(FontWeight::NORMAL),
                quiet,
                (cell.bounds.right() - left - px(4.0)).max(px(0.0)),
            );
            cell.say(said);
        }
    }
}

/// How long ago something was last changed, briefly, in the person's words (a job's
/// "started just now" read "gestartet just now" in German).
pub(crate) fn said_when(at_ms: i64) -> String {
    let ago = (olo_armada_proto::now_ms() - at_ms).max(0) / 1000;
    if ago < 60 {
        olo_kit::words::tr("just now").to_owned()
    } else if ago < 3600 {
        olo_kit::tr!("{} min ago", ago / 60)
    } else if ago < 86_400 {
        olo_kit::tr!("{} h ago", ago / 3600)
    } else {
        olo_kit::tr!("{} d ago", ago / 86_400)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The footer's popup is in the order the sections are shown, the daemon's request in
    /// its own: an item added under "Decisions for Owner" must not land in "Doing".
    #[test]
    fn the_footers_section_is_the_one_added_to() {
        for section in SECTIONS {
            assert_eq!(board_section(section_index(section)), section);
        }
    }
}
