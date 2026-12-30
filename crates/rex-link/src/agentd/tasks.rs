//! The sessions' task boards (`olo task`, and the tasks sidebar of Olo
//! Rex Client), as the agents service keeps them. The rules are
//! `agents::board`'s. Here: whose board a request is for, one change at a
//! time, each on disk before it is answered or told, and the waits for
//! the person's answer.
//!
//! Nothing here looks by itself. A board changes when someone asks, when
//! a tab or a session closes, when the agent behind a claim ends (the
//! kernel says so, `Boards::watch`), and when the service starts.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::os::fd::{FromRawFd as _, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use olo_rex_link::agents::board::{Board, Change, Claim, Holder, ItemId, Mark, Refusal, Review, Who};
use olo_rex_link::agents::wire::{BoardTold, Request, Response};
use olo_rex_link::agents::{AgentCli, now_unix_ms};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::broadcast;

use super::maker::{Kin, Maker};
use super::ops::{Caller, through_shared_server};
use super::service::{HOST, Service, logged};

/// The format of `tasks.json`.
const FORMAT: u32 = 1;

/// How long one `task-wait` is held before its asker asks again.
pub const WAIT_MOST: u64 = 600;

/// How long a board is kept whose session Rex doesn't list: it may be
/// back once Rex has restored its sessions. (A test's own time:
/// `OLO_REX_AGENTS_BOARD_KEPT_MS`.)
fn kept_unlisted_ms() -> u64 {
    const A_DAY: u64 = 24 * 60 * 60 * 1000;
    if !Service::test_env_allowed() {
        return A_DAY;
    }
    std::env::var("OLO_REX_AGENTS_BOARD_KEPT_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(A_DAY)
}

#[derive(Serialize, Deserialize)]
struct Disk {
    format: u32,
    boards: Vec<Board>,
}

type Kept = BTreeMap<String, Board>;

pub struct Boards {
    path: PathBuf,
    kept: Mutex<Kept>,
    /// One change at a time, from the board it starts from to its telling.
    turn: tokio::sync::Mutex<()>,
    told: broadcast::Sender<BoardTold>,
    /// How many tellings there were (`agent ping`).
    tellings: AtomicU64,
    /// Why nothing may be written: what is in the file couldn't be read,
    /// nor put aside.
    blocked: Option<String>,
    /// Whoever holds a claim, each with the wait for its end.
    watched: Mutex<HashMap<Holder, tokio::task::AbortHandle>>,
    me: Weak<Self>,
}

impl Boards {
    /// The boards as `path` has them. A file this build can't read is put
    /// aside whole under another name.
    pub fn load(path: &Path) -> Arc<Self> {
        let read = match std::fs::read(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e.to_string()),
            Ok(text) => match serde_json::from_slice::<Value>(&text) {
                Ok(said) if said["format"] != json!(FORMAT) => Err(format!("its format is {}, and this build reads {FORMAT}", said["format"])),
                Ok(said) => serde_json::from_value::<Disk>(said).map(|disk| disk.boards).map_err(|e| e.to_string()),
                Err(e) => Err(e.to_string()),
            },
        };
        let mut blocked = None;
        let boards = read.unwrap_or_else(|why| {
            let aside = path.with_file_name(format!("tasks.json.unread-{}", now_unix_ms()));
            match std::fs::rename(path, &aside) {
                Ok(()) => logged!("olo tasks: the boards couldn't be read ({why}): put aside as {}", aside.display()),
                Err(e) => {
                    logged!("olo tasks: the boards couldn't be read ({why}), nor put aside ({e}): none is written over them");
                    blocked = Some(format!("{} can't be read: {why}", path.display()));
                }
            }
            Vec::new()
        });
        let kept = boards.into_iter().map(|b| (b.session_id.clone(), b)).collect();
        Arc::new_cyclic(|me| Self {
            path: path.to_owned(),
            kept: Mutex::new(kept),
            turn: tokio::sync::Mutex::new(()),
            told: broadcast::channel(256).0,
            tellings: AtomicU64::new(0),
            blocked,
            watched: Mutex::new(HashMap::new()),
            me: me.clone(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn of(&self, session: &str) -> Option<Board> {
        self.lock().get(session).cloned()
    }

    /// Every board, as a follower is first told them.
    pub fn all(&self) -> BoardTold {
        BoardTold::Boards { boards: self.lock().values().cloned().collect() }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<BoardTold> {
        self.told.subscribe()
    }

    pub fn tellings(&self) -> u64 {
        self.tellings.load(Ordering::Relaxed)
    }

    /// Writes `next`, and once it is on disk makes it what is kept and
    /// tells `news`. Where it can't be written nothing has changed.
    /// (Called with the turn held.)
    async fn commit(&self, next: Kept, news: Vec<BoardTold>) -> Result<(), String> {
        if let Some(why) = &self.blocked {
            return Err(why.clone());
        }
        let disk = Disk { format: FORMAT, boards: next.values().cloned().collect() };
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || save(&path, &disk)).await.map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
        *self.lock() = next;
        for told in news {
            self.tellings.fetch_add(1, Ordering::Relaxed);
            let _ = self.told.send(told);
        }
        self.watch();
        Ok(())
    }

    pub async fn change(&self, session: &str, change: &Change, who: Who<'_>) -> Result<(Board, Vec<ItemId>), Refusal> {
        let _turn = self.turn.lock().await;
        let was = self.of(session);
        let (mut board, made) = was.clone().unwrap_or_else(|| Board::new(session)).apply(change, who)?;
        // (A board is made by its first task, and by nothing else.)
        if was.is_none() && made.is_empty() {
            return Ok((board, made));
        }
        board.unlisted_since_ms = None;
        let mut next = self.lock().clone();
        next.insert(session.to_owned(), board.clone());
        self.commit(next, vec![BoardTold::Board { board: Box::new(board.clone()) }]).await.map_err(|why| Refusal(format!("The board couldn't be saved ({why}), so nothing was changed.")))?;
        Ok((board, made))
    }

    /// A session has closed, and its board goes with it.
    pub async fn session_closed(&self, session: &str) {
        let _turn = self.turn.lock().await;
        let mut next = self.lock().clone();
        if next.remove(session).is_none() {
            return;
        }
        if let Err(why) = self.commit(next, vec![BoardTold::BoardGone { session_id: session.to_owned() }]).await {
            logged!("olo tasks: the board of {session}, which has closed, is still on disk: {why}");
        }
    }

    /// Tabs of a session that have closed: what they had claimed is free.
    pub async fn tabs_closed(&self, session: &str, windows: &[String]) {
        self.release(session, |claim| windows.contains(&claim.window_id)).await;
    }

    /// The claims of agents that have ended with their tab still open are
    /// free: `session`'s, or every board's. Called before a board is told
    /// or changed, for one whose end couldn't be waited for (`watch`).
    pub async fn look_for_ended(&self, session: Option<&str>) {
        let holders: Vec<(String, Holder)> = {
            let kept = self.lock();
            let boards = kept.values().filter(|b| session.is_none_or(|s| s == b.session_id));
            boards.flat_map(|b| b.claims().filter_map(|c| Some((b.session_id.clone(), c.holder.clone()?)))).collect()
        };
        if holders.is_empty() {
            return;
        }
        let ended = tokio::task::spawn_blocking(move || {
            let boot = this_boot();
            holders.into_iter().filter(|(_, h)| has_ended(h, &boot)).collect::<Vec<_>>()
        });
        let mut ended_in: BTreeMap<String, Vec<Holder>> = BTreeMap::new();
        for (session, holder) in ended.await.unwrap_or_default() {
            ended_in.entry(session).or_default().push(holder);
        }
        for (session, ended) in ended_in {
            // (By the holder, so that a claim made anew meanwhile stays.)
            self.release(&session, |claim| claim.holder.as_ref().is_some_and(|h| ended.contains(h))).await;
        }
    }

    /// Has the kernel say when whoever holds a claim now ends, and lets go
    /// of the waits for those that hold none any more. Called as the
    /// service starts and after every change. It costs a descriptor and a
    /// sleeping task for each, and nothing until one ends.
    pub fn watch(&self) {
        let held: HashSet<Holder> = self.lock().values().flat_map(|b| b.claims().filter_map(|c| c.holder.clone()).collect::<Vec<_>>()).collect();
        let mut watched = self.watched.lock().unwrap_or_else(|e| e.into_inner());
        watched.retain(|holder, wait| {
            let stays = held.contains(holder) && !wait.is_finished();
            if !stays {
                wait.abort();
            }
            stays
        });
        for holder in held {
            watched.entry(holder.clone()).or_insert_with(|| tokio::spawn(free_once_ended(self.me.clone(), holder)).abort_handle());
        }
    }

    /// What `holder` had claimed is free, on whichever board.
    async fn holder_ended(&self, holder: &Holder) {
        // (Its wait is over: `watch` would end the task this runs in.)
        self.watched.lock().unwrap_or_else(|e| e.into_inner()).remove(holder);
        let its = |claim: &Claim| claim.holder.as_ref() == Some(holder);
        let sessions: Vec<String> = self.lock().values().filter(|b| b.claims().any(its)).map(|b| b.session_id.clone()).collect();
        for session in sessions {
            self.release(&session, its).await;
        }
    }

    async fn release(&self, session: &str, gone: impl Fn(&Claim) -> bool) {
        let _turn = self.turn.lock().await;
        let Some(board) = self.of(session).and_then(|b| b.release(gone)) else { return };
        let mut next = self.lock().clone();
        next.insert(session.to_owned(), board.clone());
        if let Err(why) = self.commit(next, vec![BoardTold::Board { board: Box::new(board) }]).await {
            logged!("olo tasks: what has gone from {session} still has its claim: {why}");
        }
    }

    /// What Rex lists now. A board whose session isn't there is marked
    /// with the time, and goes once it has been so for long enough.
    pub async fn listed(&self, sessions: &[String]) {
        let _turn = self.turn.lock().await;
        let (now, was) = (now_unix_ms(), self.lock().clone());
        let (mut next, mut news) = (was.clone(), Vec::new());
        next.retain(|session, board| {
            if sessions.contains(session) {
                board.unlisted_since_ms = None;
                return true;
            }
            let since = *board.unlisted_since_ms.get_or_insert(now);
            let stays = now.saturating_sub(since) < kept_unlisted_ms();
            if !stays {
                news.push(BoardTold::BoardGone { session_id: session.clone() });
            }
            stays
        });
        if next != was
            && let Err(why) = self.commit(next, news).await
        {
            logged!("olo tasks: what Rex lists couldn't be noted: {why}");
        }
    }

    /// Whether a board waits for its session to be listed again.
    fn any_unlisted(&self) -> bool {
        self.lock().values().any(|b| b.unlisted_since_ms.is_some())
    }

    /// Each session that has claims, and the tabs that have them.
    fn claims(&self) -> HashMap<String, Vec<String>> {
        let windows = |b: &Board| b.claims().map(|c| c.window_id.clone()).collect::<Vec<_>>();
        self.lock().iter().map(|(session, b)| (session.clone(), windows(b))).filter(|(_, w)| !w.is_empty()).collect()
    }

    /// Holds until sign-off `id` is answered, or can't be any more; at
    /// most `seconds`.
    async fn answered(&self, session: &str, id: ItemId, seconds: u64) -> Result<Value, Refusal> {
        // (Listened for before it is looked at: nothing between the two is missed.)
        let mut told = self.told.subscribe();
        if let Some(outcome) = outcome_of(self.of(session).as_ref(), id) {
            return outcome;
        }
        let until = tokio::time::Instant::now() + Duration::from_secs(seconds.min(WAIT_MOST));
        loop {
            let outcome = match tokio::time::timeout_at(until, told.recv()).await {
                Err(_) => return Ok(json!({ "outcome": "again" })),
                // (Each telling by itself: an answer is heard even where the step is cleared away right after it.)
                Ok(Ok(BoardTold::Board { board })) if board.session_id == session => outcome_of(Some(&board), id),
                Ok(Ok(BoardTold::BoardGone { session_id })) if session_id == session => outcome_of(None, id),
                Ok(Ok(_)) => None,
                Ok(Err(_)) => outcome_of(self.of(session).as_ref(), id),
            };
            if let Some(outcome) = outcome {
                return outcome;
            }
        }
    }
}

/// How a wait for sign-off `id` ends with the board as it is; none while
/// it goes on.
fn outcome_of(board: Option<&Board>, id: ItemId) -> Option<Result<Value, Refusal>> {
    let Some(item) = board.and_then(|b| b.item(id)) else { return Some(Ok(json!({ "outcome": "removed" }))) };
    if item.mark != Mark::SignOff {
        return Some(Ok(json!({ "outcome": "unmarked" })));
    }
    match item.review {
        Review::Asked => None,
        Review::Approved => Some(Ok(json!({ "outcome": "approved" }))),
        Review::SentBack => Some(Ok(json!({ "outcome": "sent_back", "answer": item.answer }))),
        Review::None => Some(Err(Refusal(format!("Nobody has asked for the person's answer to {id}. Run `olo task ask {id}` first.")))),
    }
}

fn save(path: &Path, disk: &Disk) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    static N: AtomicU64 = AtomicU64::new(1);
    let text = serde_json::to_vec(disk)?;
    let tmp = path.with_file_name(format!("tasks.json.tmp.{}.{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    let written = file.write_all(&text).and_then(|()| file.sync_all()).and_then(|()| std::fs::rename(&tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// The kernel's ID of this boot; empty where it can't be read.
fn this_boot() -> String {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id").map(|id| id.trim().to_owned()).unwrap_or_default()
}

/// Whether what held a claim has ended for certain.
fn has_ended(holder: &Holder, boot: &str) -> bool {
    let another_boot = !boot.is_empty() && !holder.boot.is_empty() && holder.boot != boot;
    another_boot || Kin { pid: holder.pid, began: holder.began }.has_ended()
}

/// Waits until `holder` ends, and frees its claims then. Where the kernel
/// can't be asked, its end is seen when a board is read or changed.
async fn free_once_ended(boards: Weak<Boards>, holder: Holder) {
    let asked = holder.clone();
    // (Opened before it is looked at: where it still runs after that, the
    // descriptor is its own, and not of a process given its number since.)
    let look = move || (pidfd(asked.pid), has_ended(&asked, &this_boot()));
    let Ok((process, ended)) = tokio::task::spawn_blocking(look).await else { return };
    if !ended {
        // SAFETY: the descriptor is moved into the `AsyncFd`, which alone closes it.
        let Some(process) = process.and_then(|fd| unsafe { tokio::io::unix::AsyncFd::register_with_interest(fd, tokio::io::Interest::READABLE) }.ok()) else { return };
        if process.readable().await.is_err() {
            return;
        }
    }
    if let Some(boards) = boards.upgrade() {
        boards.holder_ended(&holder).await;
    }
}

/// A descriptor that reads as ready once process `pid` has ended.
fn pidfd(pid: i32) -> Option<OwnedFd> {
    // SAFETY: the call takes two numbers and gives a descriptor of our own, or -1.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0 as libc::c_uint) } as i32;
    // SAFETY: just opened, and nothing else has it.
    (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) })
}

/// The tab a command was given in.
struct Place {
    session: String,
    /// Not known where the command's pane has closed.
    window: Option<String>,
    block: String,
    /// What a child is called.
    name: Option<String>,
    /// The pane's own program, where the command is known to be of it.
    program: Option<i32>,
    /// The command's family, where that program is in it.
    maker: Option<Maker>,
}

impl Place {
    /// Who a claim made here is held by: none where that can't be told.
    async fn holder(&mut self) -> Option<Holder> {
        let (program, maker) = (self.program?, self.maker.take());
        let read = move || {
            let kin = maker.map_or_else(|| Kin::of(program), |m| m.lasting(program))?;
            Some(Holder { pid: kin.pid, began: kin.began, boot: this_boot() })
        };
        tokio::task::spawn_blocking(read).await.ok()?
    }
}

fn refused(why: &Refusal, code: i32) -> Response {
    Response { ok: false, stdout: String::new(), stderr: format!("olo task: {why}\n"), code, data: json!({ "refused": why.0 }) }
}

fn changed(done: Result<(Board, Vec<ItemId>), Refusal>) -> Response {
    match done {
        Ok((board, made)) => Response::ok(String::new(), json!({ "board": board, "made": made })),
        Err(why) => refused(&why, 1),
    }
}

impl Service {
    /// Where the asking process is, where that is certain: a board must
    /// never be changed from another session. Codex runs the commands of
    /// all its windows in one server, a process of the window that came
    /// first: for those neither `REX_BLOCK` nor whose family they are of
    /// says anything, only the conversation they name.
    async fn board_place(&self, req: &Request) -> Result<Place, Refusal> {
        let of_child = |c: olo_rex_link::agents::NativeSubagent, maker| Place {
            program: self.lock().live.get(&c.id).and_then(|l| l.pid),
            session: c.session_id,
            window: Some(c.window_id),
            block: c.block_id,
            name: c.name.filter(|n| !n.is_empty()),
            maker,
        };
        let (maker, shared) = match req.peer {
            Some(pid) => tokio::task::spawn_blocking(move || (Maker::read(pid), through_shared_server(pid))).await.unwrap_or_default(),
            None => (None, false),
        };
        if !shared && let Some(child) = self.caller_by_peer(req.peer).child {
            return Ok(of_child(child, maker));
        }
        let named = req.block.trim();
        // (The pane it names, where that pane's own program is of its family.)
        let pane = if named.is_empty() { None } else { self.session_of_block(named).await };
        let window = pane.as_ref().and_then(|session| self.lock().sessions.get(session).and_then(|s| s.blocks.get(named).cloned()));
        if !shared
            && let (Some(session), Some(maker)) = (&pane, &maker)
            && let Ok(p) = self.rex.terminal(session, named, "process", json!({})).await
            && let Some(pid) = p["child"]["pid"].as_i64().and_then(|pid| i32::try_from(pid).ok())
            && maker.has(pid)
        {
            return Ok(Place { session: session.clone(), window, block: named.to_owned(), name: None, program: Some(pid), maker: Some(maker.clone()) });
        }
        if let Some(thread) = maker.as_ref().and_then(|m| m.codex_thread.as_deref()) {
            let child = self.lock().reg.entries.iter().rev().find(|e| e.exited_at.is_none() && e.cli == AgentCli::Codex && e.effective_session_id() == Some(thread)).cloned();
            if let Some(child) = child {
                // (Its command's family is that of Codex's server, not the child's.)
                return Ok(of_child(child, None));
            }
        }
        if named.is_empty() {
            return Err(Refusal("Run this in a Rex pane: each session has its own board.".into()));
        }
        // (In the only session there is, no other can be meant.)
        match self.session_ids().await {
            Ok(mut only) if only.len() == 1 => Ok(Place { session: only.remove(0), window, block: named.to_owned(), name: None, program: None, maker: None }),
            Ok(_) => Err(Refusal("This shell can't be placed in a Rex session for certain, so no board was read or changed.".into())),
            Err(e) => Err(Refusal(format!("Rex's sessions couldn't be read ({e}), so no board was read or changed."))),
        }
    }

    /// Of the tabs that have claims on its board, those whose claims are
    /// `place`'s to change: itself, and the agents started from it.
    fn tabs_of(&self, place: &Place) -> Vec<String> {
        let (Some(own), Some(board)) = (&place.window, self.boards.of(&place.session)) else { return Vec::new() };
        let st = self.lock();
        let its = |tab: &String| tab == own || st.reg.is_strict_descendant(HOST, &place.session, own, tab);
        board.claims().map(|c| c.window_id.clone()).filter(its).collect()
    }

    /// The label of a tab, as its session has it.
    async fn tab_label(&self, session: &str, window: &str) -> Option<String> {
        let view = self.rex.call("session.view", json!({ "session_id": session })).await.ok()?;
        let label = view["windows"].as_array()?.iter().find(|w| w["window_id"] == window)?["label"].as_str()?.trim().to_owned();
        Some(label).filter(|l| !l.is_empty())
    }

    /// Boards whose sessions were missing are looked at again before one
    /// is used: no timer does it.
    async fn look_for_unlisted(&self) {
        if self.boards.any_unlisted()
            && let Ok(sessions) = self.session_ids().await
        {
            self.boards.listed(&sessions).await;
        }
    }

    /// `task`, an agent's: `list` (its session's board), or `change` with
    /// what to change in `obj`.
    pub(super) async fn task_op(&self, req: &Request) -> Response {
        self.look_for_unlisted().await;
        let mut place = match self.board_place(req).await {
            Ok(place) => place,
            Err(why) => return refused(&why, 1),
        };
        self.boards.look_for_ended(Some(&place.session)).await;
        match req.args.first().map(String::as_str) {
            Some("list") => Response::ok(String::new(), json!({ "board": self.boards.of(&place.session).unwrap_or_else(|| Board::new(&place.session)) })),
            Some("change") => {
                let mut change = match serde_json::from_value::<Change>(req.obj.clone().unwrap_or_default()) {
                    Ok(change) => change,
                    Err(e) => return refused(&Refusal(format!("This host's agents service doesn't know that change: {e}")), 2),
                };
                // (Whose claim it is, is the service's to say.)
                if let Change::Start { claim, .. } = &mut change {
                    let Some(window) = place.window.clone() else {
                        return refused(&Refusal("The tab this shell is in has closed, so it can't claim a step.".into()), 1);
                    };
                    let label = match place.name.clone() {
                        Some(name) => Some(name),
                        None => self.tab_label(&place.session, &window).await,
                    };
                    *claim = Claim { window_id: window, block_id: place.block.clone(), label: label.unwrap_or_else(|| "another tab".into()), holder: place.holder().await };
                }
                let take = req.obj.as_ref().is_some_and(|o| o["take"] == json!(true));
                let tabs = self.tabs_of(&place);
                changed(self.boards.change(&place.session, &change, Who::Agent { tabs: &tabs, take }).await)
            }
            _ => refused(&Refusal("This host's agents service doesn't know that request.".into()), 2),
        }
    }

    /// `task-wait ID SECONDS`: the person's answer to a sign-off.
    pub(super) async fn task_wait_op(&self, req: &Request) -> Response {
        let place = match self.board_place(req).await {
            Ok(place) => place,
            Err(why) => return refused(&why, 1),
        };
        let id = match req.args.first().map(|a| a.parse::<ItemId>()) {
            Some(Ok(id)) => id,
            _ => return refused(&Refusal("A wait names a step.".into()), 2),
        };
        let seconds = req.args.get(1).and_then(|s| s.parse().ok()).unwrap_or(WAIT_MOST);
        match self.boards.answered(&place.session, id, seconds).await {
            Ok(outcome) => Response::ok(String::new(), outcome),
            Err(why) => refused(&why, 1),
        }
    }

    /// `board`, the desktop's: a change made by the person. Never from a
    /// pane or a child: what an agent runs there is an agent's.
    pub(super) async fn board_op(&self, req: &Request, caller: &Caller) -> Response {
        if caller.child.is_some() || !req.block.trim().is_empty() {
            return refused(&Refusal("Only the Olo desktop asks this. In a pane, use `olo task`.".into()), 69);
        }
        #[derive(Deserialize)]
        struct Asked {
            session_id: String,
            change: Change,
        }
        let asked = match serde_json::from_value::<Asked>(req.obj.clone().unwrap_or_default()) {
            Ok(asked) => asked,
            Err(e) => return refused(&Refusal(format!("This host's agents service doesn't know that change: {e}")), 2),
        };
        match self.session_ids().await {
            Ok(sessions) if sessions.contains(&asked.session_id) => {
                self.boards.look_for_ended(Some(&asked.session_id)).await;
                changed(self.boards.change(&asked.session_id, &asked.change, Who::Person).await)
            }
            Ok(_) => refused(&Refusal("That session has closed.".into()), 1),
            Err(e) => refused(&Refusal(format!("Rex's sessions couldn't be read ({e}), so nothing was changed.")), 1),
        }
    }

    /// The boards beside Rex's sessions, as a service starts: what closed
    /// while none ran is seen now.
    pub(super) async fn boards_kept(&self, sessions: &[String]) {
        self.boards.listed(sessions).await;
        for (session, windows) in self.boards.claims() {
            if !sessions.contains(&session) || self.seen(&session).await.is_err() {
                continue;
            }
            let there = self.lock().sessions.get(&session).map(|s| s.windows.clone()).unwrap_or_default();
            let gone: Vec<String> = windows.into_iter().filter(|w| !there.contains(w)).collect();
            self.boards.tabs_closed(&session, &gone).await;
        }
        self.boards.look_for_ended(None).await;
    }

    pub(super) fn boards_soon_closed(self: &Arc<Self>, session: &str, window: Option<&str>) {
        // (Off the thread that takes the server's events: a write waits for the disk.)
        let (service, session, window) = (self.clone(), session.to_owned(), window.map(str::to_owned));
        tokio::spawn(async move {
            match window {
                Some(window) => service.boards.tabs_closed(&session, &[window]).await,
                None => service.boards.session_closed(&session).await,
            }
        });
    }
}
