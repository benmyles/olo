//! Who is here (`olo_armada_proto::presence`): each of a person's apps holds a presence
//! channel while it is connected, and says on it what it has in front of it. Kept here, in
//! memory: who, since when, by which way in, and each app's place; pushed to people's apps
//! when it changes (a person arriving or leaving at once, a move at most every
//! `PLACES_PUSHED_EVERY_MS`, the latest), asked by `oa who`. Never an event, never written
//! down: an agent reads only what `oa who` gives it of its own tree (`people_here`).

use std::{
    collections::BTreeMap,
    io::{BufReader, Write as _},
    os::unix::net::UnixStream,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use olo_armada_proto::{
    AuthLevel, PresenceEntry, ServerPush, UserIdentity, now_ms,
    presence::{PLACE_NAME_MOST, PLACES_PUSHED_EVERY_MS, PersonHere, Place, PlaceTab, PresenceSays, PresenceVia, Presenting, SAYS_LINE_MOST, Showing},
};
use olo_sync::Mutex;

use super::{ArmadaEngine, PUSH_QUEUE_CAP};

type Subs = crate::engine::PushSubs;

/// The people connected now, by their apps' channels.
pub(crate) struct People {
    shared: Arc<Shared>,
}

struct Shared {
    reg: Mutex<Registry>,
    /// Everyone's push streams (the engine's): who is here is pushed to all of them.
    subs: Subs,
}

#[derive(Default)]
struct Registry {
    /// The last channel's number.
    last: u64,
    conns: BTreeMap<u64, Conn>,
    /// When who is here was last pushed, and whether a push of places waits for its time.
    pushed_at: Option<Instant>,
    waiting: bool,
}

/// One app's channel: whose, since when, by which way in, what it shows, and its own push
/// stream (what is for that person alone: their notifications).
struct Conn {
    user: UserIdentity,
    since_ms: i64,
    via: PresenceVia,
    place: Place,
    typing_since_ms: Option<i64>,
    changed_ms: i64,
    tx: mpsc::SyncSender<ServerPush>,
    /// It draws a pin for its agent, asked (`Presenting::draws`).
    draws_pins: bool,
}

/// Which app is asked to draw a pin of a tree ([`People::drawer`]).
pub(crate) enum Drawer {
    /// This channel's, whose person is `user`.
    Channel { conn: u64, user: String },
    /// Every app that draws pins was asked within the last second: the soonest is free then.
    Busy(Instant),
    /// Apps are connected, and none draws pins (each older than it).
    Older,
    /// No app is connected.
    Nobody,
}

impl People {
    pub(crate) fn new(subs: Subs) -> People {
        // (Numbered on from this daemon's start, in thousandths of its milliseconds: a number
        // a daemon before it told an app is never one of this one's. From one, an app that
        // came back after a restart, replacing the channel it had, put out the same person's
        // other app, numbered the same here.)
        let last = u64::try_from(now_ms()).unwrap_or_default().saturating_mul(1000);
        People { shared: Arc::new(Shared { reg: Mutex::new(Registry { last, ..Registry::default() }), subs }) }
    }

    /// Everyone connected now, once each, their apps' places in the order they came.
    pub(crate) fn entries(&self) -> Vec<PresenceEntry> {
        entries_of(&self.shared.reg.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Sends `push` to each of `handle`'s apps here: whether any is.
    pub(crate) fn tell(&self, handle: &str, push: &ServerPush) -> bool {
        let reg = self.shared.reg.lock().unwrap_or_else(|e| e.into_inner());
        let mut told = false;
        for conn in reg.conns.values().filter(|c| c.user.handle == handle) {
            // (A stream too far behind to take it is closing: its app is gone or stuck.)
            told |= conn.tx.try_send(push.clone()).is_ok();
        }
        told
    }

    /// The app to ask to draw a pin of `tree_id`: one that draws pins, not asked in the
    /// `every` before `now` (the engine's clock) by `asked` (each channel's last ask); of
    /// those, one showing that tree, then the one whose place changed last (its person is
    /// most likely at it).
    pub(crate) fn drawer(&self, tree_id: &str, asked: &std::collections::HashMap<u64, Instant>, every: std::time::Duration, now: Instant) -> Drawer {
        let reg = self.shared.reg.lock().unwrap_or_else(|e| e.into_inner());
        if reg.conns.is_empty() {
            return Drawer::Nobody;
        }
        let mut soonest: Option<Instant> = None;
        let mut best: Option<(bool, i64, u64, &str)> = None;
        for (id, conn) in reg.conns.iter().filter(|(_, c)| c.draws_pins) {
            if let Some(at) = asked.get(id).filter(|at| now.saturating_duration_since(**at) < every) {
                let free = *at + every;
                soonest = Some(soonest.map_or(free, |s| s.min(free)));
                continue;
            }
            let rank = (conn.place.tree_id.as_deref() == Some(tree_id), conn.changed_ms, *id, conn.user.handle.as_str());
            if best.is_none_or(|b| (rank.0, rank.1) > (b.0, b.1)) {
                best = Some(rank);
            }
        }
        match (best, soonest) {
            (Some((_, _, conn, user)), _) => Drawer::Channel { conn, user: user.trim().to_owned() },
            (None, Some(free)) => Drawer::Busy(free),
            (None, None) => Drawer::Older,
        }
    }

    /// Whose channel `conn` is (its person's handle), while it is open.
    pub(crate) fn user_of(&self, conn: u64) -> Option<String> {
        self.shared.reg.lock().unwrap_or_else(|e| e.into_inner()).conns.get(&conn).map(|c| c.user.handle.clone())
    }

    /// Sends `push` to channel `conn` alone: whether it took it.
    pub(crate) fn send_to(&self, conn: u64, push: ServerPush) -> bool {
        let reg = self.shared.reg.lock().unwrap_or_else(|e| e.into_inner());
        reg.conns.get(&conn).is_some_and(|c| c.tx.try_send(push).is_ok())
    }

    /// Who is connected now, as `oa who TREE` gives them: each person once, and what each of
    /// their apps has in front of it in `tree_id` (an app showing another tree, or none,
    /// shows nothing of this one). How the host knows them, since when and by which ways in
    /// are a person's to read: `access::narrow` takes them out for an agent.
    pub(crate) fn here(&self, tree_id: &str) -> Vec<PersonHere> {
        let reg = self.shared.reg.lock().unwrap_or_else(|e| e.into_inner());
        let mut people: BTreeMap<&str, PersonHere> = BTreeMap::new();
        for conn in reg.conns.values() {
            let person = people.entry(conn.user.handle.as_str()).or_insert_with(|| PersonHere {
                handle: conn.user.handle.clone(),
                display_name: conn.user.display_name.clone(),
                showing: Vec::new(),
                known_by: Some(conn.user.auth_level.clone()),
                connected_at: Some(conn.since_ms),
                ways_in: Vec::new(),
            });
            person.connected_at = person.connected_at.map(|at| at.min(conn.since_ms));
            if !person.ways_in.contains(&conn.via) {
                person.ways_in.push(conn.via);
            }
            if conn.place.tree_id.as_deref() == Some(tree_id) {
                person.showing.push(Showing { tab: conn.place.tab, agent: conn.place.agent.clone(), typing: conn.place.typing });
            }
        }
        people.into_values().collect()
    }

    /// Each project's places now: its apps' places in it, by their channels, in their order
    /// (what decides whether a pin's source runs: `pin_source`).
    pub(crate) fn places_by_project(&self) -> BTreeMap<String, Vec<(u64, Place)>> {
        let reg = self.shared.reg.lock().unwrap_or_else(|e| e.into_inner());
        let mut by: BTreeMap<String, Vec<(u64, Place)>> = BTreeMap::new();
        for (id, conn) in &reg.conns {
            if let Some(tree) = &conn.place.tree_id {
                by.entry(tree.clone()).or_default().push((*id, conn.place.clone()));
            }
        }
        by
    }

    /// A channel of `user`'s opened (by `via`), replacing `replaces` where that is one of
    /// theirs: its number, told it first on `tx`; who is here pushed at once.
    pub(crate) fn join(&self, user: UserIdentity, via: PresenceVia, replaces: Option<u64>, draws_pins: bool, tx: mpsc::SyncSender<ServerPush>) -> u64 {
        let mut reg = self.shared.reg.lock().unwrap_or_else(|e| e.into_inner());
        reg.last += 1;
        let conn = reg.last;
        // (A reconnect: the channel it had may be held still, till its network's timeout.
        // Only the same person's is let go.)
        if let Some(old) = replaces
            && reg.conns.get(&old).is_some_and(|c| c.user.handle == user.handle)
        {
            reg.conns.remove(&old);
        }
        let _ = tx.try_send(ServerPush::Present { conn });
        self.shared.subs.lock().unwrap_or_else(|e| e.into_inner()).push((crate::engine::push_sub_id(), tx.clone()));
        let now = now_ms();
        reg.conns.insert(conn, Conn { user, since_ms: now, via, place: Place::default(), typing_since_ms: None, changed_ms: now, tx, draws_pins });
        push_now(&self.shared, &mut reg);
        conn
    }

    /// Channel `conn` says it shows `place` now: kept, and pushed when its time comes.
    fn moved(&self, conn: u64, place: Place) {
        let mut reg = self.shared.reg.lock().unwrap_or_else(|e| e.into_inner());
        let Some(c) = reg.conns.get_mut(&conn) else { return };
        if c.place == place {
            return;
        }
        let now = now_ms();
        c.typing_since_ms = match (place.typing, c.place.typing) {
            (None, _) => None,
            (Some(into), Some(was)) if into == was && place.agent == c.place.agent => c.typing_since_ms,
            (Some(_), _) => Some(now),
        };
        c.place = place;
        c.changed_ms = now;
        places_changed(&self.shared, &mut reg);
    }

    /// Channel `conn` closed: its place goes at once.
    fn left(&self, conn: u64) {
        let mut reg = self.shared.reg.lock().unwrap_or_else(|e| e.into_inner());
        if reg.conns.remove(&conn).is_some() {
            push_now(&self.shared, &mut reg);
        }
    }
}

/// Everyone in `reg`, once each.
fn entries_of(reg: &Registry) -> Vec<PresenceEntry> {
    let mut people: BTreeMap<&str, PresenceEntry> = BTreeMap::new();
    let mut latest: BTreeMap<&str, i64> = BTreeMap::new();
    for (id, conn) in &reg.conns {
        let place = olo_armada_proto::presence::PresencePlace {
            conn: *id,
            since_ms: conn.since_ms,
            via: conn.via,
            place: conn.place.clone(),
            typing_since_ms: conn.typing_since_ms,
            changed_ms: conn.changed_ms,
        };
        let entry = people.entry(conn.user.handle.as_str()).or_insert_with(|| PresenceEntry {
            handle: conn.user.handle.clone(),
            display_name: conn.user.display_name.clone(),
            focused_agent: None,
            auth_level: conn.user.auth_level.clone(),
            connected_at: conn.since_ms,
            places: Vec::new(),
        });
        entry.connected_at = entry.connected_at.min(conn.since_ms);
        // (What an older app reads: the agent of the app that changed last.)
        let last = latest.entry(conn.user.handle.as_str()).or_insert(i64::MIN);
        if conn.changed_ms >= *last {
            *last = conn.changed_ms;
            entry.focused_agent = conn.place.agent.clone();
        }
        entry.places.push(place);
    }
    people.into_values().collect()
}

/// Who is here, pushed to everyone's stream now.
fn push_now(shared: &Shared, reg: &mut Registry) {
    reg.pushed_at = Some(Instant::now());
    let list = entries_of(reg);
    // (With the registry still held: two changes are pushed in the order they were made.)
    let mut subs = shared.subs.lock().unwrap_or_else(|e| e.into_inner());
    subs.retain(|(_, tx)| tx.try_send(ServerPush::PresenceUpdated(list.clone())).is_ok());
}

/// A place changed: pushed now, where none was pushed in the last
/// `PLACES_PUSHED_EVERY_MS`; else once that much has passed, as places are then (a thread
/// waits for it, and ends: nothing waits while nobody moves).
fn places_changed(shared: &Arc<Shared>, reg: &mut Registry) {
    let every = Duration::from_millis(PLACES_PUSHED_EVERY_MS);
    let since = reg.pushed_at.map(|at| at.elapsed());
    match since {
        Some(since) if since < every => {
            if reg.waiting {
                return;
            }
            reg.waiting = true;
            let wait = every - since;
            let later = shared.clone();
            let spawned = std::thread::Builder::new().name("armada-people".into()).spawn(move || {
                std::thread::sleep(wait);
                let mut reg = later.reg.lock().unwrap_or_else(|e| e.into_inner());
                reg.waiting = false;
                push_now(&later, &mut reg);
            });
            if spawned.is_err() {
                reg.waiting = false;
                push_now(shared, reg);
            }
        }
        _ => push_now(shared, reg),
    }
}

/// A name in a place (a tree's id, an agent's handle) as kept: none where it is longer than
/// any the daemon has, or empty.
fn bounded(name: Option<String>) -> Option<String> {
    name.filter(|n| !n.is_empty() && n.chars().count() <= PLACE_NAME_MOST)
}

/// Who a channel is: as its header says (the bridge's word over QUIC and SSH; on the
/// person's own socket, their app's, as every request there is), as told (no address or
/// key), one line each and bounded; on this computer, the account's own number. None where
/// it names nobody.
fn who_presents(user: Option<UserIdentity>) -> Option<UserIdentity> {
    let user = user?;
    let said = |value: &str, most| olo_armada_proto::said_in_line(value, most);
    let handle = said(&user.handle, olo_armada_proto::presence::HANDLE_MOST)?;
    let display_name = said(&user.display_name, 80).unwrap_or_else(|| handle.clone());
    let mut told = UserIdentity { handle, display_name, ..user.as_told() };
    if let AuthLevel::LocalPeer { uid } = &mut told.auth_level {
        // SAFETY: getuid has no preconditions. (The socket is the account's alone.)
        *uid = unsafe { libc::getuid() };
    }
    if let AuthLevel::ClaimedHandle { handle, .. } = &mut told.auth_level {
        *handle = told.handle.clone();
    }
    Some(told)
}

impl ArmadaEngine {
    /// A presence channel on the person's own socket (`PRESENT {header}`): the person is
    /// here while it is open, and what it says of its place is kept; pushes are written to
    /// it as to a push stream. Read on this thread: a line past its bound, or the channel
    /// closing, ends it, and the person's place goes at once.
    pub(crate) fn serve_presence(&self, header: &str, mut reader: BufReader<UnixStream>, out: UnixStream) {
        let presenting = serde_json::from_str::<Presenting>(header).unwrap_or_default();
        let Some(user) = who_presents(presenting.user) else {
            // (An app whose person has no name: its pushes as a push stream's, and nobody
            // present. Refused, it was told nothing more and connected again and again.)
            self.serve_push_stream(out);
            return;
        };
        let Ok(writer) = out.try_clone() else { return };
        let (tx, rx) = mpsc::sync_channel(PUSH_QUEUE_CAP);
        let draws_pins = presenting.draws.iter().any(|d| d == olo_armada_proto::presence::DRAWS_PIN);
        let conn = self.people.join(user, presenting.via.unwrap_or_default(), presenting.replaces, draws_pins, tx);
        // (Pushes on a thread of their own, as they come; this one reads what the app says.)
        let wrote = std::thread::Builder::new().name("armada-present".into()).spawn(move || {
            let mut writer = writer;
            while let Ok(push) = rx.recv() {
                let Ok(json) = serde_json::to_string(&push) else { continue };
                if writer.write_all(format!("{json}\n").as_bytes()).is_err() {
                    break;
                }
            }
            let _ = writer.shutdown(std::net::Shutdown::Both);
        });
        if wrote.is_ok() {
            while let Some(line) = crate::endpoints::read_line_bounded(&mut reader, SAYS_LINE_MOST) {
                match serde_json::from_slice::<PresenceSays>(&line) {
                    Ok(PresenceSays::Place { place }) => {
                        let place = self.known_place(place);
                        self.people.moved(conn, place);
                        self.sources_places_changed();
                    }
                    // (A newer app's word, or none: nothing.)
                    Ok(PresenceSays::Unknown) | Err(_) => {}
                }
            }
        }
        // (Closed first: its writer, woken by the push of who is here now, ends at once.)
        let _ = out.shutdown(std::net::Shutdown::Both);
        self.people.left(conn);
        self.sources_places_changed();
    }

    /// `place` as kept: a tree the daemon doesn't have, or an agent not in it, as none; an
    /// agent only on the Agent tab; typing only to an agent.
    fn known_place(&self, place: Place) -> Place {
        let tree_id = bounded(place.tree_id).filter(|t| self.db.get_tree(t).is_ok());
        let agent = match (&tree_id, place.tab) {
            (Some(tree), Some(PlaceTab::Agent)) => bounded(place.agent).filter(|h| self.db.get_agent(tree, h).is_ok()),
            _ => None,
        };
        let typing = place.typing.filter(|_| agent.is_some());
        Place { tab: place.tab.filter(|_| tree_id.is_some()), unlocked: place.unlocked && agent.is_some(), tree_id, agent, typing }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A channel's number one daemon told an app is never another's: an app connected again
    /// to a daemon started since, saying which channel of its own it replaces, puts out none
    /// of the same person's other apps there.
    #[test]
    fn a_reconnect_to_a_daemon_started_since_puts_out_no_other_app() {
        let sam = UserIdentity { handle: "sam".into(), email: String::new(), display_name: "Sam".into(), auth_level: AuthLevel::LocalPeer { uid: 0 } };
        let before = People::new(Subs::default());
        let (tx, _first) = mpsc::sync_channel(PUSH_QUEUE_CAP);
        let told = before.join(sam.clone(), PresenceVia::Local, None, false, tx);
        // (A restart takes longer than this.)
        std::thread::sleep(Duration::from_millis(2));
        let after = People::new(Subs::default());
        let (tx, _other) = mpsc::sync_channel(PUSH_QUEUE_CAP);
        let other_app = after.join(sam.clone(), PresenceVia::Local, None, false, tx);
        let (tx, _again) = mpsc::sync_channel(PUSH_QUEUE_CAP);
        after.join(sam, PresenceVia::Local, Some(told), false, tx);
        let here = after.entries();
        assert_eq!(here.len(), 1, "one person");
        assert!(here[0].places.iter().any(|p| p.conn == other_app), "the other app was put out: {here:?}");
        assert_eq!(here[0].places.len(), 2);
    }
}
