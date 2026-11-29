//! The real account: MTProto through grammers on a tokio runtime of the
//! backend's own. Reading is done with Telegram's own calls (raw TL), so
//! everything the official apps show is within reach (archived chats,
//! folders, topics, read states, drafts, reactions); sending, editing,
//! downloading and uploading go through grammers' client. Every user and
//! chat a reply names is remembered (their access hashes in the
//! session, their names here) so messages can be shown with who sent
//! them. The chat list and each chat's latest messages are cached on
//! disk, so the app shows them at once next time while Telegram is
//! asked again.

use olo_sync::Mutex;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    },
    time::Duration,
};

use grammers_client::{Client, InvocationError, media::Attribute, message::InputMessage};
use grammers_mtsender::{ConnectionParams, SenderPool};
use grammers_session::{
    Session,
    types::{PeerId, PeerInfo, PeerKind, PeerRef},
};
use grammers_tl_types as tl;
use tokio::sync::mpsc::UnboundedReceiver;

use crate::outbox::{Change, Outbox};
use crate::{
    account::{self, Store},
    backend::{Cmd, Event, Outgoing, Pic, Sink, Status},
    model::*,
};

/// What's known of a user or chat, from the replies that named them.
#[derive(Clone, Debug, Default)]
struct Who {
    name: String,
    username: Option<String>,
    photo: Option<i64>,
    kind: ChatKind,
    contact: bool,
    verified: bool,
    seen: Option<Seen>,
    members: Option<u32>,
}

struct Ctx {
    client: Client,
    sink: Sink,
    store: Arc<Store>,
    me: AtomicI64,
    who: Mutex<HashMap<ChatId, Who>>,
    chats: Mutex<HashMap<ChatId, Chat>>,
    /// One load of the chat list at a time (a pin made elsewhere asks for
    /// another while the first is under way).
    loading: tokio::sync::Mutex<()>,
    /// The chat list changed: it's written to disk (`cache_due` wakes the
    /// writer), a second after the person's own change or a whole list
    /// (`cache_soon`), else within half a minute (a message come in), and
    /// only once `chats` holds all of it (the cache read in, or a whole
    /// list loaded: `cache_ready`).
    cache_due: tokio::sync::Notify,
    cache_soon: tokio::sync::Notify,
    cache_ready: std::sync::atomic::AtomicBool,
    /// Each message's media as Telegram described it (to download it).
    media: Mutex<HashMap<(ChatId, MsgId), tl::enums::MessageMedia>>,
    fetching: Mutex<HashSet<Pic>>,
    /// Chats an update changed the state of (archived, read, marked,
    /// muted, pinned): read again from Telegram in a moment, in batches
    /// (`confirm`), so what it has now wins over an update replayed or
    /// come out of order.
    confirming: Mutex<HashSet<ChatId>>,
    confirm_due: tokio::sync::Notify,
    /// The person's changes not yet in Telegram (`outbox`), and what
    /// wakes the task sending them.
    outbox: Mutex<Outbox>,
    outbox_due: tokio::sync::Notify,
    /// How many there were when the sending began (for "3 of 7").
    outbox_total: AtomicI64,
    /// The chat list has been read whole from Telegram this run (a chat
    /// not in it is gone).
    list_whole: std::sync::atomic::AtomicBool,
    /// Per-message FIFO queues for `Cmd::React` so a slower retry on an older
    /// choice can never overtake and overwrite a newer reaction on the same
    /// message.
    react_queues: Mutex<HashMap<(ChatId, MsgId), VecDeque<(u64, Vec<ReactionChoice>)>>>,
    /// Per-message refresh generations ordering concurrent update-triggered
    /// refreshes (`UpdateEditMessage`, `UpdateMessageReactions`) and command
    /// refreshes (`apply_reactions`, `Cmd::Edit`) so stale snapshots waiting on
    /// `by_ids` or `fetch_replies` can never overwrite newer ones.
    refreshes: RefreshTracker,
}

#[derive(Default)]
struct RefreshState {
    next_seq: u64,
    /// Per-message `(last_emitted_seq, in_flight_count)` while any refresh is active.
    active: HashMap<(ChatId, MsgId), (u64, usize)>,
    /// Messages recently mutated or deleted by a local command (`apply_reactions`,
    /// `Cmd::Edit`, `Cmd::PinMessage`, `Cmd::Delete`) so a queued `UpdateEditMessage`
    /// carrying a pre-mutation/pre-delete snapshot re-fetches current server state.
    recent_mutations: HashMap<(ChatId, MsgId), std::time::Instant>,
    /// Non-channel message IDs recently deleted via peerless `UpdateDeleteMessages`.
    recent_peerless_deletes: HashMap<MsgId, std::time::Instant>,
}

const RECENT_MUTATION_WINDOW: Duration = Duration::from_secs(60);

/// Orders concurrent refreshes of the same `(ChatId, MsgId)` without retaining
/// active entries once all in-flight refreshes finish.
///
/// Tracks the highest *emitted* (or invalidated-by-delete) sequence rather than
/// the highest started sequence, so a newer refresh that fails can never
/// suppress an earlier successful snapshot, and a command refresh that is
/// superseded only skips emission once the newer snapshot has already been
/// published.
#[derive(Default)]
struct RefreshTracker {
    state: Mutex<RefreshState>,
}

struct RefreshTicket<'a> {
    tracker: &'a RefreshTracker,
    key: (ChatId, MsgId),
    seq: u64,
    had_concurrent: bool,
}

impl RefreshTracker {
    fn begin(&self, key: (ChatId, MsgId)) -> RefreshTicket<'_> {
        let mut s = self.state.lock().unwrap();
        s.next_seq = s.next_seq.wrapping_add(1);
        let seq = s.next_seq;
        let entry = s.active.entry(key).or_insert((0, 0));
        entry.1 += 1;
        let had_concurrent = entry.1 > 1;
        RefreshTicket { tracker: self, key, seq, had_concurrent }
    }

    fn mark_mutated(&self, key: (ChatId, MsgId)) {
        let now = std::time::Instant::now();
        let mut s = self.state.lock().unwrap();
        s.recent_mutations.retain(|_, at| now.saturating_duration_since(*at) < RECENT_MUTATION_WINDOW);
        s.recent_mutations.insert(key, now);
    }

    fn was_recently_mutated(&self, key: (ChatId, MsgId)) -> bool {
        let now = std::time::Instant::now();
        let s = self.state.lock().unwrap();
        if s.recent_mutations.get(&key).is_some_and(|at| now.saturating_duration_since(*at) < RECENT_MUTATION_WINDOW) {
            return true;
        }
        !is_channel_peer(key.0) && s.recent_peerless_deletes.get(&key.1).is_some_and(|at| now.saturating_duration_since(*at) < RECENT_MUTATION_WINDOW)
    }

    /// Invalidate every in-flight refresh for deleted message(s), record the
    /// deletions so queued pre-delete edits verify server existence before
    /// publishing, and execute `f` (emitting `Event::Deleted`) under the same lock.
    fn invalidate_deleted(&self, chat: Option<ChatId>, ids: &[MsgId], f: impl FnOnce()) {
        let now = std::time::Instant::now();
        let mut s = self.state.lock().unwrap();
        s.next_seq = s.next_seq.wrapping_add(1);
        let seq = s.next_seq;
        for (&(c, id), entry) in s.active.iter_mut() {
            let matches_chat = match chat {
                Some(target) => c == target,
                None => !is_channel_peer(c),
            };
            if matches_chat && ids.contains(&id) {
                entry.0 = entry.0.max(seq);
            }
        }
        s.recent_mutations.retain(|_, at| now.saturating_duration_since(*at) < RECENT_MUTATION_WINDOW);
        s.recent_peerless_deletes.retain(|_, at| now.saturating_duration_since(*at) < RECENT_MUTATION_WINDOW);
        match chat {
            Some(target) => {
                for &id in ids {
                    s.recent_mutations.insert((target, id), now);
                }
            }
            None => {
                for &id in ids {
                    s.recent_peerless_deletes.insert(id, now);
                }
            }
        }
        f();
    }
}

impl RefreshTicket<'_> {
    fn had_concurrent(&self) -> bool {
        self.had_concurrent
    }

    /// Run `f` under the tracker lock iff no newer refresh (or deletion) for
    /// `self.key` has already been committed. Never call async code inside `f`.
    fn run_if_current(&self, f: impl FnOnce()) -> bool {
        let mut s = self.tracker.state.lock().unwrap();
        if let Some(entry) = s.active.get_mut(&self.key)
            && self.seq > entry.0
        {
            entry.0 = self.seq;
            f();
            true
        } else {
            false
        }
    }
}

impl Drop for RefreshTicket<'_> {
    fn drop(&mut self) {
        let mut s = self.tracker.state.lock().unwrap();
        if let Some(entry) = s.active.get_mut(&self.key) {
            entry.1 = entry.1.saturating_sub(1);
            if entry.1 == 0 {
                s.active.remove(&self.key);
            }
        }
    }
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn id_of(peer: &tl::enums::Peer) -> ChatId {
    PeerId::from(peer).bot_api_dialog_id_unchecked()
}

/// Decode MTProto reactions and report whether Telegram marked the payload as
/// `min` (omitting `chosen_order` for the current user).
fn reactions_from_raw(raw: Option<&tl::enums::MessageReactions>) -> (Vec<Reaction>, bool) {
    match raw {
        Some(tl::enums::MessageReactions::Reactions(r)) => {
            let list = r
                .results
                .iter()
                .filter_map(|c| {
                    let tl::enums::ReactionCount::Count(c) = c;
                    let (emoji, custom_id) = match &c.reaction {
                        tl::enums::Reaction::Emoji(e) => (e.emoticon.clone(), None),
                        tl::enums::Reaction::CustomEmoji(ce) => ("⭐".into(), Some(ce.document_id)),
                        _ => return None,
                    };
                    Some(Reaction { emoji, count: c.count.max(0) as u32, mine: c.chosen_order.is_some(), custom_id })
                })
                .collect();
            (list, r.min)
        }
        _ => (Vec::new(), false),
    }
}

/// Whether a dialog is in the archive: its own `folder_id` when Telegram
/// gives it (1 is the archive, anything else the main list), else the list
/// it was asked for, as Telegram's own apps place a dialog. A chat the
/// main list gave already isn't moved by the archive's pages unless its
/// own folder says so: asked for the archive, Telegram gives the main
/// list's pinned chats again (Ben, 2026-11-09: "my conversations STILL
/// keep moving to archived even when i don't archive them and after i
/// have unarchived them": his two pinned chats, filed as archived by every
/// load of the list since it was read in two parts; Telegram never had
/// them archived, so unarchiving them changed nothing there).
fn in_archive(asked: Option<i32>, own: Option<i32>, in_main_already: bool) -> bool {
    match own {
        Some(f) => f == 1,
        None => asked == Some(1) && !in_main_already,
    }
}

/// What an answer's updates are, by name (for the log: never their
/// content).
fn update_names(r: &tl::enums::Updates) -> Vec<&'static str> {
    use tl::Serializable as _;
    let name = |u: &tl::enums::Update| {
        let b = u.to_bytes();
        b.get(..4).map_or("?", |id| tl::name_for_id(u32::from_le_bytes([id[0], id[1], id[2], id[3]])))
    };
    match r {
        tl::enums::Updates::Updates(u) => u.updates.iter().map(name).collect(),
        tl::enums::Updates::Combined(u) => u.updates.iter().map(name).collect(),
        tl::enums::Updates::UpdateShort(u) => vec![name(&u.update)],
        tl::enums::Updates::TooLong => vec!["updatesTooLong"],
        _ => vec!["(short)"],
    }
}

fn place(archived: bool) -> &'static str {
    if archived { "archived" } else { "the main list" }
}

/// The folder `chat` is in, as Telegram's answer to moving it says (its
/// `updateFolderPeers`), if it says.
fn folder_in(r: &tl::enums::Updates, chat: ChatId) -> Option<i32> {
    let updates = match r {
        tl::enums::Updates::Updates(u) => &u.updates,
        tl::enums::Updates::Combined(u) => &u.updates,
        tl::enums::Updates::UpdateShort(u) => std::slice::from_ref(&u.update),
        _ => return None,
    };
    updates.iter().find_map(|u| match u {
        tl::enums::Update::FolderPeers(f) => f.folder_peers.iter().find_map(|p| {
            let tl::enums::FolderPeer::Peer(p) = p;
            (id_of(&p.peer) == chat).then_some(p.folder_id)
        }),
        _ => None,
    })
}

fn params() -> ConnectionParams {
    let lang = std::env::var("LANG").ok().and_then(|l| l.split(['_', '.']).next().map(str::to_owned)).filter(|l| l.len() == 2).unwrap_or_else(|| "en".into());
    ConnectionParams {
        device_model: "Olo".into(),
        system_version: "Linux".into(),
        app_version: format!("Olo Telegram {}", env!("CARGO_PKG_VERSION")),
        system_lang_code: lang.clone(),
        lang_code: lang,
        ..ConnectionParams::default()
    }
}

/// A client for `api` on `store`, its sender pool running; and the
/// updates that come in. When the network changes (Ben, 2026-11-09: a
/// cable pulled, Wi-Fi left), the connection on the old one is cut
/// (`olo_net`) and the updates would stop until grammers next looks
/// (fifteen minutes on): so a change, with a network to go on with, is
/// passed in as Telegram's own "too many to send" (`updatesTooLong`), and
/// the stream catches up at once (getDifference, on a new connection, the
/// new network's), what came meanwhile included.
pub fn connect(store: Arc<Store>, api: &account::Api) -> (Client, tokio::sync::mpsc::Receiver<grammers_session::updates::UpdatesLike>) {
    use grammers_session::updates::UpdatesLike;
    let pool = SenderPool::with_configuration(store, api.id, params());
    let client = Client::new(pool.handle);
    tokio::spawn(pool.runner.run());
    let (tx, rx) = tokio::sync::mpsc::channel(256);
    let mut from = pool.updates;
    let catch_up = tx.downgrade();
    tokio::spawn(async move {
        while let Some(u) = from.recv().await {
            if tx.send(u).await.is_err() {
                break;
            }
        }
    });
    olo_net::on_change(move || {
        if olo_net::online()
            && let Some(tx) = catch_up.upgrade()
        {
            tracing::info!("telegram: the network changed: catching up on the new one");
            let _ = tx.try_send(UpdatesLike::Updates(tl::enums::Updates::TooLong));
        }
    });
    (client, rx)
}

/// Enqueue `item` onto `key`'s FIFO queue. Returns `true` when no drainer is
/// active for `key` yet and the caller must drive [`drain_keyed_queue`].
fn enqueue_keyed<K: Eq + std::hash::Hash, V>(queues: &Mutex<HashMap<K, VecDeque<V>>>, key: K, item: V) -> bool {
    let mut qs = queues.lock().unwrap();
    match qs.get_mut(&key) {
        Some(q) => {
            q.push_back(item);
            false
        }
        None => {
            let mut q = VecDeque::new();
            q.push_back(item);
            qs.insert(key, q);
            true
        }
    }
}

/// Drain every queued item for `key` strictly in FIFO order, removing the map
/// entry only once the queue is empty under the lock (so no wakeup is lost).
async fn drain_keyed_queue<K, V, F, Fut>(queues: &Mutex<HashMap<K, VecDeque<V>>>, key: K, mut run: F)
where
    K: Eq + std::hash::Hash,
    F: FnMut(V) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    loop {
        let next = {
            let mut qs = queues.lock().unwrap();
            match qs.get_mut(&key).and_then(VecDeque::pop_front) {
                Some(v) => Some(v),
                None => {
                    qs.remove(&key);
                    None
                }
            }
        };
        let Some(item) = next else { break };
        run(item).await;
    }
}

/// Send `reactions` normalized (U+FE0F stripped on standard emoji, as Telegram
/// MTProto expects for `"❤"`, while preserving `CustomEmoji(document_id)`
/// intact). If MTProto rejects the normalized spelling with `REACTION_INVALID`
/// and it differed from the original list, retry once with the original list;
/// never retry unchanged lists or other errors.
async fn send_reactions_with_retry<F, Fut>(reactions: &[ReactionChoice], mut send: F) -> Result<(), InvocationError>
where
    F: FnMut(Vec<ReactionChoice>) -> Fut,
    Fut: std::future::Future<Output = Result<(), InvocationError>>,
{
    if reactions.is_empty() {
        return send(Vec::new()).await;
    }
    let primary: Vec<ReactionChoice> = reactions.iter().map(ReactionChoice::normalized).collect();
    match send(primary.clone()).await {
        Ok(()) => Ok(()),
        Err(err) if primary.as_slice() != reactions && matches!(&err, InvocationError::Rpc(rpc) if rpc.name == "REACTION_INVALID") => send(reactions.to_vec()).await,
        Err(err) => Err(err),
    }
}

/// What an error from Telegram means for the person.
pub fn explain(e: &InvocationError) -> String {
    match e {
        InvocationError::Rpc(rpc) => match rpc.name.as_str() {
            "FLOOD_WAIT" => format!("Telegram asks us to wait {} seconds.", rpc.value.unwrap_or(0)),
            "PHONE_NUMBER_INVALID" => "That phone number isn’t valid.".into(),
            "PHONE_CODE_INVALID" => "That code isn’t right.".into(),
            "PHONE_CODE_EXPIRED" => "That code has expired; ask for another.".into(),
            "PASSWORD_HASH_INVALID" => "That password isn’t right.".into(),
            "API_ID_INVALID" => "Telegram doesn’t know that API ID and hash.".into(),
            "AUTH_KEY_UNREGISTERED" | "SESSION_REVOKED" => "This session was signed out (from another device?).".into(),
            "CHAT_WRITE_FORBIDDEN" => "You can’t write in this chat.".into(),
            "MESSAGE_NOT_MODIFIED" => "Nothing changed.".into(),
            "REACTION_INVALID" => "That reaction isn’t allowed in this chat.".into(),
            name => format!("Telegram said {name}."),
        },
        InvocationError::Io(e) => format!("Telegram couldn’t be reached ({e})."),
        other => other.to_string(),
    }
}

pub fn spawn(from: UnboundedReceiver<Cmd>, sink: Sink) {
    let _ = std::thread::Builder::new().name("telegram".into()).spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("telegram-net").enable_all().build().expect("a runtime");
        rt.block_on(run(from, sink));
    });
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(f).await.expect("a blocking task")
}

/// Why a change didn't get to Telegram.
#[derive(Debug)]
enum Failed {
    /// Not now (asked to wait: `flood`, its seconds; offline; a chat not
    /// known yet): again after the wait.
    Later(Duration, Option<u32>),
    /// Telegram won't take it (the chat is gone, not ours to change).
    Refused(String),
}

impl Failed {
    fn of(e: &InvocationError) -> Failed {
        match e {
            InvocationError::Rpc(r) if r.code == 420 => {
                let s = r.value.unwrap_or(5);
                Failed::Later(Duration::from_secs(u64::from(s)), Some(s))
            }
            InvocationError::Rpc(r) if (400..500).contains(&r.code) => Failed::Refused(explain(e)),
            _ => Failed::Later(Duration::from_secs(5), None),
        }
    }
}

/// Whether incoming message `m` makes one more unread in chat `c`: newer
/// than any message the row knows and than what's read. An update
/// replayed (caught up on) after the list was read counts nothing again.
fn counts_unread(c: &Chat, m: &Message) -> bool {
    !m.out && m.id > c.read_inbox && c.last.as_ref().is_none_or(|l| l.id < m.id)
}

/// Whether an update saying chat `c` was read up to `up_to` is news: one
/// no newer than what's known read (replayed) carries a count of those
/// left unread older than ours.
fn read_moves_on(c: &Chat, up_to: MsgId) -> bool {
    up_to > c.read_inbox
}

/// How far back starting again catches up on updates: further, the
/// chat list read whole is all that's needed.
const CATCH_UP_SECS: i64 = 6 * 3600;

async fn run(mut from: UnboundedReceiver<Cmd>, sink: Sink) {
    let api = match blocking(account::api).await {
        Ok(Some(api)) => api,
        Ok(None) => {
            sink(Event::Status(Status::NotSetUp));
            return idle(from).await;
        }
        Err(e) => {
            sink(Event::Status(Status::Offline(format!("The keyring couldn’t be read ({e})."))));
            return idle(from).await;
        }
    };
    let store = match blocking(Store::load).await {
        Ok(Some(s)) => s,
        Ok(None) => {
            sink(Event::Status(Status::SignedOut));
            return idle(from).await;
        }
        Err(e) => {
            sink(Event::Status(Status::Offline(e)));
            return idle(from).await;
        }
    };
    if let Some(me) = store.me() {
        sink(Event::Me(me));
    }
    sink(Event::Status(Status::Connecting));
    let (client, updates) = connect(store.clone(), &api);
    let ctx = Arc::new(Ctx {
        client,
        sink: sink.clone(),
        store: store.clone(),
        me: AtomicI64::new(store.me().map_or(0, |m| m.id)),
        who: Mutex::new(HashMap::new()),
        chats: Mutex::new(HashMap::new()),
        loading: tokio::sync::Mutex::new(()),
        cache_due: tokio::sync::Notify::new(),
        cache_soon: tokio::sync::Notify::new(),
        cache_ready: std::sync::atomic::AtomicBool::new(false),
        media: Mutex::new(HashMap::new()),
        fetching: Mutex::new(HashSet::new()),
        confirming: Mutex::new(HashSet::new()),
        confirm_due: tokio::sync::Notify::new(),
        outbox: Mutex::new(blocking(Outbox::load).await),
        outbox_due: tokio::sync::Notify::new(),
        outbox_total: AtomicI64::new(0),
        list_whole: std::sync::atomic::AtomicBool::new(false),
        react_queues: Mutex::new(HashMap::new()),
        refreshes: RefreshTracker::default(),
    });
    ctx.emit_sync(None);
    // The account's own archive settings, for the log: Telegram archives
    // (and keeps archived) by itself as they say.
    {
        let client = ctx.client.clone();
        tokio::spawn(async move {
            match client.invoke(&tl::functions::account::GetGlobalPrivacySettings {}).await {
                Ok(tl::enums::GlobalPrivacySettings::Settings(g)) => tracing::info!(
                    "telegram: archive: the account's settings: new chats from non-contacts archived and muted {}, unmuted chats kept archived when a message comes {}, chats in folders kept archived {}",
                    g.archive_and_mute_new_noncontact_peers,
                    g.keep_archived_unmuted,
                    g.keep_archived_folders
                ),
                Err(e) => tracing::info!("telegram: archive: the account's settings couldn't be read: {e}"),
            }
        });
    }
    // A network again (a change, or one back): what's waiting to go, now.
    olo_net::on_change({
        let ctx = Arc::downgrade(&ctx);
        move || {
            if olo_net::online()
                && let Some(ctx) = ctx.upgrade()
            {
                ctx.outbox_due.notify_one();
            }
        }
    });
    // Chats' states as Telegram has them now, for those updates changed.
    {
        let ctx = ctx.clone();
        tokio::spawn(async move {
            loop {
                ctx.confirm_due.notified().await;
                // (The rest of the burst: a catch-up, an archive of many.)
                tokio::time::sleep(Duration::from_millis(300)).await;
                loop {
                    let ids: Vec<ChatId> = {
                        let mut c = ctx.confirming.lock().unwrap();
                        let ids: Vec<ChatId> = c.iter().copied().take(100).collect();
                        for id in &ids {
                            c.remove(id);
                        }
                        ids
                    };
                    if ids.is_empty() {
                        break;
                    }
                    ctx.confirm_now(&ids).await;
                }
            }
        });
    }
    // The chat list on disk follows it (a chat archived or not, a page
    // loaded), so starting again shows what was last known, even when the
    // last load never finished: it was written only after a whole list,
    // and a chat unarchived went back to the archive the cache had it in.
    {
        let ctx = ctx.clone();
        tokio::spawn(async move {
            loop {
                ctx.cache_due.notified().await;
                tokio::select! {
                    _ = ctx.cache_soon.notified() => {}
                    _ = tokio::time::sleep(Duration::from_secs(30)) => {}
                }
                // (The rest of the same change.)
                tokio::time::sleep(Duration::from_secs(1)).await;
                if ctx.cache_ready.load(Ordering::Relaxed) {
                    let chats: Vec<Chat> = ctx.chats.lock().unwrap().values().cloned().collect();
                    blocking(move || Ctx::cache_chats(chats)).await;
                }
            }
        });
    }
    // Who we are, retried until Telegram answers.
    let mut wait = 1;
    loop {
        match ctx.client.get_me().await {
            Ok(user) => {
                let u = &user.raw;
                ctx.remember_users(std::slice::from_ref(u)).await;
                let id = PeerId::from(&tl::enums::Peer::User(tl::types::PeerUser { user_id: user.id().bare_id_unchecked() })).bot_api_dialog_id_unchecked();
                ctx.me.store(id, Ordering::Relaxed);
                let me = Me { id, name: user.full_name(), phone: user.phone().map(|p| format!("+{p}")), username: user.username().map(str::to_owned), photo: user.photo().map(|p| p.photo_id) };
                store.set_me(me.clone());
                sink(Event::Me(me));
                break;
            }
            Err(e) if matches!(&e, InvocationError::Rpc(r) if r.name == "AUTH_KEY_UNREGISTERED" || r.name == "SESSION_REVOKED" || r.name == "USER_DEACTIVATED") => {
                sink(Event::Status(Status::SignedOut));
                sink(Event::Error(explain(&e)));
                let _ = blocking(account::forget_session).await;
                return idle(from).await;
            }
            Err(e) => {
                sink(Event::Status(Status::Offline(explain(&e))));
                tokio::time::sleep(Duration::from_secs(wait)).await;
                wait = (wait * 2).min(60);
            }
        }
    }
    sink(Event::Status(Status::Updating));
    // The person's changes, sent as they're made, and what was left
    // unsent last time now.
    {
        let ctx = ctx.clone();
        tokio::spawn(async move {
            loop {
                ctx.send_outbox().await;
                ctx.outbox_due.notified().await;
            }
        });
    }
    // Save the session now and then (the keyring only when it changed).
    {
        let store = store.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(10)).await;
                let s = store.clone();
                if let Err(e) = blocking(move || s.save(false)).await {
                    tracing::warn!("telegram: the session couldn’t be saved: {e}");
                }
            }
        });
    }
    // Updates.
    {
        let ctx = ctx.clone();
        tokio::spawn(async move {
            // What came while Olo's Telegram was closed, from where it
            // last got to; not from days back (the chat list is read
            // whole anyway, and replaying days of messages and moves
            // only lands old state on it).
            let age = now() - ctx.store.updates_date();
            // (Starting from now needs the account among the peers kept;
            // without it, catching up is still safe, only slower.)
            let catch_up = age < CATCH_UP_SECS || !ctx.store.knows_self();
            if !catch_up {
                tracing::info!("telegram: the updates were last caught up {} h ago: starting from now", age / 3600);
            }
            let cfg = grammers_mtsender::UpdatesConfiguration { catch_up, ..Default::default() };
            let mut stream = match ctx.client.stream_updates(updates, cfg).await {
                Ok(s) => s,
                Err(e) => {
                    (ctx.sink)(Event::Error(format!("Updates couldn’t start ({e}).")));
                    return;
                }
            };
            (ctx.sink)(Event::Status(Status::Online));
            loop {
                match stream.next_raw().await {
                    Ok((update, _, peers)) => {
                        for p in peers.iter_peers() {
                            ctx.remember_peer(p).await;
                        }
                        ctx.update(update).await;
                        // Where we've got to, into the session (on disk
                        // with its next save): grammers doesn't keep it
                        // itself, and without it every start replayed
                        // everything since signing in.
                        if let Err(e) = stream.sync_update_state().await {
                            tracing::warn!("telegram: the updates' state couldn't be kept: {e}");
                        }
                    }
                    Err(e) => {
                        (ctx.sink)(Event::Status(Status::Offline(explain(&e))));
                        // No network: until there's one (not every 2 s).
                        if !olo_net::online() {
                            let _ = tokio::task::spawn_blocking(|| olo_net::wait_online(None, &|| false)).await;
                        }
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        (ctx.sink)(Event::Status(Status::Online));
                        // Back: the changes waiting go now.
                        ctx.outbox_due.notify_one();
                    }
                }
            }
        });
    }
    while let Some(cmd) = from.recv().await {
        if let Cmd::React { chat, id, reactions, seq } = cmd {
            // Enqueue synchronously in exact receive order; only spawn a
            // drainer when no worker is already running for `(chat, id)`.
            if enqueue_keyed(&ctx.react_queues, (chat, id), (seq, reactions)) {
                let ctx = ctx.clone();
                tokio::spawn(async move {
                    drain_keyed_queue(&ctx.react_queues, (chat, id), |(seq, reactions)| {
                        let ctx = ctx.clone();
                        async move {
                            if let Err(e) = ctx.apply_reactions(chat, id, reactions).await {
                                (ctx.sink)(Event::Error(e));
                            }
                            (ctx.sink)(Event::ReactFinished { chat, id, seq });
                            ctx.cache_soon.notify_one();
                        }
                    })
                    .await;
                });
            }
            continue;
        }
        let ctx = ctx.clone();
        tokio::spawn(async move {
            if let Err(e) = ctx.handle(cmd).await {
                (ctx.sink)(Event::Error(e));
            }
            // What the person changed is on disk in a moment.
            ctx.cache_soon.notify_one();
        });
    }
    let _ = blocking(move || store.save(false)).await;
}

/// No account to talk to: answer what can be answered.
async fn idle(mut from: UnboundedReceiver<Cmd>) {
    while from.recv().await.is_some() {}
}

/// A picture's file name in the cache.
fn media_dir() -> PathBuf {
    account::dir().join("media")
}

fn safe_name(name: &str) -> String {
    name.chars().map(|c| if c == '/' || c == '\0' { '_' } else { c }).collect()
}

impl Ctx {
    async fn apply_reactions(&self, chat: ChatId, id: MsgId, reactions: Vec<ReactionChoice>) -> Result<(), String> {
        let peer = self.peer(chat).await?;
        send_reactions_with_retry(&reactions, |list| {
            let client = self.client.clone();
            async move {
                let input = if list.is_empty() {
                    grammers_client::message::InputReactions::remove()
                } else {
                    let raw: Vec<tl::enums::Reaction> = list
                        .into_iter()
                        .map(|choice| match choice {
                            ReactionChoice::Emoji(emoticon) => tl::enums::Reaction::Emoji(tl::types::ReactionEmoji { emoticon }),
                            ReactionChoice::CustomEmoji(document_id) => tl::enums::Reaction::CustomEmoji(tl::types::ReactionCustomEmoji { document_id }),
                        })
                        .collect();
                    grammers_client::message::InputReactions::from(raw)
                };
                client.send_reactions(peer, id, input).await
            }
        })
        .await
        .map_err(|e| explain(&e))?;
        self.refreshes.mark_mutated((chat, id));
        let ticket = self.refreshes.begin((chat, id));
        let (msgs, raw_media) = self.by_ids_for_refresh(chat, &[id]).await?;
        self.publish_refreshed(&ticket, msgs, raw_media);
        Ok(())
    }

    fn publish_refreshed(&self, ticket: &RefreshTicket<'_>, msgs: Vec<Message>, raw_media: Vec<Option<tl::enums::MessageMedia>>) {
        if msgs.is_empty() {
            return;
        }
        ticket.run_if_current(|| {
            for (m, raw_md) in msgs.into_iter().zip(raw_media) {
                {
                    let mut media = self.media.lock().unwrap();
                    match raw_md {
                        Some(md) => {
                            media.insert((m.chat, m.id), md);
                        }
                        None => {
                            media.remove(&(m.chat, m.id));
                        }
                    }
                }
                self.touch_chat(&m, false);
                self.emit(Event::Edited(m));
            }
        });
    }

    fn me(&self) -> i64 {
        self.me.load(Ordering::Relaxed)
    }

    fn emit(&self, e: Event) {
        (self.sink)(e);
    }

    async fn remember_users(&self, users: &[tl::enums::User]) {
        let mut infos = Vec::new();
        for u in users {
            infos.push(PeerInfo::from(u));
            if let tl::enums::User::User(u) = u {
                let id = u.id;
                let name = [u.first_name.as_deref(), u.last_name.as_deref()].into_iter().flatten().collect::<Vec<_>>().join(" ");
                let name = if u.deleted {
                    "Deleted Account".to_owned()
                } else if name.is_empty() {
                    "Unknown".into()
                } else {
                    name
                };
                let seen = u.status.as_ref().and_then(seen_of);
                let photo = match &u.photo {
                    Some(tl::enums::UserProfilePhoto::Photo(p)) => Some(p.photo_id),
                    _ => None,
                };
                let kind = if u.is_self {
                    ChatKind::Saved
                } else if u.bot {
                    ChatKind::Bot
                } else {
                    ChatKind::User
                };
                let w = Who { name, username: u.username.clone(), photo, kind, contact: u.contact, verified: u.verified, seen, members: None };
                let mut who = self.who.lock().unwrap();
                // A "min" user carries less than we may know already.
                if u.min
                    && let Some(old) = who.get(&id)
                {
                    let mut w = w;
                    w.contact = old.contact;
                    w.seen = w.seen.or(old.seen.clone());
                    who.insert(id, w);
                } else {
                    who.insert(id, w);
                }
            }
        }
        let _ = self.store.cache_peers(infos).await;
    }

    async fn remember_chats(&self, chats: &[tl::enums::Chat]) {
        let mut infos = Vec::new();
        for c in chats {
            infos.push(PeerInfo::from(c));
            let (id, w) = match c {
                tl::enums::Chat::Chat(c) => {
                    let photo = match &c.photo {
                        tl::enums::ChatPhoto::Photo(p) => Some(p.photo_id),
                        _ => None,
                    };
                    (-c.id, Who { name: c.title.clone(), photo, kind: ChatKind::Group, members: Some(c.participants_count.max(0) as u32), ..Who::default() })
                }
                tl::enums::Chat::Forbidden(c) => (-c.id, Who { name: c.title.clone(), kind: ChatKind::Group, ..Who::default() }),
                tl::enums::Chat::Channel(c) => {
                    let photo = match &c.photo {
                        tl::enums::ChatPhoto::Photo(p) => Some(p.photo_id),
                        _ => None,
                    };
                    let kind = if c.forum {
                        ChatKind::Forum
                    } else if c.megagroup || c.gigagroup {
                        ChatKind::Group
                    } else {
                        ChatKind::Channel
                    };
                    let members = c.participants_count.map(|n| n.max(0) as u32);
                    (-1_000_000_000_000 - c.id, Who { name: c.title.clone(), username: c.username.clone(), photo, kind, verified: c.verified, members, ..Who::default() })
                }
                tl::enums::Chat::ChannelForbidden(c) => {
                    (-1_000_000_000_000 - c.id, Who { name: c.title.clone(), kind: if c.megagroup { ChatKind::Group } else { ChatKind::Channel }, ..Who::default() })
                }
                _ => continue,
            };
            let mut who = self.who.lock().unwrap();
            let members = w.members.or(who.get(&id).and_then(|o| o.members));
            who.insert(id, Who { members, ..w });
        }
        let _ = self.store.cache_peers(infos).await;
    }

    async fn remember_peer(&self, p: &grammers_client::peer::Peer) {
        use grammers_client::peer::Peer;
        match p {
            Peer::User(u) => self.remember_users(std::slice::from_ref(&u.raw)).await,
            Peer::Group(g) => self.remember_chats(std::slice::from_ref(&g.raw)).await,
            Peer::Channel(c) => self.remember_chats(&[tl::enums::Chat::Channel(c.raw.clone())]).await,
            _ => {}
        }
    }

    fn name_of(&self, id: ChatId) -> Option<String> {
        if id == self.me() {
            return Some("You".into());
        }
        self.who.lock().unwrap().get(&id).map(|w| w.name.clone())
    }

    async fn peer(&self, chat: ChatId) -> Result<PeerRef, String> {
        let id = PeerId::from_bot_api_dialog_id(chat).ok_or("Not a chat Telegram knows.")?;
        if chat == self.me() {
            return Ok(PeerRef { id: PeerId::self_user(), auth: Default::default() });
        }
        self.store.peer_ref(id).await.ok().flatten().ok_or_else(|| "This chat isn’t known yet; open the chat list first.".into())
    }

    fn input_peer(r: &PeerRef) -> tl::enums::InputPeer {
        r.into()
    }

    /// Pure conversion of a raw TL message into `(Message, raw_media, reactions_min)`
    /// without mutating `self.media`, so deferred refresh paths only commit
    /// attachment metadata once their refresh ticket wins.
    fn convert_parts(&self, raw: &tl::enums::Message) -> Option<(Message, Option<tl::enums::MessageMedia>, bool)> {
        let me = self.me();
        match raw {
            tl::enums::Message::Empty(_) => None,
            tl::enums::Message::Message(m) => {
                let chat = id_of(&m.peer_id);
                let from_id = m.from_id.as_ref().map(id_of).or(if m.out {
                    Some(me)
                } else if chat > 0 {
                    Some(chat)
                } else {
                    None
                });
                let from = from_id.map(|id| {
                    let w = self.who.lock().unwrap().get(&id).cloned();
                    Sender { id, name: if id == me { "You".into() } else { w.as_ref().map_or_else(|| "Unknown".into(), |w| w.name.clone()) }, photo: w.and_then(|w| w.photo) }
                });
                let (reply_to, topic) = match &m.reply_to {
                    Some(tl::enums::MessageReplyHeader::Header(h)) => {
                        let topic = if h.forum_topic { h.reply_to_top_id.or(h.reply_to_msg_id) } else { None };
                        // In a forum, a reply only to the topic's first message is no reply.
                        let reply = h.reply_to_msg_id.filter(|&r| !(h.forum_topic && h.reply_to_top_id.is_none() && Some(r) == topic)).map(|id| ReplyTo { id, from: None, text: h.quote_text.clone() });
                        (reply, topic)
                    }
                    _ => (None, None),
                };
                let forwarded = m.fwd_from.as_ref().map(|f| match f {
                    tl::enums::MessageFwdHeader::Header(h) => {
                        h.from_name.clone().or_else(|| h.from_id.as_ref().and_then(|p| self.name_of(id_of(p)))).or(h.post_author.clone()).unwrap_or_else(|| "Unknown".into())
                    }
                });
                let media = m.media.as_ref().and_then(media_of);
                let (reactions, min_reactions) = reactions_from_raw(m.reactions.as_ref());
                let replies = m.replies.as_ref().map(|tl::enums::MessageReplies::Replies(r)| r.replies.max(0) as u32);
                Some((
                    Message {
                        id: m.id,
                        chat,
                        from,
                        date: m.date as i64,
                        edited: m.edit_date.filter(|_| !m.edit_hide).map(|d| d as i64),
                        out: m.out,
                        text: m.message.clone(),
                        entities: m.entities.as_deref().map(|e| entities_of(&m.message, e)).unwrap_or_default(),
                        reply_to,
                        forwarded,
                        media,
                        reactions,
                        views: m.views.map(|v| v.max(0) as u32),
                        replies,
                        topic,
                        service: None,
                        reactions_are_possible: false,
                        pinned: m.pinned,
                        mentioned: m.mentioned,
                        album: m.grouped_id,
                        via_bot: m.via_bot_id.and_then(|b| self.name_of(b)),
                        pending: None,
                    },
                    m.media.clone(),
                    min_reactions,
                ))
            }
            tl::enums::Message::Service(s) => {
                let chat = id_of(&s.peer_id);
                let actor = s.from_id.as_ref().map(id_of).and_then(|id| self.name_of(id)).unwrap_or_else(|| "Someone".into());
                let topic = match &s.reply_to {
                    Some(tl::enums::MessageReplyHeader::Header(h)) if h.forum_topic => h.reply_to_top_id.or(h.reply_to_msg_id),
                    _ if matches!(s.action, tl::enums::MessageAction::TopicCreate(_)) => Some(s.id),
                    _ => None,
                };
                let (reactions, min_reactions) = reactions_from_raw(s.reactions.as_ref());
                Some((
                    Message {
                        id: s.id,
                        chat,
                        date: s.date as i64,
                        out: s.out,
                        reactions,
                        service: Some(self.describe(&actor, &s.action)),
                        reactions_are_possible: s.reactions_are_possible,
                        topic,
                        ..Message::default()
                    },
                    None,
                    min_reactions,
                ))
            }
        }
    }

    /// A raw message, as the app shows it (None for an empty one).
    fn convert(&self, raw: &tl::enums::Message) -> Option<Message> {
        let (msg, raw_media, _) = self.convert_parts(raw)?;
        if let Some(md) = raw_media {
            self.media.lock().unwrap().insert((msg.chat, msg.id), md);
        }
        Some(msg)
    }

    /// What a service message says.
    fn describe(&self, actor: &str, action: &tl::enums::MessageAction) -> String {
        use tl::enums::MessageAction as A;
        let names = |ids: &[i64]| ids.iter().filter_map(|&id| self.name_of(id)).collect::<Vec<_>>().join(", ");
        match action {
            A::ChatCreate(c) => format!("{actor} created the group “{}”", c.title),
            A::ChannelCreate(c) => format!("Channel “{}” created", c.title),
            A::ChatEditTitle(c) => format!("{actor} renamed the group to “{}”", c.title),
            A::ChatEditPhoto(_) => format!("{actor} changed the group’s picture"),
            A::ChatAddUser(a) => {
                let who = names(&a.users);
                if who.is_empty() || who == actor { format!("{actor} joined") } else { format!("{actor} added {who}") }
            }
            A::ChatDeleteUser(d) => {
                let who = self.name_of(d.user_id).unwrap_or_default();
                if who == actor { format!("{actor} left") } else { format!("{actor} removed {who}") }
            }
            A::ChatJoinedByLink(_) => format!("{actor} joined by link"),
            A::PhoneCall(c) => {
                let missed = matches!(c.reason, Some(tl::enums::PhoneCallDiscardReason::Missed));
                let kind = if c.video { "Video call" } else { "Call" };
                match c.duration {
                    Some(d) if !missed => format!("{kind} ({})", clock(d as f32)),
                    _ => format!("Missed {}", kind.to_lowercase()),
                }
            }
            A::TopicCreate(t) => format!("{actor} created the topic “{}”", t.title),
            A::TopicEdit(t) => match &t.title {
                Some(title) => format!("{actor} renamed the topic to “{title}”"),
                None => format!("{actor} changed the topic"),
            },
            A::ChatMigrateTo(_) | A::ChannelMigrateFrom(_) => "The group was upgraded to a supergroup".into(),
            A::SetMessagesTtl(t) if t.period == 0 => format!("{actor} turned off auto-delete"),
            A::SetMessagesTtl(_) => format!("{actor} turned on auto-delete"),
            A::GroupCall(c) => match c.duration {
                Some(d) => format!("Voice chat ended ({})", clock(d as f32)),
                None => format!("{actor} started a voice chat"),
            },
            A::CustomAction(c) => c.message.clone(),
            A::PinMessage => format!("{actor} pinned a message"),
            A::ScreenshotTaken => format!("{actor} took a screenshot"),
            A::ContactSignUp => format!("{actor} joined Telegram"),
            _ => format!("{actor} did something this app can’t show yet"),
        }
    }

    fn chat_of(&self, d: &tl::types::Dialog, last: Option<&Message>, archived: bool) -> Chat {
        let id = id_of(&d.peer);
        let w = self.who.lock().unwrap().get(&id).cloned().unwrap_or_default();
        let muted = match &d.notify_settings {
            tl::enums::PeerNotifySettings::Settings(s) => s.mute_until.is_some_and(|t| t as i64 > now()),
        };
        let draft = match &d.draft {
            Some(tl::enums::DraftMessage::Message(m)) if !m.message.is_empty() => Some((m.message.clone(), m.date as i64)),
            _ => None,
        };
        let order = last.map_or(0, |m| m.date).max(draft.as_ref().map_or(0, |d| d.1));
        let kind = if id == self.me() { ChatKind::Saved } else { w.kind };
        Chat {
            id,
            kind,
            title: if kind == ChatKind::Saved { "Saved Messages".into() } else { w.name },
            username: w.username,
            photo: w.photo,
            unread: d.unread_count.max(0) as u32,
            mentions: d.unread_mentions_count.max(0) as u32,
            marked: d.unread_mark,
            pinned: d.pinned,
            archived,
            muted,
            verified: w.verified,
            contact: w.contact,
            // We've written if they've read something of ours, or the
            // latest is ours.
            unknown: crate::model::stranger(id, kind, w.contact, w.verified, d.read_outbox_max_id > 0 || last.is_some_and(|m| m.out)),
            last: last.map(Preview::of),
            draft: draft.map(|d| d.0),
            order,
            read_outbox: d.read_outbox_max_id,
            read_inbox: d.read_inbox_max_id,
            members: w.members,
            seen: w.seen,
            pin_order: 0,
        }
    }

    /// One page of dialogs: the chats (each with the folder its dialog
    /// names, if it names one; placed as `in_archive` says, as if the main
    /// list hadn't given it) and the offset for the next page.
    async fn dialogs(&self, folder: Option<i32>, offset: (i32, i32, tl::enums::InputPeer)) -> Result<(Vec<(Chat, Option<i32>)>, Option<(i32, i32, tl::enums::InputPeer)>), InvocationError> {
        let r = self
            .client
            .invoke(&tl::functions::messages::GetDialogs { exclude_pinned: false, folder_id: folder, offset_date: offset.0, offset_id: offset.1, offset_peer: offset.2, limit: 100, hash: 0 })
            .await?;
        let (dialogs, messages, chats, users, total) = match r {
            tl::enums::messages::Dialogs::Dialogs(d) => (d.dialogs, d.messages, d.chats, d.users, None),
            tl::enums::messages::Dialogs::Slice(d) => (d.dialogs, d.messages, d.chats, d.users, Some(d.count)),
            tl::enums::messages::Dialogs::NotModified(_) => return Ok((Vec::new(), None)),
        };
        self.remember_users(&users).await;
        self.remember_chats(&chats).await;
        let msgs: HashMap<(ChatId, MsgId), Message> = messages.iter().filter_map(|m| self.convert(m)).map(|m| ((m.chat, m.id), m)).collect();
        let mut out = Vec::new();
        let mut pin = 0;
        let mut last_offset = None;
        for d in &dialogs {
            let tl::enums::Dialog::Dialog(d) = d else { continue };
            let id = id_of(&d.peer);
            let last = msgs.get(&(id, d.top_message));
            let mut c = self.chat_of(d, last, in_archive(folder, d.folder_id, false));
            if c.pinned {
                c.pin_order = pin;
                pin += 1;
            }
            if let Some(m) = last {
                let peer = self.peer(id).await.ok();
                last_offset = peer.map(|p| (m.date as i32, m.id, Self::input_peer(&p)));
            }
            out.push((c, d.folder_id));
        }
        let more = match total {
            Some(n) => dialogs.len() == 100 && (out.len() as i32) < n,
            None => false,
        };
        Ok((out, if more { last_offset } else { None }))
    }

    async fn folders(&self) -> Result<Vec<Folder>, InvocationError> {
        let tl::enums::messages::DialogFilters::Filters(f) = self.client.invoke(&tl::functions::messages::GetDialogFilters {}).await?;
        let ids = |peers: &[tl::enums::InputPeer]| peers.iter().map(|p| PeerRef::from(p).id.bot_api_dialog_id_unchecked()).collect::<Vec<_>>();
        Ok(f.filters
            .iter()
            .filter_map(|f| match f {
                tl::enums::DialogFilter::Filter(f) => {
                    let tl::enums::TextWithEntities::Entities(t) = &f.title;
                    Some(Folder {
                        id: f.id,
                        title: t.text.clone(),
                        emoticon: f.emoticon.clone(),
                        contacts: f.contacts,
                        non_contacts: f.non_contacts,
                        groups: f.groups,
                        channels: f.broadcasts,
                        bots: f.bots,
                        exclude_muted: f.exclude_muted,
                        exclude_read: f.exclude_read,
                        exclude_archived: f.exclude_archived,
                        include: ids(&f.include_peers),
                        exclude: ids(&f.exclude_peers),
                        pinned: ids(&f.pinned_peers),
                    })
                }
                tl::enums::DialogFilter::Chatlist(f) => {
                    let tl::enums::TextWithEntities::Entities(t) = &f.title;
                    Some(Folder { id: f.id, title: t.text.clone(), emoticon: f.emoticon.clone(), include: ids(&f.include_peers), pinned: ids(&f.pinned_peers), ..Folder::default() })
                }
                _ => None,
            })
            .collect())
    }

    /// The messages in a `messages.Messages` reply along with their deferred raw
    /// media metadata in parallel vectors (no message cloning when filling replies),
    /// oldest first.
    async fn messages_of_parts(&self, r: tl::enums::messages::Messages) -> (Vec<Message>, Vec<Option<tl::enums::MessageMedia>>, Option<i32>) {
        let (msgs, users, chats, count) = match r {
            tl::enums::messages::Messages::Messages(m) => (m.messages, m.users, m.chats, None),
            tl::enums::messages::Messages::Slice(m) => (m.messages, m.users, m.chats, Some(m.count)),
            tl::enums::messages::Messages::ChannelMessages(m) => (m.messages, m.users, m.chats, Some(m.count)),
            tl::enums::messages::Messages::NotModified(_) => return (Vec::new(), Vec::new(), None),
        };
        self.remember_users(&users).await;
        self.remember_chats(&chats).await;
        let mut pairs: Vec<(Message, Option<tl::enums::MessageMedia>)> = msgs.iter().filter_map(|m| self.convert_parts(m).map(|(msg, md, _)| (msg, md))).collect();
        pairs.sort_by_key(|(m, _)| m.id);
        let mut out_msgs = Vec::with_capacity(pairs.len());
        let mut out_media = Vec::with_capacity(pairs.len());
        for (m, md) in pairs {
            out_msgs.push(m);
            out_media.push(md);
        }
        self.fill_replies(&mut out_msgs);
        (out_msgs, out_media, count)
    }

    /// The messages in a `messages.Messages` reply, oldest first.
    async fn messages_of(&self, r: tl::enums::messages::Messages) -> (Vec<Message>, Option<i32>) {
        let (msgs, raw_media, count) = self.messages_of_parts(r).await;
        {
            let mut media = self.media.lock().unwrap();
            for (m, raw_md) in msgs.iter().zip(raw_media) {
                if let Some(md) = raw_md {
                    media.insert((m.chat, m.id), md);
                }
            }
        }
        (msgs, count)
    }

    /// Replies' quotes, from the messages at hand.
    fn fill_replies(&self, msgs: &mut [Message]) {
        let by_id: HashMap<MsgId, (Option<String>, String)> = msgs.iter().map(|m| (m.id, (m.from.as_ref().map(|f| f.name.clone()), m.summary()))).collect();
        for m in msgs.iter_mut() {
            if let Some(r) = &mut m.reply_to
                && let Some((from, text)) = by_id.get(&r.id)
            {
                r.from = from.clone();
                if r.text.is_none() {
                    r.text = Some(text.clone());
                }
            }
        }
    }

    /// Quotes for replies to messages not in the page, asked for.
    async fn fetch_replies(&self, chat: ChatId, msgs: &mut [Message]) {
        let missing: Vec<MsgId> = msgs.iter().filter_map(|m| m.reply_to.as_ref()).filter(|r| r.from.is_none()).map(|r| r.id).collect::<HashSet<_>>().into_iter().collect();
        if missing.is_empty() {
            return;
        }
        let Ok(peer) = self.peer(chat).await else { return };
        let ids: Vec<tl::enums::InputMessage> = missing.iter().map(|&id| tl::enums::InputMessage::Id(tl::types::InputMessageId { id })).collect();
        let r = if peer.id.kind() == PeerKind::Channel {
            self.client.invoke(&tl::functions::channels::GetMessages { channel: (&peer).into(), id: ids }).await
        } else {
            self.client.invoke(&tl::functions::messages::GetMessages { id: ids }).await
        };
        let Ok(r) = r else { return };
        // Side-effect-free conversion: quote lookups must never overwrite
        // `self.media` for a quoted message whose attachment may have changed.
        let (got, _, _) = self.messages_of_parts(r).await;
        let by_id: HashMap<MsgId, &Message> = got.iter().map(|m| (m.id, m)).collect();
        for m in msgs.iter_mut() {
            if let Some(r) = &mut m.reply_to
                && let Some(q) = by_id.get(&r.id)
            {
                r.from = q.from.as_ref().map(|f| f.name.clone());
                if r.text.is_none() {
                    r.text = Some(q.summary());
                }
            }
        }
    }

    async fn history(&self, chat: ChatId, topic: Option<MsgId>, before: Option<MsgId>, around: bool) -> Result<(Vec<Message>, bool), String> {
        let peer = self.peer(chat).await?;
        let input = Self::input_peer(&peer);
        const PAGE: i32 = 40;
        let (offset_id, add_offset) = match (before, around) {
            (Some(id), true) => (id, -PAGE / 2),
            (Some(id), false) => (id, 0),
            (None, _) => (0, 0),
        };
        let r = match topic {
            Some(t) => self.client.invoke(&tl::functions::messages::GetReplies { peer: input, msg_id: t, offset_id, offset_date: 0, add_offset, limit: PAGE, max_id: 0, min_id: 0, hash: 0 }).await,
            None => self.client.invoke(&tl::functions::messages::GetHistory { peer: input, offset_id, offset_date: 0, add_offset, limit: PAGE, max_id: 0, min_id: 0, hash: 0 }).await,
        }
        .map_err(|e| explain(&e))?;
        let (mut msgs, _) = self.messages_of(r).await;
        // A topic's own first message counts as in it.
        if let Some(t) = topic {
            for m in &mut msgs {
                if m.id == t {
                    m.topic = Some(t);
                }
            }
        }
        self.fetch_replies(chat, &mut msgs).await;
        let more = msgs.len() as i32 >= PAGE / 2 && msgs.first().is_some_and(|m| m.id > 1);
        Ok((msgs, more))
    }

    async fn topics(&self, chat: ChatId) -> Result<Vec<Topic>, String> {
        let peer = self.peer(chat).await?;
        let r = self
            .client
            .invoke(&tl::functions::messages::GetForumTopics { peer: Self::input_peer(&peer), q: None, offset_date: 0, offset_id: 0, offset_topic: 0, limit: 100 })
            .await
            .map_err(|e| explain(&e))?;
        let tl::enums::messages::ForumTopics::Topics(t) = r;
        self.remember_users(&t.users).await;
        self.remember_chats(&t.chats).await;
        let last: HashMap<MsgId, Message> = t.messages.iter().filter_map(|m| self.convert(m)).map(|m| (m.id, m)).collect();
        Ok(t.topics
            .iter()
            .filter_map(|t| match t {
                tl::enums::ForumTopic::Topic(t) => Some(Topic {
                    id: t.id,
                    title: t.title.clone(),
                    emoji: None,
                    color: t.icon_color as u32,
                    unread: t.unread_count.max(0) as u32,
                    date: last.get(&t.top_message).map_or(t.date as i64, |m| m.date),
                    closed: t.closed,
                    pinned: t.pinned,
                    last: last.get(&t.top_message).map(Preview::of),
                }),
                _ => None,
            })
            .collect())
    }

    fn cached_chats() -> Option<Vec<Chat>> {
        serde_json::from_slice(&std::fs::read(account::dir().join("chats.json")).ok()?).ok()
    }

    fn cache_chats(chats: Vec<Chat>) {
        if let Ok(d) = account::private_dir() {
            let _ = account::private_write(&d.join("chats.json"), &serde_json::to_vec(&chats).unwrap_or_default());
        }
    }

    fn cached_messages(chat: ChatId) -> Option<Vec<Message>> {
        serde_json::from_slice(&std::fs::read(account::dir().join("chats").join(format!("{chat}.json"))).ok()?).ok()
    }

    fn cache_messages(chat: ChatId, msgs: &[Message]) {
        if let Ok(d) = account::private_dir() {
            let d = d.join("chats");
            let _ = std::fs::create_dir_all(&d);
            let keep = &msgs[msgs.len().saturating_sub(40)..];
            let _ = account::private_write(&d.join(format!("{chat}.json")), &serde_json::to_vec(keep).unwrap_or_default());
        }
    }

    fn known_chat(&self, id: ChatId) -> Option<Chat> {
        self.chats.lock().unwrap().get(&id).cloned()
    }

    fn put_chat(&self, mut c: Chat) {
        // What the person changed and Telegram doesn't have yet shows.
        self.outbox.lock().unwrap().apply_to(&mut c);
        self.chats.lock().unwrap().insert(c.id, c.clone());
        self.cache_due.notify_one();
        self.emit(Event::Chat(c));
    }

    /// A new or edited message's effect on its chat's row.
    fn touch_chat(&self, m: &Message, new: bool) {
        if !new {
            // Apply edit/refresh preview updates atomically under one chats
            // lock so concurrent incoming messages or unread counts are never
            // overwritten, and never fabricate/resurrect unknown/deleted chats.
            let updated = {
                let mut chats = self.chats.lock().unwrap();
                let Some(c) = chats.get_mut(&m.chat) else { return };
                let prev_last = c.last.clone();
                let prev_order = c.order;
                if c.last.as_ref().is_none_or(|l| l.id <= m.id) {
                    c.last = Some(Preview::of(m));
                    c.order = c.order.max(m.date);
                }
                if c.last == prev_last && c.order == prev_order {
                    return;
                }
                c.clone()
            };
            self.cache_due.notify_one();
            self.emit(Event::Chat(updated));
            return;
        }
        let mut c = match self.known_chat(m.chat) {
            Some(c) => c,
            None => {
                let w = self.who.lock().unwrap().get(&m.chat).cloned().unwrap_or_default();
                let unknown = crate::model::stranger(m.chat, w.kind, w.contact, w.verified, m.out);
                Chat {
                    id: m.chat,
                    kind: w.kind,
                    title: w.name,
                    username: w.username,
                    photo: w.photo,
                    contact: w.contact,
                    verified: w.verified,
                    unknown,
                    members: w.members,
                    seen: w.seen,
                    ..Chat::default()
                }
            }
        };
        // Writing back makes them known.
        if m.out {
            c.unknown = false;
        }
        let unread = counts_unread(&c, m);
        if c.last.as_ref().is_none_or(|l| l.id <= m.id) {
            c.last = Some(Preview::of(m));
            c.order = c.order.max(m.date);
        }
        if unread {
            c.unread += 1;
            if m.mentioned {
                c.mentions += 1;
            }
        }
        if m.out {
            c.draft = None;
            c.read_inbox = c.read_inbox.max(m.id);
        }
        self.put_chat(c);
    }

    async fn update(&self, update: tl::enums::Update) {
        use tl::enums::Update as U;
        match update {
            U::NewMessage(tl::types::UpdateNewMessage { message, .. }) | U::NewChannelMessage(tl::types::UpdateNewChannelMessage { message, .. }) => {
                if let Some(mut m) = self.convert(&message) {
                    self.fetch_replies(m.chat, std::slice::from_mut(&mut m)).await;
                    self.touch_chat(&m, true);
                    self.emit(Event::New(m));
                }
            }
            U::EditMessage(tl::types::UpdateEditMessage { message, .. }) | U::EditChannelMessage(tl::types::UpdateEditChannelMessage { message, .. }) => {
                if let Some((mut m, raw_media, min_reactions)) = self.convert_parts(&message) {
                    let key = (m.chat, m.id);
                    let ticket = self.refreshes.begin(key);
                    let need_server_read = min_reactions || ticket.had_concurrent() || self.refreshes.was_recently_mutated(key);
                    if need_server_read {
                        if let Ok((msgs, raws)) = self.by_ids_for_refresh(m.chat, &[m.id]).await {
                            self.publish_refreshed(&ticket, msgs, raws);
                        }
                    } else {
                        self.fetch_replies(m.chat, std::slice::from_mut(&mut m)).await;
                        self.publish_refreshed(&ticket, vec![m], vec![raw_media]);
                    }
                }
            }
            U::DeleteMessages(d) => {
                self.refreshes.invalidate_deleted(None, &d.messages, || {
                    self.emit(Event::Deleted { chat: None, ids: d.messages.clone() });
                });
            }
            U::DeleteChannelMessages(d) => {
                let chat = -1_000_000_000_000 - d.channel_id;
                self.refreshes.invalidate_deleted(Some(chat), &d.messages, || {
                    self.emit(Event::Deleted { chat: Some(chat), ids: d.messages.clone() });
                });
            }
            U::ReadHistoryInbox(r) => self.read(id_of(&r.peer), false, r.max_id, Some(r.still_unread_count)),
            U::ReadChannelInbox(r) => self.read(-1_000_000_000_000 - r.channel_id, false, r.max_id, Some(r.still_unread_count)),
            U::ReadHistoryOutbox(r) => self.read(id_of(&r.peer), true, r.max_id, None),
            U::ReadChannelOutbox(r) => self.read(-1_000_000_000_000 - r.channel_id, true, r.max_id, None),
            U::UserTyping(t) => {
                let who = self.name_of(t.user_id).unwrap_or_default();
                self.emit(Event::Doing { chat: t.user_id, topic: t.top_msg_id, who, doing: doing_of(&t.action) });
            }
            U::ChatUserTyping(t) => {
                let who = self.name_of(id_of(&t.from_id)).unwrap_or_default();
                self.emit(Event::Doing { chat: -t.chat_id, topic: None, who, doing: doing_of(&t.action) });
            }
            U::ChannelUserTyping(t) => {
                let who = self.name_of(id_of(&t.from_id)).unwrap_or_default();
                self.emit(Event::Doing { chat: -1_000_000_000_000 - t.channel_id, topic: t.top_msg_id, who, doing: doing_of(&t.action) });
            }
            U::MessageReactions(r) => {
                // Fetch the message again, to show it with its reactions.
                let chat = id_of(&r.peer);
                let ticket = self.refreshes.begin((chat, r.msg_id));
                if let Ok((msgs, raws)) = self.by_ids_for_refresh(chat, &[r.msg_id]).await {
                    self.publish_refreshed(&ticket, msgs, raws);
                }
            }
            U::DraftMessage(d) => {
                let chat = id_of(&d.peer);
                if d.top_msg_id.is_none()
                    && let Some(mut c) = self.known_chat(chat)
                {
                    c.draft = match d.draft {
                        tl::enums::DraftMessage::Message(m) if !m.message.is_empty() => Some(m.message),
                        _ => None,
                    };
                    self.put_chat(c);
                }
            }
            U::DialogPinned(p) => {
                if let tl::enums::DialogPeer::Peer(dp) = p.peer {
                    let id = id_of(&dp.peer);
                    if let Some(mut c) = self.known_chat(id) {
                        c.pinned = p.pinned;
                        self.put_chat(c);
                    }
                    self.confirm(id);
                }
            }
            U::DialogUnreadMark(u) => {
                if let tl::enums::DialogPeer::Peer(dp) = u.peer {
                    let id = id_of(&dp.peer);
                    if let Some(mut c) = self.known_chat(id) {
                        c.marked = u.unread;
                        self.put_chat(c);
                    }
                    self.confirm(id);
                }
            }
            U::FolderPeers(f) => {
                for p in f.folder_peers {
                    let tl::enums::FolderPeer::Peer(p) = p;
                    let id = id_of(&p.peer);
                    // (Moved by Telegram's word: this app's own move, another
                    // of the account's devices, or Telegram itself, as when it
                    // archives a new chat from someone not in the contacts.)
                    tracing::info!("telegram: archive: chat {id} into folder {}: Telegram's update (was {})", p.folder_id, self.known_chat(id).map_or("not known", |c| place(c.archived)));
                    if let Some(mut c) = self.known_chat(id) {
                        c.archived = p.folder_id == 1;
                        self.put_chat(c);
                    }
                    self.confirm(id);
                }
            }
            U::NotifySettings(n) => {
                if let tl::enums::NotifyPeer::Peer(p) = n.peer {
                    let id = id_of(&p.peer);
                    if let Some(mut c) = self.known_chat(id) {
                        let tl::enums::PeerNotifySettings::Settings(s) = n.notify_settings;
                        c.muted = s.mute_until.is_some_and(|t| t as i64 > now());
                        self.put_chat(c);
                    }
                    self.confirm(id);
                }
            }
            U::UserStatus(s) => {
                let seen = seen_of(&s.status);
                if let Some(w) = self.who.lock().unwrap().get_mut(&s.user_id) {
                    w.seen = seen.clone();
                }
                if let Some(mut c) = self.known_chat(s.user_id) {
                    c.seen = seen;
                    self.put_chat(c);
                }
            }
            U::DialogFilter(_) | U::DialogFilters | U::DialogFilterOrder(_) => {
                if let Ok(f) = self.folders().await {
                    self.emit(Event::Folders(f));
                }
            }
            U::PinnedDialogs(_) => {
                let _ = self.load_chats(false).await;
            }
            _ => {}
        }
    }

    fn read(&self, chat: ChatId, outbox: bool, up_to: MsgId, still_unread: Option<i32>) {
        if !outbox {
            // (How many are left unread is as of the update; read again.)
            self.confirm(chat);
        }
        if let Some(mut c) = self.known_chat(chat) {
            if outbox {
                c.read_outbox = c.read_outbox.max(up_to);
            } else if !read_moves_on(&c, up_to) {
                return;
            } else {
                c.read_inbox = c.read_inbox.max(up_to);
                c.unread = still_unread.map_or(0, |n| n.max(0) as u32);
                if c.unread == 0 {
                    c.mentions = 0;
                }
            }
            self.put_chat(c);
        }
        self.emit(Event::Read { chat, outbox, up_to });
    }

    async fn by_ids_for_refresh(&self, chat: ChatId, ids: &[MsgId]) -> Result<(Vec<Message>, Vec<Option<tl::enums::MessageMedia>>), String> {
        let peer = self.peer(chat).await?;
        let input: Vec<tl::enums::InputMessage> = ids.iter().map(|&id| tl::enums::InputMessage::Id(tl::types::InputMessageId { id })).collect();
        let r = if peer.id.kind() == PeerKind::Channel {
            self.client.invoke(&tl::functions::channels::GetMessages { channel: (&peer).into(), id: input }).await
        } else {
            self.client.invoke(&tl::functions::messages::GetMessages { id: input }).await
        }
        .map_err(|e| explain(&e))?;
        let (mut msgs, raw_media, _) = self.messages_of_parts(r).await;
        self.fetch_replies(chat, &mut msgs).await;
        Ok((msgs, raw_media))
    }

    /// The whole chat list (the main list, then the archive), in pages.
    async fn load_chats(&self, cached_first: bool) -> Result<(), String> {
        let _one = self.loading.lock().await;
        if cached_first && let Some(mut c) = blocking(Self::cached_chats).await {
            {
                let o = self.outbox.lock().unwrap();
                for chat in &mut c {
                    o.apply_to(chat);
                }
            }
            {
                let mut known = self.chats.lock().unwrap();
                for chat in &c {
                    known.entry(chat.id).or_insert_with(|| chat.clone());
                }
            }
            self.cache_ready.store(true, Ordering::Relaxed);
            self.emit(Event::Chats { chats: c, done: false, cached: true });
        }
        if let Ok(f) = self.folders().await {
            self.emit(Event::Folders(f));
        }
        let mut live = HashSet::new();
        let mut pages = 0;
        // Where each chat was before this load (the cache's, or the last
        // load's), to say what moved and why.
        let before: HashMap<ChatId, bool> = self.chats.lock().unwrap().iter().map(|(id, c)| (*id, c.archived)).collect();
        // The main list's chats, and those the archive's pages gave too.
        let mut in_main: HashSet<ChatId> = HashSet::new();
        let mut twice: Vec<(ChatId, Option<i32>)> = Vec::new();
        // Each chat's own folder, as its dialog named it (None: not named).
        let mut own: HashMap<ChatId, Option<i32>> = HashMap::new();
        // The main list (folder 0), then the archive (1): each chat's
        // place as Telegram has it. (No folder asks for every chat at
        // once, archived ones in among the rest.)
        for folder in [Some(0), Some(1)] {
            let mut offset = (0, 0, tl::enums::InputPeer::Empty);
            loop {
                let (given, next) = self.dialogs_retrying(folder, offset).await.map_err(|e| {
                    tracing::warn!("telegram: the chat list stopped after {pages} pages: {e}");
                    explain(&e)
                })?;
                pages += 1;
                let mut page = Vec::with_capacity(given.len());
                for (mut c, folder_id) in given {
                    if folder == Some(0) {
                        in_main.insert(c.id);
                    } else if in_main.contains(&c.id) {
                        // Given by the main list and again with the archive
                        // (its pinned chats): where the main list has it,
                        // unless its own folder says the archive.
                        twice.push((c.id, folder_id));
                        c.archived = in_archive(folder, folder_id, true);
                        if !c.archived {
                            continue;
                        }
                    }
                    own.insert(c.id, folder_id);
                    page.push(c);
                }
                {
                    let o = self.outbox.lock().unwrap();
                    for c in &mut page {
                        o.apply_to(c);
                    }
                }
                {
                    let mut known = self.chats.lock().unwrap();
                    for c in &page {
                        live.insert(c.id);
                        known.insert(c.id, c.clone());
                    }
                }
                self.cache_due.notify_one();
                let done = next.is_none() && folder == Some(1);
                self.emit(Event::Chats { chats: page, done, cached: false });
                match next {
                    Some(n) => offset = n,
                    None => break,
                }
            }
        }
        // What Telegram no longer gives (left, deleted, an id it no longer
        // goes by) goes, as from the list (`Store::whole`).
        let (main, archived) = {
            let mut known = self.chats.lock().unwrap();
            known.retain(|id, _| live.contains(id));
            // What moved since this app last knew, and by what.
            let waiting = self.outbox.lock().unwrap();
            for (id, c) in known.iter() {
                if let Some(&was) = before.get(id)
                    && was != c.archived
                {
                    let why = if waiting.changes().iter().any(|w| w.chat() == *id && matches!(w, Change::Archive { .. })) {
                        "your change, still to be sent".to_owned()
                    } else {
                        format!("the chat list (its own folder {:?}, from the {})", own.get(id).copied().flatten(), if in_main.contains(id) { "main list" } else { "archive" })
                    };
                    tracing::info!("telegram: archive: chat {id} from {} to {}: {why}", place(was), place(c.archived));
                }
            }
            let archived = known.values().filter(|c| c.archived).count();
            (known.len() - archived, archived)
        };
        for (id, folder_id) in &twice {
            tracing::info!(
                "telegram: archive: chat {id} given in the main list and again with the archive (its own folder {folder_id:?}): kept in {}; asked about again",
                place(in_archive(Some(1), *folder_id, true))
            );
            self.confirm(*id);
        }
        self.cache_ready.store(true, Ordering::Relaxed);
        self.list_whole.store(true, Ordering::Relaxed);
        // Changes waiting for a chat not known till now go.
        self.outbox_due.notify_one();
        self.cache_due.notify_one();
        self.cache_soon.notify_one();
        tracing::info!("telegram: the chat list: {main} in the main list, {archived} archived, in {pages} pages ({} given in both)", twice.len());
        self.emit(Event::Status(Status::Online));
        Ok(())
    }

    /// A page of the chat list, asked again when it fails rather than
    /// leaving the rest of the list as the cache had it: after the wait
    /// Telegram asks for (FLOOD_WAIT, however long: shown as Waiting), else
    /// 2, 4, 8… seconds; six tries at most.
    async fn dialogs_retrying(&self, folder: Option<i32>, offset: (i32, i32, tl::enums::InputPeer)) -> Result<(Vec<(Chat, Option<i32>)>, Option<(i32, i32, tl::enums::InputPeer)>), InvocationError> {
        let mut tries = 0u32;
        loop {
            match self.dialogs(folder, offset.clone()).await {
                Ok(r) => return Ok(r),
                Err(e) if tries < 5 => {
                    tries += 1;
                    let flood = match &e {
                        InvocationError::Rpc(r) if r.code == 420 => r.value,
                        _ => None,
                    };
                    let wait = flood.map_or(1u64 << tries, u64::from);
                    tracing::warn!("telegram: a page of the chat list (folder {folder:?}) failed ({e}): again in {wait} s");
                    if let Some(s) = flood {
                        self.emit(Event::Status(Status::Waiting(s)));
                    }
                    tokio::time::sleep(Duration::from_secs(wait)).await;
                    if flood.is_some() {
                        self.emit(Event::Status(Status::Updating));
                    }
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// The folder Telegram has a chat in now (0 the main list, 1 the
    /// archive), asked.
    /// A change of the person's: on disk, shown, and on its way.
    fn queue(&self, change: Change) {
        let chat = change.chat();
        {
            let mut o = self.outbox.lock().unwrap();
            if o.is_empty() {
                self.outbox_total.store(0, Ordering::Relaxed);
            }
            o.push(change);
            o.save();
        }
        self.outbox_total.fetch_add(1, Ordering::Relaxed);
        if let Some(c) = self.known_chat(chat) {
            self.put_chat(c);
        }
        self.emit_sync(None);
        self.outbox_due.notify_one();
    }

    /// How many changes wait to be sent (and, if Telegram asked, for how
    /// long).
    fn emit_sync(&self, waiting: Option<u32>) {
        let pending = self.outbox.lock().unwrap().len();
        let total = (self.outbox_total.load(Ordering::Relaxed).max(0) as usize).max(pending);
        self.emit(Event::Sync { pending, total, waiting });
    }

    /// Send what's waiting until none is: archive moves together, a
    /// hundred to a request, the rest one by one. A change Telegram
    /// refuses is dropped (said, and the chat read again), as is one for a
    /// chat gone from the list; one it can't take now (asked to wait,
    /// offline, a chat not known yet) is tried again after a wait, longer
    /// each time up to a minute, for as long as it waits (and at once when
    /// the connection comes back or another change is made).
    async fn send_outbox(&self) {
        let mut backoff = 0u32;
        loop {
            let waiting: Vec<Change> = self.outbox.lock().unwrap().changes().to_vec();
            if waiting.is_empty() {
                self.emit_sync(None);
                return;
            }
            let (moves, rest): (Vec<Change>, Vec<Change>) = waiting.into_iter().partition(|c| matches!(c, Change::Archive { .. }));
            let mut batches: Vec<Vec<Change>> = moves.chunks(100).map(<[Change]>::to_vec).collect();
            batches.extend(rest.into_iter().map(|c| vec![c]));
            let mut later: Option<(Duration, Option<u32>)> = None;
            let mut progress = false;
            for batch in batches {
                match self.send_changes(&batch).await {
                    Ok(left) => {
                        let done: Vec<Change> = batch.iter().filter(|c| !left.contains(c)).cloned().collect();
                        progress |= !done.is_empty();
                        self.sent(&done);
                        if !left.is_empty() {
                            later = later.or(Some((Duration::from_secs(5), None)));
                        }
                    }
                    Err(Failed::Refused(why)) => {
                        tracing::warn!("telegram: {batch:?} refused: {why}");
                        self.emit(Event::Error(format!("Telegram didn’t take a change ({why}).")));
                        self.sent(&batch);
                    }
                    Err(Failed::Later(wait, flood)) => {
                        later = Some((wait, flood));
                        // (Asked to wait, or offline: the rest would fare
                        // the same.)
                        break;
                    }
                }
            }
            let Some((wait, flood)) = later else { continue };
            backoff = if progress { 0 } else { backoff + 1 };
            let wait = wait.max(Duration::from_secs((5u64 << backoff.min(4)).min(60)));
            tracing::info!("telegram: {} changes to send, again in {} s", self.outbox.lock().unwrap().len(), wait.as_secs());
            self.emit_sync(flood);
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = self.outbox_due.notified() => {}
            }
        }
    }

    /// Those changes are in Telegram: off the disk, and the chats read
    /// again from it.
    fn sent(&self, done: &[Change]) {
        {
            let mut o = self.outbox.lock().unwrap();
            o.sent(done);
            o.save();
        }
        for c in done {
            self.confirm(c.chat());
        }
        self.emit_sync(None);
    }

    /// Send `batch`; the changes left for later (their chats not known
    /// yet). A change for a chat gone from the list is done with.
    async fn send_changes(&self, batch: &[Change]) -> Result<Vec<Change>, Failed> {
        let mut left = Vec::new();
        let mut resolved = Vec::new();
        for c in batch {
            match self.peer(c.chat()).await {
                Ok(p) => resolved.push((c.clone(), p)),
                Err(_) if self.list_whole.load(Ordering::Relaxed) && self.known_chat(c.chat()).is_none() => {
                    tracing::info!("telegram: {c:?} dropped: the chat is gone");
                }
                Err(e) => {
                    tracing::info!("telegram: {c:?} waits: {e}");
                    left.push(c.clone());
                }
            }
        }
        match resolved.as_slice() {
            [] => {}
            [(Change::Archive { .. }, _), ..] => {
                let peers = resolved
                    .iter()
                    .filter_map(|(c, p)| match *c {
                        Change::Archive { on, .. } => Some(tl::enums::InputFolderPeer::Peer(tl::types::InputFolderPeer { peer: Self::input_peer(p), folder_id: i32::from(on) })),
                        _ => None,
                    })
                    .collect();
                let r = self.client.invoke(&tl::functions::folders::EditPeerFolders { folder_peers: peers }).await.map_err(|e| Failed::of(&e))?;
                for (c, _) in &resolved {
                    if let Change::Archive { chat, on } = *c {
                        match folder_in(&r, chat) {
                            Some(f) => tracing::info!("telegram: archive: chat {chat} into folder {}: Telegram moved it into {f}", i32::from(on)),
                            // (Nothing to move: Telegram had it there already,
                            // whatever this app showed.)
                            None => tracing::info!("telegram: archive: chat {chat} into folder {}: Telegram moved nothing (its answer: {:?})", i32::from(on), update_names(&r)),
                        }
                    }
                }
            }
            [(Change::Pin { on, .. }, p)] => {
                let dp = tl::enums::InputDialogPeer::Peer(tl::types::InputDialogPeer { peer: Self::input_peer(p) });
                self.client.invoke(&tl::functions::messages::ToggleDialogPin { pinned: *on, peer: dp }).await.map_err(|e| Failed::of(&e))?;
            }
            [(Change::Mute { on, .. }, p)] => {
                let settings = tl::enums::InputPeerNotifySettings::Settings(tl::types::InputPeerNotifySettings {
                    show_previews: None,
                    silent: None,
                    mute_until: Some(if *on { i32::MAX } else { 0 }),
                    sound: None,
                    stories_muted: None,
                    stories_hide_sender: None,
                    stories_sound: None,
                });
                let np = tl::enums::InputNotifyPeer::Peer(tl::types::InputNotifyPeer { peer: Self::input_peer(p) });
                self.client.invoke(&tl::functions::account::UpdateNotifySettings { peer: np, settings }).await.map_err(|e| Failed::of(&e))?;
            }
            [(Change::Read { up_to, .. }, p)] => {
                if p.id.kind() == PeerKind::Channel {
                    self.client.invoke(&tl::functions::channels::ReadHistory { channel: p.into(), max_id: *up_to }).await.map_err(|e| Failed::of(&e))?;
                } else {
                    self.client.invoke(&tl::functions::messages::ReadHistory { peer: Self::input_peer(p), max_id: *up_to }).await.map_err(|e| Failed::of(&e))?;
                }
            }
            [(Change::MarkUnread { on, .. }, p)] => {
                let dp = tl::enums::InputDialogPeer::Peer(tl::types::InputDialogPeer { peer: Self::input_peer(p) });
                self.client.invoke(&tl::functions::messages::MarkDialogUnread { unread: *on, parent_peer: None, peer: dp }).await.map_err(|e| Failed::of(&e))?;
            }
            _ => {}
        }
        Ok(left)
    }

    /// Read chat `id`'s state from Telegram again in a moment.
    fn confirm(&self, id: ChatId) {
        self.confirming.lock().unwrap().insert(id);
        self.confirm_due.notify_one();
    }

    /// The state of chats `ids` (100 at most) as Telegram has it now:
    /// archived, unread, marked, muted, pinned, read up to where.
    async fn confirm_now(&self, ids: &[ChatId]) {
        let mut peers = Vec::new();
        for id in ids {
            if let Ok(p) = self.peer(*id).await {
                peers.push(tl::enums::InputDialogPeer::Peer(tl::types::InputDialogPeer { peer: Self::input_peer(&p) }));
            }
        }
        if peers.is_empty() {
            return;
        }
        let d = match self.client.invoke(&tl::functions::messages::GetPeerDialogs { peers }).await {
            Ok(tl::enums::messages::PeerDialogs::Dialogs(d)) => d,
            Err(e) => {
                tracing::warn!("telegram: {} chats' state couldn't be read again: {e}", ids.len());
                return;
            }
        };
        for d in &d.dialogs {
            let tl::enums::Dialog::Dialog(d) = d else { continue };
            let Some(mut c) = self.known_chat(id_of(&d.peer)) else { continue };
            let now = self.chat_of(d, None, in_archive(None, d.folder_id, false));
            let was = c.clone();
            if was.archived != now.archived {
                tracing::info!("telegram: archive: chat {} from {} to {}: Telegram, asked about it (getPeerDialogs: folder {:?})", c.id, place(was.archived), place(now.archived), d.folder_id);
            }
            c.archived = now.archived;
            c.unread = now.unread;
            c.mentions = now.mentions;
            c.marked = now.marked;
            c.muted = now.muted;
            c.pinned = now.pinned;
            c.read_inbox = now.read_inbox;
            c.read_outbox = c.read_outbox.max(now.read_outbox);
            if c != was {
                self.put_chat(c);
            }
        }
    }

    async fn send(&self, out: Outgoing) -> Result<(), String> {
        let peer = self.peer(out.chat).await?;
        let entities: Vec<tl::enums::MessageEntity> = out.entities.iter().filter_map(|e| entity_to_raw(&out.text, e)).collect();
        let reply = out.reply_to.or(out.topic);
        let mut sent = Vec::new();
        if let Some((path, duration, wave)) = &out.voice {
            let up = self.client.upload_file(path).await.map_err(|e| format!("The voice message couldn’t be sent ({e})."))?;
            let msg = InputMessage::new()
                .text(out.text.clone())
                .fmt_entities(entities.clone())
                .reply_to(reply)
                .document(up)
                .mime_type("audio/ogg")
                .attribute(Attribute::Voice { duration: Duration::from_secs_f32(*duration), waveform: Some(pack_waveform(wave)) });
            sent.push(self.client.send_message(peer, msg).await.map_err(|e| explain(&e))?);
        } else if out.files.is_empty() {
            let msg = InputMessage::new().text(out.text.clone()).fmt_entities(entities).reply_to(reply).clear_draft(true);
            sent.push(self.client.send_message(peer, msg).await.map_err(|e| explain(&e))?);
        } else {
            let n = out.files.len();
            for (i, f) in out.files.iter().enumerate() {
                (self.sink)(Event::Progress { pic: None, local: Some(out.local), done: i as f32 / n as f32 });
                let up = self.client.upload_file(f).await.map_err(|e| format!("{} couldn’t be sent ({e}).", f.display()))?;
                let photo = !out.as_files && is_photo(f);
                // The caption goes with the last file.
                let text = if i + 1 == n { out.text.clone() } else { String::new() };
                let ents = if i + 1 == n { entities.clone() } else { Vec::new() };
                let mut msg = InputMessage::new().text(text).fmt_entities(ents).reply_to(reply);
                msg = if photo { msg.photo(up) } else { msg.document(up) };
                sent.push(self.client.send_message(peer, msg).await.map_err(|e| explain(&e))?);
            }
        }
        for (i, s) in sent.iter().enumerate() {
            if let Some(mut m) = self.convert(&s.raw) {
                if m.chat == 0 {
                    m.chat = out.chat;
                }
                m.chat = out.chat;
                m.out = true;
                m.topic = m.topic.or(out.topic);
                self.fetch_replies(out.chat, std::slice::from_mut(&mut m)).await;
                self.touch_chat(&m, true);
                if i + 1 == sent.len() {
                    self.emit(Event::Sent { local: out.local, msg: m });
                } else {
                    self.emit(Event::New(m));
                }
            }
        }
        Ok(())
    }

    /// Where a picture or file goes in the cache, and how to download it.
    fn locate(&self, pic: &Pic) -> Option<(PathBuf, Loc)> {
        let dir = media_dir();
        match pic {
            Pic::Avatar(chat) => {
                let photo = if *chat == self.me() { self.store.me().and_then(|m| m.photo) } else { self.who.lock().unwrap().get(chat).and_then(|w| w.photo) }?;
                let id = PeerId::from_bot_api_dialog_id(*chat)?;
                let info = self.store.peer_info(id)?;
                let auth = info.auth();
                let peer = PeerRef { id, auth: auth.unwrap_or_default() };
                let loc = tl::enums::InputFileLocation::InputPeerPhotoFileLocation(tl::types::InputPeerPhotoFileLocation { big: false, peer: (&peer).into(), photo_id: photo });
                Some((dir.join(format!("avatar-{chat}-{photo}.jpg")), Loc { loc, size: None }))
            }
            Pic::Thumb(chat, id) | Pic::File(chat, id) => {
                let media = self.media.lock().unwrap().get(&(*chat, *id)).cloned()?;
                let whole = matches!(pic, Pic::File(..));
                match media {
                    tl::enums::MessageMedia::Photo(p) => {
                        let tl::enums::Photo::Photo(photo) = p.photo? else { return None };
                        let size = best_size(&photo.sizes, if whole { 4096 } else { 800 })?;
                        let loc = tl::enums::InputFileLocation::InputPhotoFileLocation(tl::types::InputPhotoFileLocation {
                            id: photo.id,
                            access_hash: photo.access_hash,
                            file_reference: photo.file_reference.clone(),
                            thumb_size: size.0,
                        });
                        Some((dir.join(format!("{chat}-{id}-{}.jpg", if whole { "full" } else { "thumb" })), Loc { loc, size: Some(size.1) }))
                    }
                    tl::enums::MessageMedia::Document(d) => {
                        let tl::enums::Document::Document(doc) = d.document? else { return None };
                        let sticker = doc.attributes.iter().any(|a| matches!(a, tl::enums::DocumentAttribute::Sticker(_)));
                        let name = doc.attributes.iter().find_map(|a| if let tl::enums::DocumentAttribute::Filename(f) = a { Some(f.file_name.clone()) } else { None });
                        // A static sticker is its own picture; anything else, its thumbnail.
                        let static_sticker = sticker && doc.mime_type == "image/webp";
                        if whole || static_sticker {
                            let loc = tl::enums::InputFileLocation::InputDocumentFileLocation(tl::types::InputDocumentFileLocation {
                                id: doc.id,
                                access_hash: doc.access_hash,
                                file_reference: doc.file_reference.clone(),
                                thumb_size: String::new(),
                            });
                            let ext =
                                name.as_deref().and_then(|n| n.rsplit_once('.')).map(|(_, e)| e.to_owned()).or_else(|| ext_for(&doc.mime_type).map(str::to_owned)).unwrap_or_else(|| "bin".into());
                            let file = match name {
                                Some(n) => format!("{chat}-{id}-{}", safe_name(&n)),
                                None => format!("{chat}-{id}.{ext}"),
                            };
                            Some((dir.join(file), Loc { loc, size: Some(doc.size as usize) }))
                        } else {
                            let size = best_size(doc.thumbs.as_deref().unwrap_or(&[]), 800)?;
                            let loc = tl::enums::InputFileLocation::InputDocumentFileLocation(tl::types::InputDocumentFileLocation {
                                id: doc.id,
                                access_hash: doc.access_hash,
                                file_reference: doc.file_reference.clone(),
                                thumb_size: size.0,
                            });
                            Some((dir.join(format!("{chat}-{id}-thumb.jpg")), Loc { loc, size: Some(size.1) }))
                        }
                    }
                    _ => None,
                }
            }
        }
    }

    async fn fetch(&self, pic: Pic) -> Result<(), String> {
        if !self.fetching.lock().unwrap().insert(pic.clone()) {
            return Ok(());
        }
        let r = self.fetch_now(&pic).await;
        self.fetching.lock().unwrap().remove(&pic);
        match r {
            Ok(path) => self.emit(Event::Fetched { pic, path }),
            Err(why) => self.emit(Event::FetchFailed { pic, why }),
        }
        Ok(())
    }

    async fn fetch_now(&self, pic: &Pic) -> Result<PathBuf, String> {
        let (path, loc) = self.locate(pic).ok_or("There’s nothing to download.")?;
        if path.exists() {
            return Ok(path);
        }
        let _ = account::private_dir();
        tokio::fs::create_dir_all(media_dir()).await.map_err(|e| e.to_string())?;
        let part = path.with_extension("part");
        let total = loc.size;
        let mut it = self.client.iter_download(&loc);
        let mut file = tokio::fs::File::create(&part).await.map_err(|e| e.to_string())?;
        let mut got = 0usize;
        let mut last = std::time::Instant::now();
        loop {
            match it.next().await {
                Ok(Some(chunk)) => {
                    use tokio::io::AsyncWriteExt;
                    file.write_all(&chunk).await.map_err(|e| e.to_string())?;
                    got += chunk.len();
                    if let Some(t) = total
                        && last.elapsed() > Duration::from_millis(100)
                    {
                        last = std::time::Instant::now();
                        self.emit(Event::Progress { pic: Some(pic.clone()), local: None, done: got as f32 / t.max(1) as f32 });
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    let _ = tokio::fs::remove_file(&part).await;
                    return Err(explain(&e));
                }
            }
        }
        drop(file);
        tokio::fs::rename(&part, &path).await.map_err(|e| e.to_string())?;
        Ok(path)
    }

    async fn handle(&self, cmd: Cmd) -> Result<(), String> {
        match cmd {
            Cmd::Chats => self.load_chats(true).await?,
            Cmd::Open { chat, topic } => {
                if topic.is_none()
                    && let Some(msgs) = blocking(move || Self::cached_messages(chat)).await
                {
                    let more = msgs.first().is_some_and(|m| m.id > 1);
                    self.emit(Event::Messages { chat, topic, msgs, more, before: None });
                }
                let (msgs, more) = self.history(chat, topic, None, false).await?;
                if topic.is_none() {
                    let keep = msgs.clone();
                    blocking(move || Self::cache_messages(chat, &keep)).await;
                }
                self.emit(Event::Messages { chat, topic, msgs, more, before: None });
                if topic.is_none() && self.known_chat(chat).is_some_and(|c| c.kind == ChatKind::Forum) {
                    let topics = self.topics(chat).await?;
                    self.emit(Event::Topics { chat, topics });
                }
            }
            Cmd::Older { chat, topic, before } => {
                let (msgs, more) = self.history(chat, topic, Some(before), false).await?;
                self.emit(Event::Messages { chat, topic, msgs, more, before: Some(before) });
            }
            Cmd::Around { chat, id } => {
                let (msgs, more) = self.history(chat, None, Some(id + 1), true).await?;
                self.emit(Event::Around { chat, id, msgs, more });
            }
            Cmd::Send(out) => {
                let (local, chat) = (out.local, out.chat);
                if let Err(why) = self.send(out).await {
                    self.emit(Event::SendFailed { local, chat, why });
                }
            }
            Cmd::Edit { chat, id, text, entities } => {
                let peer = self.peer(chat).await?;
                let ents: Vec<tl::enums::MessageEntity> = entities.iter().filter_map(|e| entity_to_raw(&text, e)).collect();
                self.client.edit_message(peer, id, InputMessage::new().text(text).fmt_entities(ents)).await.map_err(|e| explain(&e))?;
                self.refreshes.mark_mutated((chat, id));
                let ticket = self.refreshes.begin((chat, id));
                let (msgs, raws) = self.by_ids_for_refresh(chat, &[id]).await?;
                self.publish_refreshed(&ticket, msgs, raws);
            }
            Cmd::Delete { chat, ids, everyone } => {
                let peer = self.peer(chat).await?;
                if peer.id.kind() == PeerKind::Channel || everyone {
                    self.client.delete_messages(peer, &ids).await.map_err(|e| explain(&e))?;
                } else {
                    self.client.invoke(&tl::functions::messages::DeleteMessages { revoke: false, id: ids.clone() }).await.map_err(|e| explain(&e))?;
                }
                self.refreshes.invalidate_deleted(Some(chat), &ids, || {
                    self.emit(Event::Deleted { chat: Some(chat), ids: ids.clone() });
                });
            }
            Cmd::Forward { from, ids, to } => {
                let (src, dst) = (self.peer(from).await?, self.peer(to).await?);
                let got = self.client.forward_messages(dst, &ids, src).await.map_err(|e| explain(&e))?;
                for m in got.into_iter().flatten() {
                    if let Some(m) = self.convert(&m.raw) {
                        self.touch_chat(&m, true);
                        self.emit(Event::New(m));
                    }
                }
            }
            Cmd::React { chat, id, reactions, seq } => {
                let res = self.apply_reactions(chat, id, reactions).await;
                self.emit(Event::ReactFinished { chat, id, seq });
                res?;
            }
            // The person's changes to their chats: kept until Telegram has
            // them (`outbox`), shown at once.
            Cmd::Read { chat, up_to } => {
                if self.known_chat(chat).is_some_and(|c| c.marked) {
                    self.queue(Change::MarkUnread { chat, on: false });
                }
                self.queue(Change::Read { chat, up_to });
            }
            Cmd::MarkUnread { chat, on } => self.queue(Change::MarkUnread { chat, on }),
            Cmd::Typing { chat, topic, doing } => {
                let peer = self.peer(chat).await?;
                let action = match doing {
                    Doing::Typing => tl::enums::SendMessageAction::SendMessageTypingAction,
                    Doing::RecordingVoice => tl::enums::SendMessageAction::SendMessageRecordAudioAction,
                    Doing::SendingFile | Doing::SendingPhoto => tl::enums::SendMessageAction::SendMessageUploadDocumentAction(tl::types::SendMessageUploadDocumentAction { progress: 0 }),
                    _ => tl::enums::SendMessageAction::SendMessageCancelAction,
                };
                self.client.invoke(&tl::functions::messages::SetTyping { peer: Self::input_peer(&peer), top_msg_id: topic, action }).await.map_err(|e| explain(&e))?;
            }
            Cmd::Draft { chat, text } => {
                let peer = self.peer(chat).await?;
                self.client
                    .invoke(&tl::functions::messages::SaveDraft {
                        no_webpage: false,
                        invert_media: false,
                        reply_to: None,
                        peer: Self::input_peer(&peer),
                        message: text.clone(),
                        entities: None,
                        media: None,
                        effect: None,
                        suggested_post: None,
                        rich_message: None,
                    })
                    .await
                    .map_err(|e| explain(&e))?;
                if let Some(mut c) = self.known_chat(chat) {
                    c.draft = Some(text).filter(|t| !t.trim().is_empty());
                    self.put_chat(c);
                }
            }
            Cmd::PinChat { chat, on } => self.queue(Change::Pin { chat, on }),
            Cmd::Archive { chat, on } => self.queue(Change::Archive { chat, on }),
            Cmd::DeleteChat { chat } => {
                let peer = self.peer(chat).await?;
                self.client.delete_dialog(peer).await.map_err(|e| explain(&e))?;
                self.chats.lock().unwrap().remove(&chat);
                self.cache_due.notify_one();
                self.emit(Event::ChatGone(chat));
            }
            Cmd::Mute { chat, on } => self.queue(Change::Mute { chat, on }),
            Cmd::PinMessage { chat, id, on } => {
                let peer = self.peer(chat).await?;
                if on {
                    self.client.pin_message(peer, id).await.map_err(|e| explain(&e))?;
                } else {
                    self.client.unpin_message(peer, id).await.map_err(|e| explain(&e))?;
                }
                self.refreshes.mark_mutated((chat, id));
                let ticket = self.refreshes.begin((chat, id));
                let (msgs, raws) = self.by_ids_for_refresh(chat, &[id]).await?;
                self.publish_refreshed(&ticket, msgs, raws);
            }
            Cmd::Fetch(pic) => self.fetch(pic).await?,
            Cmd::SaveFile { chat, id, to } => {
                let path = self.fetch_now(&Pic::File(chat, id)).await?;
                let dest = to.clone();
                blocking(move || std::fs::copy(&path, &dest)).await.map_err(|e| format!("Couldn’t save {} ({e}).", to.display()))?;
                self.emit(Event::Saved { to });
            }
            Cmd::Search { query } => {
                let found = self.client.invoke(&tl::functions::contacts::Search { broadcasts: false, bots: false, q: query.clone(), limit: 20 }).await.map_err(|e| explain(&e))?;
                let tl::enums::contacts::Found::Found(found) = found;
                self.remember_users(&found.users).await;
                self.remember_chats(&found.chats).await;
                let chats: Vec<Chat> = found
                    .my_results
                    .iter()
                    .chain(&found.results)
                    .map(id_of)
                    .map(|id| {
                        self.known_chat(id).unwrap_or_else(|| {
                            let w = self.who.lock().unwrap().get(&id).cloned().unwrap_or_default();
                            Chat {
                                id,
                                kind: w.kind,
                                title: w.name,
                                username: w.username,
                                photo: w.photo,
                                contact: w.contact,
                                verified: w.verified,
                                members: w.members,
                                seen: w.seen,
                                ..Chat::default()
                            }
                        })
                    })
                    .collect();
                let r = self
                    .client
                    .invoke(&tl::functions::messages::SearchGlobal {
                        broadcasts_only: false,
                        groups_only: false,
                        users_only: false,
                        folder_id: None,
                        community: None,
                        q: query.clone(),
                        filter: tl::enums::MessagesFilter::InputMessagesFilterEmpty,
                        min_date: 0,
                        max_date: 0,
                        offset_rate: 0,
                        offset_peer: tl::enums::InputPeer::Empty,
                        offset_id: 0,
                        limit: 40,
                    })
                    .await
                    .map_err(|e| explain(&e))?;
                let (mut msgs, _) = self.messages_of(r).await;
                msgs.sort_by_key(|m| std::cmp::Reverse(m.date));
                self.emit(Event::Results { query, chats, msgs });
            }
            Cmd::Contacts => {
                let r = self.client.invoke(&tl::functions::contacts::GetContacts { hash: 0 }).await.map_err(|e| explain(&e))?;
                if let tl::enums::contacts::Contacts::Contacts(c) = r {
                    self.remember_users(&c.users).await;
                    let mut people: Vec<Contact> = c
                        .users
                        .iter()
                        .filter_map(|u| match u {
                            tl::enums::User::User(u) => {
                                let w = self.who.lock().unwrap().get(&u.id).cloned().unwrap_or_default();
                                Some(Contact { id: u.id, name: w.name, phone: u.phone.as_ref().map(|p| format!("+{p}")), username: u.username.clone(), photo: w.photo, seen: w.seen })
                            }
                            _ => None,
                        })
                        .collect();
                    people.sort_by_key(|p| p.name.to_lowercase());
                    self.emit(Event::Contacts(people));
                }
            }
            Cmd::Resolve { username } => {
                let r = self.client.invoke(&tl::functions::contacts::ResolveUsername { username: username.trim_start_matches('@').to_owned(), referer: None }).await;
                let chat = match r {
                    Ok(tl::enums::contacts::ResolvedPeer::Peer(p)) => {
                        self.remember_users(&p.users).await;
                        self.remember_chats(&p.chats).await;
                        let id = id_of(&p.peer);
                        Some(self.known_chat(id).unwrap_or_else(|| {
                            let w = self.who.lock().unwrap().get(&id).cloned().unwrap_or_default();
                            Chat {
                                id,
                                kind: w.kind,
                                title: w.name,
                                username: w.username,
                                photo: w.photo,
                                contact: w.contact,
                                verified: w.verified,
                                members: w.members,
                                seen: w.seen,
                                ..Chat::default()
                            }
                        }))
                    }
                    Err(_) => None,
                };
                self.emit(Event::Resolved { username, chat });
            }
            Cmd::SignOut => {
                let _ = self.client.sign_out().await;
                blocking(account::forget_session).await?;
                self.emit(Event::Status(Status::SignedOut));
            }
        }
        Ok(())
    }
}

/// Where a file is, for grammers' downloader.
struct Loc {
    loc: tl::enums::InputFileLocation,
    size: Option<usize>,
}

impl grammers_client::media::Downloadable for Loc {
    fn to_raw_input_location(&self) -> Option<tl::enums::InputFileLocation> {
        Some(self.loc.clone())
    }

    fn size(&self) -> Option<usize> {
        self.size
    }
}

/// The largest picture size no wider or taller than `most` (its type
/// and bytes), else the smallest there is.
fn best_size(sizes: &[tl::enums::PhotoSize], most: i32) -> Option<(String, usize)> {
    let mut fits: Option<(i32, String, usize)> = None;
    let mut smallest: Option<(i32, String, usize)> = None;
    for s in sizes {
        let (t, w, h, bytes) = match s {
            tl::enums::PhotoSize::Size(s) => (s.r#type.clone(), s.w, s.h, s.size.max(0) as usize),
            tl::enums::PhotoSize::Progressive(s) => (s.r#type.clone(), s.w, s.h, s.sizes.iter().max().copied().unwrap_or(0).max(0) as usize),
            _ => continue,
        };
        let side = w.max(h);
        if side <= most && fits.as_ref().is_none_or(|f| f.0 < side) {
            fits = Some((side, t.clone(), bytes));
        }
        if smallest.as_ref().is_none_or(|f| f.0 > side) {
            smallest = Some((side, t, bytes));
        }
    }
    fits.or(smallest).map(|f| (f.1, f.2))
}

fn ext_for(mime: &str) -> Option<&'static str> {
    Some(match mime {
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "audio/ogg" => "ogg",
        "audio/mpeg" => "mp3",
        "application/pdf" => "pdf",
        "application/x-tgsticker" => "tgs",
        _ => return None,
    })
}

fn is_photo(path: &std::path::Path) -> bool {
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "webp")
}

fn seen_of(s: &tl::enums::UserStatus) -> Option<Seen> {
    Some(match s {
        tl::enums::UserStatus::Online(_) => Seen::Online,
        tl::enums::UserStatus::Offline(o) => Seen::At(o.was_online as i64),
        tl::enums::UserStatus::Recently(_) => Seen::Recently,
        tl::enums::UserStatus::LastWeek(_) => Seen::LastWeek,
        tl::enums::UserStatus::LastMonth(_) => Seen::LastMonth,
        _ => Seen::LongAgo,
    })
}

fn doing_of(a: &tl::enums::SendMessageAction) -> Doing {
    use tl::enums::SendMessageAction as A;
    match a {
        A::SendMessageTypingAction => Doing::Typing,
        A::SendMessageRecordAudioAction => Doing::RecordingVoice,
        A::SendMessageRecordVideoAction | A::SendMessageRecordRoundAction => Doing::RecordingVideo,
        A::SendMessageUploadPhotoAction(_) => Doing::SendingPhoto,
        A::SendMessageUploadDocumentAction(_) | A::SendMessageUploadVideoAction(_) | A::SendMessageUploadAudioAction(_) => Doing::SendingFile,
        A::SendMessageChooseStickerAction => Doing::ChoosingSticker,
        A::SendMessageCancelAction => Doing::Stopped,
        _ => Doing::Typing,
    }
}

fn entities_of(text: &str, raw: &[tl::enums::MessageEntity]) -> Vec<Entity> {
    use tl::enums::MessageEntity as E;
    let mut out: Vec<Entity> = raw
        .iter()
        .filter_map(|e| {
            let (o, l, kind) = match e {
                E::Bold(e) => (e.offset, e.length, EntityKind::Bold),
                E::Italic(e) => (e.offset, e.length, EntityKind::Italic),
                E::Underline(e) => (e.offset, e.length, EntityKind::Underline),
                E::Strike(e) => (e.offset, e.length, EntityKind::Strike),
                E::Spoiler(e) => (e.offset, e.length, EntityKind::Spoiler),
                E::Code(e) => (e.offset, e.length, EntityKind::Code),
                E::Pre(e) => (e.offset, e.length, EntityKind::Pre(e.language.clone())),
                E::Url(e) => (e.offset, e.length, EntityKind::Url),
                E::TextUrl(e) => (e.offset, e.length, EntityKind::TextUrl(e.url.clone())),
                E::Mention(e) => (e.offset, e.length, EntityKind::Mention),
                E::MentionName(e) => (e.offset, e.length, EntityKind::MentionName(e.user_id)),
                E::Hashtag(e) => (e.offset, e.length, EntityKind::Hashtag),
                E::Cashtag(e) => (e.offset, e.length, EntityKind::Cashtag),
                E::BotCommand(e) => (e.offset, e.length, EntityKind::BotCommand),
                E::Email(e) => (e.offset, e.length, EntityKind::Email),
                E::Phone(e) => (e.offset, e.length, EntityKind::Phone),
                E::Blockquote(e) => (e.offset, e.length, EntityKind::Quote),
                E::CustomEmoji(e) => (e.offset, e.length, EntityKind::CustomEmoji(e.document_id)),
                _ => return None,
            };
            let (start, end) = utf16_to_bytes(text, o.max(0) as usize, l.max(0) as usize);
            (end > start).then_some(Entity { start, end, kind })
        })
        .collect();
    out.sort_by_key(|e| e.start);
    out
}

fn entity_to_raw(text: &str, e: &Entity) -> Option<tl::enums::MessageEntity> {
    use tl::enums::MessageEntity as E;
    let (offset, length) = bytes_to_utf16(text, e.start, e.end);
    if length == 0 {
        return None;
    }
    Some(match &e.kind {
        EntityKind::Bold => E::Bold(tl::types::MessageEntityBold { offset, length }),
        EntityKind::Italic => E::Italic(tl::types::MessageEntityItalic { offset, length }),
        EntityKind::Underline => E::Underline(tl::types::MessageEntityUnderline { offset, length }),
        EntityKind::Strike => E::Strike(tl::types::MessageEntityStrike { offset, length }),
        EntityKind::Spoiler => E::Spoiler(tl::types::MessageEntitySpoiler { offset, length }),
        EntityKind::Code => E::Code(tl::types::MessageEntityCode { offset, length }),
        EntityKind::Pre(lang) => E::Pre(tl::types::MessageEntityPre { offset, length, language: lang.clone() }),
        EntityKind::TextUrl(url) => E::TextUrl(tl::types::MessageEntityTextUrl { offset, length, url: url.clone() }),
        EntityKind::Quote => E::Blockquote(tl::types::MessageEntityBlockquote { collapsed: false, offset, length }),
        _ => return None,
    })
}

fn text_of(t: &tl::enums::TextWithEntities) -> String {
    let tl::enums::TextWithEntities::Entities(t) = t;
    t.text.clone()
}

fn media_of(m: &tl::enums::MessageMedia) -> Option<Media> {
    use tl::enums::MessageMedia as M;
    Some(match m {
        M::Photo(p) => {
            let Some(tl::enums::Photo::Photo(photo)) = &p.photo else { return Some(Media::Other("Photo (expired)".into())) };
            let (mut w, mut h) = (0, 0);
            let mut thumb = None;
            for s in &photo.sizes {
                match s {
                    tl::enums::PhotoSize::Size(s) if s.w.max(s.h) > w.max(h) => (w, h) = (s.w, s.h),
                    tl::enums::PhotoSize::Progressive(s) if s.w.max(s.h) > w.max(h) => (w, h) = (s.w, s.h),
                    tl::enums::PhotoSize::PhotoStrippedSize(s) => thumb = Some(s.bytes.clone()),
                    _ => {}
                }
            }
            Media::Photo { w: w.max(0) as u32, h: h.max(0) as u32, thumb }
        }
        M::Document(d) => {
            let Some(tl::enums::Document::Document(doc)) = &d.document else { return Some(Media::Other("File (expired)".into())) };
            let name = doc.attributes.iter().find_map(|a| if let tl::enums::DocumentAttribute::Filename(f) = a { Some(f.file_name.clone()) } else { None });
            let size = doc.size.max(0) as u64;
            let mut out = None;
            for a in &doc.attributes {
                match a {
                    tl::enums::DocumentAttribute::Sticker(s) => {
                        let (w, h) = doc
                            .attributes
                            .iter()
                            .find_map(|a| match a {
                                tl::enums::DocumentAttribute::ImageSize(i) => Some((i.w, i.h)),
                                tl::enums::DocumentAttribute::Video(v) => Some((v.w, v.h)),
                                _ => None,
                            })
                            .unwrap_or((512, 512));
                        out = Some(Media::Sticker { emoji: s.alt.clone(), animated: doc.mime_type != "image/webp", w: w.max(0) as u32, h: h.max(0) as u32 });
                        break;
                    }
                    tl::enums::DocumentAttribute::Audio(a) if a.voice || d.voice => {
                        out = Some(Media::Voice { duration: a.duration as f32, waveform: a.waveform.as_deref().map(unpack_waveform).unwrap_or_default(), size });
                    }
                    tl::enums::DocumentAttribute::Audio(a) if out.is_none() => {
                        out = Some(Media::Audio { title: a.title.clone(), performer: a.performer.clone(), duration: a.duration as f32, name: name.clone(), size });
                    }
                    tl::enums::DocumentAttribute::Video(v) if out.is_none() || matches!(out, Some(Media::Audio { .. })) => {
                        let gif = doc.attributes.iter().any(|a| matches!(a, tl::enums::DocumentAttribute::Animated));
                        out = Some(Media::Video { w: v.w.max(0) as u32, h: v.h.max(0) as u32, duration: v.duration as f32, round: v.round_message, gif, name: name.clone(), size });
                    }
                    _ => {}
                }
            }
            out.unwrap_or(Media::File { name: name.unwrap_or_else(|| format!("file.{}", ext_for(&doc.mime_type).unwrap_or("bin"))), size, mime: doc.mime_type.clone() })
        }
        M::Contact(c) => Media::Contact { name: format!("{} {}", c.first_name, c.last_name).trim().to_owned(), phone: c.phone_number.clone() },
        M::Geo(g) => match &g.geo {
            tl::enums::GeoPoint::Point(p) => Media::Location { lat: p.lat, lon: p.long, title: None, address: None },
            _ => Media::Other("Location".into()),
        },
        M::GeoLive(g) => match &g.geo {
            tl::enums::GeoPoint::Point(p) => Media::Location { lat: p.lat, lon: p.long, title: Some("Live location".into()), address: None },
            _ => Media::Other("Live location".into()),
        },
        M::Venue(v) => match &v.geo {
            tl::enums::GeoPoint::Point(p) => Media::Location { lat: p.lat, lon: p.long, title: Some(v.title.clone()), address: Some(v.address.clone()) },
            _ => Media::Other(v.title.clone()),
        },
        M::Poll(p) => {
            let tl::enums::Poll::Poll(poll) = &p.poll;
            let tl::enums::PollResults::Results(res) = &p.results;
            let votes: HashMap<Vec<u8>, u32> = res
                .results
                .iter()
                .flatten()
                .map(|v| {
                    let tl::enums::PollAnswerVoters::Voters(v) = v;
                    (v.option.clone(), v.voters.unwrap_or(0).max(0) as u32)
                })
                .collect();
            let answers = poll
                .answers
                .iter()
                .filter_map(|a| match a {
                    tl::enums::PollAnswer::Answer(a) => Some((text_of(&a.text), votes.get(&a.option).copied().unwrap_or(0))),
                    _ => None,
                })
                .collect();
            Media::Poll { question: text_of(&poll.question), answers, voters: res.total_voters.unwrap_or(0).max(0) as u32, closed: poll.closed, quiz: poll.quiz }
        }
        M::WebPage(w) => match &w.webpage {
            tl::enums::WebPage::Page(p) => Media::WebPage { url: p.url.clone(), site: p.site_name.clone(), title: p.title.clone(), description: p.description.clone(), photo: p.photo.is_some() },
            _ => return None,
        },
        M::Dice(d) => Media::Dice { emoji: d.emoticon.clone(), value: d.value },
        M::Game(_) => Media::Other("Game".into()),
        M::Invoice(_) => Media::Other("Invoice".into()),
        M::Story(_) => Media::Other("Story".into()),
        M::Giveaway(_) | M::GiveawayResults(_) => Media::Other("Giveaway".into()),
        M::PaidMedia(_) => Media::Other("Paid media".into()),
        M::ToDo(_) => Media::Other("Checklist".into()),
        _ => return None,
    })
}

/// Telegram's waveform: 5-bit samples packed little-endian.
fn unpack_waveform(packed: &[u8]) -> Vec<u8> {
    let n = packed.len() * 8 / 5;
    (0..n)
        .map(|i| {
            let bit = i * 5;
            let (byte, shift) = (bit / 8, bit % 8);
            let lo = packed[byte] as u16;
            let hi = packed.get(byte + 1).copied().unwrap_or(0) as u16;
            (((hi << 8 | lo) >> shift) & 31) as u8
        })
        .collect()
}

fn pack_waveform(samples: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; (samples.len() * 5).div_ceil(8)];
    for (i, &s) in samples.iter().enumerate() {
        let bit = i * 5;
        let (byte, shift) = (bit / 8, bit % 8);
        let v = ((s.min(31)) as u16) << shift;
        out[byte] |= v as u8;
        if byte + 1 < out.len() {
            out[byte + 1] |= (v >> 8) as u8;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Moving a chat: Telegram's answer names the folder it's in now, for
    /// that chat only; an answer without it says nothing (and the chat is
    /// asked about again).
    #[test]
    fn folder_from_the_answer() {
        let user = |id| tl::enums::Peer::User(tl::types::PeerUser { user_id: id });
        let moved = |id, folder_id| tl::enums::FolderPeer::Peer(tl::types::FolderPeer { peer: user(id), folder_id });
        let answer = |updates| tl::enums::Updates::Updates(tl::types::Updates { updates, users: Vec::new(), chats: Vec::new(), date: 0, seq: 0 });
        let r = answer(vec![tl::enums::Update::FolderPeers(tl::types::UpdateFolderPeers { folder_peers: vec![moved(5, 1), moved(7, 0)], pts: 1, pts_count: 1 })]);
        assert_eq!(folder_in(&r, id_of(&user(7))), Some(0));
        assert_eq!(folder_in(&r, id_of(&user(5))), Some(1));
        assert_eq!(folder_in(&r, id_of(&user(9))), None);
        assert_eq!(folder_in(&answer(Vec::new()), id_of(&user(7))), None);
        assert_eq!(folder_in(&tl::enums::Updates::TooLong, id_of(&user(7))), None);
    }

    #[test]
    fn waveforms_round_trip() {
        let w: Vec<u8> = (0..64).map(|i| (i * 7 % 32) as u8).collect();
        let packed = pack_waveform(&w);
        assert_eq!(packed.len(), 40);
        assert_eq!(unpack_waveform(&packed), w);
    }

    #[test]
    fn entities_both_ways() {
        let text = "a😀 bold";
        let raw = vec![tl::enums::MessageEntity::Bold(tl::types::MessageEntityBold { offset: 4, length: 4 })];
        let e = entities_of(text, &raw);
        assert_eq!(e, [Entity { start: 6, end: 10, kind: EntityKind::Bold }]);
        let back = entity_to_raw(text, &e[0]).unwrap();
        assert_eq!(format!("{back:?}"), format!("{:?}", raw[0]));
    }
}

#[cfg(test)]
mod replay_tests {
    use super::*;

    /// Updates caught up on after the chat list was read change nothing
    /// they already account for: Justin's 35 unread came from old
    /// messages counted again on every start.
    /// A dialog's place: its own folder when it names one; else the list
    /// asked for, except that the archive's pages don't move a chat the
    /// main list gave (its pinned chats, given again with the archive).
    #[test]
    fn pinned_chats_given_with_the_archive_stay_in_the_main_list() {
        // The main list's pinned chat, given again with the archive and
        // naming no folder of its own: the main list's (was: archived).
        assert!(!in_archive(Some(1), None, true));
        // Naming the archive itself: archived, wherever else it came.
        assert!(in_archive(Some(1), Some(1), true));
        // Naming the main list, though given with the archive.
        assert!(!in_archive(Some(1), Some(0), false));
        // An archived chat, from the archive alone.
        assert!(in_archive(Some(1), None, false));
        // The main list's own, and a chat asked about alone (getPeerDialogs).
        assert!(!in_archive(Some(0), None, false));
        assert!(in_archive(None, Some(1), false));
        assert!(!in_archive(None, None, false));
    }

    #[test]
    fn replayed_updates_change_nothing() {
        let msg = |id, out| Message { id, chat: 5, out, ..Message::default() };
        let chat = Chat { id: 5, read_inbox: 40, last: Some(Preview::of(&msg(42, false))), unread: 2, ..Chat::default() };
        // Already in the list (and so in its count), or read: not again.
        assert!(!counts_unread(&chat, &msg(42, false)));
        assert!(!counts_unread(&chat, &msg(30, false)));
        // New, from them: one more; ours: none.
        assert!(counts_unread(&chat, &msg(43, false)));
        assert!(!counts_unread(&chat, &msg(43, true)));
        // A read older than, or as old as, what's known read is old news.
        assert!(!read_moves_on(&chat, 35) && !read_moves_on(&chat, 40));
        assert!(read_moves_on(&chat, 42));
    }

    fn rpc_err(name: &str) -> InvocationError {
        InvocationError::Rpc(grammers_mtsender::RpcError { code: 400, name: name.into(), value: None, caused_by: None })
    }

    #[test]
    fn explain_reaction_invalid_is_plain_english() {
        assert_eq!(explain(&rpc_err("REACTION_INVALID")), "That reaction isn’t allowed in this chat.");
    }

    #[test]
    fn send_reactions_with_retry_covers_stripped_fallback_custom_unchanged_error_and_removal() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        rt.block_on(async {
            let em = |s: &str| ReactionChoice::Emoji(s.into());
            // 1. Stripped form succeeds on first try and preserves CustomEmoji intact.
            let mut seen = Vec::new();
            let res = send_reactions_with_retry(&[em("❤️"), ReactionChoice::CustomEmoji(5368324170671202286)], |list| {
                seen.push(list);
                async { Ok(()) }
            })
            .await;
            assert!(res.is_ok());
            assert_eq!(seen, vec![vec![em("❤"), ReactionChoice::CustomEmoji(5368324170671202286)]]);

            // 2. REACTION_INVALID on stripped spelling retries once with original spelling.
            let mut seen = Vec::new();
            let res = send_reactions_with_retry(&[em("❤️")], |list| {
                let first = seen.is_empty();
                seen.push(list);
                async move { if first { Err(rpc_err("REACTION_INVALID")) } else { Ok(()) } }
            })
            .await;
            assert!(res.is_ok());
            assert_eq!(seen, vec![vec![em("❤")], vec![em("❤️")]]);

            // 3. Unchanged spelling (no U+FE0F) does NOT retry on REACTION_INVALID.
            let mut seen = Vec::new();
            let res = send_reactions_with_retry(&[em("👍")], |list| {
                seen.push(list);
                async { Err(rpc_err("REACTION_INVALID")) }
            })
            .await;
            assert!(res.is_err());
            assert_eq!(seen, vec![vec![em("👍")]]);

            // 4. Non-REACTION_INVALID error (e.g. IO/transport) does NOT retry.
            let mut seen = Vec::new();
            let res = send_reactions_with_retry(&[em("❤️")], |list| {
                seen.push(list);
                async { Err(InvocationError::Io(std::io::Error::new(std::io::ErrorKind::ConnectionReset, "reset"))) }
            })
            .await;
            assert!(res.is_err());
            assert_eq!(seen, vec![vec![em("❤")]]);

            // 5. Empty vector sends removal once.
            let mut seen = Vec::new();
            let res = send_reactions_with_retry(&[], |list| {
                seen.push(list);
                async { Ok(()) }
            })
            .await;
            assert!(res.is_ok());
            assert_eq!(seen, vec![Vec::<ReactionChoice>::new()]);
        });
    }

    #[test]
    fn keyed_react_queue_serializes_same_message_and_allows_other_messages_concurrently() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        rt.block_on(async {
            type QueueMap = HashMap<(ChatId, MsgId), VecDeque<u32>>;
            let queues: Arc<Mutex<QueueMap>> = Arc::new(Mutex::new(HashMap::new()));
            let log: Arc<Mutex<Vec<(&'static str, u32)>>> = Arc::new(Mutex::new(Vec::new()));
            let first_started = Arc::new(tokio::sync::Notify::new());
            let release_first = Arc::new(tokio::sync::Notify::new());
            let other_done = Arc::new(tokio::sync::Notify::new());

            // Enqueue item 1 for msg (1, 10) -> starts drainer A.
            assert!(enqueue_keyed(&queues, (1, 10), 1));
            // Enqueue item 2 for same msg (1, 10) -> piggybacks on drainer A.
            assert!(!enqueue_keyed(&queues, (1, 10), 2));
            // Enqueue item 99 for different msg (1, 11) -> starts independent drainer B.
            assert!(enqueue_keyed(&queues, (1, 11), 99));

            let h_a = {
                let (queues, log, first_started, release_first) = (queues.clone(), log.clone(), first_started.clone(), release_first.clone());
                tokio::spawn(async move {
                    drain_keyed_queue(&queues, (1, 10), |item| {
                        let (log, first_started, release_first) = (log.clone(), first_started.clone(), release_first.clone());
                        async move {
                            log.lock().unwrap().push(("start", item));
                            if item == 1 {
                                first_started.notify_one();
                                release_first.notified().await;
                            }
                            log.lock().unwrap().push(("end", item));
                        }
                    })
                    .await;
                })
            };

            first_started.notified().await;

            // Drainer B for (1, 11) must complete while drainer A is blocked on item 1.
            let h_b = {
                let (queues, log, other_done) = (queues.clone(), log.clone(), other_done.clone());
                tokio::spawn(async move {
                    drain_keyed_queue(&queues, (1, 11), |item| {
                        let (log, other_done) = (log.clone(), other_done.clone());
                        async move {
                            log.lock().unwrap().push(("start", item));
                            log.lock().unwrap().push(("end", item));
                            other_done.notify_one();
                        }
                    })
                    .await;
                })
            };

            other_done.notified().await;
            release_first.notify_one();
            h_a.await.unwrap();
            h_b.await.unwrap();

            assert!(queues.lock().unwrap().is_empty(), "queues map must be cleaned up after drain");
            assert_eq!(
                *log.lock().unwrap(),
                vec![("start", 1), ("start", 99), ("end", 99), ("end", 1), ("start", 2), ("end", 2)],
                "item 2 must wait until item 1 finishes while independent message 99 runs concurrently"
            );
        });
    }

    #[test]
    fn refresh_tracker_orders_handles_failures_deletes_and_recent_mutations() {
        let tracker = RefreshTracker::default();
        let emitted: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

        // Scenario 1: slow update starts first, then command starts and commits;
        // the slow update is discarded once the command has emitted.
        let update_ticket = tracker.begin((10, 42));
        let cmd_ticket = tracker.begin((10, 42));
        assert!(cmd_ticket.had_concurrent());
        assert!(cmd_ticket.run_if_current(|| emitted.lock().unwrap().push("cmd")));
        drop(cmd_ticket);
        assert!(!update_ticket.run_if_current(|| emitted.lock().unwrap().push("stale_update")));
        drop(update_ticket);
        assert_eq!(*emitted.lock().unwrap(), vec!["cmd"]);
        assert!(tracker.state.lock().unwrap().active.is_empty(), "tracker must drop entry once in-flight refreshes finish");

        // Scenario 2: a newer refresh starts and FAILS without emitting; the
        // earlier successful refresh must still emit (not be suppressed).
        emitted.lock().unwrap().clear();
        let good_edit = tracker.begin((10, 42));
        let failed_newer = tracker.begin((10, 42));
        drop(failed_newer);
        assert!(good_edit.run_if_current(|| emitted.lock().unwrap().push("good_edit")));
        drop(good_edit);
        assert_eq!(*emitted.lock().unwrap(), vec!["good_edit"]);
        assert!(tracker.state.lock().unwrap().active.is_empty());

        // Scenario 3: an earlier refresh finishes first, then a newer one
        // finishes second; both publish in monotonic order.
        emitted.lock().unwrap().clear();
        let older_cmd = tracker.begin((10, 42));
        let newer_update = tracker.begin((10, 42));
        assert!(older_cmd.run_if_current(|| emitted.lock().unwrap().push("cmd_first")));
        assert!(newer_update.run_if_current(|| emitted.lock().unwrap().push("update_second")));
        drop(older_cmd);
        drop(newer_update);
        assert_eq!(*emitted.lock().unwrap(), vec!["cmd_first", "update_second"]);
        assert!(tracker.state.lock().unwrap().active.is_empty());

        // Scenario 4: deletion invalidates in-flight refreshes in the matching
        // namespace only (peerless delete skips channel peers).
        emitted.lock().unwrap().clear();
        let dm_refresh = tracker.begin((10, 42));
        let chan_refresh = tracker.begin((-1_001_234_567_890, 42));
        tracker.invalidate_deleted(None, &[42], || emitted.lock().unwrap().push("deleted_non_channel"));
        assert!(!dm_refresh.run_if_current(|| emitted.lock().unwrap().push("resurrected_dm")));
        assert!(chan_refresh.run_if_current(|| emitted.lock().unwrap().push("chan_survives")));
        drop(dm_refresh);
        drop(chan_refresh);
        assert_eq!(*emitted.lock().unwrap(), vec!["deleted_non_channel", "chan_survives"]);
        assert!(tracker.state.lock().unwrap().active.is_empty());

        // Scenario 5: recent local mutation AND deletion both mark the key so a
        // queued pre-mutation/pre-delete UpdateEditMessage verifies server state
        // before publishing (never resurrecting a deleted message), while
        // peerless deletes mark only the non-channel namespace.
        assert!(!tracker.was_recently_mutated((10, 99)));
        tracker.mark_mutated((10, 99));
        assert!(tracker.was_recently_mutated((10, 99)));
        tracker.invalidate_deleted(Some(10), &[100], || {});
        assert!(tracker.was_recently_mutated((10, 100)), "local delete must force queued edits to verify server existence");
        tracker.invalidate_deleted(None, &[101], || {});
        assert!(tracker.was_recently_mutated((10, 101)), "peerless delete must mark non-channel IDs");
        assert!(!tracker.was_recently_mutated((-1_001_234_567_890, 101)), "peerless delete must not mark channel peers");
    }

    #[test]
    fn reactions_from_raw_decodes_standard_custom_and_min_flag() {
        let raw = tl::enums::MessageReactions::Reactions(tl::types::MessageReactions {
            min: false,
            can_see_list: false,
            reactions_as_tags: false,
            results: vec![
                tl::enums::ReactionCount::Count(tl::types::ReactionCount {
                    chosen_order: Some(0), reaction: tl::enums::Reaction::Emoji(tl::types::ReactionEmoji { emoticon: "❤".into() }), count: 3
                }),
                tl::enums::ReactionCount::Count(tl::types::ReactionCount {
                    chosen_order: None,
                    reaction: tl::enums::Reaction::CustomEmoji(tl::types::ReactionCustomEmoji { document_id: 999_001 }),
                    count: 2,
                }),
            ],
            recent_reactions: None,
            top_reactors: None,
        });
        let (got, is_min) = reactions_from_raw(Some(&raw));
        assert!(!is_min);
        assert_eq!(got, vec![Reaction { emoji: "❤".into(), count: 3, mine: true, custom_id: None }, Reaction { emoji: "⭐".into(), count: 2, mine: false, custom_id: Some(999_001) }]);
        let raw_min = tl::enums::MessageReactions::Reactions(tl::types::MessageReactions {
            min: true,
            can_see_list: false,
            reactions_as_tags: false,
            results: vec![tl::enums::ReactionCount::Count(tl::types::ReactionCount {
                chosen_order: None,
                reaction: tl::enums::Reaction::Emoji(tl::types::ReactionEmoji { emoticon: "❤".into() }),
                count: 3,
            })],
            recent_reactions: None,
            top_reactors: None,
        });
        let (min_got, is_min) = reactions_from_raw(Some(&raw_min));
        assert!(is_min, "min: true reaction payload must be flagged for server re-fetch");
        assert_eq!(min_got.len(), 1);
        assert_eq!(reactions_from_raw(None), (Vec::new(), false));
    }
}
