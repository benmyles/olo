//! The tasks of the session in front, in a sidebar at the window's right
//! (View ▸ Show Tasks): what its agents plan and do ([`crate::tasks`]), for
//! the person to tick, change and add to, and to sign off what waits for
//! them.
//!
//! What a click, a key or an agent's change does to it is decided in
//! [`Model`], which draws nothing and is tested by itself. Every change
//! goes through `RexHub::change_board`, and none is made while the host is
//! away.

use std::collections::{HashMap, HashSet};

use olo_kit::{
    Bounds, Child, ClickEvent, Cx, Element, FocusHandle, FontWeight, Hsla, InteractiveElement as _, IntoElement, KeyDownEvent, Keystroke, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ParentElement as _, Pixels, Point, ScrollHandle, SharedString, Styled as _, TextPurpose, agent, canvas, div,
    menu::{self, Menu},
    metrics as m, px, style, theme,
    undo::{History, Purpose},
    widgets::{
        self, ArrowButton, Button, CheckBox, EmptyState, Front, Glyph, GlyphButton, LinkButton, ScrollView, Segment, SegmentedControl, SidePane, StringView, TextButton, TextControl, TextField,
        TextFieldEvent, Tone, WARNING_AMBER,
        marks::{self, Mark as Drawn},
        segmented_least, segmented_width,
    },
};
use olo_rex_link::agents::board::{Board, Change, Item, ItemId, ItemState, Mark, Review, Who};
use serde::{Deserialize, Serialize};

use crate::{
    hub::{HostConnState, HubState},
    tasks::Known,
    ui::{RexWindow, WinMsg, WinRole},
};

/// Its width at first, and at the least.
pub const TASKS_W: f32 = 280.0;
pub const TASKS_LEAST: f32 = 220.0;

/// A row's height.
const ROW: f32 = 24.0;
/// The room at its left before a task's latch, for the latch, and between
/// a box and its title.
const LEFT: f32 = 8.0;
const LATCH: f32 = 14.0;
/// Where a step's box stands: under its task's title.
const STEP: f32 = LEFT + LATCH + m::MARK_SIZE + m::TIGHT;
/// The edge a row that asks for the person is marked with.
const EDGE: f32 = 2.0;
/// The widest a claim's tab name may be.
const CLAIM_MOST: f32 = 80.0;
/// The lines of a note shown before More.
const NOTE_LINES: usize = 4;

/// How the board in front stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stands {
    /// It can be changed.
    Ready,
    /// The host's service hasn't said its boards yet.
    NotYet,
    /// The host is away: its last known board, to be read.
    Away,
    /// Its helper is older than the boards.
    TooOld,
    /// Nothing of Olo's answers there.
    NoHelper,
    /// It isn't reached over SSH, so it has no helper.
    NoSsh,
    /// The window shows no session.
    NoSession,
}

/// What the sidebar shows.
#[derive(Clone, Debug)]
pub struct Showing {
    pub host_key: String,
    /// The host as a sentence names it.
    pub host: String,
    pub session: String,
    /// The session's name, and its host's where that is another computer:
    /// what the Tasks window says it is of.
    pub named: String,
    pub stands: Stands,
    pub board: Option<Board>,
    /// What of it the host hasn't numbered yet: not to be changed till then.
    pub adding: Vec<ItemId>,
}

impl Showing {
    /// Of `session` on `host_key`, the window's in front.
    pub fn of(st: &HubState, host_key: &str, session: Option<&str>) -> Showing {
        let host = st.hosts.get(host_key);
        let mut showing = Showing {
            host_key: host_key.to_owned(),
            host: host.map(crate::tasks::host_said).unwrap_or_default(),
            session: session.unwrap_or_default().to_owned(),
            named: String::new(),
            stands: Stands::NoSession,
            board: None,
            adding: Vec::new(),
        };
        let (Some(h), Some(session)) = (host, session) else { return showing };
        let label = h.session_summaries.iter().find(|s| s.session_id == session).map(|s| s.label.clone()).unwrap_or_default();
        showing.named = if h.is_local || label.is_empty() { label } else { format!("{label} · {}", h.label) };
        let boards = st.boards.get(host_key);
        let (board, adding) = boards.map(|b| b.shown_with_added(session)).unwrap_or_default();
        (showing.board, showing.adding) = (board.filter(|b| !b.tasks.is_empty()), adding);
        let demo_away = crate::asks::demo_stage("OLO_REX_DEMO_TASKS").is_some_and(|s| s == "disconnected");
        showing.stands = if h.conn_state != HostConnState::Connected || demo_away {
            Stands::Away
        } else if !h.is_local && !crate::server::demo_mode() && !matches!(h.endpoint, Some(olo_rex_client::RexEndpoint::Ssh { .. })) {
            Stands::NoSsh
        } else {
            match boards.map(|b| b.known).unwrap_or_default() {
                Known::Boards => Stands::Ready,
                Known::NotYet => Stands::NotYet,
                Known::TooOld => Stands::TooOld,
                Known::NoHelper => Stands::NoHelper,
            }
        };
        showing
    }

    pub fn editable(&self) -> bool {
        self.stands == Stands::Ready
    }

    fn item(&self, id: ItemId) -> Option<&Item> {
        self.board.as_ref()?.item(id)
    }

    /// `id`'s own list, and what stands before it there.
    fn before(&self, id: ItemId) -> Option<ItemId> {
        let level = self.level(id);
        let at = level.iter().position(|i| i.id == id)?;
        at.checked_sub(1).map(|i| level[i].id)
    }

    fn level(&self, id: ItemId) -> &[Item] {
        let Some(board) = &self.board else { return &[] };
        match id.step {
            Some(_) => board.item(ItemId { task: id.task, step: None }).map_or(&[], |t| &t.steps),
            None => &board.tasks,
        }
    }
}

/// Whose tasks the list shows (the choice under the pane's header).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Whose {
    #[default]
    All,
    /// What waits for the person's answer.
    Mine,
    /// What an agent can get on with: all but what waits for the person
    /// or only they can tick. A supervised step is the agent's to do.
    Agents,
}

impl Whose {
    const EACH: [(Whose, &'static str); 3] = [(Whose::All, "All"), (Whose::Mine, "My Review"), (Whose::Agents, "Agents")];
}

/// What of the board the list shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Filter {
    pub whose: Whose,
    pub hide_done: bool,
}

impl Filter {
    /// Whether it shows `item`: a task for any of its steps.
    fn takes(self, item: &Item) -> bool {
        if !item.steps.is_empty() {
            return item.steps.iter().any(|s| self.takes(s));
        }
        let whose = match self.whose {
            Whose::All => true,
            Whose::Mine => item.review == Review::Asked,
            Whose::Agents => item.review != Review::Asked && item.mark != Mark::SignOff,
        };
        whose && !(self.hide_done && item.state_now() == ItemState::Done)
    }
}

/// Where a board is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// At the terminals' right.
    Beside,
    /// In their place, in a window too narrow for both.
    Alone,
    /// In the Tasks window, which is of nothing else.
    Window,
}

/// What the open field is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FieldFor {
    Title(ItemId),
    /// A new task, or a step under one.
    New(Option<ItemId>),
    /// What to say as a sign-off is sent back.
    Answer(ItemId),
}

/// The open field: whose board it is for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Open {
    pub host_key: String,
    pub session: String,
    pub what: FieldFor,
}

/// What Undo brings back: what was removed, each with what it stood after.
#[derive(Clone, Debug, PartialEq)]
pub struct Removed(Vec<(Item, Option<ItemId>)>);

/// A row pressed, and once it's a drag, where the pointer is down the list.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Drag {
    id: ItemId,
    from: Point<Pixels>,
    /// What it would come after, and where the line for it goes.
    to: Option<(Option<ItemId>, f32)>,
}

/// The row the keyboard is on, and how far down the list it was: once it
/// has gone (deleted, or finished with Hide Done on), the row now there.
#[derive(Clone, Debug, PartialEq, Eq)]
struct At {
    session: String,
    id: ItemId,
    row: usize,
}

/// What a key pressed in the list does.
#[derive(Clone, Debug, PartialEq)]
enum Key {
    /// It isn't the list's.
    Other,
    /// It is, and does nothing now.
    Taken,
    /// Another row is chosen: this far down.
    Moved(usize),
    /// The menu of the row this far down.
    Menu(usize, ItemId),
    Do(TasksMsg),
}

/// How a typed field ended.
#[derive(Clone, Debug, PartialEq)]
pub enum Entered {
    /// Closed, with the change to make where there is one.
    Closed(Option<Change>),
    /// Left open, with what is wrong.
    Kept(String),
}

/// What the sidebar of one window has open, folded and done.
#[derive(Debug, Default)]
pub struct Model {
    pub open: Option<Open>,
    pub filter: Filter,
    /// Tasks the person opened or closed themselves, by session. The
    /// others are open until they are finished.
    folds: HashMap<(String, u32), bool>,
    /// Notes shown whole.
    whole: HashSet<(String, ItemId)>,
    drag: Option<Drag>,
    at: Option<At>,
    history: HashMap<(String, String), History<Removed>>,
}

impl Model {
    /// Whether the steps of `task` are put away: never with a field open
    /// among them, though an agent finishes the task meanwhile.
    pub fn folded(&self, session: &str, task: &Item) -> bool {
        !self.field_under(session, task.id) && self.folds.get(&(session.to_owned(), task.id.task)).copied().unwrap_or(task.state_now() == ItemState::Done)
    }

    /// Whether the open field is one among `task`'s steps.
    fn field_under(&self, session: &str, task: ItemId) -> bool {
        self.open.as_ref().filter(|o| o.session == session).is_some_and(|o| match o.what {
            FieldFor::New(under) => under == Some(task),
            FieldFor::Title(id) | FieldFor::Answer(id) => id.step.is_some() && id.task == task.task,
        })
    }

    /// Whether the list shows `item`: what a field is open on stays in
    /// sight, whatever the filter.
    fn shows(&self, session: &str, item: &Item) -> bool {
        let open = self.open.as_ref().filter(|o| o.session == session).map(|o| o.what);
        let typed_in = match open {
            Some(FieldFor::Title(id) | FieldFor::Answer(id)) => id == item.id,
            _ => false,
        };
        self.filter.takes(item) || typed_in || item.id.step.is_none() && self.field_under(session, item.id)
    }

    fn fold(&mut self, session: &str, task: &Item) {
        self.fold_to(!self.folded(session, task), session, task);
    }

    fn fold_to(&mut self, to: bool, session: &str, task: &Item) {
        let key = (session.to_owned(), task.id.task);
        // (As it would be by itself: no longer theirs to say.)
        if to == (task.state_now() == ItemState::Done) {
            self.folds.remove(&key)
        } else {
            self.folds.insert(key, to)
        };
    }

    /// Whether a task is folded over a step that waits for the person: its
    /// own row says so then.
    fn waits_within(&self, session: &str, task: &Item) -> bool {
        task.steps.iter().any(|s| s.review == Review::Asked) && self.folded(session, task)
    }

    /// The tasks the list shows that have steps to fold.
    fn foldable<'a>(&'a self, showing: &'a Showing) -> impl Iterator<Item = &'a Item> {
        showing.board.iter().flat_map(|b| &b.tasks).filter(|t| !t.steps.is_empty() && self.shows(&showing.session, t))
    }

    /// Whether there is a task to fold (Collapse All), and one to open.
    fn folds_left(&self, showing: &Showing) -> (bool, bool) {
        let folded = |t: &Item| self.folded(&showing.session, t);
        (self.foldable(showing).any(|t| !folded(t)), self.foldable(showing).any(folded))
    }

    /// Collapse All (`to`) or Expand All, of the tasks the list shows.
    fn fold_all(&mut self, to: bool, showing: &Showing) {
        let tasks: Vec<Item> = self.foldable(showing).cloned().collect();
        for task in &tasks {
            self.fold_to(to, &showing.session, task);
        }
    }

    /// Collapse All and Expand All, for the View menu, of what is `named`
    /// there (a workspace's menu says of what), where the list is `shown`.
    pub fn fold_items(&self, menu: Menu, showing: &Showing, named: [&'static str; 2], shown: bool) -> Menu {
        let (open, folded) = if shown { self.folds_left(showing) } else { (false, false) };
        menu.item(named[0], "app.collapse_tasks").enabled(open).item(named[1], "app.expand_tasks").enabled(folded)
    }

    /// The rows the list shows, from its top.
    fn rows(&self, showing: &Showing) -> Vec<ItemId> {
        let (Some(board), session) = (&showing.board, &showing.session) else { return Vec::new() };
        let mut rows = Vec::new();
        for task in board.tasks.iter().filter(|t| self.shows(session, t)) {
            rows.push(task.id);
            if !self.folded(session, task) {
                rows.extend(task.steps.iter().filter(|s| self.shows(session, s)).map(|s| s.id));
            }
        }
        rows
    }

    /// The row the keyboard is on among `rows`. For a step that was folded
    /// away it is its task, and for one that has gone the row now there.
    fn on(&self, rows: &[ItemId], showing: &Showing) -> Option<(usize, ItemId)> {
        let row = self.at.as_ref().filter(|at| at.session == showing.session).map_or(0, |at| {
            let row_of = |id| rows.iter().position(|r| *r == id);
            let folded = || row_of(ItemId { step: None, ..at.id }).filter(|_| showing.item(at.id).is_some());
            row_of(at.id).or_else(folded).unwrap_or(at.row).min(rows.len().saturating_sub(1))
        });
        rows.get(row).map(|id| (row, *id))
    }

    fn choose(&mut self, id: ItemId, showing: &Showing) {
        if let Some(row) = self.rows(showing).iter().position(|r| *r == id) {
            self.at = Some(At { session: showing.session.clone(), id, row });
        }
    }

    /// A key with the keyboard in the list, which shows `page` rows. The
    /// arrows are the kit's lists' own, and ← on a step goes to its task,
    /// as in BeOS's outline lists. One `held` down only moves: it never
    /// ticks or deletes row after row.
    fn key(&mut self, k: &Keystroke, held: bool, page: usize, showing: &Showing) -> Key {
        let rows = self.rows(showing);
        let Some((row, id)) = self.on(&rows, showing) else { return Key::Other };
        let mods = k.modifiers;
        if k.key == "menu" && !mods.modified() || k.key == "f10" && mods.shift && !(mods.control || mods.alt || mods.platform) {
            return Key::Menu(row, id);
        }
        if mods.modified() {
            return Key::Other;
        }
        let steps = |id: ItemId| id.step.is_none().then(|| showing.item(id)).flatten().filter(|t| !t.steps.is_empty());
        let to = match k.key.as_str() {
            "up" => row.saturating_sub(1),
            "down" => row + 1,
            "pageup" => row.saturating_sub(page),
            "pagedown" => row + page,
            "home" => 0,
            "end" => rows.len(),
            "left" => match steps(id) {
                Some(task) if !self.folded(&showing.session, task) => return Key::Do(TasksMsg::Fold(id)),
                _ => rows[..=row].iter().rposition(|r| *r == ItemId { step: None, ..id }).unwrap_or(row),
            },
            "right" => match steps(id) {
                Some(task) if self.folded(&showing.session, task) => return Key::Do(TasksMsg::Fold(id)),
                Some(_) if rows.get(row + 1).is_some_and(|r| r.step.is_some()) => row + 1,
                _ => row,
            },
            "space" | "enter" | "delete" if held => return Key::Taken,
            "space" => return Key::Do(TasksMsg::Tick(id)),
            "enter" => return Key::Do(TasksMsg::Begin(FieldFor::Title(id))),
            "delete" => return Key::Do(TasksMsg::Chose(id, "delete".into())),
            _ => return Key::Other,
        };
        let to = to.min(rows.len() - 1);
        self.at = Some(At { session: showing.session.clone(), id: rows[to], row: to });
        Key::Moved(to)
    }

    pub fn saved_folds(&self) -> Vec<(String, u32, bool)> {
        let mut folds: Vec<_> = self.folds.iter().map(|((s, t), f)| (s.clone(), *t, *f)).collect();
        folds.sort();
        folds
    }

    fn open_here(&self, showing: &Showing) -> Option<FieldFor> {
        self.open.as_ref().filter(|o| o.host_key == showing.host_key && o.session == showing.session).map(|o| o.what)
    }

    /// Opens a field for `what`: the text it starts with. None where it
    /// can't be had.
    pub fn begin(&mut self, what: FieldFor, showing: &Showing) -> Option<String> {
        if !showing.editable() {
            return None;
        }
        let text = match what {
            FieldFor::Title(id) => showing.item(id)?.title.clone(),
            FieldFor::New(Some(under)) => {
                let task = showing.item(under)?;
                if self.folded(&showing.session, task) {
                    self.fold(&showing.session, &task.clone());
                }
                String::new()
            }
            FieldFor::New(None) => String::new(),
            FieldFor::Answer(id) => {
                showing.item(id).filter(|i| i.review == Review::Asked)?;
                String::new()
            }
        };
        // (Nothing new waits for an answer: added under My Review, it
        // would be gone as it was entered.)
        if matches!(what, FieldFor::New(_)) && self.filter.whose == Whose::Mine {
            self.filter.whose = Whose::All;
        }
        self.open = Some(Open { host_key: showing.host_key.clone(), session: showing.session.clone(), what });
        Some(text)
    }

    /// Return in the open field, holding `text`.
    pub fn entered(&mut self, text: &str, showing: &Showing) -> Entered {
        let Some(what) = self.open_here(showing) else { return Entered::Closed(None) };
        if !showing.editable() {
            return Entered::Kept(olo_kit::tr!("Not connected to {}, so its tasks can’t be changed.", showing.host));
        }
        let title = text.trim().to_owned();
        let change = match what {
            FieldFor::Title(id) => (!title.is_empty() && showing.item(id).is_some_and(|i| i.title != title)).then(|| Change::Edit { id, title: title.clone() }),
            FieldFor::New(under) => (!title.is_empty()).then(|| Change::Add { title: title.clone(), mark: Mark::None, under, after: None, steps: Vec::new() }),
            FieldFor::Answer(id) => Some(Change::SendBack { id, note: title }),
        };
        if let Some(change) = &change
            && let Err(why) = showing.board.clone().unwrap_or_else(|| Board::new(&showing.session)).apply(change, Who::Person)
        {
            return Entered::Kept(crate::tasks::refusal_said(&why.0));
        }
        self.open = None;
        Entered::Closed(change)
    }

    /// The board changed under an open field: closed where what it is for
    /// has gone, with what to say of it. What is typed is never touched.
    pub fn caught_up(&mut self, showing: &Showing) -> Option<String> {
        let what = self.open_here(showing)?;
        // (Not known is not gone: a host that is away, or only just back.)
        if !showing.editable() {
            return None;
        }
        let said = match what {
            FieldFor::Title(id) | FieldFor::New(Some(id)) if showing.item(id).is_none() => olo_kit::words::tr("The task being edited was removed."),
            FieldFor::Answer(id) if showing.item(id).is_none_or(|i| i.review != Review::Asked) => olo_kit::words::tr("This step no longer waits for your answer."),
            _ => return None,
        };
        self.open = None;
        Some(said.to_owned())
    }

    /// `id`'s box clicked. Where the step waits for the person it is their
    /// answer, as Approve is: the first one given stands.
    pub fn tick(&self, id: ItemId, showing: &Showing) -> Option<Change> {
        let item = showing.editable().then(|| showing.item(id))??;
        Some(match item.state_now() {
            ItemState::Done => Change::Reopen { id },
            _ if item.review == Review::Asked => Change::Approve { id },
            _ => Change::Done { id },
        })
    }

    /// `id` taken off the board, to be brought back by Undo.
    pub fn delete(&mut self, id: ItemId, showing: &Showing) -> Option<Change> {
        let item = showing.editable().then(|| showing.item(id))??.clone();
        self.history(showing).done("Delete", Removed(vec![(item, showing.before(id))]));
        Some(Change::Remove { id })
    }

    /// The finished tasks taken off the board, to be brought back by Undo:
    /// these and no others, since one an agent finishes meanwhile was never
    /// seen finished, and Undo wouldn't have it.
    pub fn clear_done(&mut self, showing: &Showing) -> Option<Change> {
        let board = showing.board.as_ref().filter(|_| showing.editable())?;
        let done: Vec<_> = board.tasks.iter().filter(|t| t.state_now() == ItemState::Done).map(|t| (t.clone(), showing.before(t.id))).collect();
        if done.is_empty() {
            return None;
        }
        let ids = done.iter().map(|(task, _)| task.id).collect();
        self.history(showing).done("Clear Done", Removed(done));
        Some(Change::ClearDone { ids })
    }

    fn history(&mut self, showing: &Showing) -> &mut History<Removed> {
        self.history.entry((showing.host_key.clone(), showing.session.clone())).or_default()
    }

    /// Undo (or Redo) of what was last taken off this board.
    pub fn undo(&mut self, redo: bool, showing: &Showing) -> Vec<Change> {
        if !showing.editable() {
            return Vec::new();
        }
        let history = self.history(showing);
        let Some(step) = (if redo { history.take_redo() } else { history.take_undo() }) else { return Vec::new() };
        let changes = step.change.0.iter().map(|(item, after)| if redo { Change::Remove { id: item.id } } else { Change::Restore { item: Box::new(item.clone()), after: *after } }).collect();
        history.record(if redo { Purpose::Redo } else { Purpose::Undo }, step.name, step.change);
        changes
    }

    /// Edit ▸ Undo and Redo, for the board in front.
    pub fn edit_items(&self, menu: Menu, showing: &Showing) -> Menu {
        let history = self.history.get(&(showing.host_key.clone(), showing.session.clone())).filter(|_| showing.editable());
        match history {
            Some(history) => history.edit_items(menu),
            None => History::<Removed>::default().edit_items(menu),
        }
    }

    /// A dragged row let go: where it goes, unless it goes nowhere. It is
    /// among the rows that show: let go over the first of them, it comes
    /// before that one, after whatever is hidden ahead of it.
    fn dropped(&mut self, showing: &Showing) -> Option<Change> {
        let drag = self.drag.take()?;
        let (after, _) = drag.to?;
        let seen: Vec<ItemId> = showing.level(drag.id).iter().filter(|i| self.shows(&showing.session, i)).map(|i| i.id).collect();
        let at = seen.iter().position(|id| *id == drag.id)?;
        let stands = at.checked_sub(1).map(|i| seen[i]);
        if !showing.editable() || after == Some(drag.id) || after == stands {
            return None;
        }
        Some(Change::Move { id: drag.id, after: after.or_else(|| showing.before(seen[0])) })
    }

    /// A menu command on `id` that is a change by itself.
    fn chosen(&mut self, id: ItemId, command: &str, showing: &Showing) -> Option<Change> {
        if !showing.editable() {
            return None;
        }
        let mark = |mark| Some(Change::Mark { id, mark });
        match command {
            "approve" => Some(Change::Approve { id }),
            "reopen" => Some(Change::Reopen { id }),
            "mark-none" => mark(Mark::None),
            "mark-sign-off" => mark(Mark::SignOff),
            "mark-supervise" => mark(Mark::Supervise),
            "delete" => self.delete(id, showing),
            _ => None,
        }
    }
}

/// Where a row dragged to `y` goes among its own level's `spans` (each
/// with its top and bottom): after which, and where the line for it is.
fn drop_at(spans: &[(ItemId, f32, f32)], y: f32) -> Option<(Option<ItemId>, f32)> {
    let first = spans.first()?;
    let over = spans.iter().take_while(|(_, top, bottom)| y > (top + bottom) / 2.0).last();
    Some(over.map_or((None, first.1), |(id, _, bottom)| (Some(*id), *bottom)))
}

/// The menu of `item`'s row.
fn row_menu(item: &Item, editable: bool) -> Menu {
    let done = item.state_now() == ItemState::Done;
    let mut menu = Menu::new("");
    if item.review == Review::Asked {
        menu = menu.item("Approve", "approve").enabled(editable).item("Send Back…", "send-back").enabled(editable).separator();
    }
    if item.id.step.is_none() {
        menu = menu.item("Add Subtask…", "add-step").enabled(editable && item.mark != Mark::SignOff);
    }
    menu = menu.item("Edit Title…", "edit").enabled(editable).submenu(
        Menu::new("Mark")
            .item("No Mark", "mark-none")
            .checked(item.mark == Mark::None)
            .enabled(editable)
            .item("Needs My Sign-Off", "mark-sign-off")
            .checked(item.mark == Mark::SignOff)
            .enabled(editable && item.steps.is_empty())
            .item("Supervise", "mark-supervise")
            .checked(item.mark == Mark::Supervise)
            .enabled(editable),
    );
    menu = menu.item("Reopen", "reopen").enabled(editable && done);
    if item.note.is_some() {
        menu = menu.item("Copy Note", "copy-note");
    }
    if item.claim.is_some() {
        menu = menu.item("Show Its Tab", "show-tab");
    }
    menu.separator().item("Delete", "delete").enabled(editable)
}

/// How `item` stands, in words: what agents read of its row.
fn state_words(item: &Item) -> String {
    let tr = olo_kit::words::tr;
    let mut said = vec![match item.state_now() {
        ItemState::Todo => tr("To do"),
        ItemState::Doing => tr("In progress"),
        ItemState::Done => tr("Done"),
    }];
    match (item.mark, item.review) {
        (_, Review::Asked) => said.push(tr("Needs you")),
        (_, Review::SentBack) => said.push(tr("Sent back")),
        (Mark::SignOff, _) => said.push(tr("Needs your sign-off")),
        (Mark::Supervise, _) => said.push(tr("Supervise")),
        (Mark::None, _) => {}
    }
    said.join(", ")
}

#[derive(Clone, Debug, PartialEq)]
pub enum TasksMsg {
    Toggle,
    /// The keyboard to the list, shown if it isn't.
    Focus,
    /// To the Tasks window, out of this one.
    PopOut,
    /// Its divider was dragged.
    Moved,
    Whose(Whose),
    HideDone(bool),
    ShowAll,
    Tick(ItemId),
    Fold(ItemId),
    /// Collapse All, or with false Expand All.
    FoldAll(bool),
    WholeNote(ItemId),
    Begin(FieldFor),
    Entered,
    Cancel,
    Approve(ItemId),
    Press(ItemId, Point<Pixels>),
    Menu(ItemId, Point<Pixels>),
    Chose(ItemId, String),
    ShowTab(ItemId),
    ClearDone,
    Undo,
    Redo,
}

/// One window's tasks sidebar.
pub struct TasksPane {
    pub side: SidePane,
    pub model: Model,
    field: Option<Child<TextField>>,
    /// The rows, one stop for Tab, and all that the pane holds.
    list: FocusHandle,
    within: FocusHandle,
    /// The open field was asked for from the list: it gives the keyboard
    /// back there.
    from_list: bool,
    scroll: ScrollHandle,
    answer_scroll: ScrollHandle,
    /// What each thing in the list is, in order: for where a drag is.
    rows: Vec<Option<ItemId>>,
}

/// What of it a window keeps over an in-place reload.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedTasks {
    pub shown: bool,
    pub width: Option<f32>,
    /// Each session's tasks the person closed or opened.
    pub folds: Vec<(String, u32, bool)>,
    /// The open field, and what is typed in it.
    pub open: Option<(Open, String)>,
    pub filter: Filter,
}

impl TasksPane {
    pub fn new(saved: SavedTasks, cx: &mut Cx<RexWindow>) -> TasksPane {
        let model = Model { folds: saved.folds.into_iter().map(|(s, t, f)| ((s, t), f)).collect(), filter: saved.filter, ..Model::default() };
        let mut pane = TasksPane {
            side: SidePane::new(TASKS_W, TASKS_LEAST).first(Front::Rest).at_end().restored(saved.width, !saved.shown),
            model,
            field: None,
            list: FocusHandle::new(),
            within: FocusHandle::new(),
            from_list: false,
            scroll: ScrollHandle::new(),
            answer_scroll: ScrollHandle::new(),
            rows: Vec::new(),
        };
        if let Some((open, typed)) = saved.open {
            pane.put_field(open.what, typed, cx);
            pane.model.open = Some(open);
        }
        pane
    }

    pub fn saved(&self, cx: &olo_kit::WindowCx) -> SavedTasks {
        let open = self.model.open.clone().zip(self.field.as_ref().map(|f| f.read(cx).text().to_owned()));
        SavedTasks { shown: !self.side.collapsed(), width: Some(self.side.width()), folds: self.model.saved_folds(), open, filter: self.model.filter }
    }

    fn field_has_keyboard(&self, cx: &Cx<RexWindow>) -> bool {
        self.field.as_ref().is_some_and(|f| f.is_focused(cx))
    }

    /// Whether anything of the pane's has the keyboard. The terminals get
    /// no key then, and the pane none otherwise.
    pub fn has_keyboard(&self, cx: &Cx<RexWindow>) -> bool {
        self.within.contains_focused(cx)
    }

    /// Whether what has it is something a row holds (a button, the field).
    fn row_has_keyboard(&self, cx: &Cx<RexWindow>) -> bool {
        self.list.contains_focused(cx) && !self.list.is_focused(cx)
    }

    /// The keyboard as the Tasks window opens: to the field open in it,
    /// else to the list.
    pub fn focus_first(&self, cx: &mut Cx<RexWindow>) {
        match &self.field {
            Some(field) => {
                field.focus(cx);
                field.update(cx, |f, cx| f.caret_to_end(cx));
            }
            None => self.list.focus(cx),
        }
    }

    fn put_field(&mut self, what: FieldFor, text: String, cx: &mut Cx<RexWindow>) {
        self.answer_scroll = ScrollHandle::new();
        let scroll = self.answer_scroll.clone();
        let field = widgets::text_field(cx, move |f| match what {
            FieldFor::Title(_) => f.name("Title").with_text(text),
            FieldFor::New(None) => f.name("New Task").hint("New task").with_text(text),
            FieldFor::New(Some(_)) => f.name("New Subtask").hint("New subtask").with_text(text),
            FieldFor::Answer(_) => f.name("What to Change").hint("What should change?").multiline(true).scrolled_by(&scroll).with_text(text),
        });
        cx.subscribe(&field, |_: &mut RexWindow, e: &TextFieldEvent, cx| {
            if matches!(e, TextFieldEvent::Entered) {
                cx.send(WinMsg::Tasks(TasksMsg::Entered));
            }
        });
        self.field = Some(field);
    }

    /// Where the rows of `id`'s own level are, down the list. A task's
    /// goes to the end of its steps.
    fn spans(&self, id: ItemId) -> Vec<(ItemId, f32, f32)> {
        let mut spans: Vec<(ItemId, f32, f32)> = Vec::new();
        for (i, row) in self.rows.iter().enumerate() {
            let Some(at) = self.scroll.bounds_for_item(i) else { continue };
            let (top, bottom) = (f32::from(at.top()), f32::from(at.bottom()));
            match row {
                Some(row) if row.step.is_some() == id.step.is_some() && (id.step.is_none() || row.task == id.task) => spans.push((*row, top, bottom)),
                // (A step, or a field open under one, of the task above.)
                _ if id.step.is_none() => {
                    if let Some(task) = spans.last_mut() {
                        task.2 = bottom;
                    }
                }
                _ => {}
            }
        }
        spans
    }
}

impl RexWindow {
    pub(crate) fn tasks_showing(&self) -> Showing {
        let hub = crate::ui::the_hub().clone();
        let st = hub.state.lock().unwrap_or_else(|e| e.into_inner());
        Showing::of(&st, &self.active_host, self.active_session.as_deref())
    }

    fn change_tasks(&self, showing: &Showing, changes: impl IntoIterator<Item = Change>) {
        for change in changes {
            crate::ui::the_hub().change_board(&showing.host_key, &showing.session, change);
        }
    }

    /// The field put away, and the keyboard, if it or a button under it
    /// had that, back where it was asked for from.
    fn close_tasks_field(&mut self, cx: &mut Cx<Self>) {
        self.tasks.model.open = None;
        if self.tasks.field.take().is_none() || !self.tasks.row_has_keyboard(cx) {
            return;
        }
        if self.tasks.from_list || self.role == WinRole::Tasks { self.focus_tasks(cx) } else { self.focus.focus(cx) }
    }

    /// The keyboard to the list. In a workspace only where it shows a row:
    /// it would take it from the terminal later, as an agent adds one.
    fn focus_tasks(&mut self, cx: &mut Cx<Self>) {
        if self.role == WinRole::Tasks || !self.tasks.model.rows(&self.tasks_showing()).is_empty() {
            self.tasks.list.focus(cx);
        } else {
            self.focus.focus(cx);
        }
    }

    /// Something of the list's is about to go with the keyboard in it.
    fn leave_tasks_list(&mut self, cx: &mut Cx<Self>) {
        if self.role == WinRole::Workspace && self.tasks.list.contains_focused(cx) {
            self.focus.focus(cx);
        }
    }

    /// A key with the keyboard in the pane. What it leaves alone is the
    /// window's shortcuts or nothing's: never the terminal's.
    fn tasks_key(&mut self, e: &KeyDownEvent, cx: &mut Cx<Self>) {
        let (k, workspace) = (&e.keystroke, self.role == WinRole::Workspace);
        let command = k.modifiers.control || k.modifiers.alt || k.modifiers.platform;
        match k.key.as_str() {
            "escape" if !k.modifiers.modified() => {
                if self.tasks.field_has_keyboard(cx) {
                    self.tasks_message(TasksMsg::Cancel, cx);
                } else if workspace {
                    self.bring_rest_forward();
                    self.focus.focus(cx);
                    cx.invalidate();
                } else {
                    self.focus_tasks(cx);
                }
            }
            // (Past the pane's end the keyboard is the terminals' again: the
            // rest of the window hands them its keys.)
            "tab" if !command && workspace => {
                cx.focus_next(k.modifiers.shift);
                if !self.tasks.has_keyboard(cx) {
                    if self.tasks.side.alone() { self.focus_tasks(cx) } else { self.focus.focus(cx) }
                }
            }
            _ if self.tasks.list.is_focused(cx) => {
                let showing = self.tasks_showing();
                let scroll = &self.tasks.scroll;
                let page = (f32::from(scroll.bounds().size.height) / ROW).floor().max(1.0) as usize;
                let child = |w: &Self, id: ItemId| w.tasks.rows.iter().position(|r| *r == Some(id));
                match self.tasks.model.key(k, e.is_held, page, &showing) {
                    Key::Other => return,
                    Key::Taken => {}
                    Key::Moved(row) => {
                        let id = self.tasks.model.rows(&showing)[row];
                        if let Some(i) = child(self, id) {
                            self.tasks.scroll.scroll_to_item(cx, i);
                        }
                        cx.invalidate();
                    }
                    Key::Menu(_, id) => {
                        let row = child(self, id).and_then(|i| scroll.bounds_for_item(i)).unwrap_or_default();
                        let at = olo_kit::point(scroll.bounds().left() + px(LEFT + LATCH), scroll.bounds().top() + scroll.visual_offset().y + row.top() + px(ROW));
                        self.tasks_message(TasksMsg::Menu(id, at), cx);
                    }
                    Key::Do(msg) => self.tasks_message(msg, cx),
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    /// Return in the field, or another one asked for: false where what is
    /// typed can't be taken, and stays.
    fn enter_tasks_field(&mut self, showing: &Showing, cx: &mut Cx<Self>) -> bool {
        let Some(field) = &self.tasks.field else { return true };
        let text = field.read(cx).text().to_owned();
        match self.tasks.model.entered(&text, showing) {
            Entered::Closed(change) => {
                self.close_tasks_field(cx);
                self.change_tasks(showing, change);
                true
            }
            Entered::Kept(why) => {
                self.say(why, cx);
                false
            }
        }
    }

    pub(crate) fn tasks_message(&mut self, msg: TasksMsg, cx: &mut Cx<Self>) {
        let mut showing = self.tasks_showing();
        let on = match &msg {
            TasksMsg::Tick(id) | TasksMsg::Approve(id) | TasksMsg::Press(id, _) | TasksMsg::Menu(id, _) | TasksMsg::Chose(id, _) => Some(*id),
            TasksMsg::Begin(FieldFor::Title(id) | FieldFor::New(Some(id))) => Some(*id),
            _ => None,
        };
        if on.is_some_and(|id| showing.adding.contains(&id)) {
            if !matches!(msg, TasksMsg::Press(..)) {
                self.say(olo_kit::words::tr(crate::tasks::STILL_ADDED).to_owned(), cx);
            }
            return;
        }
        match msg {
            TasksMsg::Focus => {
                if !self.tasks.side.showing() {
                    self.tasks_message(TasksMsg::Toggle, cx);
                }
                self.focus_tasks(cx);
            }
            TasksMsg::Toggle => {
                self.tasks.side.toggle();
                if self.tasks.side.alone() {
                    self.side_pane.show_rest();
                }
                self.keep_tasks_place();
            }
            TasksMsg::PopOut => {
                // (What is typed goes along, and the terminals get the room.)
                let saved = self.tasks.saved(cx);
                if crate::ui::open_tasks_window(Some(saved)) {
                    self.close_tasks_field(cx);
                }
                self.tasks.side.set_collapsed(true);
                self.keep_tasks_place();
            }
            TasksMsg::Moved => self.keep_tasks_place(),
            TasksMsg::Whose(whose) => self.tasks.model.filter.whose = whose,
            TasksMsg::HideDone(on) => {
                self.tasks.model.filter.hide_done = on;
                self.keep_tasks_place();
            }
            TasksMsg::ShowAll => {
                self.tasks.model.filter = Filter::default();
                self.keep_tasks_place();
            }
            TasksMsg::Tick(id) => {
                let change = self.tasks.model.tick(id, &showing);
                if self.tasks.model.open_here(&showing) == Some(FieldFor::Answer(id)) {
                    self.close_tasks_field(cx);
                }
                self.change_tasks(&showing, change);
            }
            TasksMsg::Fold(id) => {
                // (A field open among its steps is done with first, as when another is asked for.)
                if self.tasks.model.field_under(&showing.session, id) {
                    if matches!(self.tasks.model.open_here(&showing), Some(FieldFor::Answer(_))) {
                        self.close_tasks_field(cx);
                    } else if !self.enter_tasks_field(&showing, cx) {
                        return;
                    }
                    showing = self.tasks_showing();
                }
                if let Some(task) = showing.item(id) {
                    self.tasks.model.fold(&showing.session, task);
                }
            }
            TasksMsg::FoldAll(to) => {
                // (As for one task: a field open on a step is done with first.)
                let stepped = matches!(self.tasks.model.open_here(&showing), Some(FieldFor::New(Some(_)) | FieldFor::Title(ItemId { step: Some(_), .. })));
                if to && matches!(self.tasks.model.open_here(&showing), Some(FieldFor::Answer(_))) {
                    self.close_tasks_field(cx);
                } else if to && stepped && !self.enter_tasks_field(&showing, cx) {
                    return;
                }
                self.tasks.model.fold_all(to, &self.tasks_showing());
            }
            TasksMsg::WholeNote(id) => {
                let key = (showing.session.clone(), id);
                if !self.tasks.model.whole.remove(&key) {
                    self.tasks.model.whole.insert(key);
                }
            }
            TasksMsg::Begin(what) => {
                let from_list = self.tasks.list.contains_focused(cx) && (self.tasks.from_list || !self.tasks.field_has_keyboard(cx));
                // (One sending back, opened and left, is no answer.)
                let left = self.tasks.model.open.as_ref().is_some_and(|o| matches!(o.what, FieldFor::Answer(_)) || (&o.host_key, &o.session) != (&showing.host_key, &showing.session));
                if left {
                    self.close_tasks_field(cx);
                } else if !self.enter_tasks_field(&showing, cx) {
                    return;
                }
                if let Some(text) = self.tasks.model.begin(what, &showing) {
                    self.tasks.put_field(what, text, cx);
                    self.tasks.from_list = from_list;
                    if let Some(field) = &self.tasks.field {
                        field.focus(cx);
                        field.update(cx, |f, cx| f.select_all_text(cx));
                    }
                    if what == FieldFor::New(None) {
                        self.tasks.scroll.scroll_to_bottom(cx);
                    }
                }
            }
            TasksMsg::Entered => {
                self.enter_tasks_field(&showing, cx);
            }
            TasksMsg::Cancel => self.close_tasks_field(cx),
            TasksMsg::Approve(id) => {
                // (Pressed from the keyboard, the button goes with the answer.)
                if self.tasks.row_has_keyboard(cx) && !self.tasks.field_has_keyboard(cx) {
                    self.tasks.model.choose(id, &showing);
                    self.focus_tasks(cx);
                }
                if self.tasks.model.open_here(&showing) == Some(FieldFor::Answer(id)) {
                    self.close_tasks_field(cx);
                }
                let change = self.tasks.model.chosen(id, "approve", &showing);
                self.change_tasks(&showing, change);
            }
            TasksMsg::Press(id, from) => {
                self.tasks.model.drag = showing.editable().then_some(Drag { id, from, to: None });
                self.tasks.model.choose(id, &showing);
                self.tasks.list.focus(cx);
            }
            TasksMsg::Menu(id, at) => {
                self.tasks.model.choose(id, &showing);
                let Some(item) = showing.item(id) else { return };
                let mut menu = row_menu(item, showing.editable());
                menu::resolve(std::slice::from_mut(&mut menu), true);
                let chosen = cx.messenger();
                menu::context_menu(cx, menu, at, move |command, _| {
                    chosen.send(WinMsg::Tasks(TasksMsg::Chose(id, command.to_owned())));
                });
            }
            TasksMsg::Chose(id, command) => match command.as_str() {
                "edit" => cx.send(WinMsg::Tasks(TasksMsg::Begin(FieldFor::Title(id)))),
                "add-step" => cx.send(WinMsg::Tasks(TasksMsg::Begin(FieldFor::New(Some(id))))),
                "send-back" => cx.send(WinMsg::Tasks(TasksMsg::Begin(FieldFor::Answer(id)))),
                "show-tab" => cx.send(WinMsg::Tasks(TasksMsg::ShowTab(id))),
                "copy-note" => {
                    if let Some(note) = showing.item(id).and_then(|i| i.note.clone()) {
                        olo_kit::clipboard::write(olo_kit::ClipboardItem::new_string(note));
                    }
                }
                command => {
                    let change = self.tasks.model.chosen(id, command, &showing);
                    self.change_tasks(&showing, change);
                }
            },
            TasksMsg::ShowTab(id) => {
                if let Some(claim) = showing.item(id).and_then(|i| i.claim.clone()) {
                    let (host, session) = (showing.host_key.clone(), showing.session.clone());
                    if self.role == WinRole::Tasks {
                        crate::ui::show_tab_in_front(host, session, claim.window_id);
                    } else {
                        self.bring_rest_forward();
                        cx.send(WinMsg::SelectWindow(host, session, claim.window_id));
                    }
                }
            }
            TasksMsg::ClearDone => {
                let change = self.tasks.model.clear_done(&showing);
                self.change_tasks(&showing, change);
            }
            TasksMsg::Undo | TasksMsg::Redo => {
                let changes = self.tasks.model.undo(matches!(msg, TasksMsg::Redo), &showing);
                self.change_tasks(&showing, changes);
            }
        }
        cx.invalidate();
    }

    /// What an agent changed under the open field, if it closed it.
    pub(crate) fn tasks_caught_up(&mut self, showing: &Showing, cx: &mut Cx<Self>) -> Option<String> {
        let said = self.tasks.model.caught_up(showing)?;
        self.close_tasks_field(cx);
        Some(said)
    }

    /// Its width, whether it shows, and whether what is done is hidden,
    /// kept for the windows to come.
    fn keep_tasks_place(&self) {
        let mut st = crate::ui::the_hub().state.lock().unwrap_or_else(|e| e.into_inner());
        if self.role == WinRole::Workspace {
            (st.settings.tasks_shown, st.settings.tasks_width) = (!self.tasks.side.collapsed(), self.tasks.side.width());
        }
        st.settings.tasks_hide_done = self.tasks.model.filter.hide_done;
        st.settings.save();
    }

    /// The pointer moved with a row pressed.
    fn drag_task(&mut self, e: &MouseMoveEvent, cx: &mut Cx<Self>) {
        let Some(drag) = self.tasks.model.drag else { return };
        if e.pressed_button != Some(MouseButton::Left) {
            self.tasks.model.drag = None;
            cx.invalidate();
            return;
        }
        if drag.to.is_none() && f32::from(e.position.y - drag.from.y).abs() < 4.0 {
            return;
        }
        let scroll = &self.tasks.scroll;
        let y = f32::from(e.position.y - scroll.bounds().top() - scroll.visual_offset().y);
        let to = drop_at(&self.tasks.spans(drag.id), y);
        if to != drag.to {
            self.tasks.model.drag = Some(Drag { to, ..drag });
            cx.invalidate();
        }
    }

    fn drop_task(&mut self, cx: &mut Cx<Self>) {
        if self.tasks.model.drag.is_some() {
            let showing = self.tasks_showing();
            let change = self.tasks.model.dropped(&showing);
            self.change_tasks(&showing, change);
            cx.invalidate();
        }
    }

    /// The Tasks window: the board of the session in front in the Rex
    /// window used last, and follows it.
    pub(crate) fn render_tasks_window(&mut self, cx: &mut Cx<Self>) -> Element {
        (self.active_host, self.active_session) = crate::ui::followed_session(self.id);
        let showing = self.tasks_showing();
        // (Out of sight, another session's: what is typed there is kept.)
        if self.tasks.model.open_here(&showing).is_none() && self.tasks.field_has_keyboard(cx) {
            self.focus_tasks(cx);
        }
        if let Some(said) = self.tasks_caught_up(&showing, cx) {
            self.say(said, cx);
        }
        let in_sight = self.window_active.then(|| self.active_session.clone().map(|s| (self.active_host.clone(), s))).flatten();
        crate::ui::board_in_sight(self.id, in_sight);
        let menus = |w: &Self| {
            let showing = w.tasks_showing();
            vec![
                Menu::new("Olo Rex Client").app_items(Some("rex")).item("Close Window", "close").item("Quit", "quit"),
                w.tasks.model.edit_items(Menu::new("Edit"), &showing),
                w.tasks.model.fold_items(Menu::new("View"), &showing, ["Collapse All", "Expand All"], true),
            ]
        };
        let said = menus(self);
        let menu_bar = menu::MenuBar::said(cx, said, move |w: &mut Self, _| menus(w), menu::on_command, true);
        let width = f32::from(cx.viewport_size().width);
        let pane = self.render_tasks(&showing, width, Place::Window, cx);
        div().size_full().flex().flex_col().child(menu_bar).child(div().flex_1().min_h_0().w_full().child(pane))
    }

    /// The board, `width` wide.
    pub(crate) fn render_tasks(&mut self, showing: &Showing, width: f32, place: Place, cx: &mut Cx<Self>) -> Element {
        let beside = place == Place::Beside;
        let back = canvas(move |g, b| {
            let p = theme::palette();
            style::fill_rect(g, b, style::c(p.panel_background));
            if beside {
                style::vline(g, b.left(), b.top(), b.bottom(), style::shade(&p, p.panel_background, 1.3));
            }
        })
        .paint_key(beside as u64)
        .absolute()
        .inset_0();
        let rule = canvas(|g, b| {
            let (shadow, _) = crate::ui::bevel_colors(&theme::palette());
            style::hline_above(g, b.left(), b.right(), b.bottom(), shadow);
        })
        .paint_key(2)
        .absolute()
        .inset_0();
        let add = cx.msg(WinMsg::Tasks(TasksMsg::Begin(FieldFor::New(None))));
        let mut head = div()
            .relative()
            .w_full()
            .h(px(widgets::STRIP_HEIGHT))
            .flex_shrink_0()
            .pt(px(if beside { 8.0 } else { 4.0 }))
            .px(px(m::SPACING))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(m::TIGHT))
            .child(rule);
        if place == Place::Alone {
            head = head.child(ArrowButton::back("Show Terminal").on_click(cx.msg(WinMsg::Tasks(TasksMsg::Toggle))));
        }
        head = head
            .child(div().flex_1().min_w_0().child(match place {
                // (Its title says Tasks: here, whose.)
                Place::Window if !showing.named.is_empty() => StringView::new(showing.named.clone()).bold(true).cut(true),
                _ => StringView::new("Tasks").bold(true).cut(true),
            }))
            .child({
                // (One button for both, so that the head stays roomy at its
                // least width: it folds while any task is open.)
                let (open, folded) = self.tasks.model.folds_left(showing);
                let fold = open || !folded;
                let all = cx.msg(WinMsg::Tasks(TasksMsg::FoldAll(fold)));
                let (name, glyph) = if fold { ("Collapse All", Glyph::CollapseAll) } else { ("Expand All", Glyph::ExpandAll) };
                GlyphButton::new(name, glyph).id("rex-tasks-fold-all").enabled(open || folded).on_click(move |e: &ClickEvent, cx| all(e, cx))
            })
            .children((place != Place::Window).then(|| {
                let out = cx.msg(WinMsg::Tasks(TasksMsg::PopOut));
                GlyphButton::new("Open Tasks Window", Glyph::PopOut).id("rex-tasks-pop-out").on_click(move |e: &ClickEvent, cx| out(e, cx))
            }))
            .child(GlyphButton::new("New Task", Glyph::Plus).id("rex-tasks-new").enabled(showing.editable()).on_click(move |e: &ClickEvent, cx| add(e, cx)));

        let mut pane = div()
            .relative()
            .w(px(width))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .with_focus_handle(&self.tasks.within)
            .on_focus_changed(|_, cx| cx.invalidate_owner())
            // (A box or a button pressed leaves the keyboard where it is, in the
            // terminal most often. A row's title takes it: `TasksMsg::Press`.)
            .keeps_focus()
            .on_key_down(cx.listener(|w: &mut RexWindow, e: &KeyDownEvent, cx| w.tasks_key(e, cx)))
            // (What types with no field to take it goes nowhere. It would go up to
            // the window, which types it into the terminal.)
            .on_text_input(|_, _| {})
            .text_purpose(TextPurpose::Terminal)
            .on_drag_move(cx.listener(|w: &mut RexWindow, e: &MouseMoveEvent, cx| w.drag_task(e, cx)))
            .on_mouse_up(MouseButton::Left, cx.listener(|w: &mut RexWindow, _: &MouseUpEvent, cx| w.drop_task(cx)))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|w: &mut RexWindow, _: &MouseUpEvent, cx| w.drop_task(cx)))
            .child(back)
            .child(head);
        if showing.stands == Stands::Away && showing.board.is_some() {
            let said = olo_kit::tr!("Not connected to {}", showing.host);
            pane = pane.child(div().w_full().flex_shrink_0().px(px(m::SPACING)).pt(px(m::TIGHT)).child(StringView::new(said).dim(true).cut(true).height(m::LABEL_ROW)));
        }
        let adding = self.tasks.model.open_here(showing) == Some(FieldFor::New(None));
        let Some(board) = showing.board.clone().or_else(|| adding.then(|| Board::new(&showing.session))) else {
            self.leave_tasks_list(cx);
            return pane.child(a_third_down(nothing_to_show(showing, cx)));
        };
        pane = pane.child(self.filter_row(width, cx));
        let filter = self.tasks.model.filter;
        // (A field open for a new task is in the list, whatever else is.)
        if !adding && !board.tasks.iter().any(|t| self.tasks.model.shows(&showing.session, t)) {
            self.leave_tasks_list(cx);
            let all = cx.msg(WinMsg::Tasks(TasksMsg::ShowAll));
            let tr = |text: &'static str| SharedString::from(olo_kit::words::tr(text));
            let (text, detail) = match filter.whose {
                Whose::Mine => (tr("Nothing to Review"), tr("No task waits for your answer.")),
                Whose::All => (tr("All Done"), tr("The finished tasks are hidden.")),
                Whose::Agents => (tr("Nothing for Agents"), tr("Every task here is yours, or done.")),
            };
            let none = EmptyState::new(text).icon("todo").detail(detail).action("Show All", move |e: &ClickEvent, cx| all(e, cx));
            pane = pane.child(a_third_down(none.into_element()));
            self.tasks.rows.clear();
        } else {
            pane = pane.child(self.tasks_list(&board, showing, width, cx));
        }

        let (done, all) = board.progress();
        let waits = board.needs_person().len();
        let p = theme::palette();
        // (The Tasks window has no status bar: a passing word is said here.)
        let word = if place == Place::Window { self.passing_word(cx) } else { None };
        let said = if let Some(word) = word {
            StringView::new(word)
        } else if waits > 0 {
            StringView::new(olo_kit::words::count(waits as u64, "1 needs you", "{n} need you")).color(style::c(olo_theme::readable(p.warning, p.panel_background, 4.5)))
        } else {
            StringView::new(olo_kit::tr!("{} of {} done", done, all)).dim(true)
        };
        let finished = showing.editable() && board.tasks.iter().any(|t| t.state_now() == ItemState::Done);
        // (As tall as the footer of the sidebar across, its line level with that one's.)
        let line = canvas(|g, b| {
            let p = theme::palette();
            style::hline(g, b.left(), b.right(), b.top(), style::shade(&p, p.panel_background, 1.25));
        })
        .paint_key(4)
        .absolute()
        .inset_0();
        pane.child(
            div()
                .relative()
                .w_full()
                .flex_shrink_0()
                .h(px(m::CONTROL_HEIGHT + 16.0))
                .px(px(m::SPACING))
                .child(line)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(m::TIGHT))
                .child(div().flex_1().min_w_0().child(said.cut(true)))
                .child(TextButton::new("Clear Done").id("rex-tasks-clear").enabled(finished).on_click(cx.msg(WinMsg::Tasks(TasksMsg::ClearDone)))),
        )
    }

    /// Under the header: whose tasks show, and whether the finished do.
    /// Beside each other where they fit, else one under the other; the
    /// first a menu where its names don't fit a pane this narrow.
    fn filter_row(&self, width: f32, cx: &mut Cx<Self>) -> Element {
        let filter = self.tasks.model.filter;
        let room = width - 2.0 * m::SPACING;
        let chosen = Whose::EACH.iter().position(|(w, _)| *w == filter.whose).unwrap_or_default();
        let segments = Whose::EACH.map(|(_, name)| Segment::new(name));
        let choose = cx.msg_with(|i: &usize| WinMsg::Tasks(TasksMsg::Whose(Whose::EACH.get(*i).map_or(Whose::All, |(w, _)| *w))));
        let (natural, done) = (segmented_width(&segments), widgets::check_box_width("Hide Done"));
        let one_line = natural + m::SPACING + done <= room;
        let whose = if segmented_least(&segments) <= room {
            SegmentedControl::new("rex-tasks-whose", segments, chosen).width(if one_line { natural } else { room }).on_choose(choose).into_element()
        } else {
            let names: Vec<SharedString> = Whose::EACH.iter().map(|(_, name)| olo_kit::words::tr(name).into()).collect();
            widgets::MenuField::new("rex-tasks-whose", names, chosen).name("Show").width(room).on_change(choose).into_element()
        };
        let hide = cx.msg_with(|on: &bool| WinMsg::Tasks(TasksMsg::HideDone(*on)));
        let hide = CheckBox::new("Hide Done", filter.hide_done).id("rex-tasks-hide-done").height(m::CONTROL_HEIGHT).on_toggle(hide);
        // (With the list's own half over its first row, a whole one between them.)
        let row = div().w_full().flex_shrink_0().flex().px(px(m::SPACING)).pt(px(m::TIGHT)).pb(px(m::TIGHT / 2.0));
        if one_line { row.flex_row().items_center().justify_between().child(whose).child(hide) } else { row.flex_col().items_start().child(whose).child(hide) }
    }

    fn tasks_list(&mut self, board: &Board, showing: &Showing, width: f32, cx: &mut Cx<Self>) -> Element {
        let mut rows = Vec::new();
        let mut list = ScrollView::new(&self.tasks.scroll).auto_hide(true).border(false);
        let open = self.tasks.model.open_here(showing);
        // (Chosen only while the keyboard is in the pane: at rest nothing is.)
        let keyboard = self.tasks.has_keyboard(cx) && !self.tasks.field_has_keyboard(cx);
        let on = keyboard.then(|| self.tasks.model.on(&self.tasks.model.rows(showing), showing)).flatten();
        let focused = self.tasks.list.is_focused(cx);
        let lit = |id: ItemId| on.filter(|(_, row)| *row == id).map(|_| focused);
        for task in board.tasks.iter().filter(|t| self.tasks.model.shows(&showing.session, t)) {
            rows.push(Some(task.id));
            list = list.child(self.task_row(task, showing, width, lit(task.id), cx));
            if !self.tasks.model.folded(&showing.session, task) {
                for step in task.steps.iter().filter(|s| self.tasks.model.shows(&showing.session, s)) {
                    rows.push(Some(step.id));
                    list = list.child(self.task_row(step, showing, width, lit(step.id), cx));
                }
                if open == Some(FieldFor::New(Some(task.id))) {
                    rows.push(None);
                    list = list.child(self.new_item_row(STEP, cx));
                }
            }
        }
        if open == Some(FieldFor::New(None)) {
            rows.push(None);
            list = list.child(self.new_item_row(LEFT + LATCH, cx));
        }
        self.tasks.rows = rows;
        let holder = div().relative().flex_1().min_h_0().w_full().flex().flex_col().pt(px(m::TIGHT / 2.0)).with_focus_handle(&self.tasks.list).tab_stop();
        let mut holder = holder.on_focus_changed(|_, cx| cx.invalidate_owner()).child(div().relative().flex_1().min_h_0().w_full().child(list.into_element()));
        if let Some(Drag { id, to: Some((_, y)), .. }) = self.tasks.model.drag {
            // (Over the list, as scrolled, at the gap it would go in.)
            let top = y + f32::from(self.tasks.scroll.visual_offset().y) + m::TIGHT / 2.0 - 1.0;
            let left = if id.step.is_some() { STEP } else { LEFT };
            holder = holder.child(
                canvas(|g, b| style::fill_rect(g, b, style::c(theme::palette().keyboard_navigation))).paint_key(3).absolute().left(px(left)).right(px(m::SPACING)).top(px(top.max(0.0))).h(px(2.0)),
            );
        }
        holder
    }

    /// A field for a title, where the titles of its level are (`left`: their boxes).
    fn new_item_row(&self, left: f32, cx: &mut Cx<Self>) -> Element {
        let row = div().w_full().h(px(ROW)).flex_shrink_0().flex().flex_row().items_center().pl(px(left + m::MARK_SIZE + m::TIGHT)).pr(px(m::SPACING));
        row.children(self.tasks.field.as_ref().map(|f| TextControl::new(cx, f)))
    }

    /// A task's row, or a step's, with what stands under it: what an agent
    /// asks, and the answers. `lit`: it is the chosen one, and whether the
    /// list itself has the keyboard.
    fn task_row(&self, item: &Item, showing: &Showing, width: f32, lit: Option<bool>, cx: &mut Cx<Self>) -> Element {
        // (Words and marks on the kit's selection in full color are all in its ink.)
        let on_band = lit == Some(true);
        let (id, key, editable) = (item.id, format!("rex-task-{}", item.id), showing.editable());
        let state = item.state_now();
        let open = self.tasks.model.open_here(showing);
        let asked = item.review == Review::Asked;
        let within = self.tasks.model.waits_within(&showing.session, item);
        let watched = item.mark == Mark::Supervise && state == ItemState::Doing;
        let msg = |m: TasksMsg| cx.msg::<()>(WinMsg::Tasks(m));

        let mut row = div().relative().w_full().h(px(ROW)).flex_shrink_0().flex().flex_row().items_center().pr(px(m::SPACING));
        if let Some(focused) = lit {
            let band = canvas(move |g, b| {
                let p = theme::palette();
                style::fill_rect(g, b, style::c(style::selection_ground(&p, p.panel_background, focused)));
            });
            // (Clear of the edge of a row that asks, or is watched.)
            let left = if asked || watched { EDGE } else { 0.0 };
            row = row.child(band.paint_key(focused as u64).absolute().inset_0().left(px(left)));
        }
        if item.id.step.is_some() {
            row = row.child(div().w(px(STEP)).flex_shrink_0());
        } else {
            let folded = self.tasks.model.folded(&showing.session, item);
            let fold = msg(TasksMsg::Fold(id));
            let has = !item.steps.is_empty();
            let name = olo_kit::tr!("Steps of {}", item.title);
            let mut latch = canvas(move |g, b| {
                if has {
                    style::latch(g, b, !folded, quiet_ink(&theme::palette(), on_band));
                    g.agent(agent::Node {
                        role: "Button",
                        name: Some(name.clone().into()),
                        value: Some(olo_kit::words::tr(if folded { "Closed" } else { "Open" }).into()),
                        bounds: b,
                        enabled: true,
                        clickable: true,
                        ..Default::default()
                    });
                }
            })
            .paint_key(style::key((has, folded, on_band, &item.title)))
            .w(px(LATCH))
            .h_full()
            .flex_shrink_0();
            if has {
                latch = latch.on_mouse_down(MouseButton::Left, move |_, cx| {
                    fold(&(), cx);
                    cx.stop_propagation();
                });
            }
            row = row.child(div().w(px(LEFT)).flex_shrink_0()).child(latch);
        }
        let part_done = state != ItemState::Done && item.steps.iter().any(|s| s.state == ItemState::Done);
        let tick = msg(TasksMsg::Tick(id));
        row = row.child(
            div().w(px(m::MARK_SIZE + m::TIGHT)).flex_shrink_0().child(
                CheckBox::new(item.title.clone(), state == ItemState::Done)
                    .id(format!("{key}-box"))
                    .mark_only()
                    .tab_stop(false)
                    .mixed(part_done)
                    .height(ROW)
                    .enabled(editable)
                    .on_toggle(move |_, cx| tick(&(), cx)),
            ),
        );

        if open == Some(FieldFor::Title(id)) {
            return row.child(div().flex_1().min_w_0().children(self.tasks.field.as_ref().map(|f| TextControl::new(cx, f))));
        }
        row = row.child(title_of(
            item,
            within,
            lit,
            cx.msg_with(move |e: &MouseDownEvent| WinMsg::Tasks(if e.click_count >= 2 { TasksMsg::Begin(FieldFor::Title(id)) } else { TasksMsg::Press(id, e.position) })),
        ));

        // At its right: who has it or what it waits for, its mark, its count.
        let aside = |what: Element| div().flex_shrink_0().pl(px(m::TIGHT)).child(what);
        let p = theme::palette();
        let small = |text: SharedString| StringView::new(text).size(style::SMALL_SIZE).height(ROW).beside(style::PLAIN_SIZE).color(quiet_ink(&p, on_band));
        if asked || within {
            row = row.child(aside(
                small(olo_kit::words::tr("Needs you").into()).bold(true).color(if on_band { quiet_ink(&p, true) } else { style::c(Tone::Warning.title_ink(&p)) }).unlabelled().into_element(),
            ));
        } else if let Some(claim) = item.claim.as_ref().filter(|c| !c.label.trim().is_empty()) {
            let label: SharedString = claim.label.trim().to_owned().into();
            let natural = f32::from(style::text_width(label.clone(), style::SMALL_SIZE, style::ui_font(FontWeight::NORMAL))).ceil() + 1.0;
            let show = msg(TasksMsg::ShowTab(id));
            row = row.child(aside(
                div()
                    .w(px(natural.min(CLAIM_MOST).min(width * 0.28)))
                    .flex_shrink_0()
                    .child(LinkButton::new(label).id(format!("{key}-tab")).size(style::SMALL_SIZE).beside(style::PLAIN_SIZE).cut().on_click(move |_, cx| show(&(), cx))),
            ));
        } else if state == ItemState::Doing && item.steps.is_empty() {
            row = row.child(aside(small(olo_kit::words::tr("In progress").into()).unlabelled().into_element()));
        }
        if let Some(mark) = match item.mark {
            Mark::SignOff => Some(Drawn::Person),
            Mark::Supervise => Some(Drawn::Eye),
            Mark::None => None,
        } {
            let quiet = !asked && !watched;
            let drawn = canvas(move |g, b| {
                let p = theme::palette();
                marks::paint(g, mark, b, if quiet || on_band { quiet_ink(&p, on_band) } else { style::c(p.panel_text) });
            })
            .paint_key(style::key((mark, quiet, on_band)))
            .w(px(marks::MARK))
            .h_full()
            .flex_shrink_0();
            let tip = if mark == Drawn::Person { "Only you can tick this step" } else { "You want to watch this step" };
            row = row.child(aside(olo_kit::tip::on_row(drawn, format!("{key}-mark"), tip).into_element()));
        }
        if !item.steps.is_empty() {
            let done = item.steps.iter().filter(|s| s.state == ItemState::Done).count();
            row = row.child(aside(small(format!("{done}/{}", item.steps.len()).into()).unlabelled().into_element()));
        }
        let row = row.on_mouse_down(MouseButton::Right, {
            let menu = cx.msg_with(move |e: &MouseDownEvent| WinMsg::Tasks(TasksMsg::Menu(id, e.position)));
            move |e, cx| {
                menu(e, cx);
                cx.stop_propagation();
            }
        });

        let sent_back = item.answer.as_ref().filter(|_| item.review == Review::SentBack);
        if !asked && !watched && sent_back.is_none() {
            return row;
        }
        let left = if id.step.is_some() { STEP } else { LEFT + LATCH } + m::MARK_SIZE + m::TIGHT;
        let mut block = div().relative().w_full().flex_shrink_0().flex().flex_col();
        if asked || watched {
            block = block.child(
                canvas(move |g, b| {
                    let p = theme::palette();
                    if asked {
                        style::fill_rect(g, b, style::c(Tone::Warning.fill(&p)));
                    }
                    let edge = Bounds { size: olo_kit::size(px(EDGE), b.size.height), ..b };
                    style::fill_rect(g, edge, style::c(if asked { WARNING_AMBER } else { p.keyboard_navigation }));
                })
                .paint_key(asked as u64)
                .absolute()
                .inset_0(),
            );
        }
        block = block.child(row);
        let mut under = div().relative().w_full().flex().flex_col().gap(px(m::TIGHT)).pl(px(left)).pr(px(m::SPACING));
        if let Some(answer) = sent_back {
            let said = olo_kit::tr!("You sent it back: {}", answer.split_whitespace().collect::<Vec<_>>().join(" "));
            return block.child(under.pb(px(m::TIGHT / 2.0)).child(StringView::new(said).size(style::SMALL_SIZE).dim(true).lines(2)));
        }
        if !asked {
            return block;
        }
        if let Some(note) = &item.note {
            let room = width - left - m::SPACING;
            let flat = note.split_whitespace().collect::<Vec<_>>().join(" ");
            let words = StringView::new(flat).size(style::SMALL_SIZE).color(style::c(Tone::Warning.words_ink(&p)));
            let whole = self.tasks.model.whole.contains(&(showing.session.clone(), id));
            let long = note.lines().count() > NOTE_LINES || words.lines_at(room) > NOTE_LINES;
            if long && whole {
                under = under.child(div().w_full().flex().flex_col().children(note.lines().map(|line| {
                    StringView::new(if line.trim().is_empty() { " ".to_owned() } else { line.to_owned() }).size(style::SMALL_SIZE).color(style::c(Tone::Warning.words_ink(&p))).wrap(true)
                })));
            } else {
                under = under.child(words.lines(NOTE_LINES));
            }
            if long {
                let more = msg(TasksMsg::WholeNote(id));
                under = under.child(
                    div().flex().child(
                        LinkButton::new(if whole { "Less" } else { "More" })
                            .id(format!("{key}-more"))
                            .size(style::SMALL_SIZE)
                            .line(style::line_row(style::SMALL_SIZE))
                            .on_click(move |_, cx| more(&(), cx)),
                    ),
                );
            }
        }
        let button = |label: &'static str, what: &str| Button::new(label).id(format!("{key}-{what}")).small().enabled(editable);
        let mut answers = div().flex().flex_row().flex_wrap().gap(px(m::TIGHT));
        if open == Some(FieldFor::Answer(id)) {
            if let Some(field) = &self.tasks.field {
                let focused = field.is_focused(cx);
                under = under.child(
                    // (The box's edge is this view's to draw, as the keyboard comes and goes.)
                    div().w_full().h(px(58.0)).on_focus_changed(cx.listener(|_: &mut RexWindow, _: &bool, cx| cx.invalidate())).child(
                        ScrollView::new(&self.tasks.answer_scroll).auto_hide(true).focused(focused).background(p.document_background).child(
                            div().min_h(px(54.0)).flex().flex_col().px(px(m::TIGHT)).py(px(m::TIGHT / 2.0)).child(field).child(div().flex_1().on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|w: &mut RexWindow, _: &MouseDownEvent, cx| {
                                    if let Some(f) = &w.tasks.field {
                                        f.focus(cx);
                                        f.update(cx, |f, cx| f.caret_to_end(cx));
                                    }
                                }),
                            )),
                        ),
                    ),
                );
            }
            let (send, cancel) = (msg(TasksMsg::Entered), msg(TasksMsg::Cancel));
            answers = answers.child(button("Send Back", "send").default(true).on_click(move |_, cx| send(&(), cx))).child(button("Cancel", "cancel").on_click(move |_, cx| cancel(&(), cx)));
        } else {
            let (approve, back) = (msg(TasksMsg::Approve(id)), msg(TasksMsg::Begin(FieldFor::Answer(id))));
            answers = answers.child(button("Approve", "approve").on_click(move |_, cx| approve(&(), cx))).child(button("Send Back…", "send-back").on_click(move |_, cx| back(&(), cx)));
        }
        block.child(under.pb(px(m::TIGHT)).child(answers))
    }
}

/// A finished task's title: half faded into the panel, a step quieter
/// than secondary text, so that what is left to do stands out of a list
/// of mostly finished work. Never under 3:1.
fn done_ink(p: &olo_theme::Palette) -> Hsla {
    let half = olo_theme::mix(p.panel_text, p.panel_background, if p.mode == olo_theme::ThemeMode::Dark { 0.48 } else { 0.52 });
    style::c(olo_theme::readable(half, p.panel_background, 3.0))
}

/// The ink of what a row says beside its title, its marks too: secondary,
/// or the selection's own on the chosen row (`on_band`).
fn quiet_ink(p: &olo_theme::Palette, on_band: bool) -> Hsla {
    if on_band { style::c(style::selection_text(p, p.panel_text, true)) } else { style::secondary_text(p) }
}

/// A row's title, as wide as is left for it.
fn title_of(item: &Item, waits_within: bool, lit: Option<bool>, pressed: impl Fn(&MouseDownEvent, &mut olo_kit::WindowCx) + 'static) -> Element {
    let (title, done, doing) = (SharedString::from(item.title.clone()), item.state_now() == ItemState::Done, item.state_now() == ItemState::Doing);
    let mut says = state_words(item);
    if waits_within {
        says = format!("{says}, {}", olo_kit::words::tr("Needs you"));
    }
    let says = SharedString::from(says);
    let key = style::key((&title, done, doing, lit, &says));
    canvas(move |g, b| {
        let p = theme::palette();
        let ink = match lit {
            Some(true) => quiet_ink(&p, true),
            _ if done => done_ink(&p),
            _ => style::c(p.panel_text),
        };
        let font = style::ui_font(if doing { FontWeight::BOLD } else { FontWeight::NORMAL });
        style::label_fit(g, b.left(), b.center().y, style::Align::Left, title.clone(), style::PLAIN_SIZE, font, ink, b.size.width);
        g.agent(agent::Node {
            role: "ListItem",
            name: Some(title.clone()),
            value: Some(says.clone()),
            bounds: b,
            enabled: true,
            clickable: true,
            selected: Some(lit.is_some()),
            focused: lit == Some(true),
            ..Default::default()
        });
    })
    .paint_key(key)
    .h_full()
    .flex_1()
    .min_w_0()
    .on_mouse_down(MouseButton::Left, move |e, cx| {
        pressed(e, cx);
        cx.stop_propagation();
    })
}

/// Where a list that has nothing says so.
fn a_third_down(said: Element) -> Element {
    let room = || div().flex_1();
    let said = div().w_full().flex_shrink_0().child(said);
    div().flex_1().min_h_0().w_full().flex().flex_col().items_center().px(px(m::SPACING)).child(room()).child(said).child(room()).child(room())
}

/// In place of a board that isn't there: why, and what to do.
fn nothing_to_show(showing: &Showing, cx: &mut Cx<RexWindow>) -> Element {
    let host = &showing.host;
    let empty = |text: SharedString, detail: SharedString| EmptyState::new(text).icon("todo").detail(detail);
    let tr = |text: &'static str| SharedString::from(olo_kit::words::tr(text));
    match showing.stands {
        Stands::Ready => {
            let add = cx.msg(WinMsg::Tasks(TasksMsg::Begin(FieldFor::New(None))));
            empty(tr("No Tasks"), tr("Agents add their plan for this session here.")).action("Add Task", move |e: &ClickEvent, cx| add(e, cx))
        }
        Stands::NotYet => empty(tr("Tasks"), olo_kit::tr!("Asking {} for its tasks…", host).into()),
        Stands::Away => empty(olo_kit::tr!("Not connected to {}", host).into(), tr("Its tasks show again once it is connected.")),
        Stands::TooOld => empty(tr("Tasks Need an Update"), olo_kit::tr!("Olo’s helper on {} needs an update to show tasks.", host).into()),
        Stands::NoHelper => empty(tr("No Tasks Here"), olo_kit::tr!("Olo’s helper on {} isn’t answering, and it keeps the tasks.", host).into()),
        Stands::NoSsh => empty(tr("No Tasks Here"), tr("Tasks need a host reached over SSH.")),
        Stands::NoSession => empty(tr("No Session"), tr("Open a session to see its tasks.")),
    }
    .into_element()
}

/// The status bar's word of the board in front, "Tasks 2/6", which shows
/// and hides the sidebar.
pub fn status_button(board: &Board, height: f32, cx: &Cx<RexWindow>) -> Element {
    let (done, all) = board.progress();
    let waits = board.needs_person().len();
    let mut said = olo_kit::tr!("Tasks {}/{}", done, all);
    if waits > 0 {
        said = format!("{said} · {}", olo_kit::words::count(waits as u64, "1 needs you", "{n} need you"));
    }
    let width = f32::from(style::text_width(said.clone(), style::SMALL_SIZE, style::ui_font(FontWeight::NORMAL))).ceil();
    let (name, key) = (said.clone(), style::key((&said, waits > 0)));
    let toggle = cx.msg(WinMsg::Tasks(TasksMsg::Toggle));
    widgets::control("rex-tasks-status", width, height, move |g, b, s| {
        let p = theme::palette();
        let ink = match waits > 0 {
            true => style::c(olo_theme::readable(p.warning, p.panel_background, 4.5)),
            false if s.hovered || s.pressed => style::c(p.panel_text),
            false => style::secondary_text(&p),
        };
        style::label(g, b.left(), b.center().y, style::Align::Left, said.clone(), style::SMALL_SIZE, style::ui_font(FontWeight::NORMAL), ink);
    })
    .look(key)
    .agent("Button", name, None)
    .on_click(move |e: &ClickEvent, cx| toggle(e, cx))
    .into_element()
}

/// The demo's board at its stage (`OLO_REX_DEMO_TASKS`, and `@FILE` for one
/// that changes as it runs), for pictures and the lint.
pub fn follow_demo(w: &mut RexWindow, cx: &mut Cx<RexWindow>) {
    static LAST: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
    let Some(stage) = crate::asks::demo_stage("OLO_REX_DEMO_TASKS") else { return };
    if std::mem::replace(&mut *LAST.lock().unwrap_or_else(|e| e.into_inner()), stage.clone()) == stage {
        return;
    }
    let mut boards = crate::tasks::HostBoards::default();
    let told = demo_board(&stage).into_iter().collect();
    boards.told(olo_rex_link::agents::wire::BoardTold::Boards { boards: told });
    boards.known = match stage.as_str() {
        "too-old" => Known::TooOld,
        "no-helper" => Known::NoHelper,
        "waiting" => Known::NotYet,
        _ => Known::Boards,
    };
    crate::ui::the_hub().state.lock().unwrap_or_else(|e| e.into_inner()).boards.insert("local".into(), boards);
    crate::ui::redraw_tasks_window();
    w.tasks.side.set_collapsed(false);
    w.tasks.model = Model { filter: w.tasks.model.filter, ..Model::default() };
    w.tasks.field = None;
    if stage == "sending-back" {
        cx.send(WinMsg::Tasks(TasksMsg::Begin(FieldFor::Answer(ItemId { task: 1, step: Some(3) }))));
    }
}

fn demo_board(stage: &str) -> Option<Board> {
    use olo_rex_link::agents::board::{Claim, NewStep};
    if matches!(stage, "empty" | "too-old" | "no-helper" | "waiting") {
        return None;
    }
    let id = |s: &str| s.parse::<ItemId>().expect("a number of the demo's own");
    let step = |title: &str, mark| NewStep { title: title.into(), mark };
    let task = |title: &str, steps| Change::Add { title: title.into(), mark: Mark::None, under: None, after: None, steps };
    let claim = |n: &str, label: &str| Claim { window_id: n.into(), label: label.into(), ..Claim::default() };
    let mut changes = vec![
        task(
            "Task board",
            vec![
                step("Brainstorm", Mark::None),
                step("Write spec", Mark::None),
                step("Review spec", Mark::SignOff),
                step("Development", Mark::None),
                step("Review", Mark::None),
                step("Build and deploy", Mark::Supervise),
            ],
        ),
        task("Update icons", vec![step("Draw the marks", Mark::None), step("Check them at every scale", Mark::None)]),
        task("Answer the bug report about copying", Vec::new()),
        Change::Done { id: id("1.1") },
        Change::Done { id: id("1.2") },
        Change::Done { id: id("2.1") },
        Change::Done { id: id("2.2") },
    ];
    let note = "The design is in docs/specs/task-board.md. Please check how long a board is kept and who may tick a sign-off. The sidebar is drawn under “What it looks like”, and the list of what is left out is at the end, with a reason for each.";
    match stage {
        "needs-you" | "sending-back" => changes.push(Change::Ask { id: id("1.3"), note: Some(note.into()) }),
        "supervised" => changes.extend([
            Change::Done { id: id("1.3") },
            Change::Done { id: id("1.4") },
            Change::Done { id: id("1.5") },
            Change::Start { id: id("1.6"), take: false, claim: claim("win-1", "claude") },
        ]),
        "long" => changes.extend([
            Change::Edit { id: id("1"), title: "Keep every session’s plan where both the agents and the person can see it".into() },
            Change::Edit { id: id("1.4"), title: "Write the service, the command and the sidebar, then check each of them by itself".into() },
            Change::Start { id: id("1.4"), take: false, claim: claim("win-sub-1", "claude: Refactor the terminal’s renderer") },
            Change::Ask { id: id("1.3"), note: Some(format!("{note}\n\n{note}")) },
        ]),
        "sent-back" => changes.extend([Change::Ask { id: id("1.3"), note: None }, Change::SendBack { id: id("1.3"), note: "Say what happens when the host restarts.".into() }]),
        _ => changes.push(Change::Start { id: id("1.4"), take: false, claim: claim("win-sub-1", "API Audit") }),
    }
    changes
        .iter()
        .try_fold(Board::new("demo-main"), |board, change| board.apply(change, if matches!(change, Change::Start { .. } | Change::Ask { .. }) { Who::AGENT } else { Who::Person }).map(|(b, _)| b))
        .ok()
}

#[cfg(test)]
mod tests {
    use olo_rex_link::agents::board::NewStep;

    use super::*;

    fn id(s: &str) -> ItemId {
        s.parse().unwrap()
    }

    /// Two tasks, the first with a step, a sign-off and a last step.
    fn board() -> Board {
        let step = |title: &str, mark| NewStep { title: title.into(), mark };
        let steps = vec![step("Write spec", Mark::None), step("Review spec", Mark::SignOff), step("Ship", Mark::None)];
        let add = |title: &str, steps| Change::Add { title: title.into(), mark: Mark::None, under: None, after: None, steps };
        let board = Board::new("s1").apply(&add("Task board", steps), Who::AGENT).unwrap().0;
        board.apply(&add("Icons", Vec::new()), Who::AGENT).unwrap().0
    }

    fn of(board: &Board, stands: Stands) -> Showing {
        Showing { host_key: "local".into(), host: "studio".into(), session: "s1".into(), named: "main".into(), stands, board: Some(board.clone()), adding: Vec::new() }
    }

    fn made(showing: &Showing, change: Change) -> Showing {
        Showing { board: Some(showing.board.as_ref().unwrap().apply(&change, Who::Person).unwrap().0), ..showing.clone() }
    }

    #[test]
    fn typing_is_kept_when_an_agent_renames_the_item() {
        let (mut model, showing) = (Model::default(), of(&board(), Stands::Ready));
        assert_eq!(model.begin(FieldFor::Title(id("1.1")), &showing).as_deref(), Some("Write spec"));
        let renamed = made(&showing, Change::Edit { id: id("1.1"), title: "Write the long spec".into() });
        assert_eq!(model.caught_up(&renamed), None);
        assert_eq!(model.entered(" Write a short spec ", &renamed), Entered::Closed(Some(Change::Edit { id: id("1.1"), title: "Write a short spec".into() })));
        // Left as it is, nothing is sent; too long, it stays to be shortened.
        model.begin(FieldFor::Title(id("1.1")), &renamed);
        assert_eq!(model.entered("Write the long spec", &renamed), Entered::Closed(None));
        model.begin(FieldFor::New(None), &renamed);
        assert!(matches!(model.entered(&"x".repeat(400), &renamed), Entered::Kept(_)));
        assert!(model.open.is_some());
    }

    #[test]
    fn a_removed_item_closes_its_field_and_says_so() {
        let (mut model, showing) = (Model::default(), of(&board(), Stands::Ready));
        model.begin(FieldFor::Title(id("1.1")), &showing);
        assert!(model.caught_up(&made(&showing, Change::Remove { id: id("1.1") })).is_some());
        assert_eq!(model.open, None);
        // An answer another window gave first.
        let asked = made(&showing, Change::Ask { id: id("1.2"), note: None });
        assert!(model.begin(FieldFor::Answer(id("1.2")), &asked).is_some());
        assert!(model.caught_up(&made(&asked, Change::Approve { id: id("1.2") })).is_some());
        // The session's board of another window's host isn't this field's.
        model.begin(FieldFor::Title(id("1.1")), &showing);
        assert_eq!(model.caught_up(&Showing { session: "s2".into(), board: None, ..showing.clone() }), None);
        assert!(model.open.is_some());
    }

    #[test]
    fn a_disconnected_board_takes_no_edits() {
        let mut model = Model::default();
        let ready = of(&made(&of(&board(), Stands::Ready), Change::Done { id: id("2") }).board.unwrap(), Stands::Ready);
        model.begin(FieldFor::Title(id("1.1")), &ready);
        model.delete(id("2"), &ready);
        let away = Showing { stands: Stands::Away, ..ready };
        assert_eq!(model.tick(id("1.1"), &away), None);
        assert!(matches!(model.entered("Typed before it went away", &away), Entered::Kept(_)), "what is typed stays");
        assert_eq!(model.begin(FieldFor::New(None), &away), None);
        model.drag = Some(Drag { id: id("1.1"), from: Point::default(), to: Some((Some(id("1.3")), 0.0)) });
        assert_eq!(model.dropped(&away), None);
        for command in ["approve", "reopen", "mark-supervise", "delete"] {
            assert_eq!(model.chosen(id("1.1"), command, &away), None, "{command}");
        }
        assert_eq!(model.clear_done(&away), None);
        assert!(model.undo(false, &away).is_empty());
    }

    #[test]
    fn undo_brings_back_a_deleted_task_with_its_steps() {
        let (mut model, showing) = (Model::default(), of(&board(), Stands::Ready));
        let was = showing.board.clone().unwrap();
        let all = |showing: &Showing, changes: Vec<Change>| changes.into_iter().fold(showing.clone(), |s, c| made(&s, c));
        let gone = made(&showing, model.delete(id("1"), &showing).unwrap());
        assert_eq!(gone.board.as_ref().unwrap().tasks.len(), 1);
        let back = model.undo(false, &gone);
        let restored = all(&gone, back);
        assert_eq!(restored.board.as_ref().unwrap().tasks, was.tasks);
        let again = model.undo(true, &restored);
        assert_eq!(again, [Change::Remove { id: id("1") }]);

        // A step, put back where it stood; and all that Clear Done took.
        let showing = all(&gone, model.undo(false, &gone));
        let gone = made(&showing, model.delete(id("1.2"), &showing).unwrap());
        let showing = all(&gone, model.undo(false, &gone));
        assert_eq!(showing.board.as_ref().unwrap().tasks, was.tasks);
        let finished = all(&showing, vec![Change::Approve { id: id("1.2") }, Change::Done { id: id("1") }, Change::Done { id: id("2") }]);
        let cleared = made(&finished, model.clear_done(&finished).unwrap());
        assert!(cleared.board.as_ref().unwrap().tasks.is_empty());
        let back = model.undo(false, &cleared);
        assert_eq!(all(&cleared, back).board.unwrap().tasks, finished.board.unwrap().tasks);

        // An agent finishes another as it is clicked: that one stays, or Undo couldn't bring it back.
        let one = made(&showing, Change::Done { id: id("2") });
        let clear = model.clear_done(&one).unwrap();
        let both = all(&one, vec![Change::Approve { id: id("1.2") }, Change::Done { id: id("1") }]);
        assert_eq!(made(&both, clear).board.unwrap().tasks, both.board.unwrap().tasks[..1]);
    }

    #[test]
    fn a_row_is_dropped_where_its_line_shows() {
        let (mut model, showing) = (Model::default(), of(&board(), Stands::Ready));
        let spans = [(id("1.1"), 24.0, 48.0), (id("1.2"), 48.0, 120.0), (id("1.3"), 120.0, 144.0)];
        let mut dropped = |dragged: &str, y: f32| {
            let to = drop_at(&spans, y);
            model.drag = Some(Drag { id: id(dragged), from: Point::default(), to });
            (to.unwrap().1, model.dropped(&showing))
        };
        assert_eq!(dropped("1.3", 10.0), (24.0, Some(Change::Move { id: id("1.3"), after: None })));
        assert_eq!(dropped("1.1", 90.0), (120.0, Some(Change::Move { id: id("1.1"), after: Some(id("1.2")) })));
        // Back where it was: nothing to ask for.
        assert_eq!(dropped("1.2", 60.0).1, None);
        assert_eq!(dropped("1.2", 100.0).1, None);
    }

    /// What the list shows of `showing`, by number.
    fn seen(model: &Model, showing: &Showing) -> Vec<String> {
        let tasks = showing.board.as_ref().unwrap().tasks.iter().filter(|t| model.shows("s1", t));
        tasks.flat_map(|t| std::iter::once(t).chain(t.steps.iter().filter(|s| model.shows("s1", s)))).map(|i| i.id.to_string()).collect()
    }

    #[test]
    fn a_filter_shows_whose_tasks_they_are() {
        let (mut model, showing) = (Model::default(), of(&board(), Stands::Ready));
        let showing = [Change::Done { id: id("1.1") }, Change::Mark { id: id("1.3"), mark: Mark::Supervise }].into_iter().fold(showing, |s, c| made(&s, c));
        assert_eq!(seen(&model, &showing), ["1", "1.1", "1.2", "1.3", "2"]);
        // A sign-off is for review once it is asked for; till then it is nobody's to do.
        model.filter.whose = Whose::Mine;
        assert!(seen(&model, &showing).is_empty());
        let asked = made(&showing, Change::Ask { id: id("1.2"), note: None });
        assert_eq!(seen(&model, &asked), ["1", "1.2"]);
        model.filter.whose = Whose::Agents;
        assert_eq!(seen(&model, &asked), ["1", "1.1", "1.3", "2"]);
        model.filter.hide_done = true;
        assert_eq!(seen(&model, &asked), ["1", "1.3", "2"]);
        model.filter.whose = Whose::All;
        assert_eq!(seen(&model, &made(&asked, Change::Done { id: id("2") })), ["1", "1.2", "1.3"]);
    }

    #[test]
    fn what_is_typed_in_stays_in_sight() {
        let (mut model, showing) = (Model::default(), of(&board(), Stands::Ready));
        model.filter = Filter { whose: Whose::Mine, hide_done: true };
        let asked = made(&showing, Change::Ask { id: id("1.2"), note: None });
        model.begin(FieldFor::Title(id("1.2")), &asked);
        assert_eq!(seen(&model, &made(&asked, Change::Approve { id: id("1.2") })), ["1", "1.2"]);
        // A new one would be gone as it was entered: all show.
        model.begin(FieldFor::New(None), &asked);
        assert_eq!(model.filter, Filter { whose: Whose::All, hide_done: true });
        model.filter.whose = Whose::Agents;
        let done = ["1.1", "1.3"].into_iter().fold(asked, |s, i| made(&s, Change::Done { id: id(i) }));
        assert_eq!(seen(&model, &done), ["2"]);
        model.begin(FieldFor::New(Some(id("1"))), &done);
        assert_eq!(seen(&model, &done), ["1", "2"]);
    }

    /// Rows hidden between two that show are passed over, not counted as
    /// a move, and stay ahead of what is dropped first.
    #[test]
    fn a_row_is_dropped_among_those_that_show() {
        let (mut model, showing) = (Model::default(), of(&board(), Stands::Ready));
        model.filter.hide_done = true;
        let add = |title: &str| Change::Add { title: title.into(), mark: Mark::None, under: Some(id("1")), after: None, steps: Vec::new() };
        // 1.1 done, 1.2, 1.3 done, 1.4, 1.5.
        let showing = [add("Four"), add("Five"), Change::Done { id: id("1.1") }, Change::Done { id: id("1.3") }].into_iter().fold(showing, |s, c| made(&s, c));
        assert_eq!(seen(&model, &showing), ["1", "1.2", "1.4", "1.5", "2"]);
        let mut to = |dragged: &str, after: Option<&str>| {
            model.drag = Some(Drag { id: id(dragged), from: Point::default(), to: Some((after.map(id), 0.0)) });
            model.dropped(&showing)
        };
        assert_eq!(to("1.4", Some("1.2")), None, "only a hidden one stands between");
        assert_eq!(to("1.2", None), None, "already the first that shows");
        assert_eq!(to("1.5", None), Some(Change::Move { id: id("1.5"), after: Some(id("1.1")) }));
        assert_eq!(to("1.5", Some("1.2")), Some(Change::Move { id: id("1.5"), after: Some(id("1.2")) }));
        assert_eq!(to("1.2", Some("1.4")), Some(Change::Move { id: id("1.2"), after: Some(id("1.4")) }));
    }

    /// `key` pressed on what `model` shows of `showing`, and the row it is on then.
    fn pressed(model: &mut Model, key: &str, showing: &Showing) -> (Key, String) {
        let did = model.key(&Keystroke::parse(key).unwrap(), false, 3, showing);
        let on = model.on(&model.rows(showing), showing).unwrap().1.to_string();
        (did, on)
    }

    #[test]
    fn the_arrows_go_by_the_rows_that_show() {
        let (mut model, showing) = (Model::default(), of(&board(), Stands::Ready));
        let mut on = |keys: &[&str]| keys.iter().map(|k| pressed(&mut model, k, &showing).1).collect::<Vec<_>>();
        assert_eq!(on(&["down", "up", "up", "end", "down", "pageup", "home", "pagedown"]), ["1.1", "1", "1", "2", "2", "1.1", "1", "1.3"]);
        assert_eq!(on(&["left", "right", "right"]), ["1", "1.1", "1.1"]);
        model.filter.hide_done = true;
        let done = made(&showing, Change::Done { id: id("1.1") });
        assert_eq!(pressed(&mut model, "home", &done).1, "1");
        assert_eq!(pressed(&mut model, "down", &done).1, "1.2", "the finished one is hidden");
        // The window's shortcuts and what a list has no use for aren't its keys.
        for key in ["ctrl-shift-z", "ctrl-down", "x"] {
            assert_eq!(pressed(&mut model, key, &showing).0, Key::Other, "{key}");
        }
    }

    #[test]
    fn a_key_does_what_a_click_on_its_row_does() {
        let (mut model, showing) = (Model::default(), of(&board(), Stands::Ready));
        pressed(&mut model, "down", &showing);
        assert_eq!(pressed(&mut model, "space", &showing).0, Key::Do(TasksMsg::Tick(id("1.1"))));
        assert_eq!(pressed(&mut model, "enter", &showing).0, Key::Do(TasksMsg::Begin(FieldFor::Title(id("1.1")))));
        assert_eq!(pressed(&mut model, "shift-f10", &showing).0, Key::Menu(1, id("1.1")));
        assert_eq!(pressed(&mut model, "delete", &showing).0, Key::Do(TasksMsg::Chose(id("1.1"), "delete".into())));
        assert_eq!(model.key(&Keystroke::parse("delete").unwrap(), true, 3, &showing), Key::Taken, "held down, it takes one row and no more");
        // Its row gone, the one that came up is next; its task folded over it, the task.
        let gone = made(&showing, Change::Remove { id: id("1.1") });
        assert_eq!(pressed(&mut model, "x", &gone).1, "1.2");
        assert_eq!(pressed(&mut model, "left", &showing).1, "1");
        assert_eq!(pressed(&mut model, "left", &showing).0, Key::Do(TasksMsg::Fold(id("1"))));
        pressed(&mut model, "end", &showing);
        pressed(&mut model, "up", &showing);
        model.fold("s1", showing.item(id("1")).unwrap());
        assert_eq!(pressed(&mut model, "x", &showing).1, "1");
        assert_eq!(pressed(&mut model, "right", &showing).0, Key::Do(TasksMsg::Fold(id("1"))));
        // Another session's list begins at its top.
        pressed(&mut model, "end", &showing);
        assert_eq!(pressed(&mut model, "x", &Showing { session: "s2".into(), ..showing }).1, "1");
    }

    #[test]
    fn a_finished_task_folds_unless_the_person_opened_it() {
        let (mut model, showing) = (Model::default(), of(&board(), Stands::Ready));
        let task = |s: &Showing| s.item(id("1")).unwrap().clone();
        assert!(!model.folded("s1", &task(&showing)));
        let done = made(&made(&showing, Change::Approve { id: id("1.2") }), Change::Done { id: id("1") });
        assert!(model.folded("s1", &task(&done)));
        model.fold("s1", &task(&done));
        assert!(!model.folded("s1", &task(&done)));
        assert_eq!(model.saved_folds(), [("s1".to_owned(), 1, false)]);
    }

    #[test]
    fn all_fold_and_open_at_once() {
        let steps = vec![NewStep { title: "Draw".into(), mark: Mark::None }];
        let more = Change::Add { title: "Sounds".into(), mark: Mark::None, under: None, after: None, steps };
        let asked = board().apply(&Change::Ask { id: id("1.2"), note: None }, Who::AGENT).unwrap().0;
        let showing = made(&of(&asked, Stands::Ready), more);
        let mut model = Model::default();
        assert_eq!(model.folds_left(&showing), (true, false), "a task with no steps has nothing to fold");
        let waits = |m: &Model| showing.board.as_ref().unwrap().tasks.iter().filter(|t| m.waits_within("s1", t)).map(|t| t.id).collect::<Vec<_>>();
        assert_eq!(waits(&model), []);
        model.fold_all(true, &showing);
        assert_eq!(waits(&model), [id("1")], "the step that waits is out of sight, and its task says so");
        assert_eq!((model.rows(&showing), model.folds_left(&showing)), (vec![id("1"), id("2"), id("3")], (false, true)));
        // One opened again, and both are there to choose.
        model.fold("s1", showing.item(id("3")).unwrap());
        assert_eq!(model.folds_left(&showing), (true, true));
        model.fold_all(false, &showing);
        assert_eq!((model.rows(&showing).len(), model.folds_left(&showing)), (7, (true, false)));
        // A finished one opens too, and what a filter hides stays as it is.
        let done = made(&showing, Change::Done { id: id("3") });
        model.fold_all(false, &done);
        assert!(!model.folded("s1", done.item(id("3")).unwrap()));
        model.filter.hide_done = true;
        model.fold_all(true, &done);
        assert!(!model.folded("s1", done.item(id("3")).unwrap()));
        assert_eq!(model.folds_left(&of(&Board::new("s1"), Stands::Ready)), (false, false));
    }

    #[test]
    fn a_task_stays_open_while_a_field_under_it_is() {
        for what in [FieldFor::New(Some(id("1"))), FieldFor::Title(id("1.3"))] {
            let mut model = Model::default();
            let almost = [Change::Done { id: id("1.1") }, Change::Done { id: id("1.2") }].into_iter().fold(of(&board(), Stands::Ready), |s, c| made(&s, c));
            assert!(model.begin(what, &almost).is_some());
            let done = made(&almost, Change::Done { id: id("1.3") });
            let task = done.item(id("1")).unwrap();
            assert_eq!((model.caught_up(&done), task.state_now()), (None, ItemState::Done));
            assert!(!model.folded("s1", task), "{what:?} is under a fold");
            model.open = None;
            assert!(model.folded("s1", task));
        }
    }

    /// Its box is an answer, which the host refuses where another window
    /// has sent it back meanwhile.
    #[test]
    fn the_box_of_a_step_that_waits_approves_it() {
        let showing = of(&board(), Stands::Ready);
        let asked = made(&showing, Change::Ask { id: id("1.2"), note: None });
        assert_eq!(Model::default().tick(id("1.2"), &asked), Some(Change::Approve { id: id("1.2") }));
    }
}
