//! The sessions' task boards as this desktop has them: what each host's
//! agents service last said (`olo-rex-link agent follow --tasks`), with
//! the person's own edits over it until the service has answered them.
//!
//! A host's service keeps its boards and decides what is allowed. This
//! keeps only what the tasks sidebar shows ([`crate::tasks_pane`]).

use std::collections::{HashMap, HashSet};

use olo_rex_link::agents::{
    board::{Board, Change, Item, ItemId, Refusal, Who},
    wire::BoardTold,
};

/// The host as a sentence about its tasks names it.
pub fn host_said(host: &crate::hub::HostRuntime) -> String {
    if host.is_local { olo_kit::words::tr("this computer").to_owned() } else { olo_kit::tr!("“{}”", host.label) }
}

/// Why a change was refused, in the language chosen. A refusal is written
/// in English where the rules are, for the command line too.
pub fn refusal_said(why: &str) -> String {
    match why.strip_prefix("Answer the sign-off “").and_then(|rest| rest.strip_suffix("” first.")) {
        Some(title) => olo_kit::tr!("Answer the sign-off “{}” first.", title),
        None => olo_kit::words::of_text(why).to_string(),
    }
}

/// What is known of a host's boards.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Known {
    /// Its service hasn't said yet.
    #[default]
    NotYet,
    /// Its service is older than the boards.
    TooOld,
    /// Nothing of Olo's answers there.
    NoHelper,
    Boards,
}

/// An edit of the person's that the boards told don't have yet.
#[derive(Clone, Debug)]
struct Pending {
    edit: u64,
    session: String,
    change: Change,
    /// The item it added here, and its title: the service may give it
    /// another number.
    made: Option<(ItemId, String)>,
    sent: bool,
    /// The service made it, in the board's revision of this number.
    accepted: Option<u64>,
}

impl Pending {
    /// Whether `told` has what this added already: the service says a new
    /// board to its followers before it answers who asked, and the same
    /// task would show twice in between.
    fn told_in(&self, told: &Board) -> bool {
        let (Change::Add { under, .. }, Some((made, title))) = (&self.change, &self.made) else { return false };
        let number = |id: ItemId| id.step.unwrap_or(id.task);
        let level: &[Item] = match under {
            Some(task) => told.item(*task).map_or(&[], |t| &t.steps),
            None => &told.tasks,
        };
        level.iter().any(|i| number(i.id) >= number(*made) && i.title == *title)
    }
}

/// What is said of an edit to a task the host hasn't given its number yet.
pub const STILL_ADDED: &str = "This task is still being added. Try again in a moment.";

/// What `change` is made to, where that is one task or step.
fn made_to(change: &Change) -> Option<ItemId> {
    match change {
        Change::Add { under, .. } => *under,
        Change::ClearDone { .. } | Change::Restore { .. } => None,
        Change::Start { id, .. }
        | Change::Done { id }
        | Change::Reopen { id }
        | Change::Edit { id, .. }
        | Change::Mark { id, .. }
        | Change::Remove { id }
        | Change::Move { id, .. }
        | Change::Ask { id, .. }
        | Change::Approve { id }
        | Change::SendBack { id, .. } => Some(*id),
    }
}

/// What a line from the service changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct News {
    /// The session whose board changed; none: any of them.
    pub session: Option<String>,
    /// The sign-offs that began to wait for the person: each said once.
    pub asked: Vec<Asked>,
    /// Whether what waits for the person changed (a session's mark).
    pub needs_changed: bool,
}

/// A sign-off that waits for the person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asked {
    pub session_id: String,
    pub id: ItemId,
    pub title: String,
}

/// One host's boards.
#[derive(Debug, Default)]
pub struct HostBoards {
    pub known: Known,
    told: HashMap<String, Board>,
    pending: Vec<Pending>,
    next_edit: u64,
    /// One of `pending` is being asked of the service.
    sending: bool,
    /// The sign-offs the person has been told of, while they wait. Kept
    /// when the host goes away, so that coming back says none again.
    told_of: HashSet<(String, ItemId)>,
    /// This follower's service has said its boards.
    said: bool,
}

impl HostBoards {
    /// As they were before an in-place reload: only who was told of what.
    pub fn restored(told_of: impl IntoIterator<Item = (String, ItemId)>) -> Self {
        Self { told_of: told_of.into_iter().collect(), ..Self::default() }
    }

    pub fn told_of(&self) -> impl Iterator<Item = &(String, ItemId)> {
        self.told_of.iter()
    }

    /// A follower begins: what its service can do isn't known until it
    /// speaks. The last boards stay to be read.
    pub fn follower_began(&mut self) {
        self.said = false;
    }

    /// The service said its agents. One that knows boards said them first.
    pub fn agents_told(&mut self) -> bool {
        let too_old = !self.said && self.known != Known::TooOld;
        if too_old {
            (self.known, self.told) = (Known::TooOld, HashMap::new());
        }
        too_old
    }

    /// A follower ended without a word.
    pub fn nothing_said(&mut self) -> bool {
        let changed = self.known == Known::NotYet;
        if changed {
            self.known = Known::NoHelper;
        }
        changed
    }

    /// A line of the service's about boards.
    pub fn told(&mut self, line: BoardTold) -> News {
        let before = self.needs();
        let session = match line {
            BoardTold::Boards { boards } => {
                (self.said, self.known) = (true, Known::Boards);
                self.told = boards.into_iter().map(|b| (b.session_id.clone(), b)).collect();
                None
            }
            BoardTold::Board { board } => {
                let session = board.session_id.clone();
                self.told.insert(session.clone(), *board);
                Some(session)
            }
            BoardTold::BoardGone { session_id } => {
                self.told.remove(&session_id);
                self.pending.retain(|p| p.session != session_id);
                Some(session_id)
            }
        };
        let told = &self.told;
        self.pending.retain(|p| p.accepted.is_none_or(|made_in| told.get(&p.session).is_none_or(|b| b.revision < made_in)));
        let now = self.needs();
        let mut asked = Vec::new();
        for (session_id, id) in now.iter().filter(|need| !self.told_of.contains(*need)) {
            let title = self.told[session_id].item(*id).map(|i| i.title.clone()).unwrap_or_default();
            asked.push(Asked { session_id: session_id.clone(), id: *id, title });
        }
        asked.sort_by(|a, b| (&a.session_id, a.id).cmp(&(&b.session_id, b.id)));
        let needs_changed = before != now;
        self.told_of = now;
        News { session, asked, needs_changed }
    }

    /// Every sign-off that waits, as the service says it.
    fn needs(&self) -> HashSet<(String, ItemId)> {
        self.told.values().flat_map(|b| b.needs_person().into_iter().map(|id| (b.session_id.clone(), id))).collect()
    }

    /// Whether step `id` of `session` still waits for the person, as far
    /// as is known. An answer of theirs counts as soon as it is given.
    pub fn waits(&self, session: &str, id: ItemId) -> bool {
        self.shown(session).is_some_and(|b| b.needs_person().contains(&id))
    }

    /// An edit of the person's: over the board at once, and kept to be
    /// asked of the service in its turn. Refused where the board shown
    /// doesn't allow it, or what it is made to is still being added, with
    /// nothing asked.
    pub fn begin(&mut self, session: &str, change: Change) -> Result<u64, Refusal> {
        let (shown, adding) = self.shown_with_added(session);
        if made_to(&change).is_some_and(|id| adding.contains(&id)) {
            return Err(Refusal(STILL_ADDED.into()));
        }
        let shown = shown.unwrap_or_else(|| Board::new(session));
        let (after, made) = shown.apply(&change, Who::Person)?;
        let made = made.first().and_then(|id| Some((*id, after.item(*id)?.title.clone())));
        self.next_edit += 1;
        self.pending.push(Pending { edit: self.next_edit, session: session.to_owned(), change, made, sent: false, accepted: None });
        Ok(self.next_edit)
    }

    /// The edit to ask of the service now. One at a time, in the order
    /// made: none while another is out.
    pub fn next_to_send(&mut self) -> Option<(u64, String, Change)> {
        if self.sending {
            return None;
        }
        let next = self.pending.iter_mut().find(|p| !p.sent)?;
        (next.sent, self.sending) = (true, true);
        Some((next.edit, next.session.clone(), next.change.clone()))
    }

    /// The service's answer to `edit`: the revision that has it, or none
    /// where it was refused or couldn't be asked.
    pub fn answered(&mut self, edit: u64, revision: Option<u64>) {
        self.sending = false;
        let told = &self.told;
        self.pending.retain_mut(|p| {
            if p.edit != edit {
                return true;
            }
            p.accepted = revision;
            revision.is_some_and(|made_in| told.get(&p.session).is_none_or(|b| b.revision < made_in))
        });
    }

    /// Those not yet asked are let go (the host went away): how many.
    pub fn let_go_unsent(&mut self) -> usize {
        let before = self.pending.len();
        self.pending.retain(|p| p.sent);
        before - self.pending.len()
    }

    /// `session`'s board as it shows: what was told with the person's
    /// edits over it, in their order. One that a newer board no longer
    /// allows is passed over.
    pub fn shown(&self, session: &str) -> Option<Board> {
        self.shown_with_added(session).0
    }

    /// [`Self::shown`], and what of it the board told doesn't have yet:
    /// under numbers that are guesses, as the host may have given them to
    /// what an agent added meanwhile.
    pub fn shown_with_added(&self, session: &str) -> (Option<Board>, Vec<ItemId>) {
        let told = self.told.get(session);
        let (mut board, mut added) = (None, Vec::new());
        for edit in self.pending.iter().filter(|p| p.session == session) {
            if told.is_some_and(|b| edit.told_in(b)) {
                continue;
            }
            let on = board.take().or_else(|| told.cloned()).unwrap_or_else(|| Board::new(session));
            board = Some(match on.apply(&edit.change, Who::Person) {
                Ok((after, made)) => {
                    if matches!(edit.change, Change::Add { .. }) {
                        added.extend(made);
                    }
                    after
                }
                Err(_) => on,
            });
        }
        (board.or_else(|| told.cloned()), added)
    }

    /// `session`'s board as the service last said it.
    pub fn told_board(&self, session: &str) -> Option<&Board> {
        self.told.get(session)
    }

    /// Whether a sign-off on `session`'s board waits for the person.
    pub fn any_waits(&self, session: &str) -> bool {
        let waits = |b: &Board| !b.needs_person().is_empty();
        // (Asked at every draw of the window: copied only over an edit.)
        if self.pending.iter().any(|p| p.session == session) { self.shown(session).is_some_and(|b| waits(&b)) } else { self.told.get(session).is_some_and(waits) }
    }
}

#[cfg(test)]
mod tests {
    use olo_rex_link::agents::board::{ItemState, Mark, NewStep};

    use super::*;

    fn id(s: &str) -> ItemId {
        s.parse().unwrap()
    }

    fn add(title: &str) -> Change {
        Change::Add { title: title.into(), mark: Mark::None, under: None, after: None, steps: Vec::new() }
    }

    /// A service's side of it: a board changed there by its own rules.
    fn after(board: &Board, change: Change, who: Who) -> Board {
        board.apply(&change, who).unwrap().0
    }

    /// "Ship it" with a step and a sign-off, revision 1.
    fn board() -> Board {
        let steps = vec![NewStep { title: "Write spec".into(), mark: Mark::None }, NewStep { title: "Review spec".into(), mark: Mark::SignOff }];
        after(&Board::new("s1"), Change::Add { title: "Ship it".into(), mark: Mark::None, under: None, after: None, steps }, Who::AGENT)
    }

    fn one(board: &Board) -> BoardTold {
        BoardTold::Board { board: Box::new(board.clone()) }
    }

    fn all(boards: &[&Board]) -> BoardTold {
        BoardTold::Boards { boards: boards.iter().map(|b| (*b).clone()).collect() }
    }

    fn titles(boards: &HostBoards) -> Vec<String> {
        boards.shown("s1").unwrap().tasks.iter().map(|t| t.title.clone()).collect()
    }

    #[test]
    fn an_edit_shows_at_once_and_stays() {
        let mut here = HostBoards::default();
        let mut there = board();
        here.told(all(&[&there]));
        here.begin("s1", add("Announce")).unwrap();
        assert_eq!(titles(&here), ["Ship it", "Announce"]);
        let (edit, session, change) = here.next_to_send().unwrap();
        assert_eq!(session, "s1");

        // An agent's change comes first; the edit hasn't reached the service.
        there = after(&there, Change::Edit { id: id("1.1"), title: "Write the spec".into() }, Who::AGENT);
        here.told(one(&there));
        assert_eq!(titles(&here), ["Ship it", "Announce"]);

        // The board with it is told before it is answered: once, not twice.
        there = after(&there, change, Who::Person);
        here.told(one(&there));
        assert_eq!(titles(&here), ["Ship it", "Announce"]);
        here.answered(edit, Some(there.revision));
        assert_eq!(titles(&here), ["Ship it", "Announce"]);

        // And the other way round: answered before it is told.
        here.begin("s1", Change::Edit { id: id("2"), title: "Tell everyone".into() }).unwrap();
        let (edit, _, change) = here.next_to_send().unwrap();
        let later = after(&there, change, Who::Person);
        here.answered(edit, Some(later.revision));
        here.told(one(&there));
        assert_eq!(titles(&here), ["Ship it", "Tell everyone"]);
        here.told(one(&later));
        assert_eq!(titles(&here), ["Ship it", "Tell everyone"]);
        // It is the service's from now on: a new title from another window shows.
        here.told(one(&after(&later, Change::Edit { id: id("2"), title: "Post it".into() }, Who::Person)));
        assert_eq!(titles(&here), ["Ship it", "Post it"]);
    }

    #[test]
    fn a_refused_edit_goes_back() {
        let mut here = HostBoards::default();
        here.told(all(&[&board()]));
        here.begin("s1", Change::Done { id: id("1.1") }).unwrap();
        here.begin("s1", Change::Edit { id: id("1"), title: "Ship it today".into() }).unwrap();
        let (first, ..) = here.next_to_send().unwrap();
        assert_eq!(here.next_to_send(), None, "one at a time");
        here.answered(first, None);
        let shown = here.shown("s1").unwrap();
        assert_eq!(shown.item(id("1.1")).unwrap().state, ItemState::Todo);
        assert_eq!(shown.item(id("1")).unwrap().title, "Ship it today", "the later edit is kept");
        assert!(matches!(here.next_to_send(), Some((_, _, Change::Edit { .. }))));
        // What the board shown doesn't allow isn't asked at all.
        assert!(here.begin("s1", Change::Approve { id: id("1.1") }).is_err());
    }

    #[test]
    fn an_ask_is_told_once() {
        let mut here = HostBoards::default();
        let asked = after(&board(), Change::Ask { id: id("1.2"), note: None }, Who::AGENT);
        let news = here.told(one(&asked));
        assert_eq!(news.asked, [Asked { session_id: "s1".into(), id: id("1.2"), title: "Review spec".into() }]);
        assert!(news.needs_changed);
        assert!(here.told(one(&asked)).asked.is_empty());
        // The host gone and back; then Rex itself, reloaded in place.
        here.follower_began();
        assert!(here.told(all(&[&asked])).asked.is_empty());
        let mut reloaded = HostBoards::restored(here.told_of().cloned().collect::<Vec<_>>());
        assert!(reloaded.told(all(&[&asked])).asked.is_empty());

        let back = after(&asked, Change::SendBack { id: id("1.2"), note: "Shorter".into() }, Who::Person);
        assert!(here.told(one(&back)).asked.is_empty());
        let again = after(&back, Change::Ask { id: id("1.2"), note: None }, Who::AGENT);
        assert_eq!(here.told(one(&again)).asked.len(), 1);
        // Answered here: it waits no longer, whatever the service has said.
        assert!(here.waits("s1", id("1.2")));
        here.begin("s1", Change::Approve { id: id("1.2") }).unwrap();
        assert!(!here.waits("s1", id("1.2")));
    }

    #[test]
    fn an_older_service_is_known() {
        let mut here = HostBoards::default();
        here.follower_began();
        assert!(here.agents_told());
        assert_eq!(here.known, Known::TooOld);
        // Its helper updated: the next follower says boards first.
        here.follower_began();
        here.told(all(&[]));
        assert!(!here.agents_told());
        assert_eq!(here.known, Known::Boards);
        // A moment with no answer (a service taking over) isn't a host without one.
        here.follower_began();
        assert!(!here.nothing_said());
        assert_eq!(here.known, Known::Boards);
    }

    /// A task just added shows under the number it would get. Until the
    /// host has given it one, that number may be another task's there.
    #[test]
    fn a_task_still_being_added_isnt_changed() {
        let mut here = HostBoards::default();
        let mut there = board();
        here.told(all(&[&there]));
        here.begin("s1", add("Mine")).unwrap();
        let (edit, _, change) = here.next_to_send().unwrap();
        let on_it = || [Change::Remove { id: id("2") }, Change::Done { id: id("2") }, Change::Add { title: "A step".into(), mark: Mark::None, under: Some(id("2")), after: None, steps: Vec::new() }];
        for change in on_it() {
            assert!(here.begin("s1", change).is_err());
        }
        // An agent's comes first and has that number: it can be changed, and the person's, now shown as 3, can't yet.
        there = after(&there, add("The agent's"), Who::AGENT);
        here.told(one(&there));
        assert_eq!(titles(&here), ["Ship it", "The agent's", "Mine"]);
        assert!(here.begin("s1", Change::Remove { id: id("3") }).is_err());
        there = after(&there, change, Who::Person);
        here.answered(edit, Some(there.revision));
        assert!(here.begin("s1", Change::Remove { id: id("3") }).is_err());
        here.told(one(&there));
        here.begin("s1", Change::Remove { id: id("3") }).unwrap();
        assert_eq!(titles(&here), ["Ship it", "The agent's"]);
    }
}
