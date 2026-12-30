//! A session's task board: what `olo task` and the tasks sidebar of Olo
//! Rex Client change, and every rule about who may change what.
//!
//! The agents service keeps the boards (`agentd/tasks.rs`) and applies
//! each change with [`Board::apply`]. The desktop applies its own edits
//! with the same function to show them before the service has answered.
//! Nothing here reads a file, a clock or a socket.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// The most tasks and steps on one board, together.
pub const ITEMS_MOST: usize = 200;
/// The most characters in a title.
pub const TITLE_MOST: usize = 300;
/// The most characters in a note.
pub const NOTE_MOST: usize = 2000;

/// A task's number (`3`), or a step's under it (`3.2`). Never used again
/// on its board once given.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub struct ItemId {
    pub task: u32,
    pub step: Option<u32>,
}

impl fmt::Display for ItemId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.step {
            Some(step) => write!(f, "{}.{step}", self.task),
            None => write!(f, "{}", self.task),
        }
    }
}

impl From<ItemId> for String {
    fn from(id: ItemId) -> Self {
        id.to_string()
    }
}

impl TryFrom<String> for ItemId {
    type Error = String;
    fn try_from(raw: String) -> Result<Self, String> {
        raw.parse()
    }
}

impl FromStr for ItemId {
    type Err = String;
    fn from_str(raw: &str) -> Result<Self, String> {
        let number = |s: &str| if s.bytes().all(|b| b.is_ascii_digit()) { s.parse::<u32>().ok().filter(|n| *n > 0) } else { None };
        let parsed = match raw.split_once('.') {
            Some((task, step)) => number(task).zip(number(step)).map(|(task, step)| ItemId { task, step: Some(step) }),
            None => number(raw).map(|task| ItemId { task, step: None }),
        };
        parsed.ok_or_else(|| format!("`{raw}` is not a task's number (such as 3) or a step's (such as 3.2)"))
    }
}

impl ItemId {
    /// `Task 3`, or `Step 3.2`.
    fn named(self) -> String {
        format!("{} {self}", if self.step.is_some() { "Step" } else { "Task" })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemState {
    #[default]
    Todo,
    Doing,
    Done,
}

/// What an item asks of the person.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mark {
    #[default]
    None,
    /// Only the person ticks it.
    SignOff,
    /// The person wants to watch it being done.
    Supervise,
}

/// How a sign-off stands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Review {
    /// Not asked for yet.
    #[default]
    None,
    /// It waits for the person.
    Asked,
    Approved,
    SentBack,
}

/// The tab that works on an item.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    pub window_id: String,
    #[serde(default)]
    pub block_id: String,
    #[serde(default)]
    pub label: String,
    /// Whose end frees it, though the tab stays open. None where the
    /// service couldn't tell: such a claim is the tab's until it closes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder: Option<Holder>,
}

/// The process behind a claim: the agent that asked for it, or its pane's
/// own program where a person or a script did. Never `olo task` itself,
/// which ends as it is answered.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Holder {
    pub pid: i32,
    /// When it began, in clock ticks since `boot`: another process given
    /// its number later began at another time.
    pub began: u64,
    /// The kernel's ID of the boot it ran in.
    pub boot: String,
}

/// A task, or a step of one (whose own `steps` is empty).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub id: ItemId,
    pub title: String,
    /// Its own state. A task with steps goes by theirs: [`Item::state_now`].
    #[serde(default)]
    pub state: ItemState,
    #[serde(default)]
    pub mark: Mark,
    /// The person wrote it: only they rename it or take it away.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_person: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim: Option<Claim>,
    #[serde(default)]
    pub review: Review,
    /// What the agent said when it asked for the sign-off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// What the person said when they sent it back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    /// The number its next step gets.
    #[serde(default = "one")]
    pub next_step: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<Item>,
}

fn one() -> u32 {
    1
}

impl Item {
    fn new(id: ItemId, title: String, mark: Mark, by_person: bool) -> Self {
        Self { id, title, state: ItemState::Todo, mark, by_person, claim: None, review: Review::None, note: None, answer: None, next_step: 1, steps: Vec::new() }
    }

    /// How it stands: by its steps where it has any.
    pub fn state_now(&self) -> ItemState {
        if self.steps.is_empty() {
            self.state
        } else if self.steps.iter().all(|s| s.state == ItemState::Done) {
            ItemState::Done
        } else if self.steps.iter().all(|s| s.state == ItemState::Todo) {
            ItemState::Todo
        } else {
            ItemState::Doing
        }
    }

    /// Itself, or its steps where it has any: what is worked on and counted.
    pub fn leaves(&self) -> &[Item] {
        if self.steps.is_empty() { std::slice::from_ref(self) } else { &self.steps }
    }

    fn leaves_mut(&mut self) -> &mut [Item] {
        if self.steps.is_empty() { std::slice::from_mut(self) } else { &mut self.steps }
    }

    fn finish(&mut self) {
        self.state = ItemState::Done;
        self.claim = None;
        if self.mark == Mark::SignOff {
            self.review = Review::Approved;
            self.answer = None;
        }
    }

    fn start_over(&mut self) {
        (self.state, self.claim, self.review, self.note, self.answer) = (ItemState::Todo, None, Review::None, None, None);
    }

    /// Its tab or its agent has gone: to do again, but for a sign-off that waits.
    fn let_go(&mut self) {
        if self.claim.take().is_some() && self.state == ItemState::Doing && self.review != Review::Asked {
            self.state = ItemState::Todo;
        }
    }
}

/// One session's board.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Board {
    pub session_id: String,
    /// One more at each change.
    #[serde(default)]
    pub revision: u64,
    /// The number the next task gets.
    #[serde(default = "one")]
    pub next_task: u32,
    #[serde(default)]
    pub tasks: Vec<Item>,
    /// Since when Rex hasn't listed its session (Unix milliseconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unlisted_since_ms: Option<u64>,
}

/// A step given with the task it is added in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewStep {
    pub title: String,
    #[serde(default)]
    pub mark: Mark,
}

/// Who asks for a change: an agent (`olo task`), or the person (the
/// sidebar).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Who<'a> {
    Agent {
        /// The tabs whose claims are its to change: its own, and those of
        /// the agents it started.
        tabs: &'a [String],
        /// It said `--take`: another tab's too.
        take: bool,
    },
    Person,
}

impl Who<'_> {
    /// An agent with no claims.
    pub const AGENT: Who<'static> = Who::Agent { tabs: &[], take: false };

    /// Refused where one of `items` is another tab's.
    fn may_change(self, items: &[Item]) -> Result<(), Refusal> {
        let Who::Agent { tabs, take: false } = self else { return Ok(()) };
        for item in items {
            if let Some(theirs) = item.claim.as_ref().filter(|c| !tabs.contains(&c.window_id)) {
                return refuse(format!("{} is claimed by {}. Say `--take` as well to change it all the same.", item.id.named(), theirs.label));
            }
        }
        Ok(())
    }
}

/// A change asked for. An `after` names the item of the same level it
/// comes after.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum Change {
    /// A task, or a step `under` one. With no `after`, it comes last.
    Add {
        title: String,
        #[serde(default)]
        mark: Mark,
        #[serde(default)]
        under: Option<ItemId>,
        #[serde(default)]
        after: Option<ItemId>,
        #[serde(default)]
        steps: Vec<NewStep>,
    },
    /// Claim it. `take` takes it from the tab that has it.
    Start {
        id: ItemId,
        #[serde(default)]
        take: bool,
        claim: Claim,
    },
    Done {
        id: ItemId,
    },
    Reopen {
        id: ItemId,
    },
    Edit {
        id: ItemId,
        title: String,
    },
    Mark {
        id: ItemId,
        mark: Mark,
    },
    Remove {
        id: ItemId,
    },
    /// With no `after`, it comes first in its level.
    Move {
        id: ItemId,
        #[serde(default)]
        after: Option<ItemId>,
    },
    /// A sign-off is ready for the person.
    Ask {
        id: ItemId,
        #[serde(default)]
        note: Option<String>,
    },
    Approve {
        id: ItemId,
    },
    SendBack {
        id: ItemId,
        #[serde(default)]
        note: String,
    },
    /// Takes away those of `ids`, the tasks the person saw finished, that
    /// still are.
    ClearDone {
        ids: Vec<ItemId>,
    },
    /// Brings back what `Remove` took. With no `after`, it comes first.
    Restore {
        item: Box<Item>,
        #[serde(default)]
        after: Option<ItemId>,
    },
}

/// Why a change wasn't made, in words for whoever asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal(pub String);

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refusal {}

fn refuse<T>(why: impl Into<String>) -> Result<T, Refusal> {
    Err(Refusal(why.into()))
}

/// What an agent can take up next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    /// The first open item nobody has claimed.
    Step(ItemId),
    /// Nothing is free, and this waits for the person.
    WaitsForPerson(ItemId),
    Nothing,
}

const ANSWERED: &str = "This step has already been answered.";

impl Board {
    pub fn new(session_id: &str) -> Self {
        Self { session_id: session_id.to_owned(), revision: 0, next_task: 1, tasks: Vec::new(), unlisted_since_ms: None }
    }

    pub fn item(&self, id: ItemId) -> Option<&Item> {
        let task = self.tasks.iter().find(|t| t.id.task == id.task)?;
        if id.step.is_some() { task.steps.iter().find(|s| s.id == id) } else { Some(task) }
    }

    fn item_mut(&mut self, id: ItemId) -> Result<&mut Item, Refusal> {
        let found = match self.tasks.iter_mut().find(|t| t.id.task == id.task) {
            Some(task) if id.step.is_some() => task.steps.iter_mut().find(|s| s.id == id),
            task => task,
        };
        found.ok_or_else(|| Refusal(format!("There is no {} on this board; it may have been removed.", id.named().to_lowercase())))
    }

    /// The list `id` is in: the tasks, or its task's steps.
    fn level_mut(&mut self, id: ItemId) -> Result<&mut Vec<Item>, Refusal> {
        match id.step {
            Some(_) => Ok(&mut self.item_mut(ItemId { task: id.task, step: None })?.steps),
            None => Ok(&mut self.tasks),
        }
    }

    fn items(&self) -> usize {
        self.tasks.iter().map(|t| 1 + t.steps.len()).sum()
    }

    pub fn next(&self) -> Next {
        let open = || self.tasks.iter().flat_map(Item::leaves).filter(|i| i.state != ItemState::Done);
        if let Some(free) = open().find(|i| i.claim.is_none() && i.review != Review::Asked) {
            return Next::Step(free.id);
        }
        open().find(|i| i.review == Review::Asked).map_or(Next::Nothing, |i| Next::WaitsForPerson(i.id))
    }

    /// The claims on it.
    pub fn claims(&self) -> impl Iterator<Item = &Claim> {
        self.tasks.iter().flat_map(Item::leaves).filter_map(|i| i.claim.as_ref())
    }

    /// How many are done, of how many: steps, and tasks that have none.
    pub fn progress(&self) -> (usize, usize) {
        let leaves = || self.tasks.iter().flat_map(Item::leaves);
        (leaves().filter(|i| i.state == ItemState::Done).count(), leaves().count())
    }

    /// The sign-offs that wait for the person.
    pub fn needs_person(&self) -> Vec<ItemId> {
        self.tasks.iter().flat_map(Item::leaves).filter(|i| i.review == Review::Asked).map(|i| i.id).collect()
    }

    /// The board with the claims that have `gone` free again; none where
    /// there are none.
    pub fn release(&self, gone: impl Fn(&Claim) -> bool) -> Option<Board> {
        let theirs = |i: &Item| i.claim.as_ref().is_some_and(&gone);
        if !self.tasks.iter().flat_map(Item::leaves).any(theirs) {
            return None;
        }
        let mut board = self.clone();
        board.tasks.iter_mut().flat_map(Item::leaves_mut).filter(|i| theirs(i)).for_each(Item::let_go);
        board.revision += 1;
        Some(board)
    }

    /// The board with `change` made by `who`, and the items it added, in
    /// order; or why it isn't made. This board is left as it was.
    pub fn apply(&self, change: &Change, who: Who) -> Result<(Board, Vec<ItemId>), Refusal> {
        let mut board = self.clone();
        let made = board.make(change, who)?;
        board.revision += 1;
        Ok((board, made))
    }

    fn make(&mut self, change: &Change, who: Who) -> Result<Vec<ItemId>, Refusal> {
        let agent = who != Who::Person;
        match change {
            Change::Add { title, mark, under, after, steps } => return self.add(title, *mark, *under, *after, steps, who),
            Change::Start { id, take, claim } => {
                let item = self.item_mut(*id)?;
                if !item.steps.is_empty() {
                    return refuse(format!("{} has steps. Start one of its steps.", id.named()));
                }
                if item.state == ItemState::Done {
                    return refuse(format!("{} is done already. `olo task reopen {id}` opens it again.", id.named()));
                }
                if item.review == Review::Asked {
                    return refuse(format!("{} waits for the person's answer. Run `olo task wait {id}`.", id.named()));
                }
                if let Some(theirs) = item.claim.as_ref().filter(|c| c.window_id != claim.window_id && !take) {
                    return refuse(format!("{} is claimed by {}. `olo task start {id} --take` takes it over.", id.named(), theirs.label));
                }
                item.state = ItemState::Doing;
                item.claim = Some(Claim { label: clean_line(&claim.label), ..claim.clone() });
            }
            Change::Done { id } => {
                let item = self.item_mut(*id)?;
                if agent && let Some(theirs) = item.leaves().iter().find(|i| i.mark == Mark::SignOff && (i.id == *id || i.review != Review::Approved)) {
                    let at = theirs.id;
                    return refuse(format!("{} is the person's to tick. Run `olo task ask {at}`, then `olo task wait {at}`.", at.named()));
                }
                who.may_change(item.leaves())?;
                // (An agent that waits takes an approval as leave to go on:
                // only the sign-off's own box or Approve gives one.)
                if let Some(open) = item.steps.iter().find(|s| s.mark == Mark::SignOff && s.review != Review::Approved) {
                    return refuse(format!("Answer the sign-off “{}” first.", open.title));
                }
                item.leaves_mut().iter_mut().filter(|i| i.state != ItemState::Done).for_each(Item::finish);
            }
            Change::Reopen { id } => {
                let item = self.item_mut(*id)?;
                if agent && let Some(theirs) = item.leaves().iter().find(|i| i.mark == Mark::SignOff && (i.id == *id || i.state == ItemState::Done)) {
                    return refuse(format!("{} is a sign-off: only the person can reopen it.", theirs.id.named()));
                }
                who.may_change(std::slice::from_ref(item))?;
                if item.steps.is_empty() {
                    item.start_over();
                } else {
                    item.steps.iter_mut().filter(|s| s.state == ItemState::Done).for_each(Item::start_over);
                }
            }
            Change::Edit { id, title } => {
                let title = title_of(title)?;
                let item = self.item_mut(*id)?;
                if agent && matches!(item.review, Review::Asked | Review::Approved) {
                    return refuse(format!("{} is what the person was asked to sign off: only they can change its title now.", id.named()));
                }
                if agent && item.by_person {
                    return refuse(format!("{} was written by the person: only they can change its title.", id.named()));
                }
                who.may_change(std::slice::from_ref(item))?;
                item.title = title;
            }
            Change::Mark { id, mark } => self.mark(*id, *mark, who)?,
            Change::Remove { id } => {
                let item = self.item_mut(*id)?;
                if agent && let Some(theirs) = item.leaves().iter().find(|i| i.mark == Mark::SignOff) {
                    return refuse(format!("{} is a sign-off: only the person can remove it.", theirs.id.named()));
                }
                if agent && let Some(theirs) = std::iter::once(&*item).chain(&item.steps).find(|i| i.by_person) {
                    return refuse(format!("{} was written by the person: only they can remove it.", theirs.id.named()));
                }
                who.may_change(item.leaves())?;
                self.level_mut(*id)?.retain(|i| i.id != *id);
            }
            Change::Move { id, after } => {
                if agent {
                    return refuse("Only the person can reorder the board.");
                }
                let item = self.item_mut(*id)?.clone();
                let level = self.level_mut(*id)?;
                if *after == Some(*id) {
                    return Ok(Vec::new());
                }
                level.retain(|i| i.id != *id);
                put(level, item, *after)?;
            }
            Change::Ask { id, note } => {
                let note = note_of(note.as_deref().unwrap_or_default())?;
                let item = self.item_mut(*id)?;
                if item.mark != Mark::SignOff {
                    return refuse(format!("{} is no sign-off. `olo task mark {id} sign-off` makes it one.", id.named()));
                }
                if item.state == ItemState::Done {
                    return refuse(format!("{} is approved already.", id.named()));
                }
                // (An answer on its way would be to a note the person never read.)
                if item.review == Review::Asked && item.note != note {
                    return refuse(format!("{} waits for the person's answer already. Run `olo task wait {id}`. To ask something else, tell them to send it back first.", id.named()));
                }
                (item.state, item.review, item.note, item.answer) = (ItemState::Doing, Review::Asked, note, None);
            }
            Change::Approve { id } => {
                let item = self.answered(*id, agent)?;
                item.finish();
            }
            Change::SendBack { id, note } => {
                let note = note_of(note)?;
                let item = self.answered(*id, agent)?;
                if item.review != Review::Asked {
                    return refuse(format!("{} isn't waiting for an answer.", id.named()));
                }
                (item.state, item.review, item.answer) = (ItemState::Doing, Review::SentBack, note);
            }
            Change::ClearDone { ids } => {
                if agent {
                    return refuse("Only the person can clear the board.");
                }
                self.tasks.retain(|t| t.state_now() != ItemState::Done || !ids.contains(&t.id));
            }
            Change::Restore { item, after } => {
                if agent {
                    return refuse("Only the person can bring back what was removed.");
                }
                self.restore(item, *after)?;
            }
        }
        Ok(Vec::new())
    }

    /// Item `id`, where the person answers it and it has no answer yet.
    fn answered(&mut self, id: ItemId, agent: bool) -> Result<&mut Item, Refusal> {
        let item = self.item_mut(id)?;
        if agent {
            return refuse(format!("{} is the person's to answer.", id.named()));
        }
        if item.mark != Mark::SignOff {
            return refuse(format!("{} is no sign-off.", id.named()));
        }
        if matches!(item.review, Review::Approved | Review::SentBack) {
            return refuse(ANSWERED);
        }
        Ok(item)
    }

    fn mark(&mut self, id: ItemId, mark: Mark, who: Who) -> Result<(), Refusal> {
        let agent = who != Who::Person;
        let item = self.item_mut(id)?;
        if item.mark == mark {
            return Ok(());
        }
        if agent && item.mark != Mark::None {
            return refuse(format!("Only the person can take the mark off {}.", id.named().to_lowercase()));
        }
        if mark == Mark::SignOff {
            if !item.steps.is_empty() {
                return refuse(format!("{} has steps, and a sign-off is a single step. Mark one of them.", id.named()));
            }
            if agent && item.state == ItemState::Done {
                return refuse(format!("{} is done already, with no sign-off.", id.named()));
            }
        }
        who.may_change(std::slice::from_ref(item))?;
        let was = std::mem::replace(&mut item.mark, mark);
        if was == Mark::SignOff {
            (item.review, item.note, item.answer) = (Review::None, None, None);
            if item.state == ItemState::Doing && item.claim.is_none() {
                item.state = ItemState::Todo;
            }
        }
        if mark == Mark::SignOff && item.state == ItemState::Done {
            item.review = Review::Approved;
        }
        Ok(())
    }

    fn room_for(&self, more: usize) -> Result<(), Refusal> {
        if self.items() + more > ITEMS_MOST {
            return refuse(format!("A board holds {ITEMS_MOST} tasks and steps. Remove some first, or clear the finished ones."));
        }
        Ok(())
    }

    fn add(&mut self, title: &str, mark: Mark, under: Option<ItemId>, after: Option<ItemId>, steps: &[NewStep], who: Who) -> Result<Vec<ItemId>, Refusal> {
        let by_person = who == Who::Person;
        let title = title_of(title)?;
        self.room_for(1 + steps.len())?;
        if !steps.is_empty() && under.is_some() {
            return refuse("A step can't have steps of its own.");
        }
        if !steps.is_empty() && mark == Mark::SignOff {
            return refuse("A sign-off is a single step: mark one of the steps instead of the task.");
        }
        let mut made = Vec::with_capacity(1 + steps.len());
        let (item, level) = match under {
            Some(parent) => {
                if parent.step.is_some() {
                    return refuse(format!("{} can't have steps of its own.", parent.named()));
                }
                let task = self.item_mut(parent)?;
                if task.mark == Mark::SignOff {
                    return refuse(format!("{} is a sign-off, and a sign-off is a single step.", parent.named()));
                }
                if task.steps.is_empty() {
                    who.may_change(std::slice::from_ref(task))?;
                    // (From now on it stands as its steps do.)
                    task.start_over();
                }
                let item = Item::new(ItemId { task: parent.task, step: Some(task.next_step) }, title, mark, by_person);
                task.next_step += 1;
                (item, &mut task.steps)
            }
            None => {
                let mut item = Item::new(ItemId { task: self.next_task, step: None }, title, mark, by_person);
                self.next_task += 1;
                for step in steps {
                    let id = ItemId { task: item.id.task, step: Some(item.next_step) };
                    item.next_step += 1;
                    item.steps.push(Item::new(id, title_of(&step.title)?, step.mark, by_person));
                }
                (item, &mut self.tasks)
            }
        };
        made.push(item.id);
        made.extend(item.steps.iter().map(|s| s.id));
        let last = level.last().map(|i| i.id);
        put(level, item, after.or(last))?;
        Ok(made)
    }

    fn restore(&mut self, item: &Item, after: Option<ItemId>) -> Result<(), Refusal> {
        self.room_for(1 + item.steps.len())?;
        let mut item = item.clone();
        item.title = title_of(&item.title)?;
        item.leaves_mut().iter_mut().for_each(Item::let_go);
        item.claim = None;
        // (Only what this board once gave a number to: numbers are never used twice.)
        let known = match item.id.step {
            Some(step) => item.steps.is_empty() && step < self.item_mut(ItemId { task: item.id.task, step: None })?.next_step,
            None => item.id.task < self.next_task && item.steps.iter().all(|s| s.steps.is_empty() && s.id.task == item.id.task && s.id.step.is_some_and(|n| n < item.next_step)),
        };
        let level = self.level_mut(item.id)?;
        if !known || level.iter().any(|i| i.id == item.id) {
            return refuse(format!("{} can't be brought back to this board.", item.id.named()));
        }
        // (What it stood after may have gone meanwhile: it comes last then.)
        let after = after.map(|a| if level.iter().any(|i| i.id == a) { a } else { level.last().map_or(a, |l| l.id) });
        if level.is_empty() {
            level.push(item);
            return Ok(());
        }
        put(level, item, after)
    }
}

/// `item` into its level, after `after`; first with none.
fn put(level: &mut Vec<Item>, item: Item, after: Option<ItemId>) -> Result<(), Refusal> {
    let at = match after {
        None => 0,
        Some(after) => match level.iter().position(|i| i.id == after) {
            Some(at) => at + 1,
            None => return refuse(format!("{} isn't in the same list.", after.named())),
        },
    };
    level.insert(at, item);
    Ok(())
}

/// `raw` without terminal escape sequences, control characters but the
/// newline, and the characters that turn text's direction round.
fn clean(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        // (ESC and what follows it, or its one-character form.)
        let opened = match c {
            '\x1b' => chars.next_if(|n| *n != '\n' && *n != '\x1b'),
            '\u{9b}' => Some('['),
            '\u{9d}' => Some(']'),
            '\u{90}' | '\u{98}' | '\u{9e}' | '\u{9f}' => Some('P'),
            '\r' if chars.peek() == Some(&'\n') => continue,
            '\r' => {
                out.push('\n');
                continue;
            }
            '\t' => {
                out.push(' ');
                continue;
            }
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => continue,
            c if c.is_control() && c != '\n' => continue,
            c => {
                out.push(c);
                continue;
            }
        };
        match opened {
            Some('[') => {
                while chars.next_if(|n| ('\x20'..='\x3f').contains(n)).is_some() {}
                chars.next_if(|n| ('\x40'..='\x7e').contains(n));
            }
            // (A string ends at BEL or ST, or with its line where it never ends.)
            Some(']' | 'P' | 'X' | '^' | '_') => {
                while let Some(n) = chars.next_if(|n| *n != '\n') {
                    if n == '\x07' || n == '\u{9c}' || (n == '\x1b' && chars.next_if_eq(&'\\').is_some()) {
                        break;
                    }
                }
            }
            Some('\x20'..='\x2f') => {
                while chars.next_if(|n| ('\x20'..='\x2f').contains(n)).is_some() {}
                chars.next_if(|n| ('\x30'..='\x7e').contains(n));
            }
            _ => {}
        }
    }
    out
}

/// `raw` as one clean line.
fn clean_line(raw: &str) -> String {
    clean(raw).split_whitespace().collect::<Vec<_>>().join(" ")
}

fn title_of(raw: &str) -> Result<String, Refusal> {
    let title = clean_line(raw);
    if title.is_empty() {
        return refuse("A task needs a title.");
    }
    if title.chars().count() > TITLE_MOST {
        return refuse(format!("A title has {TITLE_MOST} characters at most."));
    }
    Ok(title)
}

fn note_of(raw: &str) -> Result<Option<String>, Refusal> {
    let note = clean(raw).trim().to_owned();
    if note.chars().count() > NOTE_MOST {
        return refuse(format!("A note has {NOTE_MOST} characters at most."));
    }
    Ok(Some(note).filter(|n| !n.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(s: &str) -> ItemId {
        s.parse().unwrap()
    }

    fn ids(made: &[ItemId]) -> Vec<String> {
        made.iter().map(ItemId::to_string).collect()
    }

    fn step(title: &str, mark: Mark) -> NewStep {
        NewStep { title: title.into(), mark }
    }

    fn add(title: &str, under: Option<&str>) -> Change {
        Change::Add { title: title.into(), mark: Mark::None, under: under.map(id), after: None, steps: Vec::new() }
    }

    fn start(at: &str, window: &str, take: bool) -> Change {
        Change::Start { id: id(at), take, claim: Claim { window_id: window.into(), block_id: format!("{window}-pane"), label: format!("tab {window}"), holder: None } }
    }

    /// `board` after `change`, which must be let through.
    fn did(board: &Board, change: Change, who: Who) -> Board {
        board.apply(&change, who).unwrap_or_else(|why| panic!("{change:?} by {who:?}: {why}")).0
    }

    /// Why `change` was refused.
    fn refused(board: &Board, change: Change, who: Who) -> String {
        match board.apply(&change, who) {
            Err(why) => why.0,
            Ok(_) => panic!("{change:?} by {who:?} was let through"),
        }
    }

    /// 1 Task board: 1.1 Brainstorm, 1.2 Review spec (sign-off), 1.3 Development.
    fn feature() -> Board {
        let steps = vec![step("Brainstorm", Mark::None), step("Review spec", Mark::SignOff), step("Development", Mark::None)];
        let (board, made) = Board::new("s1").apply(&Change::Add { title: "Task board".into(), mark: Mark::None, under: None, after: None, steps }, Who::AGENT).unwrap();
        assert_eq!(ids(&made), ["1", "1.1", "1.2", "1.3"]);
        board
    }

    fn ask(at: &str, note: Option<&str>) -> Change {
        Change::Ask { id: id(at), note: note.map(Into::into) }
    }

    #[test]
    fn a_features_steps_are_added_in_one_go() {
        let board = feature();
        assert_eq!(board.item(id("1.2")).map(|i| (i.title.as_str(), i.mark)), Some(("Review spec", Mark::SignOff)));
        refused(&board, add("Deeper", Some("1.1")), Who::AGENT);
        // (A step taken away keeps its number to itself; one put after another stands there.)
        let board = did(&board, Change::Remove { id: id("1.2") }, Who::Person);
        let (board, made) = board.apply(&Change::Add { title: "Deploy".into(), mark: Mark::None, under: Some(id("1")), after: Some(id("1.1")), steps: Vec::new() }, Who::AGENT).unwrap();
        assert_eq!(ids(&made), ["1.4"]);
        assert_eq!(board.tasks[0].steps.iter().map(|s| s.id.to_string()).collect::<Vec<_>>(), ["1.1", "1.4", "1.3"]);
    }

    #[test]
    fn a_tasks_state_is_its_steps() {
        let board = feature();
        assert_eq!(board.tasks[0].state_now(), ItemState::Todo);
        assert!(refused(&board, start("1", "a", false), Who::AGENT).contains("Start one of its steps"));
        let part = did(&board, Change::Done { id: id("1.1") }, Who::AGENT);
        assert_eq!((part.tasks[0].state_now(), part.progress()), (ItemState::Doing, (1, 3)));
        // (The task can't be finished past its open sign-off, upcoming, asked or sent back: an agent
        // that waits for it would be told it was approved.)
        assert!(refused(&part, Change::Done { id: id("1") }, Who::AGENT).contains("1.2"));
        let asked = did(&part, ask("1.2", None), Who::AGENT);
        let back = did(&asked, Change::SendBack { id: id("1.2"), note: "Shorter".into() }, Who::Person);
        for open in [&part, &asked, &back] {
            assert_eq!(refused(open, Change::Done { id: id("1") }, Who::Person), "Answer the sign-off “Review spec” first.");
        }
        // (With the sign-off given, either may finish the rest at once.)
        let given = did(&part, Change::Approve { id: id("1.2") }, Who::Person);
        for who in [Who::AGENT, Who::Person] {
            let all = did(&given, Change::Done { id: id("1") }, who);
            assert_eq!((all.tasks[0].state_now(), all.progress()), (ItemState::Done, (3, 3)));
        }
    }

    #[test]
    fn a_sign_off_is_only_the_persons() {
        let upcoming = feature();
        let asked = did(&upcoming, ask("1.2", Some("Read docs/spec.md")), Who::AGENT);
        let approved = did(&asked, Change::Approve { id: id("1.2") }, Who::Person);
        for (board, at) in [(&upcoming, "upcoming"), (&asked, "asked"), (&approved, "approved")] {
            let edit = Change::Edit { id: id("1.2"), title: "Something else".into() };
            for change in [
                Change::Done { id: id("1.2") },
                Change::Mark { id: id("1.2"), mark: Mark::None },
                Change::Mark { id: id("1.2"), mark: Mark::Supervise },
                Change::Remove { id: id("1.2") },
                Change::Remove { id: id("1") },
                Change::Reopen { id: id("1.2") },
                Change::Approve { id: id("1.2") },
                Change::SendBack { id: id("1.2"), note: "no".into() },
            ] {
                assert!(board.apply(&change, Who::AGENT).is_err(), "{at}: an agent's {change:?}");
            }
            assert_eq!(board.apply(&edit, Who::AGENT).is_ok(), at == "upcoming", "{at}: an agent's new title");
            for change in [edit, Change::Mark { id: id("1.2"), mark: Mark::None }, Change::Remove { id: id("1.2") }, Change::Remove { id: id("1") }, Change::Reopen { id: id("1.2") }] {
                assert!(board.apply(&change, Who::Person).is_ok(), "{at}: the person's {change:?}");
            }
        }
        // (An agent is told what to do instead.)
        assert_eq!(refused(&upcoming, Change::Done { id: id("1.2") }, Who::AGENT), "Step 1.2 is the person's to tick. Run `olo task ask 1.2`, then `olo task wait 1.2`.");
        // (Finished steps can't be dressed up as approved, nor can what was approved be undone with its task.)
        let done = did(&upcoming, Change::Done { id: id("1.1") }, Who::AGENT);
        refused(&done, Change::Mark { id: id("1.1"), mark: Mark::SignOff }, Who::AGENT);
        refused(&did(&approved, Change::Done { id: id("1") }, Who::AGENT), Change::Reopen { id: id("1") }, Who::AGENT);
        // (A sign-off is one step: it has none of its own, and what has some is none.)
        refused(&upcoming, Change::Mark { id: id("1"), mark: Mark::SignOff }, Who::Person);
        let (alone, _) = Board::new("s").apply(&Change::Add { title: "Deploy?".into(), mark: Mark::SignOff, under: None, after: None, steps: Vec::new() }, Who::AGENT).unwrap();
        refused(&alone, add("First this", Some("1")), Who::AGENT);
    }

    #[test]
    fn supervise_is_ticked_by_either_and_unmarked_by_the_person() {
        let board = did(&feature(), Change::Mark { id: id("1.3"), mark: Mark::Supervise }, Who::AGENT);
        refused(&board, Change::Mark { id: id("1.3"), mark: Mark::None }, Who::AGENT);
        assert_eq!(did(&board, Change::Mark { id: id("1.3"), mark: Mark::None }, Who::Person).item(id("1.3")).unwrap().mark, Mark::None);
        for who in [Who::AGENT, Who::Person] {
            assert_eq!(did(&board, Change::Done { id: id("1.3") }, who).item(id("1.3")).unwrap().state, ItemState::Done);
        }
    }

    #[test]
    fn one_claim_at_a_time() {
        let board = did(&feature(), start("1.1", "a", false), Who::AGENT);
        assert!(refused(&board, start("1.1", "b", false), Who::AGENT).contains("tab a"));
        did(&board, start("1.1", "a", false), Who::AGENT);
        let taken = did(&board, start("1.1", "b", true), Who::AGENT);
        assert_eq!(taken.item(id("1.1")).unwrap().claim.as_ref().unwrap().window_id, "b");
        let of = |tab: &'static str| move |c: &Claim| c.window_id == tab;
        assert!(taken.release(of("a")).is_none());
        let released = taken.release(of("b")).unwrap();
        assert_eq!(released.item(id("1.1")).map(|i| (i.state, i.claim.clone())), Some((ItemState::Todo, None)));
        assert!(released.revision > taken.revision);
        // (What waits for the person waits on when the tab that asked has closed.)
        let asked = did(&did(&feature(), start("1.2", "a", false), Who::AGENT), ask("1.2", None), Who::AGENT).release(of("a")).unwrap();
        assert_eq!(asked.needs_person(), [id("1.2")]);
        // (What is done isn't started over by mistake.)
        refused(&did(&taken, Change::Done { id: id("1.1") }, Who::Agent { tabs: &["b".to_owned()], take: false }), start("1.1", "b", false), Who::AGENT);
    }

    /// What changes a claimed step or what is in it, and the whole task's.
    fn on_a_claimed_step() -> [Change; 6] {
        [
            Change::Done { id: id("1.1") },
            Change::Edit { id: id("1.1"), title: "Something else".into() },
            Change::Mark { id: id("1.1"), mark: Mark::SignOff },
            Change::Reopen { id: id("1.1") },
            Change::Remove { id: id("1.1") },
            Change::Done { id: id("1") },
        ]
    }

    #[test]
    fn another_tabs_claim_is_left_alone() {
        // (With no sign-off in it, which would refuse the whole task's by itself.)
        let board = did(&did(&feature(), Change::Remove { id: id("1.2") }, Who::Person), start("1.1", "a", false), Who::AGENT);
        let tabs = |tabs: &[&str]| tabs.iter().map(|t| (*t).to_owned()).collect::<Vec<_>>();
        let (other, own, lead) = (tabs(&["b"]), tabs(&["a"]), tabs(&["b", "a"]));
        for change in on_a_claimed_step().into_iter().chain([Change::Remove { id: id("1") }]) {
            let why = refused(&board, change.clone(), Who::Agent { tabs: &other, take: false });
            assert!(why.starts_with("Step 1.1 is claimed by tab a.") && why.contains("--take"), "{change:?}: {why}");
            did(&board, change.clone(), Who::Agent { tabs: &other, take: true });
            did(&board, change.clone(), Who::Agent { tabs: &own, take: false });
            // (One that started the agent in tab a.)
            did(&board, change.clone(), Who::Agent { tabs: &lead, take: false });
            did(&board, change, Who::Person);
        }
        // (The other steps are anyone's, and so is the task they are in.)
        let who = Who::Agent { tabs: &other, take: false };
        did(&board, Change::Done { id: id("1.3") }, who);
        did(&board, Change::Edit { id: id("1"), title: "The task board".into() }, who);
        // (A first step would take the claim off the task it is put in.)
        let alone = did(&did(&Board::new("s"), add("Icons", None), who), start("1", "a", false), who);
        assert!(refused(&alone, add("Draw them", Some("1")), who).contains("claimed by tab a"));
        did(&alone, add("Draw them", Some("1")), Who::Agent { tabs: &own, take: false });
    }

    #[test]
    fn what_the_person_wrote_is_theirs_to_rename_and_delete() {
        let board = did(&did(&feature(), add("Mine", None), Who::Person), add("Mine too", Some("1")), Who::Person);
        for at in ["2", "1.4"] {
            let title = Change::Edit { id: id(at), title: "Not theirs".into() };
            for change in [title.clone(), Change::Remove { id: id(at) }] {
                // (Another's claim can be taken, but not this.)
                assert!(refused(&board, change.clone(), Who::Agent { tabs: &[], take: true }).contains("written by the person"), "{change:?}");
                did(&board, change, Who::Person);
            }
            // (To do, it is the agents' as much as any.)
            let started = did(&board, start(at, "a", false), Who::AGENT);
            did(&started, Change::Done { id: id(at) }, Who::Agent { tabs: &["a".to_owned()], take: false });
        }
        let unsigned = did(&board, Change::Remove { id: id("1.2") }, Who::Person);
        assert!(refused(&unsigned, Change::Remove { id: id("1") }, Who::AGENT).starts_with("Step 1.4 was written by the person"));
        // (Deleted by the person and brought back, it is still theirs.)
        let mine = Change::Restore { item: Box::new(board.item(id("2")).unwrap().clone()), after: None };
        let back = did(&did(&board, Change::Remove { id: id("2") }, Who::Person), mine, Who::Person);
        refused(&back, Change::Remove { id: id("2") }, Who::AGENT);
    }

    #[test]
    fn sent_back_and_asked_again() {
        let board = did(&feature(), start("1.2", "a", false), Who::AGENT);
        assert!(refused(&board, Change::SendBack { id: id("1.2"), note: "early".into() }, Who::Person).contains("1.2"));
        refused(&board, ask("1.1", None), Who::AGENT);
        let asked = did(&board, ask("1.2", Some("Read docs/spec.md")), Who::AGENT);
        assert_eq!((asked.needs_person(), asked.item(id("1.2")).unwrap().note.as_deref()), (vec![id("1.2")], Some("Read docs/spec.md")));
        // (What the person is reading stays the question: another is refused until this one is answered.)
        assert!(refused(&asked, ask("1.2", Some("Drop the old table")), Who::AGENT).contains("olo task wait 1.2"));
        assert_eq!(did(&asked, ask("1.2", Some("Read docs/spec.md")), Who::AGENT).item(id("1.2")), asked.item(id("1.2")));
        let back = did(&asked, Change::SendBack { id: id("1.2"), note: "Say what a restart does.".into() }, Who::Person);
        let item = back.item(id("1.2")).unwrap();
        assert_eq!((item.state, item.review, item.answer.as_deref(), item.claim.is_some()), (ItemState::Doing, Review::SentBack, Some("Say what a restart does."), true));
        // (The first answer stands.)
        assert_eq!(refused(&back, Change::Approve { id: id("1.2") }, Who::Person), "This step has already been answered.");
        assert_eq!(refused(&back, Change::SendBack { id: id("1.2"), note: "x".into() }, Who::Person), "This step has already been answered.");
        let again = did(&back, ask("1.2", Some("Restarts are in now.")), Who::AGENT);
        let item = again.item(id("1.2")).unwrap();
        assert_eq!((item.review, item.note.as_deref(), item.answer.as_deref()), (Review::Asked, Some("Restarts are in now."), None));
        let approved = did(&again, Change::Approve { id: id("1.2") }, Who::Person);
        assert_eq!(approved.item(id("1.2")).map(|i| (i.state, i.review, i.claim.clone())), Some((ItemState::Done, Review::Approved, None)));
        assert_eq!(refused(&approved, Change::SendBack { id: id("1.2"), note: "x".into() }, Who::Person), "This step has already been answered.");
        // (Ahead of time is fine; and so is ticking what was sent back, the person's own second thought.)
        did(&feature(), Change::Approve { id: id("1.2") }, Who::Person);
        assert_eq!(did(&back, Change::Done { id: id("1.2") }, Who::Person).item(id("1.2")).unwrap().review, Review::Approved);
    }

    #[test]
    fn next_passes_over_what_waits() {
        let board = feature();
        assert_eq!(board.next(), Next::Step(id("1.1")));
        let board = did(&board, start("1.1", "a", false), Who::AGENT);
        assert_eq!(board.next(), Next::Step(id("1.2")));
        let board = did(&board, ask("1.2", None), Who::AGENT);
        assert_eq!(board.next(), Next::Step(id("1.3")));
        let board = did(&did(&board, Change::Done { id: id("1.3") }, Who::AGENT), Change::Done { id: id("1.1") }, Who::Agent { tabs: &["a".to_owned()], take: false });
        assert_eq!(board.next(), Next::WaitsForPerson(id("1.2")));
        assert_eq!(did(&board, Change::Approve { id: id("1.2") }, Who::Person).next(), Next::Nothing);
    }

    #[test]
    fn titles_and_notes_are_cleaned_and_bounded() {
        let board = did(&Board::new("s"), add("a\n\x1b[31mb\tc", None), Who::AGENT);
        assert_eq!(board.tasks[0].title, "a b c");
        let board = did(&board, Change::Edit { id: id("1"), title: "\x1b]0;window title\x07 \u{9b}1mplain\u{202e} \r\n".into() }, Who::AGENT);
        assert_eq!(board.tasks[0].title, "plain");
        refused(&board, add(" \n\t ", None), Who::AGENT);
        refused(&board, Change::Edit { id: id("1"), title: "\x1b[0m".into() }, Who::Person);
        did(&board, add(&"ř".repeat(TITLE_MOST), None), Who::AGENT);
        assert!(refused(&board, add(&"ř".repeat(TITLE_MOST + 1), None), Who::AGENT).contains("300"));
        let board = did(&feature(), ask("1.2", Some("one\r\n\x1b[1mtwo\x08\n")), Who::AGENT);
        assert_eq!(board.item(id("1.2")).unwrap().note.as_deref(), Some("one\ntwo"));
        assert!(refused(&board, ask("1.2", Some(&"x".repeat(NOTE_MOST + 1))), Who::AGENT).contains("2000"));
    }

    #[test]
    fn an_add_past_the_limit_adds_nothing() {
        let mut board = Board::new("s");
        for n in 0..ITEMS_MOST - 2 {
            board = did(&board, add(&format!("Task {n}"), None), Who::AGENT);
        }
        let before = board.clone();
        let more = |steps: usize| Change::Add { title: "Feature".into(), mark: Mark::None, under: None, after: None, steps: vec![step("One", Mark::None); steps] };
        assert!(refused(&board, more(2), Who::AGENT).contains("A board holds 200 tasks and steps"));
        assert_eq!(board, before);
        did(&board, more(1), Who::AGENT);
    }

    #[test]
    fn the_person_orders_clears_and_restores() {
        let board = did(&did(&feature(), add("Icons", None), Who::AGENT), add("Docs", None), Who::AGENT);
        for change in [Change::Move { id: id("2"), after: None }, Change::ClearDone { ids: vec![id("2")] }] {
            refused(&board, change, Who::AGENT);
        }
        let order = |b: &Board| b.tasks.iter().map(|t| t.id.to_string()).collect::<Vec<_>>();
        let moved = did(&board, Change::Move { id: id("3"), after: None }, Who::Person);
        assert_eq!(order(&moved), ["3", "1", "2"]);
        assert_eq!(order(&did(&moved, Change::Move { id: id("3"), after: Some(id("1")) }, Who::Person)), ["1", "3", "2"]);
        refused(&board, Change::Move { id: id("1.1"), after: Some(id("2")) }, Who::Person);
        // (What is cleared is the finished tasks, never a finished step of one that goes on.)
        let some = did(&did(&board, Change::Done { id: id("2") }, Who::AGENT), Change::Done { id: id("1.1") }, Who::AGENT);
        let cleared = did(&some, Change::ClearDone { ids: vec![id("1"), id("2")] }, Who::Person);
        assert_eq!((order(&cleared), cleared.tasks[0].steps.len()), (vec!["1".to_owned(), "3".to_owned()], 3));
        // (Only what the person saw finished goes: not a task an agent finished since, nor one it took up again.)
        let more = did(&some, Change::Done { id: id("3") }, Who::AGENT);
        assert_eq!(order(&did(&more, Change::ClearDone { ids: vec![id("1"), id("2")] }, Who::Person)), ["1", "3"]);
        // (A task deleted and brought back is as it was, where it was, but for its claims: a tab may have closed meanwhile.)
        let working = did(&board, start("1.3", "a", false), Who::AGENT);
        let gone = did(&working, Change::Remove { id: id("1") }, Who::Person);
        let back = Change::Restore { item: Box::new(working.tasks[0].clone()), after: None };
        refused(&gone, back.clone(), Who::AGENT);
        let restored = did(&gone, back.clone(), Who::Person);
        assert_eq!(restored.tasks, board.tasks);
        refused(&restored, back, Who::Person);
        // (A step comes back under its task, and nowhere once that has gone.)
        let one = Change::Restore { item: Box::new(board.item(id("1.2")).unwrap().clone()), after: Some(id("1.1")) };
        assert_eq!(did(&did(&board, Change::Remove { id: id("1.2") }, Who::Person), one.clone(), Who::Person).tasks, board.tasks);
        refused(&gone, one, Who::Person);
    }

    #[test]
    fn what_was_removed_is_said_to_be() {
        let board = did(&feature(), Change::Remove { id: id("1.3") }, Who::Person);
        assert_eq!(refused(&board, Change::Done { id: id("1.3") }, Who::AGENT), "There is no step 1.3 on this board; it may have been removed.");
        assert_eq!(refused(&board, Change::Done { id: id("7") }, Who::AGENT), "There is no task 7 on this board; it may have been removed.");
        for bad in ["", "1.", ".1", "1.2.3", "0", "1.0", "+1", "one"] {
            assert!(bad.parse::<ItemId>().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_board_reads_back_from_its_json() {
        let board = did(&did(&feature(), start("1.1", "a", false), Who::AGENT), ask("1.2", Some("Look")), Who::AGENT);
        let mut said = serde_json::to_value(&board).unwrap();
        assert_eq!(said["tasks"][0]["steps"][1]["id"], "1.2");
        // (A later build's field is passed over.)
        said["color"] = "blue".into();
        said["tasks"][0]["due"] = 7.into();
        assert_eq!(serde_json::from_value::<Board>(said).unwrap(), board);
    }
}
