//! Central `ArmadaEngine`: executes every [`Request`] in `olo-armada-proto`,
//! enforcing fork read-only guards, two-stage verified resume, conservative
//! liveness, safe stop, approval safety, deterministic allow rules, pinned
//! inbox re-injection on compaction, daemon-owned jobs & resource slots,
//! Token Pool management, remote Agent Screens, and multi-user profiles.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Weak, mpsc};
use std::time::{Duration, Instant};

use olo_armada_proto::{
    AgentManifest, AgentState, AgentView, AgyLoginState, ArmadaEvent, CallerContext, CliKind, DaemonStatus, DeliveryStatus, ENV_AGENT, ENV_SESSION, ENV_SOCK, ENV_TREE, EventKind, MessageEnvelope,
    PROTOCOL_VERSION, PoolStatus, PresenceEntry, ProviderConfigInfo, Request, ResponseData, RpcEnvelope, RpcReply, SendReceipt, ServerPush, SessionLineage, TargetSelector, VaultItemDetail,
    VaultItemSummary, VaultSecretValue, VaultSnapshot, VerbResult, WaitState, new_id, now_ms,
};
use olo_armada_pty::{PtyEvent, PtyManager, PtySpawnConfig};
use olo_sync::Mutex;

use crate::agy_auth::AgyAuthManager;
use crate::db::{Db, StoredAgent};
use crate::harness::{
    backup_conversation, build_spawn_argv_with_fresh, classify_screen, compact_command, discover_latest_conversation, extract_last_assistant_message, find_slow_menu_choice, import_session,
    matches_allow_rule, named_key_bytes, parse_context_usage, probe_conversation, set_effort_command, verify_resume_stage1_loaded, verify_resume_stage2_progressed,
};
use crate::jobs::JobRunner;
use crate::redact::redact_text;
use crate::screens::ScreenManager;
use crate::vault::{VaultCrypto, sync_screen_vault_dir, verify_screen_vault_token};

const PUSH_QUEUE_CAP: usize = 128;

/// Live runtime engine behind `olo-armadad`.
pub struct ArmadaEngine {
    pub db: Arc<Db>,
    pub ptys: Arc<PtyManager>,
    pub jobs: Arc<JobRunner>,
    pub screens: Arc<ScreenManager>,
    pub agy_auth: Arc<AgyAuthManager>,
    pub vault_crypto: Arc<VaultCrypto>,
    pub state_dir: PathBuf,
    pub socket_path: PathBuf,
    pub home_dir: PathBuf,
    pub user_name: String,
    started_at: Instant,
    monitor_heartbeat_ms: AtomicI64,
    /// The watch is asleep: nothing lives for it to watch.
    monitor_at_rest: std::sync::atomic::AtomicBool,
    push_subs: Arc<Mutex<Vec<mpsc::SyncSender<ServerPush>>>>,
    presence: Mutex<HashMap<String, PresenceEntry>>,
    /// Per-provider last launch timestamp (for per-provider start staggering).
    last_provider_start: Mutex<HashMap<String, Instant>>,
    /// Login IDs whose completion has already triggered a seamless rolling restart.
    restarted_logins: Mutex<HashSet<String>>,
    /// Agents deferred for restart until their current turn reaches `Idle` (never kill mid-turn!).
    pending_restarts: Mutex<HashMap<(String, String), (String, CallerContext)>>,
    /// Resumed agents awaiting Stage-2 verification after their first post-resume turn completes.
    pending_stage2_verify: Mutex<HashMap<(String, String), (String, u64)>>,
    /// Spawn timestamps so newly created sessions can discover their on-disk harness conversation ID.
    spawned_at_ms: Mutex<HashMap<(String, String), i64>>,
    /// Event seq at which each standing box was first opened (so `watch` never spins on already-seen boxes).
    box_opened_seq: Mutex<HashMap<(String, String), u64>>,
    /// Brief prompts queued to deliver once a newly started agent first renders an idle prompt.
    pending_briefs: Mutex<HashMap<(String, String), String>>,
    /// Weak self-handle so &self dispatch arms can spawn non-blocking rolling verified-resume restarts.
    self_weak: Mutex<Weak<Self>>,
}

impl Drop for ArmadaEngine {
    /// (The watch may be asleep with nothing to watch: woken, it finds the engine gone
    /// and ends.)
    fn drop(&mut self) {
        self.ptys.wake_watchers();
    }
}

impl ArmadaEngine {
    pub fn open(state_dir: PathBuf, socket_path: PathBuf, home_dir: PathBuf, user_name: String) -> Result<Arc<Self>, crate::db::DbError> {
        std::fs::create_dir_all(&state_dir)?;
        let db = Arc::new(Db::open(state_dir.join("armada.db"))?);
        let push_subs = Arc::new(Mutex::new(Vec::new()));
        let ptys = Arc::new(PtyManager::new());
        let jobs = Arc::new(JobRunner::new(db.clone(), state_dir.clone(), push_subs.clone()));
        let screens = Arc::new(ScreenManager::new(db.clone(), state_dir.clone(), &home_dir));
        let agy_auth = Arc::new(AgyAuthManager::new(state_dir.clone(), home_dir.clone()));
        let vault_crypto = Arc::new(VaultCrypto::open(&state_dir).map_err(std::io::Error::other)?);

        let engine = Arc::new(Self {
            db,
            ptys,
            jobs,
            screens,
            agy_auth,
            vault_crypto,
            state_dir,
            socket_path,
            home_dir,
            user_name,
            started_at: Instant::now(),
            monitor_heartbeat_ms: AtomicI64::new(now_ms()),
            monitor_at_rest: std::sync::atomic::AtomicBool::new(false),
            push_subs,
            presence: Mutex::new(HashMap::new()),
            last_provider_start: Mutex::new(HashMap::new()),
            restarted_logins: Mutex::new(HashSet::new()),
            pending_restarts: Mutex::new(HashMap::new()),
            pending_stage2_verify: Mutex::new(HashMap::new()),
            spawned_at_ms: Mutex::new(HashMap::new()),
            box_opened_seq: Mutex::new(HashMap::new()),
            pending_briefs: Mutex::new(HashMap::new()),
            self_weak: Mutex::new(Weak::new()),
        });
        *engine.self_weak.lock().unwrap_or_else(|e| e.into_inner()) = Arc::downgrade(&engine);
        engine.start_pty_monitor_thread();
        Ok(engine)
    }

    /// Reconcile persisted agent records after daemon startup / `SIGURG` FD handoff adoption:
    /// any agent still marked live in SQLite that has no live PTY is marked `Exited(-1)` and
    /// emits one explicit `AgentExited` event so a crash is never silent.
    pub fn reconcile_after_adopt(&self) {
        let Ok(all) = self.db.list_stored_agents(None) else { return };
        for mut ag in all {
            if ag.state.is_live() && self.ptys.get(&ag.manifest.tree_id, &ag.manifest.handle).is_none() {
                ag.state = AgentState::Exited { code: -1 };
                let _ = self.db.save_agent(&ag);
                let _ = self.emit(
                    &ag.manifest.tree_id,
                    Some(&ag.agent_id),
                    Some(&ag.manifest.handle),
                    EventKind::AgentExited,
                    format!("{} lost its terminal across daemon restart (reconciled)", ag.manifest.handle),
                    serde_json::json!({ "reconciled_on_startup": true }),
                    ag.last_message.clone(),
                );
            }
        }
    }

    /// Subscribe to real-time [`ServerPush`] events for a connected QUIC / Unix client.
    /// Bounded queue: slow clients that fall behind are dropped rather than growing daemon RSS.
    /// Where a terminal's output and its ending go to reach the clients: a channel, and the
    /// thread (named for `whose`) that passes them on to every client listening.
    fn pty_forwarder(&self, whose: &str) -> mpsc::Sender<PtyEvent> {
        let (pty_tx, pty_rx) = mpsc::channel::<PtyEvent>();
        let push_subs = self.push_subs.clone();
        std::thread::Builder::new()
            .name(format!("pty-fwd-{whose}"))
            .spawn(move || {
                while let Ok(ev) = pty_rx.recv() {
                    let push = match ev {
                        PtyEvent::Output { tree_id, handle, bytes, .. } => ServerPush::PtyOutput { tree_id, handle, bytes },
                        PtyEvent::Exited { tree_id, handle, code, .. } => ServerPush::PtyExited { tree_id, handle, code },
                    };
                    let mut subs = push_subs.lock().unwrap_or_else(|e| e.into_inner());
                    subs.retain(|tx| tx.try_send(push.clone()).is_ok());
                }
            })
            .ok();
        pty_tx
    }

    /// The terminals the build that ran before handed over (a daemon updated in place) are
    /// taken up: each with its screen as it was, and its output going to the clients as any
    /// terminal's does (taken up with nobody listening, an agent's terminal in the app was
    /// silent after an update until the agent was started again). How many were taken up.
    ///
    /// # Safety
    /// Each entry's `master_fd` must be a valid PTY master descriptor inherited from that build.
    pub unsafe fn adopt_handoff(&self, entries: &[olo_armada_pty::HandoffEntry]) -> usize {
        let pty_tx = self.pty_forwarder("adopted");
        unsafe { self.ptys.adopt_all(entries, Some(pty_tx)) }
    }

    pub fn subscribe_push(&self) -> mpsc::Receiver<ServerPush> {
        let (tx, rx) = mpsc::sync_channel(PUSH_QUEUE_CAP);
        self.push_subs.lock().unwrap_or_else(|e| e.into_inner()).push(tx);
        rx
    }

    fn broadcast(&self, push: ServerPush) {
        let mut subs = self.push_subs.lock().unwrap_or_else(|e| e.into_inner());
        subs.retain(|tx| tx.try_send(push.clone()).is_ok());
    }

    /// Saves what a look of the watch found of an agent (`look`) onto the agent as it is
    /// now, and gives that back. The watch owns what it reads off the terminal and the
    /// transcript: the state, usage, resources, last message and the conversation it is
    /// in. The rest is the requests' (a pause, a wait state, a note, the manifest). Saved
    /// whole, a look put back what a request had changed while it looked: one pause in
    /// four, acknowledged, came out "drained", the pause gone. The look's state is saved
    /// where the state is still the one it read (`read`, kept current here), or where the
    /// program has ended, unless it was stopped: a stop is an end of its own, and one made
    /// while a look saw its ^C end the program came out "Exited (130)", in red.
    fn save_look(&self, look: StoredAgent, read: &mut AgentState) -> StoredAgent {
        let ended = matches!(look.state, AgentState::Exited { .. } | AgentState::Done);
        let saved = self.db.update_agent(&look.manifest.tree_id, &look.manifest.handle, |now| {
            if now.state == *read || (ended && now.state != AgentState::Stopped) {
                now.state = look.state.clone();
            }
            now.usage = look.usage.clone();
            now.resources = look.resources.clone();
            now.last_message = look.last_message.clone();
            now.lineage.conversation_id = look.lineage.conversation_id.clone();
            now.lineage.cli_session_id = look.lineage.cli_session_id.clone();
            now.lineage.step_count = look.lineage.step_count;
            now.lineage.transcript_path = look.lineage.transcript_path.clone();
            now.lineage.resume_verified = look.lineage.resume_verified;
        });
        match saved {
            Ok(now) => {
                *read = now.state.clone();
                now
            }
            Err(_) => look,
        }
    }

    /// An agent whose state a request has changed, told to the desktops as it is made,
    /// and its view for the answer. (The watch tells only what it sees change, a look or
    /// more later: a desktop showed "working" after a pause and "paused" after the
    /// restore.) Kept out of `dispatch`, whose frame is already near clippy's limit.
    #[inline(never)]
    fn told(&self, ag: &StoredAgent) -> AgentView {
        let view = self.view_of(ag);
        self.broadcast(ServerPush::AgentUpdated(view.clone()));
        view
    }

    /// Remove a user from live presence when their QUIC/socket connection closes.
    pub fn disconnect_user(&self, handle: &str) {
        let mut p = self.presence.lock().unwrap_or_else(|e| e.into_inner());
        p.remove(handle);
        let list: Vec<PresenceEntry> = p.values().cloned().collect();
        drop(p);
        self.broadcast(ServerPush::PresenceUpdated(list));
    }

    /// Background watcher that samples live PTY screens & `/proc` stats when active,
    /// detects typed states, captures real `last_message` from transcripts, applies
    /// deterministic allow rules, re-injects pinned inbox items ONCE per compaction,
    /// drains held inbox messages once boxes clear, and triggers deferred idle restarts.
    fn start_pty_monitor_thread(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let _ = std::thread::Builder::new().name("armada-monitor".into()).spawn(move || {
            let mut last_reraise: HashMap<(String, String), Instant> = HashMap::new();
            let mut auto_approve_seen: HashMap<(String, String, String), Instant> = HashMap::new();
            let mut idle_since: HashMap<(String, String), Instant> = HashMap::new();
            let mut last_keep_going: HashMap<(String, String), Instant> = HashMap::new();
            let mut compaction_latched: HashSet<(String, String)> = HashSet::new();
            let mut stale_inbox_alerted: HashSet<String> = HashSet::new();
            let mut last_broadcast_sig: HashMap<(String, String), String> = HashMap::new();
            // Track agents whose screen turned Idle while the transcript's latest text was still
            // a mid-turn `tool_use` progress message, so once the `end_turn` final line flushes
            // we update `last_message` and emit an updated `AgentIdle` event even if screen stays Idle.
            let mut awaiting_final_turn: HashMap<(String, String), (Instant, Option<String>)> = HashMap::new();

            while let Some(eng) = weak.upgrade() {
                eng.monitor_heartbeat_ms.store(now_ms(), Ordering::Relaxed);
                eng.monitor_at_rest.store(false, Ordering::Relaxed);
                // (Read before the terminals are looked at: one that joins during the
                // look is not slept through after it.)
                let joined = eng.ptys.joined();
                let mut saw_alive = false;
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let sessions = eng.ptys.all();
                    for sess in sessions {
                        // (Before anything else is asked of it: a terminal that lives
                        // keeps the watch awake, whatever is known of its agent yet.)
                        saw_alive |= sess.is_alive();
                        let Ok(mut stored) = eng.db.get_agent(&sess.tree_id, &sess.handle) else { continue };
                        // (The state it had when read: what a request may change while this
                        // looks. See `save_look`.)
                        let mut read = stored.state.clone();
                        let key = (stored.manifest.tree_id.clone(), stored.manifest.handle.clone());
                        let (proc_snap, res_stats) = sess.sample_resources();
                        stored.resources = res_stats;

                        if !sess.is_alive() {
                            // (Taken out by a stop, before its ^C ended the program, or put in
                            // another's place by a restart: this end isn't the agent's to tell.
                            // The stop tells its own; told here too, 4 stops in 140 reached
                            // the lead as "exited with code 130".)
                            if !eng.ptys.get(&sess.tree_id, &sess.handle).is_some_and(|now| now.pty_id == sess.pty_id) {
                                continue;
                            }
                            let code = sess.exit_code().unwrap_or(-1);
                            if !matches!(stored.state, AgentState::Exited { .. } | AgentState::Stopped | AgentState::Done) {
                                let screen_tail = sess.active_bottom_text(24);
                                let tp = stored.lineage.transcript_path.as_deref().map(std::path::Path::new);
                                if let Some(msg) = extract_last_assistant_message(tp, &screen_tail) {
                                    stored.last_message = Some(msg);
                                }
                                stored.state = if stored.manifest.auto_close_on_done && code == 0 { AgentState::Done } else { AgentState::Exited { code } };
                                stored = eng.save_look(stored, &mut read);
                                // (Stopped while this looked: the stop has said so, to the
                                // desktops and the lead. Told again, an agent stopped "exited
                                // with code 130" in the lead's inbox.)
                                if !matches!(stored.state, AgentState::Exited { .. } | AgentState::Done) {
                                    continue;
                                }
                                let _ = eng.emit(
                                    &stored.manifest.tree_id,
                                    Some(&stored.agent_id),
                                    Some(&stored.manifest.handle),
                                    EventKind::AgentExited,
                                    format!("{} exited with code {code}", stored.manifest.handle),
                                    serde_json::json!({ "code": code }),
                                    stored.last_message.clone(),
                                );
                                let view = eng.view_of(&stored);
                                eng.broadcast(ServerPush::AgentUpdated(view));
                                // (A terminal is its shell: once that has ended there is
                                // nothing of it to start again, and its record goes with
                                // it. Every terminal ever opened stayed in its tree,
                                // "exited", with no way in the app to take it out.)
                                if stored.manifest.role.as_deref() == Some(olo_armada_proto::TERMINAL_ROLE) {
                                    let _ = eng.db.prune_agent(&stored.manifest.tree_id, &stored.manifest.handle);
                                    eng.ptys.remove(&stored.manifest.tree_id, &stored.manifest.handle);
                                }
                            }
                            continue;
                        }

                        // Discover real on-disk harness conversation ID for daemon-started sessions!
                        if stored.lineage.conversation_id.is_none()
                            && stored.manifest.cli != CliKind::Command
                            && let Some(spawn_ms) = eng.spawned_at_ms.lock().unwrap_or_else(|e| e.into_inner()).get(&key).copied()
                            && let Some(found) = discover_latest_conversation(stored.manifest.cli, &eng.home_dir, &stored.manifest.cwd, spawn_ms.saturating_sub(2000))
                        {
                            stored.lineage.conversation_id = Some(found.conversation_id.clone());
                            stored.lineage.cli_session_id = Some(found.conversation_id);
                            stored.lineage.step_count = found.step_count;
                            stored.lineage.transcript_path = found.transcript_path.map(|p| p.to_string_lossy().to_string());
                            stored = eng.save_look(stored, &mut read);
                        }

                        // Live screen classification directly from in-process GhosttyTerminal.
                        let bottom = sess.active_bottom_text(32);
                        stored.usage = parse_context_usage(&bottom, &stored.usage);
                        let prev_state = stored.state.clone();
                        let (mut next_state, compacted) = classify_screen(stored.manifest.cli, &bottom, &stored.state);

                        // Compaction re-delivery fires ONCE per compaction (latched until banner leaves screen)
                        // and NEVER types into a standing box!
                        if compacted {
                            if compaction_latched.insert(key.clone()) {
                                let _ = eng.emit(
                                    &stored.manifest.tree_id,
                                    Some(&stored.agent_id),
                                    Some(&stored.manifest.handle),
                                    EventKind::Compacted,
                                    format!("{} compacted context; re-delivering pinned inbox items", stored.manifest.handle),
                                    serde_json::json!({ "automatic": true }),
                                    None,
                                );
                                if !next_state.on_box()
                                    && let Ok(pinned) = eng.db.list_inbox(&stored.manifest.tree_id, &stored.manifest.handle, true)
                                {
                                    for item in pinned {
                                        let banner = format!("[Pinned ruling re-delivered after compaction]\n{}", item.body);
                                        let _ = sess.write_message_and_submit(&banner);
                                    }
                                }
                            }
                        } else {
                            compaction_latched.remove(&key);
                        }

                        // Deterministic per-agent allow rules: auto-answer known safe `--once` boxes in-process!
                        if let AgentState::WaitingApproval(ref box_) = next_state
                            && let Some(choice_idx) = matches_allow_rule(&stored.manifest.policy.auto_allow, box_)
                        {
                            let _ = sess.write_input(format!("{choice_idx}\r").into_bytes());
                            let _ = eng.emit(
                                &stored.manifest.tree_id,
                                Some(&stored.agent_id),
                                Some(&stored.manifest.handle),
                                EventKind::ApprovalResolved,
                                format!("{} auto-approved once by deterministic manifest rule", stored.manifest.handle),
                                serde_json::json!({ "approval_id": box_.approval_id, "choice": choice_idx, "by": "policy_rule" }),
                                None,
                            );
                            next_state = AgentState::Working;
                        }

                        // Rex-style Auto Approve: ONLY select a choice explicitly verified safe_once
                        // (never blind fallback to first choice, respects deny_commands, never mode-changing).
                        if stored.manifest.policy.auto_approve
                            && !stored.lineage.read_only_fork
                            && let AgentState::WaitingApproval(ref box_) = next_state
                        {
                            let cmd_text = box_.command.as_deref().unwrap_or(&box_.summary);
                            let denied = stored.manifest.policy.deny_commands.iter().any(|p| cmd_text.starts_with(p));
                            if !denied && let Some(choice) = box_.choices.iter().find(|c| c.safe_once && !c.changes_mode && !c.is_reject) {
                                let akey = (stored.manifest.tree_id.clone(), stored.manifest.handle.clone(), box_.approval_id.clone());
                                let first_seen = *auto_approve_seen.entry(akey.clone()).or_insert_with(Instant::now);
                                if first_seen.elapsed() >= Duration::from_millis(2500) {
                                    let _ = sess.write_input(format!("{}\r", choice.index).into_bytes());
                                    auto_approve_seen.remove(&akey);
                                    let _ = eng.emit(
                                        &stored.manifest.tree_id,
                                        Some(&stored.agent_id),
                                        Some(&stored.manifest.handle),
                                        EventKind::ApprovalResolved,
                                        format!("{} auto-approved choice {} (Auto Approve)", stored.manifest.handle, choice.index),
                                        serde_json::json!({ "approval_id": box_.approval_id, "choice": choice.index, "by": "auto_approve" }),
                                        None,
                                    );
                                    next_state = AgentState::Working;
                                }
                            }
                        }

                        // Deliver queued initial brief once a newly started agent renders its idle prompt.
                        if matches!(next_state, AgentState::Idle) && !next_state.on_box() {
                            let brief = eng.pending_briefs.lock().unwrap_or_else(|e| e.into_inner()).remove(&key);
                            if let Some(brief_text) = brief {
                                let _ = sess.write_message_and_submit(&brief_text);
                                next_state = AgentState::Working;
                            }
                        }

                        // Drain held undelivered inbox messages automatically once standing box clears!
                        if !next_state.on_box() && matches!(next_state, AgentState::Idle | AgentState::Working) {
                            if let Ok(held) = eng.db.list_undelivered_inbox(&stored.manifest.tree_id, &stored.manifest.handle) {
                                for item in held {
                                    let formatted = format_envelope_text(&item.body, &item.envelope);
                                    if sess.write_message_and_submit(&formatted).is_ok() {
                                        let _ = eng.db.mark_inbox_delivered(&item.id);
                                        stale_inbox_alerted.remove(&item.id);
                                        next_state = AgentState::Working;
                                    }
                                }
                            }
                        } else if next_state.on_box() {
                            // Alert once if any held inbox message has been waiting > 60 seconds on a standing box.
                            if let Ok(held) = eng.db.list_undelivered_inbox(&stored.manifest.tree_id, &stored.manifest.handle) {
                                let now = now_ms();
                                for item in held {
                                    if now.saturating_sub(item.created_at) >= 60_000 && stale_inbox_alerted.insert(item.id.clone()) {
                                        let _ = eng.emit(
                                            &stored.manifest.tree_id,
                                            Some(&stored.agent_id),
                                            Some(&stored.manifest.handle),
                                            EventKind::HeldMessageStale,
                                            format!("held message {} for {} waiting >60s on standing box", &item.id[..8.min(item.id.len())], stored.manifest.handle),
                                            serde_json::json!({ "msg_id": item.id, "age_secs": (now - item.created_at) / 1000 }),
                                            None,
                                        );
                                    }
                                }
                            }
                        }

                        // Rex-style Keep It Going: ONLY nudge when idle, quiet >= 20s, and wait_state == Working!
                        if stored.manifest.policy.keep_going
                            && !stored.lineage.read_only_fork
                            && matches!(next_state, AgentState::Idle)
                            && stored.wait_state == WaitState::Working
                            && !matches!(stored.state, AgentState::Draining { .. } | AgentState::Paused { .. })
                        {
                            let quiet_for = idle_since.entry(key.clone()).or_insert_with(Instant::now).elapsed();
                            let cooldown_ok = last_keep_going.get(&key).is_none_or(|t| t.elapsed() >= Duration::from_secs(45));
                            if quiet_for >= Duration::from_secs(20) && cooldown_ok {
                                let nudge = stored
                                    .manifest
                                    .policy
                                    .keep_going_message
                                    .as_deref()
                                    .filter(|s| !s.trim().is_empty())
                                    .unwrap_or("Please keep going — continue working through the remaining tasks.");
                                let _ = sess.write_message_and_submit(nudge);
                                last_keep_going.insert(key.clone(), Instant::now());
                                idle_since.remove(&key);
                                next_state = AgentState::Working;
                            }
                        } else {
                            idle_since.remove(&key);
                        }

                        // Standing box periodic re-raise (every 3 minutes) so approvals never go stale unseen.
                        if let AgentState::WaitingApproval(ref mut box_) = next_state {
                            let due = last_reraise.get(&key).is_some_and(|t| t.elapsed() >= Duration::from_secs(180));
                            if due {
                                box_.reraise_count += 1;
                                last_reraise.insert(key.clone(), Instant::now());
                                let _ = eng.emit(
                                    &stored.manifest.tree_id,
                                    Some(&stored.agent_id),
                                    Some(&stored.manifest.handle),
                                    EventKind::ApprovalReraised,
                                    format!("{} still waiting for approval: {}", stored.manifest.handle, box_.summary),
                                    serde_json::to_value(box_).unwrap_or_default(),
                                    None,
                                );
                            }
                        }

                        // On transition from Working -> Idle / Done, capture real last_message from transcript
                        // AND run Stage-2 verified resume progression check if pending!
                        let turn_finished = matches!(prev_state, AgentState::Working) && matches!(next_state, AgentState::Idle | AgentState::Done);
                        if turn_finished {
                            if let Some(ref cid) = stored.lineage.conversation_id {
                                let p = probe_conversation(stored.manifest.cli, &eng.home_dir, &stored.manifest.cwd, cid);
                                if p.found {
                                    stored.lineage.step_count = p.step_count;
                                    stored.lineage.transcript_path = p.transcript_path.map(|x| x.to_string_lossy().to_string());
                                }
                            }
                            let tp = stored.lineage.transcript_path.as_deref().map(std::path::Path::new);
                            if let Some(detail) = crate::harness::extract_last_assistant_message_detail(tp, &bottom) {
                                stored.last_message = Some(detail.text.clone());
                                if !detail.is_final_turn {
                                    awaiting_final_turn.insert(key.clone(), (Instant::now(), Some(detail.text)));
                                } else {
                                    awaiting_final_turn.remove(&key);
                                }
                            }

                            // Stage-2 verified resume check after first post-resume turn!
                            let s2 = eng.pending_stage2_verify.lock().unwrap_or_else(|e| e.into_inner()).remove(&key);
                            if let Some((expected_cid, before_steps)) = s2
                                && stored.manifest.cli != CliKind::Command
                            {
                                match verify_resume_stage2_progressed(stored.manifest.cli, &eng.home_dir, &stored.manifest.cwd, &expected_cid, before_steps, stored.lineage.conversation_id.as_deref())
                                {
                                    Ok(after) => {
                                        stored.lineage.step_count = after.step_count;
                                        stored.lineage.resume_verified = true;
                                    }
                                    Err(mismatch) => {
                                        stored.lineage.resume_verified = false;
                                        next_state = mismatch;
                                    }
                                }
                            }
                        }

                        // Preserve explicit Draining / Paused states until acked or stopped.
                        if matches!(stored.state, AgentState::Draining { .. } | AgentState::Paused { .. }) && matches!(next_state, AgentState::Working | AgentState::Idle) {
                            if matches!(next_state, AgentState::Idle) {
                                match &mut stored.state {
                                    AgentState::Draining { acked, .. } | AgentState::Paused { acked } => *acked = true,
                                    _ => {}
                                }
                            }
                        } else if next_state != stored.state {
                            let kind = match &next_state {
                                AgentState::WaitingApproval(_) => {
                                    last_reraise.insert(key.clone(), Instant::now());
                                    EventKind::ApprovalNeeded
                                }
                                AgentState::WaitingQuestion(_) | AgentState::QueuedQuestion(_) => EventKind::QuestionNeeded,
                                AgentState::Idle => EventKind::AgentIdle,
                                AgentState::Done => EventKind::AgentDone,
                                AgentState::ResumeMismatch { .. } => EventKind::ResumeMismatch,
                                _ => EventKind::StateChanged,
                            };
                            let summary = format!("{} -> {}", stored.manifest.handle, next_state.short_label());
                            let payload = serde_json::to_value(&next_state).unwrap_or_default();
                            stored.state = next_state.clone();
                            stored = eng.save_look(stored, &mut read);
                            if let Ok(ev) = eng.emit(&stored.manifest.tree_id, Some(&stored.agent_id), Some(&stored.manifest.handle), kind, summary.clone(), payload, stored.last_message.clone()) {
                                if next_state.on_box() || matches!(next_state, AgentState::AuthExpired { .. } | AgentState::ResumeMismatch { .. }) {
                                    eng.box_opened_seq.lock().unwrap_or_else(|e| e.into_inner()).insert(key.clone(), ev.seq);
                                } else {
                                    eng.box_opened_seq.lock().unwrap_or_else(|e| e.into_inner()).remove(&key);
                                }
                            }
                            if next_state.needs_attention() {
                                eng.notify_users(&stored.manifest.tree_id, Some(&stored.manifest.handle), &format!("{} needs attention", stored.manifest.handle), &summary, true);
                            }
                        } else if proc_snap.alive {
                            // If we transitioned to Idle earlier while the transcript still ended with a
                            // `tool_use` progress line, re-check for the flushed `end_turn` final text!
                            if matches!(stored.state, AgentState::Idle | AgentState::Done)
                                && let Some((since, prev_sent)) = awaiting_final_turn.get(&key).cloned()
                            {
                                if since.elapsed() >= Duration::from_secs(60) {
                                    awaiting_final_turn.remove(&key);
                                } else {
                                    let tp = stored.lineage.transcript_path.as_deref().map(std::path::Path::new);
                                    if let Some(detail) = crate::harness::extract_last_assistant_message_detail(tp, &bottom)
                                        && detail.is_final_turn
                                        && prev_sent.as_deref() != Some(detail.text.as_str())
                                    {
                                        stored.last_message = Some(detail.text.clone());
                                        awaiting_final_turn.remove(&key);
                                        stored = eng.save_look(stored, &mut read);
                                        let kind = if matches!(stored.state, AgentState::Done) { EventKind::AgentDone } else { EventKind::AgentIdle };
                                        let _ = eng.emit(
                                            &stored.manifest.tree_id,
                                            Some(&stored.agent_id),
                                            Some(&stored.manifest.handle),
                                            kind,
                                            format!("{} -> {} (final turn text)", stored.manifest.handle, stored.state.short_label()),
                                            serde_json::to_value(&stored.state).unwrap_or_default(),
                                            Some(detail.text),
                                        );
                                    }
                                }
                            } else if matches!(stored.state, AgentState::Working) {
                                awaiting_final_turn.remove(&key);
                            }
                            stored = eng.save_look(stored, &mut read);
                        }

                        // Trigger any deferred rolling restart now that this agent reached Idle safely!
                        if matches!(stored.state, AgentState::Idle) && !stored.state.on_box() {
                            let deferred = eng.pending_restarts.lock().unwrap_or_else(|e| e.into_inner()).remove(&key);
                            if let Some((reason, caller)) = deferred {
                                eng.spawn_rolling_restart(vec![key.clone()], reason, caller);
                            }
                        }

                        // Change-only broadcast so resting agents don't flood slow desktop subscribers.
                        let view = eng.view_of(&stored);
                        let sig = format!(
                            "{:?}|{:.1}|{:.1}|{}|{:?}|{:?}",
                            view.state.short_label(),
                            view.usage.context_pct,
                            view.resources.cpu_pct,
                            view.resources.proc_count,
                            view.wait_state,
                            view.last_message.as_deref().map(str::len)
                        );
                        if last_broadcast_sig.get(&key).map(String::as_str) != Some(sig.as_str()) {
                            last_broadcast_sig.insert(key, sig);
                            eng.broadcast(ServerPush::AgentUpdated(view));
                        }
                    }
                }));
                if saw_alive {
                    std::thread::sleep(Duration::from_millis(600));
                    continue;
                }
                // Nothing lives (what ended in this look has been seen to end): asleep
                // until a terminal joins, not woken every 600 ms for good to find none
                // ("idle costs nothing": a host with no agents). The engine isn't held
                // meanwhile; its going away wakes this too (`Drop`).
                let ptys = eng.ptys.clone();
                eng.monitor_at_rest.store(true, Ordering::Relaxed);
                drop(eng);
                ptys.wait_for_another(joined);
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn emit(
        &self,
        tree_id: &str,
        agent_id: Option<&str>,
        handle: Option<&str>,
        kind: EventKind,
        summary: String,
        payload: serde_json::Value,
        last_message: Option<String>,
    ) -> Result<ArmadaEvent, crate::db::DbError> {
        let ev = self.db.append_event(tree_id, agent_id, handle, kind, summary, payload, last_message)?;
        self.broadcast(ServerPush::Event(ev.clone()));
        Ok(ev)
    }

    /// Notify connected users immediately and queue notifications for offline users.
    fn notify_users(&self, tree_id: &str, handle: Option<&str>, title: &str, body: &str, urgent: bool) {
        let connected: std::collections::HashSet<String> = self.presence.lock().unwrap().keys().cloned().collect();
        let known = self.db.list_known_user_handles().unwrap_or_default();
        for user in known {
            if connected.contains(&user) {
                let n = olo_armada_proto::QueuedNotification {
                    id: 0,
                    ts: now_ms(),
                    tree_id: tree_id.to_owned(),
                    handle: handle.map(str::to_owned),
                    title: title.to_owned(),
                    body: body.to_owned(),
                    urgent,
                };
                self.broadcast(ServerPush::Notification(n));
            } else {
                let _ = self.db.queue_notification(&user, tree_id, handle, title, body, urgent);
            }
        }
    }

    fn view_of(&self, stored: &StoredAgent) -> AgentView {
        let live = self.ptys.get(&stored.manifest.tree_id, &stored.manifest.handle);
        // (Its terminal is there to read after it has ended; its process isn't.)
        let pty_id = live.as_ref().map(|s| s.pty_id.clone());
        let pid = live.as_ref().filter(|s| s.is_alive()).map(|s| s.pid);
        self.db.to_agent_view(stored, pty_id, pid)
    }

    /// Resolve the calling agent from `CallerContext` — checking kernel `SO_PEERCRED`
    /// PID ancestry FIRST (immune to unsetting env vars!), then live harness session ID,
    /// and only falling back to explicit hints for non-socket unit/remote callers.
    fn resolve_caller_agent(&self, caller: &CallerContext) -> Option<StoredAgent> {
        if let Some(peer_pid) = caller.peer_pid
            && let Some((tid, h)) = self.ptys.find_owner_for_pid(peer_pid)
            && let Ok(found) = self.db.get_agent(&tid, &h)
        {
            return Some(found);
        }
        if let Some(ref sid) = caller.harness_session_id
            && let Ok(Some(found)) = self.db.find_agent_by_session(sid)
        {
            return Some(found);
        }
        if let (Some(tid), Some(h)) = (&caller.tree_hint, &caller.agent_hint)
            && let Ok(found) = self.db.get_agent(tid, h)
        {
            return Some(found);
        }
        None
    }

    /// Enforce that a privileged action is called ONLY by the human operator or the tree's lead
    /// (never by a subagent — even one that unset its `OLO_ARMADA_*` environment variables!).
    fn require_lead_or_operator(&self, tree_id: Option<&str>, caller: &CallerContext, action: &str) -> Result<(), (String, String)> {
        let caller_agent = self.resolve_caller_agent(caller);
        let allowed = match (tree_id, caller_agent.as_ref()) {
            (_, None) => true,
            (Some(tid), Some(ag)) => self.is_tree_lead_or_operator(tid, Some(ag)),
            (None, Some(ag)) => self.is_tree_lead_or_operator(&ag.manifest.tree_id, Some(ag)),
        };
        if !allowed {
            let who = caller_agent.map(|a| a.manifest.handle).unwrap_or_else(|| "unknown".into());
            return Err(("forbidden".into(), format!("subagent `{who}` is not authorized to perform `{action}` (operator or tree lead only)")));
        }
        Ok(())
    }

    /// Refuse mutating tree/agent commands coming from a read-only fork unless the
    /// operator explicitly adopted the tree (`TreeAdopt { from_fork: true }`).
    fn check_fork_write_guard(&self, caller: &CallerContext, req: &Request) -> Result<(), (String, String)> {
        let is_mutating = !matches!(
            req,
            Request::Hello { .. }
                | Request::DaemonStatus
                | Request::WhoAmI { .. }
                | Request::FsList { .. }
                | Request::TreeList
                | Request::TreeGet { .. }
                | Request::TreeExport { .. }
                | Request::AgentList { .. }
                | Request::AgentRead { .. }
                | Request::InboxList { .. }
                | Request::VerbContext { .. }
                | Request::Watch { .. }
                | Request::JobList { .. }
                | Request::JobWait { .. }
                | Request::SlotList
                | Request::BoardGet { .. }
                | Request::PinList { .. }
                | Request::ProfileGet { .. }
                | Request::ProfileSave { .. }
                | Request::PresenceUpdate { .. }
                | Request::PresenceList
                | Request::NotificationsDrain { .. }
                | Request::PoolStatus
                | Request::ScreenList
                | Request::AgyAuthStatus
                | Request::AgyLoginPoll { .. }
                | Request::ProviderList
                | Request::VaultList { .. }
                | Request::VaultRead { .. }
                | Request::ScreenVaultList { .. }
                | Request::TreeAdopt { from_fork: true, .. }
        );
        if !is_mutating {
            return Ok(());
        }
        if let Some(agent) = self.resolve_caller_agent(caller)
            && agent.lineage.is_fork
            && agent.lineage.read_only_fork
        {
            return Err((
                "fork_read_only".into(),
                format!(
                    "caller `{}` is a read-only fork; mutating tree commands are refused unless explicitly handed over with `oa tree adopt {} --from-fork`",
                    agent.manifest.handle, agent.manifest.tree_id
                ),
            ));
        }
        Ok(())
    }

    /// Execute any RPC envelope and return its typed reply.
    pub fn handle(&self, env: RpcEnvelope) -> RpcReply {
        let id = env.id;
        if let Err((code, msg)) = self.check_fork_write_guard(&env.caller, &env.request) {
            return RpcReply::err(id, code, msg);
        }
        match self.dispatch(&env.caller, env.request) {
            Ok(data) => RpcReply::ok(id, data),
            Err((code, msg)) => RpcReply::err(id, code, msg),
        }
    }

    fn dispatch(&self, caller: &CallerContext, req: Request) -> Result<ResponseData, (String, String)> {
        let dbe = |e: crate::db::DbError| ("db_error".to_owned(), e.to_string());
        match req {
            Request::Hello { protocol_version, client_name: _, user } => {
                if protocol_version != PROTOCOL_VERSION {
                    return Err(("protocol_mismatch".into(), format!("expected protocol {PROTOCOL_VERSION}, got {protocol_version}")));
                }
                let profile = self.db.get_or_create_profile(&user).map_err(dbe)?;
                let entry = PresenceEntry {
                    handle: user.handle.clone(),
                    display_name: if user.display_name.is_empty() { user.handle.clone() } else { user.display_name.clone() },
                    focused_agent: None,
                    auth_level: user.auth_level.clone(),
                    connected_at: now_ms(),
                };
                self.presence.lock().unwrap().insert(user.handle.clone(), entry);
                let presence: Vec<PresenceEntry> = self.presence.lock().unwrap().values().cloned().collect();
                self.broadcast(ServerPush::PresenceUpdated(presence.clone()));
                let queued_notifications = self.db.drain_notifications(&user.handle).unwrap_or_default();
                let trees = self.db.list_trees().map_err(dbe)?;
                let status = self.daemon_status();
                Ok(ResponseData::Hello { status, profile, trees, presence, queued_notifications })
            }

            Request::DaemonStatus => Ok(ResponseData::DaemonStatus(self.daemon_status())),

            Request::DaemonHold { until_epoch_ms, reason } => {
                self.require_lead_or_operator(None, caller, "daemon_hold")?;
                self.db.set_meta("upgrade_hold_until", until_epoch_ms.map(|v| v.to_string()).as_deref()).map_err(dbe)?;
                self.db.set_meta("upgrade_hold_reason", reason.as_deref()).map_err(dbe)?;
                let _ = self.db.record_audit(caller.user.as_ref(), "daemon_hold", "daemon", serde_json::json!({ "until": until_epoch_ms, "reason": reason }));
                Ok(ResponseData::DaemonStatus(self.daemon_status()))
            }

            Request::WhoAmI { harness_session_id, pid, agent_hint } => {
                let ctx = CallerContext {
                    harness_session_id: harness_session_id.or_else(|| caller.harness_session_id.clone()),
                    pid: pid.or(caller.pid),
                    peer_pid: caller.peer_pid,
                    peer_uid: caller.peer_uid,
                    verified_from_socket: caller.verified_from_socket,
                    screen_token: caller.screen_token.clone(),
                    agent_hint: agent_hint.or_else(|| caller.agent_hint.clone()),
                    tree_hint: caller.tree_hint.clone(),
                    user: caller.user.clone(),
                };
                let found = self.resolve_caller_agent(&ctx);
                let (is_fork, read_only) = found.as_ref().map_or((false, false), |a| (a.lineage.is_fork, a.lineage.read_only_fork));
                Ok(ResponseData::WhoAmI { agent: found.as_ref().map(|a| self.view_of(a)), is_fork, read_only })
            }

            // --- Trees ---
            Request::FsList { path, show_hidden, with_files } => {
                if let Some(agent) = self.resolve_caller_agent(caller) {
                    return Err(("forbidden".into(), format!("agent `{}` may not list the host's folders", agent.manifest.handle)));
                }
                Ok(ResponseData::DirListing(list_dir(&self.home_dir, path.as_deref(), show_hidden, with_files).map_err(|e| ("fs_error".to_owned(), e))?))
            }

            Request::TreeList => Ok(ResponseData::Trees(self.db.list_trees().map_err(dbe)?)),

            Request::TreeCreate { mut manifest } => {
                // Expand kind templates onto declared agents.
                let templates = manifest.templates.clone();
                for agent in &mut manifest.agents {
                    agent.tree_id = manifest.tree_id.clone();
                    if let Some(ref kind_name) = agent.kind
                        && let Some(tpl) = templates.iter().find(|t| &t.name == kind_name)
                    {
                        agent.apply_template(tpl);
                    }
                }
                self.db.upsert_tree(&manifest).map_err(dbe)?;
                for agent in &manifest.agents {
                    self.db.upsert_agent(agent).map_err(dbe)?;
                }
                let _ = self.db.record_audit(caller.user.as_ref(), "tree_create", &manifest.tree_id, serde_json::json!({ "agents": manifest.agents.len() }));
                Ok(ResponseData::TreeManifest(self.db.get_tree(&manifest.tree_id).map_err(dbe)?))
            }

            Request::TreeGet { tree_id } | Request::TreeExport { tree_id } => Ok(ResponseData::TreeManifest(self.db.get_tree(&tree_id).map_err(dbe)?)),

            Request::TreeUp { tree_id, tag, stagger_ms } => {
                let tree = self.db.get_tree(&tree_id).map_err(dbe)?;
                let agents = self.db.list_stored_agents(Some(&tree_id)).map_err(dbe)?;
                let mut views = Vec::new();
                for stored in agents {
                    if let Some(ref t) = tag
                        && !stored.manifest.tags.iter().any(|x| x == t)
                    {
                        continue;
                    }
                    // Conservative liveness: leave healthy running OR Unknown agents untouched!
                    if stored.state.is_live() {
                        views.push(self.view_of(&stored));
                        continue;
                    }
                    // Apply per-provider start stagger cleanly.
                    let provider = stored.manifest.cli.provider_name().to_owned();
                    let stagger = stagger_ms.or_else(|| tree.provider_stagger_ms.get(&provider).copied()).unwrap_or(tree.default_stagger_ms);
                    if stagger > 0 {
                        let wait_for = {
                            let last = self.last_provider_start.lock().unwrap();
                            last.get(&provider).and_then(|t| Duration::from_millis(stagger).checked_sub(t.elapsed()))
                        };
                        if let Some(d) = wait_for {
                            std::thread::sleep(d);
                        }
                    }
                    let view = self.start_agent_internal(&tree_id, &stored.manifest.handle, caller)?;
                    self.last_provider_start.lock().unwrap().insert(provider, Instant::now());
                    views.push(view);
                }
                Ok(ResponseData::Agents(views))
            }

            Request::TreeAdopt { tree_id, new_owner_handle, from_fork } => {
                let mut tree = self.db.get_tree(&tree_id).map_err(dbe)?;
                tree.owner_role_handle = Some(new_owner_handle.clone());
                self.db.upsert_tree(&tree).map_err(dbe)?;
                if from_fork && let Ok(mut ag) = self.db.get_agent(&tree_id, &new_owner_handle) {
                    ag.lineage.read_only_fork = false;
                    self.db.save_agent(&ag).map_err(dbe)?;
                }
                let _ = self.db.record_audit(caller.user.as_ref(), "tree_adopt", &tree_id, serde_json::json!({ "owner": new_owner_handle, "from_fork": from_fork }));
                let _ = self.emit(
                    &tree_id,
                    None,
                    Some(&new_owner_handle),
                    EventKind::DaemonNotice,
                    format!("tree `{tree_id}` adopted by `{new_owner_handle}`"),
                    serde_json::json!({ "from_fork": from_fork }),
                    None,
                );
                Ok(ResponseData::TreeManifest(tree))
            }

            Request::TreeDrain { selector, pause_only, timeout_secs, message } => {
                self.require_lead_or_operator(Some(&selector.tree_id), caller, "tree_drain")?;
                let targets = self.select_agents(&selector)?;
                let now = now_ms();
                let mut views = Vec::new();
                let default_msg = if pause_only {
                    "[Olo Agent Armada] Tree pause requested. Reach a safe point and run `oa ack-drain`."
                } else {
                    "[Olo Agent Armada] Tree drain requested. Reach a safe point, commit/save state, and run `oa ack-drain`."
                };
                let body = message.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or(default_msg);
                let env = self.verified_envelope(
                    caller,
                    &MessageEnvelope::Human {
                        user: caller.user.clone().unwrap_or_else(|| olo_armada_proto::UserIdentity {
                            handle: "operator".into(),
                            email: String::new(),
                            display_name: "Operator".into(),
                            auth_level: olo_armada_proto::AuthLevel::LocalPeer { uid: caller.peer_uid.unwrap_or(0) },
                        }),
                    },
                );
                for mut ag in targets {
                    if !ag.state.is_live() {
                        views.push(self.view_of(&ag));
                        continue;
                    }
                    // Route pause/drain notice through the single box-gated delivery path (NEVER type into a box!).
                    let _ = self.deliver_message(&ag, body, &env, false);
                    ag.state = if pause_only { AgentState::Paused { acked: false } } else { AgentState::Draining { requested_at: now, acked: false } };
                    self.db.save_agent(&ag).map_err(dbe)?;
                    let _ = self.emit(
                        &ag.manifest.tree_id,
                        Some(&ag.agent_id),
                        Some(&ag.manifest.handle),
                        EventKind::DrainRequested,
                        format!("{} requested to reach safe point", ag.manifest.handle),
                        serde_json::json!({ "pause_only": pause_only, "timeout_secs": timeout_secs }),
                        None,
                    );
                    views.push(self.told(&ag));
                }
                Ok(ResponseData::Agents(views))
            }

            Request::TreeRestore { selector, swap_account, stagger_ms, message } => {
                self.require_lead_or_operator(Some(&selector.tree_id), caller, "tree_restore")?;
                let targets = self.select_agents(&selector)?;
                let mut views = Vec::new();
                let resume_body = message.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or("Resume work.");
                let env = self.verified_envelope(
                    caller,
                    &MessageEnvelope::Human {
                        user: caller.user.clone().unwrap_or_else(|| olo_armada_proto::UserIdentity {
                            handle: "operator".into(),
                            email: String::new(),
                            display_name: "Operator".into(),
                            auth_level: olo_armada_proto::AuthLevel::LocalPeer { uid: caller.peer_uid.unwrap_or(0) },
                        }),
                    },
                );
                for mut ag in targets {
                    let mut swapped = false;
                    if let Some(ref acct) = ag.manifest.provider_account
                        && let Some(new_acct) = swap_account.get(acct)
                    {
                        ag.manifest.provider_account = Some(new_acct.clone());
                        swapped = true;
                        self.db.save_agent(&ag).map_err(dbe)?;
                    }
                    if let Some(ms) = stagger_ms
                        && ms > 0
                    {
                        std::thread::sleep(Duration::from_millis(ms.min(5000)));
                    }
                    // If a paused/draining agent is still alive and didn't swap account, resume it via message — NEVER kill it!
                    if !swapped && matches!(ag.state, AgentState::Paused { .. } | AgentState::Draining { .. }) && self.ptys.get(&ag.manifest.tree_id, &ag.manifest.handle).is_some_and(|s| s.is_alive())
                    {
                        ag.state = AgentState::Working;
                        self.db.save_agent(&ag).map_err(dbe)?;
                        let _ = self.deliver_message(&ag, resume_body, &env, false);
                        views.push(self.told(&ag));
                    } else if ag.state.is_live() && !swapped {
                        views.push(self.view_of(&ag));
                    } else {
                        if let Some(sess) = self.ptys.remove(&ag.manifest.tree_id, &ag.manifest.handle) {
                            sess.terminate(Duration::from_secs(10));
                        }
                        views.push(self.start_agent_internal(&ag.manifest.tree_id, &ag.manifest.handle, caller)?);
                    }
                }
                Ok(ResponseData::Agents(views))
            }

            // --- Agents ---
            Request::AgentList { tree_id, tag } => {
                let list = self.db.list_stored_agents(tree_id.as_deref()).map_err(dbe)?;
                let views: Vec<AgentView> = list.into_iter().filter(|a| tag.as_ref().is_none_or(|t| a.manifest.tags.iter().any(|x| x == t))).map(|a| self.view_of(&a)).collect();
                Ok(ResponseData::Agents(views))
            }

            Request::AgentUpsert { mut manifest, start_now } => {
                if let Ok(tree) = self.db.get_tree(&manifest.tree_id)
                    && let Some(ref kind_name) = manifest.kind
                    && let Some(tpl) = tree.templates.iter().find(|t| &t.name == kind_name)
                {
                    manifest.apply_template(tpl);
                }
                // An agent added to a tree nobody declared makes the tree: a lead launched
                // on a new host is its first, and what a tree has (its board, jobs and vault,
                // its place in every client's list) is found through the tree's own record.
                if matches!(self.db.get_tree(&manifest.tree_id), Err(crate::db::DbError::NotFound(_))) {
                    let is_lead = manifest.parent_handle.is_none() && manifest.role.as_deref() == Some("lead");
                    let mut tree: olo_armada_proto::TreeManifest = serde_json::from_value(serde_json::json!({ "tree_id": manifest.tree_id, "name": manifest.tree_id, "root_cwd": manifest.cwd }))
                        .map_err(|e| ("internal".to_owned(), e.to_string()))?;
                    tree.owner_role_handle = is_lead.then(|| manifest.handle.clone());
                    self.db.upsert_tree(&tree).map_err(dbe)?;
                }
                let stored = self.db.upsert_agent(&manifest).map_err(dbe)?;
                if start_now {
                    return Ok(ResponseData::Agent(self.start_agent_internal(&manifest.tree_id, &manifest.handle, caller)?));
                }
                Ok(ResponseData::Agent(self.view_of(&stored)))
            }

            Request::AgentStart { tree_id, handle } => Ok(ResponseData::Agent(self.start_agent_internal(&tree_id, &handle, caller)?)),

            Request::AgentStop { tree_id, handle, tree_subtree } => {
                // Subagents may only stop themselves; operator or tree lead may stop any agent/subtree.
                let caller_ag = self.resolve_caller_agent(caller);
                let self_stop = caller_ag.as_ref().is_some_and(|a| a.manifest.tree_id == tree_id && a.manifest.handle == handle && !tree_subtree);
                if !self_stop {
                    self.require_lead_or_operator(Some(&tree_id), caller, "agent_stop")?;
                }
                // Safe stop: NEVER prunes records automatically!
                let mut handles = vec![handle.clone()];
                if tree_subtree {
                    let all = self.db.list_stored_agents(Some(&tree_id)).map_err(dbe)?;
                    let mut changed = true;
                    while changed {
                        changed = false;
                        for a in &all {
                            if a.manifest.parent_handle.as_ref().is_some_and(|p| handles.contains(p)) && !handles.contains(&a.manifest.handle) {
                                handles.push(a.manifest.handle.clone());
                                changed = true;
                            }
                        }
                    }
                }
                let mut views = Vec::new();
                for h in handles {
                    if let Some(sess) = self.ptys.remove(&tree_id, &h) {
                        // Polite quit first, then up to 10s grace so transcripts flush cleanly before SIGKILL.
                        let _ = sess.write_input(vec![0x03]);
                        std::thread::sleep(Duration::from_millis(120));
                        sess.terminate(Duration::from_secs(10));
                    }
                    if let Ok(mut ag) = self.db.get_agent(&tree_id, &h) {
                        ag.state = AgentState::Stopped;
                        self.db.save_agent(&ag).map_err(dbe)?;
                        // (A terminal stopped is a terminal closed: see the monitor.)
                        if ag.manifest.role.as_deref() == Some(olo_armada_proto::TERMINAL_ROLE) {
                            self.db.prune_agent(&tree_id, &h).map_err(dbe)?;
                        }
                        // (Told as it is made, a terminal's and an agent's alike: its terminal
                        // is gone, so the watch never looks at it again, and an agent stopped
                        // by `oa` or its lead was "working" in every window until its tree
                        // was shown again.)
                        views.push(self.told(&ag));
                    }
                }
                let _ = self.db.record_audit(caller.user.as_ref(), "agent_stop", &format!("{tree_id}/{handle}"), serde_json::json!({ "subtree": tree_subtree }));
                Ok(ResponseData::Agents(views))
            }

            Request::AgentPrune { tree_id, handle } => {
                self.require_lead_or_operator(Some(&tree_id), caller, "agent_prune")?;
                if self.ptys.get(&tree_id, &handle).is_some_and(|s| s.is_alive()) {
                    return Err(("still_running".into(), format!("stop `{handle}` before pruning")));
                }
                self.db.prune_agent(&tree_id, &handle).map_err(dbe)?;
                Ok(ResponseData::Ok)
            }

            Request::AgentFork { tree_id, handle, new_handle } => {
                let orig = self.db.get_agent(&tree_id, &handle).map_err(dbe)?;
                let fork_handle = new_handle.unwrap_or_else(|| format!("{handle}-fork-{}", &new_id()[..4]));
                let mut fork_manifest = orig.manifest.clone();
                fork_manifest.handle = fork_handle.clone();
                fork_manifest.parent_handle = Some(handle.clone());
                let mut fork_agent = self.db.upsert_agent(&fork_manifest).map_err(dbe)?;
                // Inherit parent's real conversation ID so the fork can actually start/inspect instead of failing on a fabricated UUID.
                fork_agent.lineage = SessionLineage {
                    conversation_id: orig.lineage.conversation_id.clone(),
                    transcript_path: orig.lineage.transcript_path.clone(),
                    step_count: orig.lineage.step_count,
                    fork_of_session_id: orig.lineage.conversation_id.clone().or(Some(orig.agent_id.clone())),
                    is_fork: true,
                    read_only_fork: true, // Enforced read-only by default!
                    ..Default::default()
                };
                self.db.save_agent(&fork_agent).map_err(dbe)?;
                let _ = self.emit(
                    &tree_id,
                    Some(&fork_agent.agent_id),
                    Some(&fork_handle),
                    EventKind::ForkDetected,
                    format!("fork `{fork_handle}` created from `{handle}` (read-only by default)"),
                    serde_json::json!({ "original": handle, "fork": fork_handle, "read_only": true }),
                    None,
                );
                Ok(ResponseData::Agent(self.view_of(&fork_agent)))
            }

            Request::AgentRead { tree_id, handle, lines, raw } => {
                let tree = self.db.get_tree(&tree_id).ok();
                let should_redact = !raw && tree.is_none_or(|t| t.redaction_enabled);
                let text = if let Some(sess) = self.ptys.get(&tree_id, &handle) {
                    sess.plain_text(if lines == 0 { 120 } else { lines })
                } else {
                    let ag = self.db.get_agent(&tree_id, &handle).map_err(dbe)?;
                    ag.last_message.unwrap_or_else(|| format!("[{handle} is {} — no live PTY]", ag.state.short_label()))
                };
                let text = if should_redact { redact_text(&text, true) } else { text };
                Ok(ResponseData::ReadOutput { handle, text, redacted: should_redact })
            }

            Request::AgentAckDrain { tree_id, handle } => {
                let mut ag = self.db.get_agent(&tree_id, &handle).map_err(dbe)?;
                match &mut ag.state {
                    AgentState::Draining { acked, .. } | AgentState::Paused { acked } => *acked = true,
                    _ => ag.state = AgentState::Draining { requested_at: now_ms(), acked: true },
                }
                self.db.save_agent(&ag).map_err(dbe)?;
                let _ = self.emit(&tree_id, Some(&ag.agent_id), Some(&handle), EventKind::DrainAcked, format!("{handle} acknowledged safe point"), serde_json::Value::Null, None);
                Ok(ResponseData::Agent(self.told(&ag)))
            }

            Request::AgentSetWaitState { tree_id, handle, wait_state } => {
                let mut ag = self.db.get_agent(&tree_id, &handle).map_err(dbe)?;
                ag.wait_state = wait_state;
                self.db.save_agent(&ag).map_err(dbe)?;
                let view = self.view_of(&ag);
                self.broadcast(ServerPush::AgentUpdated(view.clone()));
                Ok(ResponseData::Agent(view))
            }

            Request::AgentSetStatusNote { tree_id, handle, note } => {
                let mut ag = self.db.get_agent(&tree_id, &handle).map_err(dbe)?;
                ag.status_note = note;
                self.db.save_agent(&ag).map_err(dbe)?;
                let view = self.view_of(&ag);
                self.broadcast(ServerPush::AgentUpdated(view.clone()));
                Ok(ResponseData::Agent(view))
            }

            Request::AgentSetAssist { tree_id, handle, auto_approve, keep_going, full_permissions, allow_sudo, keep_going_message } => {
                self.require_lead_or_operator(Some(&tree_id), caller, "agent_set_assist")?;
                let mut ag = self.db.get_agent(&tree_id, &handle).map_err(dbe)?;
                let mut needs_restart = false;
                if let Some(v) = auto_approve {
                    ag.manifest.policy.auto_approve = v;
                }
                if let Some(v) = keep_going {
                    ag.manifest.policy.keep_going = v;
                }
                if let Some(v) = full_permissions
                    && ag.manifest.policy.full_permissions != v
                {
                    ag.manifest.policy.full_permissions = v;
                    needs_restart = true;
                }
                if let Some(v) = allow_sudo
                    && ag.manifest.policy.allow_sudo != v
                {
                    ag.manifest.policy.allow_sudo = v;
                    needs_restart = true;
                }
                if let Some(msg) = keep_going_message {
                    ag.manifest.policy.keep_going_message = (!msg.trim().is_empty()).then_some(msg);
                }
                self.db.save_agent(&ag).map_err(dbe)?;
                let _ = self.db.record_audit(
                    caller.user.as_ref(),
                    "agent_set_assist",
                    &format!("{tree_id}/{handle}"),
                    serde_json::json!({
                        "auto_approve": ag.manifest.policy.auto_approve,
                        "keep_going": ag.manifest.policy.keep_going,
                        "full_permissions": ag.manifest.policy.full_permissions,
                        "allow_sudo": ag.manifest.policy.allow_sudo,
                        "auto_restart": needs_restart,
                    }),
                );
                if needs_restart && self.ptys.get(&tree_id, &handle).is_some_and(|s| s.is_alive()) {
                    self.schedule_safe_rolling_restart(vec![(tree_id.clone(), handle.clone())], "permissions updated", caller.clone());
                }
                let view = self.view_of(&ag);
                self.broadcast(ServerPush::AgentUpdated(view.clone()));
                Ok(ResponseData::Agent(view))
            }

            Request::SessionImport { tree_id, handle, cli, source_home, conversation_id, source_cwd, target_cwd } => {
                let target_cwd = target_cwd.unwrap_or_else(|| source_cwd.clone());
                let lin = import_session(cli, &PathBuf::from(source_home), &self.home_dir, &conversation_id, &source_cwd, &target_cwd).map_err(|e| ("import_failed".into(), e))?;
                let mut ag = match self.db.get_agent(&tree_id, &handle) {
                    Ok(a) => a,
                    Err(_) => self.db.upsert_agent(&AgentManifest::minimal(&tree_id, &handle, cli, &target_cwd)).map_err(dbe)?,
                };
                ag.manifest.conversation_id = Some(conversation_id);
                ag.manifest.cwd = target_cwd;
                ag.lineage = lin;
                self.db.save_agent(&ag).map_err(dbe)?;
                Ok(ResponseData::Agent(self.view_of(&ag)))
            }

            // --- Messaging, Inbox & Approvals ---
            Request::Send { selector, text, envelope, pin } => {
                // Server always stamps the verified envelope so an agent can NEVER spoof Human words!
                let verified_env = self.verified_envelope(caller, &envelope);
                let targets = self.select_agents(&selector)?;
                let mut receipts = Vec::with_capacity(targets.len());
                let preview = text.lines().next().unwrap_or("").chars().take(160).collect::<String>();
                for ag in targets {
                    let receipt = self.deliver_message(&ag, &text, &verified_env, pin)?;
                    // (Said in the tree's events, as a `tell` is: who watches the tree sees
                    // what passes between its agents, whichever way it was sent.)
                    let kind = if matches!(verified_env, MessageEnvelope::Relayed { .. }) { EventKind::RelayedMessage } else { EventKind::PeerMessage };
                    let _ = self.emit(
                        &ag.manifest.tree_id,
                        Some(&ag.agent_id),
                        Some(&ag.manifest.handle),
                        kind,
                        format!("message to {}: {preview}", ag.manifest.handle),
                        serde_json::json!({ "envelope": verified_env, "msg_id": receipt.msg_id }),
                        None,
                    );
                    receipts.push(receipt);
                }
                Ok(ResponseData::Receipts(receipts))
            }

            Request::Tell { target_tree, target_handle, target_session_id, text, envelope } => {
                let verified_env = self.verified_envelope(caller, &envelope);
                // Durable-identity routing: if a specific reply_to_session_id was requested,
                // follow that exact session even if the pane changed to a fork!
                let ag = if let Some(ref sid) = target_session_id
                    && let Ok(Some(by_sess)) = self.db.find_agent_by_session(sid)
                {
                    by_sess
                } else {
                    self.db.get_agent(&target_tree, &target_handle).map_err(dbe)?
                };
                let mut receipt = self.deliver_message(&ag, &text, &verified_env, false)?;
                if ag.manifest.handle != target_handle || ag.lineage.headless {
                    receipt.status = DeliveryStatus::TargetMoved { new_location: format!("{}/{}{}", ag.manifest.tree_id, ag.manifest.handle, if ag.lineage.headless { " (headless)" } else { "" }) };
                }
                let kind = match &verified_env {
                    MessageEnvelope::Relayed { .. } => EventKind::RelayedMessage,
                    _ => EventKind::PeerMessage,
                };
                let preview = if text.chars().count() > 512 { format!("{}…", text.chars().take(511).collect::<String>()) } else { text.clone() };
                let _ = self.emit(
                    &ag.manifest.tree_id,
                    Some(&ag.agent_id),
                    Some(&ag.manifest.handle),
                    kind,
                    format!("message delivered to {}: {}", ag.manifest.handle, preview.lines().next().unwrap_or("")),
                    serde_json::json!({ "envelope": verified_env, "msg_id": receipt.msg_id, "text": preview }),
                    Some(preview),
                );
                Ok(ResponseData::Receipts(vec![receipt]))
            }

            Request::InboxList { tree_id, handle, pinned_only } => Ok(ResponseData::Inbox(self.db.list_inbox(&tree_id, &handle, pinned_only).map_err(dbe)?)),

            Request::InboxUnpin { tree_id, handle, item_id } => {
                self.db.unpin_inbox(&tree_id, &handle, &item_id).map_err(dbe)?;
                Ok(ResponseData::Ok)
            }

            Request::Approve { tree_id, handle, approval_id, choice_index, allow_mode_change, reason } => {
                self.require_lead_or_operator(Some(&tree_id), caller, "approve")?;
                let mut ag = self.db.get_agent(&tree_id, &handle).map_err(dbe)?;
                let AgentState::WaitingApproval(ref box_) = ag.state else {
                    return Err(("no_approval_pending".into(), format!("`{handle}` is not standing on an approval box")));
                };
                if box_.approval_id != approval_id {
                    return Err(("stale_approval_id".into(), format!("approval_id `{approval_id}` is stale; current box is `{}`", box_.approval_id)));
                }
                let choice = box_.choices.iter().find(|c| c.index == choice_index).ok_or_else(|| ("invalid_choice".to_owned(), format!("choice index {choice_index} not in approval box")))?;
                if choice.changes_mode && !allow_mode_change {
                    return Err(("mode_change_requires_flag".into(), format!("choice `{}` changes permission mode; pass `--allow-mode-change` explicitly", choice.label)));
                }
                if let Some(sess) = self.ptys.get(&tree_id, &handle) {
                    let _ = sess.write_input(format!("{choice_index}\r").into_bytes());
                    if choice.is_reject
                        && let Some(ref why) = reason
                    {
                        std::thread::sleep(Duration::from_millis(80));
                        let _ = sess.write_input(format!("{why}\r").into_bytes());
                    }
                }
                let choice_label = choice.label.clone();
                ag.state = AgentState::Working;
                self.db.save_agent(&ag).map_err(dbe)?;
                let _ = self.db.record_audit(
                    caller.user.as_ref(),
                    "approve",
                    &format!("{tree_id}/{handle}"),
                    serde_json::json!({
                        "approval_id": approval_id,
                        "choice_index": choice_index,
                        "choice_label": choice_label,
                        "allow_mode_change": allow_mode_change,
                        "auth_verified": caller.user.as_ref().is_some_and(|u| u.auth_level.is_verified()),
                    }),
                );
                let _ = self.emit(
                    &tree_id,
                    Some(&ag.agent_id),
                    Some(&handle),
                    EventKind::ApprovalResolved,
                    format!("{handle} approval answered: {choice_label}"),
                    serde_json::json!({ "approval_id": approval_id, "choice": choice_index }),
                    None,
                );
                Ok(ResponseData::Agent(self.view_of(&ag)))
            }

            Request::AnswerQuestion { tree_id, handle, question_id, answer } => {
                self.require_lead_or_operator(Some(&tree_id), caller, "answer_question")?;
                let mut ag = self.db.get_agent(&tree_id, &handle).map_err(dbe)?;
                let is_queued = match &ag.state {
                    AgentState::WaitingQuestion(q) if q.question_id == question_id => false,
                    AgentState::QueuedQuestion(q) if q.question_id == question_id => true,
                    _ => {
                        return Err(("stale_question_id".into(), format!("question `{question_id}` is no longer active on `{handle}`")));
                    }
                };
                if let Some(sess) = self.ptys.get(&tree_id, &handle) {
                    if is_queued {
                        // Open Codex's queued question overlay first via Shift+Left before typing the answer!
                        let _ = sess.write_input(b"\x1b[1;2D".to_vec());
                        std::thread::sleep(Duration::from_millis(200));
                    }
                    let _ = sess.write_message_and_submit(&answer);
                }
                ag.state = AgentState::Working;
                self.db.save_agent(&ag).map_err(dbe)?;
                Ok(ResponseData::Agent(self.view_of(&ag)))
            }

            Request::SlowMenuAction { tree_id, handle, keep_waiting } => {
                self.require_lead_or_operator(Some(&tree_id), caller, "slow_menu")?;
                let mut ag = self.db.get_agent(&tree_id, &handle).map_err(dbe)?;
                let AgentState::SlowResponseMenu { ref options, .. } = ag.state else {
                    return Err(("no_slow_menu".into(), format!("`{handle}` is not on a slow-response menu")));
                };
                // Choose option strictly by its on-screen label — NEVER guess digit 1 vs 2!
                let choice_idx = find_slow_menu_choice(options, keep_waiting).map_err(|e| ("ambiguous_slow_menu".into(), e))?;
                if let Some(sess) = self.ptys.get(&tree_id, &handle) {
                    let _ = sess.write_input(format!("{choice_idx}\r").into_bytes());
                }
                ag.state = AgentState::Working;
                self.db.save_agent(&ag).map_err(dbe)?;
                let _ = self.db.record_audit(caller.user.as_ref(), "slow_menu", &format!("{tree_id}/{handle}"), serde_json::json!({ "keep_waiting": keep_waiting, "choice_index": choice_idx }));
                Ok(ResponseData::Agent(self.view_of(&ag)))
            }

            Request::SendKey { tree_id, handle, key } => {
                self.require_lead_or_operator(Some(&tree_id), caller, "send_key")?;
                let bytes = named_key_bytes(&key).map_err(|e| ("invalid_key".into(), e))?;
                let sess = self.ptys.get(&tree_id, &handle).ok_or_else(|| ("no_live_pty".to_owned(), format!("agent `{tree_id}/{handle}` has no live PTY")))?;
                sess.write_input(bytes).map_err(|e| ("pty_write_err".into(), e.to_string()))?;
                let _ = self.db.record_audit(caller.user.as_ref(), "send_key", &format!("{tree_id}/{handle}"), serde_json::json!({ "key": key }));
                Ok(ResponseData::Ok)
            }

            // --- Honest Unified Verbs ---
            Request::VerbCompact { tree_id, handle } => {
                let ag = self.db.get_agent(&tree_id, &handle).map_err(dbe)?;
                let Some(cmd) = compact_command(ag.manifest.cli) else {
                    return Ok(ResponseData::Verb(VerbResult {
                        supported: false,
                        applied: false,
                        message: format!("compact is not supported by `{}`", ag.manifest.cli.as_str()),
                        effective_effort: ag.manifest.effort,
                        context_before: Some(ag.usage.clone()),
                        context_after: None,
                    }));
                };
                if ag.state.on_box() || matches!(ag.state, AgentState::Working) {
                    return Err(("busy_or_on_box".into(), format!("cannot compact `{handle}` while state is `{}`", ag.state.short_label())));
                }
                if let Some(sess) = self.ptys.get(&tree_id, &handle) {
                    let _ = sess.write_input(cmd.as_bytes().to_vec());
                }
                Ok(ResponseData::Verb(VerbResult {
                    supported: true,
                    applied: true,
                    message: format!("sent compact to `{handle}`"),
                    effective_effort: ag.manifest.effort,
                    context_before: Some(ag.usage.clone()),
                    context_after: Some(ag.usage),
                }))
            }

            Request::VerbSetEffort { tree_id, handle, effort } => {
                let mut ag = self.db.get_agent(&tree_id, &handle).map_err(dbe)?;
                let allows_mid_turn = ag.manifest.cli == CliKind::Claude;
                if ag.state.on_box() || (matches!(ag.state, AgentState::Working) && !allows_mid_turn) {
                    return Err(("busy_or_on_box".into(), format!("cannot change effort on `{handle}` while state is `{}`", ag.state.short_label())));
                }
                let Some(cmd) = set_effort_command(ag.manifest.cli, effort) else {
                    return Ok(ResponseData::Verb(VerbResult {
                        supported: false,
                        applied: false,
                        message: format!("live set-effort is not supported by `{}` (update manifest & restart instead)", ag.manifest.cli.as_str()),
                        effective_effort: ag.manifest.effort,
                        context_before: None,
                        context_after: None,
                    }));
                };
                if let Some(sess) = self.ptys.get(&tree_id, &handle) {
                    let _ = sess.write_input(cmd.into_bytes());
                }
                // Write effective effort back into the manifest!
                ag.manifest.effort = Some(effort);
                self.db.save_agent(&ag).map_err(dbe)?;
                Ok(ResponseData::Verb(VerbResult {
                    supported: true,
                    applied: true,
                    message: format!("effort on `{handle}` set to `{}` and persisted to manifest", effort.as_str()),
                    effective_effort: Some(effort),
                    context_before: None,
                    context_after: None,
                }))
            }

            Request::VerbContext { tree_id, handle } => {
                let ag = self.db.get_agent(&tree_id, &handle).map_err(dbe)?;
                Ok(ResponseData::Verb(VerbResult {
                    supported: true,
                    applied: true,
                    message: format!("{:.1}% context used ({} / {} tokens)", ag.usage.context_pct, ag.usage.context_used_tokens, ag.usage.context_limit_tokens),
                    effective_effort: ag.manifest.effort,
                    context_before: Some(ag.usage.clone()),
                    context_after: Some(ag.usage),
                }))
            }

            // --- Durable Event Inbox Watch (standing boxes FIRST + explicit ack cursor!) ---
            Request::Watch { tree_id, since, role_cursor, kinds, timeout_secs, limit, ack_seq, auto_ack } => {
                // Explicit acknowledgement (`oa watch --ack SEQ`) advances the durable role cursor.
                if let (Some(role), Some(ack)) = (&role_cursor, ack_seq) {
                    let cur = self.db.get_role_cursor(&tree_id, role).map_err(dbe)?;
                    if ack > cur {
                        let _ = self.db.set_role_cursor(&tree_id, role, ack);
                    }
                }
                let start_seq = match (since, &role_cursor) {
                    (Some(s), _) => s,
                    (None, Some(role)) => self.db.get_role_cursor(&tree_id, role).map_err(dbe)?,
                    (None, None) => 0,
                };
                let deadline = Instant::now() + Duration::from_secs(timeout_secs.min(120));
                loop {
                    let agents = self.db.list_stored_agents(Some(&tree_id)).map_err(dbe)?;
                    // Always surface agents standing on an approval/question/queued-q/auth box FIRST!
                    let standing_boxes: Vec<AgentView> =
                        agents.iter().filter(|a| a.state.on_box() || matches!(a.state, AgentState::AuthExpired { .. } | AgentState::ResumeMismatch { .. })).map(|a| self.view_of(a)).collect();
                    let waiting_for_lead: Vec<AgentView> =
                        agents.iter().filter(|a| matches!(a.state, AgentState::Idle) && a.wait_state == WaitState::WaitingForLead).map(|a| self.view_of(a)).collect();
                    let events = self.db.list_events_since(&tree_id, start_seq, &kinds, limit).map_err(dbe)?;
                    // Only wake early for boxes that are NEW since `start_seq` so polling never busy-spins on an already-seen box!
                    let has_new_box = {
                        let opened = self.box_opened_seq.lock().unwrap_or_else(|e| e.into_inner());
                        standing_boxes.iter().any(|b| {
                            let seq = opened.get(&(b.tree_id.clone(), b.handle.clone())).copied().unwrap_or(u64::MAX);
                            seq > start_seq
                        })
                    };
                    if !events.is_empty() || has_new_box || timeout_secs == 0 || Instant::now() >= deadline {
                        let new_cursor = events.last().map(|e| e.seq).unwrap_or(start_seq);
                        if auto_ack
                            && let Some(ref role) = role_cursor
                            && new_cursor > start_seq
                        {
                            let _ = self.db.set_role_cursor(&tree_id, role, new_cursor);
                        }
                        return Ok(ResponseData::Events { cursor: new_cursor, standing_boxes, waiting_for_lead, events });
                    }
                    std::thread::sleep(Duration::from_millis(120));
                }
            }

            // --- Daemon Job Runner & Resource Slots ---
            Request::JobRun { tree_id, name, command, cwd, lock_name, slot_name, output_path, retry_on_capacity } => {
                // Inherit caller's `allow_sudo` policy (false for every subagent unless manifest explicitly grants allow_sudo).
                let caller_ag = self.resolve_caller_agent(caller);
                let allow_sudo = match caller_ag.as_ref() {
                    Some(ag) => ag.manifest.policy.allow_sudo,
                    None => true,
                };
                let requested_by = caller_ag.as_ref().map(|a| a.manifest.handle.clone()).or_else(|| caller.user.as_ref().map(|u| u.handle.clone()));
                let rec = self.jobs.submit(tree_id, requested_by, name, command, cwd, lock_name, slot_name, output_path, retry_on_capacity, allow_sudo).map_err(|e| ("job_error".into(), e))?;
                Ok(ResponseData::Job(rec))
            }

            Request::JobList { tree_id } => Ok(ResponseData::Jobs(self.db.list_jobs(&tree_id).map_err(dbe)?)),

            Request::JobCancel { job_id } => {
                self.require_lead_or_operator(None, caller, "job_cancel")?;
                self.jobs.cancel(&job_id);
                Ok(ResponseData::Ok)
            }

            Request::JobWait { job_id, timeout_secs } => {
                let rec = self.jobs.wait_job(&job_id, timeout_secs).map_err(|e| ("job_error".into(), e))?;
                Ok(ResponseData::Job(rec))
            }

            Request::SlotConfigure { name, capacity } => {
                self.require_lead_or_operator(None, caller, "slot_configure")?;
                self.jobs.configure_slot(&name, capacity);
                Ok(ResponseData::Slots(self.jobs.list_slots()))
            }

            Request::SlotList => Ok(ResponseData::Slots(self.jobs.list_slots())),

            Request::SlotAcquire { name, holder, timeout_secs } => {
                self.jobs.acquire_external_slot(&name, &holder, timeout_secs).map_err(|e| ("slot_timeout".into(), e))?;
                Ok(ResponseData::SlotHeld { name, holder })
            }

            Request::SlotRelease { name, holder } => {
                self.jobs.release_external_slot(&name, &holder);
                Ok(ResponseData::Ok)
            }

            // --- Tree Status Board ---
            // --- Agent Pins ---
            Request::PinList { tree_id } => Ok(ResponseData::Pins(self.db.list_pins(&tree_id).map_err(dbe)?)),

            Request::PinSet { tree_id, name, title, view, data, owner } => {
                let name = name.trim().to_owned();
                if name.is_empty() || name.len() > 64 || !name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) {
                    return Err(("invalid_request".into(), "a pin's name is letters, digits, '-', '_' and '.', at most 64 of them".into()));
                }
                let too_big = |what: &str, value: &serde_json::Value| -> Result<(), (String, String)> {
                    let bytes = serde_json::to_vec(value).map(|v| v.len()).unwrap_or(usize::MAX);
                    if bytes > olo_armada_proto::PIN_MAX_BYTES {
                        return Err(("pin_too_big".into(), format!("a pin's {what} can be at most {} KiB as JSON (this is {} KiB)", olo_armada_proto::PIN_MAX_BYTES / 1024, bytes / 1024)));
                    }
                    Ok(())
                };
                if let Some(view) = &view {
                    too_big("view", view)?;
                    if !view.is_object() {
                        return Err(("invalid_request".into(), "a pin's view is one block: a JSON object with a \"type\" (see the skill's Agent Pins)".into()));
                    }
                }
                if let Some(data) = &data {
                    too_big("data", data)?;
                }
                let asking = self.resolve_caller_agent(caller);
                let now = now_ms();
                let pin = match self.db.get_pin(&tree_id, &name).map_err(dbe)? {
                    Some(mut pin) => {
                        // (An agent sets its own pins; the lead and the person, anyone's.)
                        if let Some(agent) = &asking
                            && agent.manifest.handle != pin.owner
                            && !self.is_tree_lead_or_operator(&tree_id, asking.as_ref())
                        {
                            return Err(("pin_forbidden".into(), format!("pin `{name}` is {}'s: only it, the tree's lead or the person can set it", pin.owner)));
                        }
                        if let Some(title) = title {
                            pin.title = title;
                            pin.updated_at = now;
                        }
                        if let Some(view) = view {
                            pin.view = view;
                            pin.updated_at = now;
                        }
                        if let Some(data) = data {
                            pin.data = data;
                            pin.data_updated_at = now;
                        }
                        if let Some(owner) = owner.filter(|_| asking.is_none()) {
                            pin.owner = owner;
                        }
                        pin
                    }
                    None => {
                        let owner = match (&asking, owner) {
                            (Some(agent), _) => agent.manifest.handle.clone(),
                            (None, Some(owner)) => owner,
                            (None, None) => {
                                self.db.get_tree(&tree_id).ok().and_then(|t| t.owner_role_handle).ok_or_else(|| ("invalid_request".to_owned(), "say whose the pin is: --owner HANDLE".to_owned()))?
                            }
                        };
                        if self.db.get_agent(&tree_id, &owner).is_err() {
                            return Err(("no_such_agent".into(), format!("tree `{tree_id}` has no agent `{owner}` to own the pin")));
                        }
                        let Some(view) = view else {
                            return Err(("invalid_request".into(), format!("pin `{name}` is new: it needs a view (see the skill's Agent Pins)")));
                        };
                        olo_armada_proto::PinInfo {
                            tree_id: tree_id.clone(),
                            title: title.unwrap_or_else(|| name.clone()),
                            name: name.clone(),
                            owner,
                            view,
                            data: data.unwrap_or(serde_json::Value::Null),
                            created_at: now,
                            updated_at: now,
                            data_updated_at: now,
                        }
                    }
                };
                self.db.save_pin(&pin).map_err(dbe)?;
                let pins = self.db.list_pins(&tree_id).map_err(dbe)?;
                self.broadcast(ServerPush::PinsUpdated { tree_id, pins: pins.clone() });
                Ok(ResponseData::Pins(pins))
            }

            Request::PinData { tree_id, name, data, merge } => {
                let Some(mut pin) = self.db.get_pin(&tree_id, &name).map_err(dbe)? else {
                    return Err(("no_such_pin".into(), format!("tree `{tree_id}` has no pin `{name}` (make it with: oa pin set)")));
                };
                let asking = self.resolve_caller_agent(caller);
                if let Some(agent) = &asking
                    && agent.manifest.handle != pin.owner
                    && !self.is_tree_lead_or_operator(&tree_id, asking.as_ref())
                {
                    return Err(("pin_forbidden".into(), format!("pin `{name}` is {}'s", pin.owner)));
                }
                pin.data = match (merge, std::mem::take(&mut pin.data), data) {
                    (true, serde_json::Value::Object(mut old), serde_json::Value::Object(new)) => {
                        old.extend(new);
                        serde_json::Value::Object(old)
                    }
                    (_, _, data) => data,
                };
                if serde_json::to_vec(&pin.data).map(|v| v.len()).unwrap_or(usize::MAX) > olo_armada_proto::PIN_MAX_BYTES {
                    return Err(("pin_too_big".into(), format!("a pin's data can be at most {} KiB as JSON", olo_armada_proto::PIN_MAX_BYTES / 1024)));
                }
                pin.data_updated_at = now_ms();
                self.db.save_pin(&pin).map_err(dbe)?;
                let pins = self.db.list_pins(&tree_id).map_err(dbe)?;
                self.broadcast(ServerPush::PinsUpdated { tree_id, pins: pins.clone() });
                Ok(ResponseData::Pins(pins))
            }

            Request::PinRemove { tree_id, name } => {
                let asking = self.resolve_caller_agent(caller);
                if let (Some(agent), Some(pin)) = (&asking, self.db.get_pin(&tree_id, &name).map_err(dbe)?)
                    && agent.manifest.handle != pin.owner
                    && !self.is_tree_lead_or_operator(&tree_id, asking.as_ref())
                {
                    return Err(("pin_forbidden".into(), format!("pin `{name}` is {}'s", pin.owner)));
                }
                self.db.remove_pin(&tree_id, &name).map_err(dbe)?;
                let pins = self.db.list_pins(&tree_id).map_err(dbe)?;
                self.broadcast(ServerPush::PinsUpdated { tree_id, pins: pins.clone() });
                Ok(ResponseData::Pins(pins))
            }

            Request::PinAction { tree_id, name, action, values } => {
                let Some(pin) = self.db.get_pin(&tree_id, &name).map_err(dbe)? else {
                    return Err(("no_such_pin".into(), format!("tree `{tree_id}` has no pin `{name}`")));
                };
                // (Pressed by a person, never by an agent for another: an agent that could
                // press would be writing to its peer in the person's name.)
                if self.resolve_caller_agent(caller).is_some() {
                    return Err(("pin_forbidden".into(), "a pin is pressed by a person, in the app".into()));
                }
                let owner = self.db.get_agent(&tree_id, &pin.owner).map_err(|_| ("no_such_agent".to_owned(), format!("{}, who owns pin `{name}`, is no longer in the tree", pin.owner)))?;
                let action: String = action.chars().filter(|c| !c.is_control()).take(120).collect();
                let mut text = format!("Your pin “{}” ({name}): “{action}” was pressed.", pin.title);
                if values.as_object().is_some_and(|v| !v.is_empty()) {
                    text.push_str(&format!(" Its fields: {values}"));
                }
                text.push_str(&format!(" (Set what it shows with: oa pin data {tree_id} {name} JSON)"));
                let envelope = self.verified_envelope(
                    caller,
                    &MessageEnvelope::Human {
                        user: caller.user.clone().unwrap_or_else(|| olo_armada_proto::UserIdentity {
                            handle: "operator".into(),
                            email: String::new(),
                            display_name: "operator".into(),
                            auth_level: olo_armada_proto::AuthLevel::LocalPeer { uid: caller.peer_uid.unwrap_or(0) },
                        }),
                    },
                );
                let receipt = self.deliver_message(&owner, &text, &envelope, false)?;
                let _ = self.emit(
                    &tree_id,
                    Some(&owner.agent_id),
                    Some(&owner.manifest.handle),
                    EventKind::PeerMessage,
                    format!("pin {name}: {action}"),
                    serde_json::json!({ "envelope": envelope, "pin": name, "action": action }),
                    None,
                );
                Ok(ResponseData::Receipts(vec![receipt]))
            }

            Request::BoardGet { tree_id } => Ok(ResponseData::Board(self.db.list_board(&tree_id).map_err(dbe)?)),

            Request::BoardAdd { tree_id, section, text, owner } => {
                let by = caller.agent_hint.as_deref().or_else(|| caller.user.as_ref().map(|u| u.handle.as_str())).unwrap_or("system");
                let _ = self.db.add_board_entry(&tree_id, section, &text, owner.as_deref(), by).map_err(dbe)?;
                let entries = self.db.list_board(&tree_id).map_err(dbe)?;
                self.broadcast(ServerPush::BoardUpdated { tree_id: tree_id.clone(), entries: entries.clone() });
                let _ = self.emit(&tree_id, None, caller.agent_hint.as_deref(), EventKind::BoardUpdated, format!("board [{}]: {text}", section.label()), serde_json::Value::Null, None);
                Ok(ResponseData::Board(entries))
            }

            Request::BoardRemove { tree_id, entry_id } => {
                self.db.remove_board_entry(&tree_id, &entry_id).map_err(dbe)?;
                let entries = self.db.list_board(&tree_id).map_err(dbe)?;
                self.broadcast(ServerPush::BoardUpdated { tree_id, entries: entries.clone() });
                Ok(ResponseData::Board(entries))
            }

            Request::BoardMove { tree_id, entry_id, section, owner } => {
                let by = caller.agent_hint.as_deref().or_else(|| caller.user.as_ref().map(|u| u.handle.as_str())).unwrap_or("system");
                if !self.db.move_board_entry(&tree_id, &entry_id, section, owner.as_ref().map(|o| o.as_deref()), by).map_err(dbe)? {
                    return Err(("no_such_entry".into(), format!("the board of `{tree_id}` has no entry `{entry_id}`")));
                }
                let entries = self.db.list_board(&tree_id).map_err(dbe)?;
                self.broadcast(ServerPush::BoardUpdated { tree_id: tree_id.clone(), entries: entries.clone() });
                let text = entries.iter().find(|e| e.id == entry_id).map(|e| e.text.clone()).unwrap_or_default();
                let _ = self.emit(&tree_id, None, caller.agent_hint.as_deref(), EventKind::BoardUpdated, format!("board [{}]: {text}", section.label()), serde_json::Value::Null, None);
                Ok(ResponseData::Board(entries))
            }

            // --- Profiles, Presence & Notifications ---
            Request::ProfileGet { handle } => {
                let p = self.db.get_profile(&handle).map_err(dbe)?.unwrap_or_else(|| olo_armada_proto::UserProfile { handle, ..Default::default() });
                Ok(ResponseData::Profile(p))
            }

            Request::ProfileSave { profile } => {
                self.db.save_profile(&profile).map_err(dbe)?;
                Ok(ResponseData::Profile(profile))
            }

            Request::PresenceUpdate { focused_agent } => {
                if let Some(ref u) = caller.user {
                    let mut p = self.presence.lock().unwrap();
                    if let Some(entry) = p.get_mut(&u.handle) {
                        entry.focused_agent = focused_agent;
                    }
                    let list: Vec<PresenceEntry> = p.values().cloned().collect();
                    drop(p);
                    self.broadcast(ServerPush::PresenceUpdated(list.clone()));
                    return Ok(ResponseData::Presence(list));
                }
                Ok(ResponseData::Presence(self.presence.lock().unwrap().values().cloned().collect()))
            }

            Request::PresenceList => Ok(ResponseData::Presence(self.presence.lock().unwrap().values().cloned().collect())),

            Request::NotificationsDrain { user_handle } => Ok(ResponseData::Notifications(self.db.drain_notifications(&user_handle).map_err(dbe)?)),

            // --- PTY Attach / Input / Resize ---
            Request::PtyAttach { tree_id, handle, cols, rows } => {
                let sess = self.ptys.get(&tree_id, &handle).ok_or_else(|| ("no_live_pty".to_owned(), format!("agent `{tree_id}/{handle}` has no live PTY")))?;
                if cols >= 20 && rows >= 5 {
                    let _ = sess.resize(cols, rows, 0, 0);
                }
                let (snapshot, c, r) = sess.encode_snapshot().map_err(|e| ("snapshot_err".into(), e.to_string()))?;
                Ok(ResponseData::PtyAttached { pty_id: sess.pty_id.clone(), snapshot, cols: c, rows: r })
            }

            Request::PtyInput { tree_id, handle, bytes, writer, seq } => {
                let sess = self.ptys.get(&tree_id, &handle).ok_or_else(|| ("no_live_pty".to_owned(), format!("agent `{tree_id}/{handle}` has no live PTY")))?;
                match writer {
                    Some(writer) => sess.write_input_once(&writer, seq, bytes),
                    None => sess.write_input(bytes),
                }
                // (`handing_over`: not written, and to be asked again in a moment.)
                .map_err(|e| (if e.kind() == std::io::ErrorKind::WouldBlock { "handing_over" } else { "pty_write_err" }.to_owned(), e.to_string()))?;
                Ok(ResponseData::Ok)
            }

            Request::PtyResize { tree_id, handle, cols, rows, cell_w, cell_h } => {
                let sess = self.ptys.get(&tree_id, &handle).ok_or_else(|| ("no_live_pty".to_owned(), format!("agent `{tree_id}/{handle}` has no live PTY")))?;
                sess.resize(cols, rows, cell_w, cell_h).map_err(|e| ("pty_resize_err".into(), e.to_string()))?;
                Ok(ResponseData::Ok)
            }

            Request::PtyColors { tree_id, handle, foreground, background, cursor, palette } => {
                let sess = self.ptys.get(&tree_id, &handle).ok_or_else(|| ("no_live_pty".to_owned(), format!("agent `{tree_id}/{handle}` has no live PTY")))?;
                sess.set_colors(foreground, background, cursor, &palette).map_err(|e| ("pty_colors_err".into(), e.to_string()))?;
                Ok(ResponseData::Ok)
            }

            // --- Direct Secrets-to-Screen Injection (zero transcript leakage!) ---
            Request::ScreenPasteSecret { tree_id, handle, screen_id, op_ref, secret_value } => {
                let ag = self.db.get_agent(&tree_id, &handle).map_err(dbe)?;
                if ag.manifest.screen_id.as_deref().is_some_and(|s| s != screen_id) {
                    return Err(("screen_pin_violation".into(), format!("agent `{handle}` is pinned to screen `{:?}`, not `{screen_id}`", ag.manifest.screen_id)));
                }
                let secret = match secret_value {
                    Some(v) => v,
                    None => olo_armada_proto::op_cli::read_secret(&op_ref).map_err(|e| ("op_error".into(), e.to_string()))?,
                };
                let pasted_into = self.screens.paste_secret(&screen_id, &secret).map_err(|e| ("screen_error".into(), e))?;
                // Zeroize local copy & audit without ever recording the secret value!
                drop(secret);
                let _ = self.db.record_audit(caller.user.as_ref(), "screen_paste_secret", &screen_id, serde_json::json!({ "agent": handle, "op_ref": op_ref, "pasted_into": pasted_into }));
                Ok(ResponseData::ScreenSecretPasted { screen_id, pasted_into })
            }

            // --- Remote Host Token Pool Management ---
            Request::PoolStatus => Ok(ResponseData::PoolStatus(self.pool_status())),

            // (An account is added to the pool by signing in to it, which is the pool's own
            // to do: from Armada's Token Pool window of the host, in a browser.)
            Request::PoolAccountUpsert { .. } => {
                Err(("unsupported".into(), "A Token Pool account is added by signing in: open Providers ▸ Manage Token Pool… in Olo Agent Armada and choose Add Account.".into()))
            }

            Request::PoolAccountSetEnabled { account_id, enabled } => {
                self.require_lead_or_operator(None, caller, "pool_account_set_enabled")?;
                crate::pool::ask(&serde_json::json!({ "do": "enable", "id": account_id, "on": enabled })).map_err(|e| ("pool_error".to_owned(), e))?;
                let _ = self.db.record_audit(caller.user.as_ref(), "pool_account_set_enabled", &account_id, serde_json::json!({ "enabled": enabled }));
                let st = self.pool_status();
                self.broadcast(ServerPush::PoolUpdated(st.clone()));
                Ok(ResponseData::PoolStatus(st))
            }

            Request::PoolAccountRemove { account_id } => {
                self.require_lead_or_operator(None, caller, "pool_account_remove")?;
                crate::pool::ask(&serde_json::json!({ "do": "remove", "id": account_id })).map_err(|e| ("pool_error".to_owned(), e))?;
                let _ = self.db.record_audit(caller.user.as_ref(), "pool_account_remove", &account_id, serde_json::Value::Null);
                let st = self.pool_status();
                self.broadcast(ServerPush::PoolUpdated(st.clone()));
                Ok(ResponseData::PoolStatus(st))
            }

            // --- Remote Host Agent Screens Viewing & Management ---
            Request::ScreenList => Ok(ResponseData::Screens(self.screens.list())),

            Request::ScreenCreate { name, width, height, assign_agent, initial_command } => {
                // (A screen an agent starts is its own, unless it says whose.)
                let assign_agent = assign_agent.or_else(|| self.resolve_caller_agent(caller).map(|agent| agent.manifest.handle));
                if let Some(ref handle) = assign_agent {
                    // Enforce policy.max_screens!
                    let all = self.db.list_stored_agents(None).map_err(dbe)?;
                    if let Some(ag) = all.into_iter().find(|a| &a.manifest.handle == handle) {
                        let cur = self.screens.count_assigned_to(handle);
                        if cur >= ag.manifest.policy.max_screens {
                            return Err(("max_screens_exceeded".into(), format!("agent `{handle}` is limited to {} Agent Screen(s)", ag.manifest.policy.max_screens)));
                        }
                    }
                }
                let info = self.screens.create(name, width, height, assign_agent, initial_command).map_err(|e| ("screen_error".into(), e))?;
                self.sync_screen_vault(&info.screen_id);
                self.broadcast(ServerPush::ScreensUpdated(self.screens.list()));
                Ok(ResponseData::Screen(info))
            }

            Request::ScreenStop { screen_id } => {
                let info = self.screens.stop(&screen_id).map_err(|e| ("screen_error".into(), e))?;
                self.broadcast(ServerPush::ScreensUpdated(self.screens.list()));
                Ok(ResponseData::Screen(info))
            }

            Request::ScreenAssign { screen_id, agent_handle } => {
                let info = self.screens.assign(&screen_id, agent_handle).map_err(|e| ("screen_error".into(), e))?;
                self.sync_screen_vault(&info.screen_id);
                self.broadcast(ServerPush::ScreensUpdated(self.screens.list()));
                Ok(ResponseData::Screen(info))
            }

            // --- Per-Harness Provider Pool Mode & Direct Sign-In (`claude`, `codex`, `agy`, `pi`) ---
            Request::ProviderList => Ok(ResponseData::Providers(self.provider_configs())),

            Request::ProviderSetPoolEnabled { cli, enabled } => {
                self.require_lead_or_operator(None, caller, "provider_set_pool")?;
                // (The pool's own switch for that client: its requests the pool's, or passed
                // through on its own sign-in, from its next request. Nothing is restarted.)
                let Some(provider) = crate::pool::provider_of(cli) else {
                    return Err(("unsupported".into(), format!("{} signs in by itself: the Token Pool serves Claude Code and Codex.", crate::agy_auth::cli_display_name(cli))));
                };
                crate::pool::ask(&serde_json::json!({ "do": "client", "provider": provider, "on": enabled })).map_err(|e| ("pool_error".to_owned(), e))?;
                let _ = self.db.record_audit(caller.user.as_ref(), "provider_set_pool", cli.as_str(), serde_json::json!({ "enabled": enabled }));
                let list = self.provider_configs();
                self.broadcast(ServerPush::ProvidersUpdated(list.clone()));
                Ok(ResponseData::Providers(list))
            }

            Request::ProviderLoginStart { cli } => {
                self.require_lead_or_operator(None, caller, "provider_login_start")?;
                let sess = self.agy_auth.start_login_for(cli).map_err(|e| ("provider_auth_error".into(), e))?;
                let _ = self.db.record_audit(caller.user.as_ref(), "provider_login_start", cli.as_str(), serde_json::json!({ "login_id": sess.login_id }));
                Ok(ResponseData::AgyLoginSession(sess))
            }

            Request::AgyAuthStatus => Ok(ResponseData::AgyAuthStatus(self.agy_auth.status())),

            Request::AgyLoginStart => {
                self.require_lead_or_operator(None, caller, "agy_login_start")?;
                let sess = self.agy_auth.start_login().map_err(|e| ("agy_auth_error".into(), e))?;
                let _ = self.db.record_audit(caller.user.as_ref(), "agy_login_start", &sess.login_id, serde_json::Value::Null);
                Ok(ResponseData::AgyLoginSession(sess))
            }

            Request::AgyLoginPoll { login_id } => {
                let sess = self.agy_auth.poll_login(&login_id).map_err(|e| ("agy_auth_error".into(), e))?;
                self.maybe_restart_after_login(&sess, caller.clone());
                Ok(ResponseData::AgyLoginSession(sess))
            }

            Request::AgyLoginSubmitCode { login_id, code } => {
                self.require_lead_or_operator(None, caller, "agy_login_submit_code")?;
                let sess = self.agy_auth.submit_code(&login_id, &code).map_err(|e| ("agy_auth_error".into(), e))?;
                let _ = self.db.record_audit(caller.user.as_ref(), "agy_login_submit_code", &login_id, serde_json::json!({ "state": sess.state, "email": sess.email }));
                self.maybe_restart_after_login(&sess, caller.clone());
                Ok(ResponseData::AgyLoginSession(sess))
            }

            Request::AgyLoginCancel { login_id } => {
                self.require_lead_or_operator(None, caller, "agy_login_cancel")?;
                let sess = self.agy_auth.cancel_login(&login_id).map_err(|e| ("agy_auth_error".into(), e))?;
                Ok(ResponseData::AgyLoginSession(sess))
            }

            // --- Scoped Lead & Subagent Passwords Vaults (with automatic Agent Screen flow) ---
            Request::VaultList { tree_id, agent_handle } => {
                let caller_agent = self.resolve_caller_agent(caller);
                let is_lead_or_op = self.is_tree_lead_or_operator(&tree_id, caller_agent.as_ref());
                let scope = if !is_lead_or_op {
                    // Subagents can ONLY view their own scoped vault.
                    caller_agent.as_ref().map(|a| a.manifest.handle.clone())
                } else {
                    agent_handle
                };
                let snap = self.build_vault_snapshot(&tree_id, scope.as_deref()).map_err(dbe)?;
                Ok(ResponseData::VaultSnapshot(snap))
            }

            Request::VaultImport { tree_id, title, category, url, username, source_op_ref, fields } => {
                let caller_agent = self.resolve_caller_agent(caller);
                if !self.is_tree_lead_or_operator(&tree_id, caller_agent.as_ref()) {
                    return Err(("vault_forbidden".into(), "only the operator or tree lead can add items to the Lead Vault".into()));
                }
                if title.trim().is_empty() {
                    return Err(("invalid_request".into(), "vault item title cannot be empty".into()));
                }
                let item_id = olo_armada_proto::short_id("vi");
                let field_keys: Vec<String> = fields.iter().map(|f| f.key.clone()).collect();
                let sealed = self.vault_crypto.seal_fields(&tree_id, &item_id, &fields).map_err(|e| ("vault_crypto".into(), e))?;
                let created_by = caller_agent.as_ref().map(|a| a.manifest.handle.clone()).or_else(|| caller.user.as_ref().map(|u| u.handle.clone())).unwrap_or_else(|| "operator".into());
                let summary = self
                    .db
                    .upsert_vault_item(
                        &item_id,
                        &tree_id,
                        title.trim(),
                        if category.trim().is_empty() { "LOGIN" } else { category.trim() },
                        url.as_deref().filter(|s| !s.trim().is_empty()),
                        username.as_deref().filter(|s| !s.trim().is_empty()),
                        source_op_ref.as_deref().filter(|s| !s.trim().is_empty()),
                        &field_keys,
                        &sealed,
                        &created_by,
                    )
                    .map_err(dbe)?;
                let _ = self.db.record_audit(
                    caller.user.as_ref(),
                    "vault_import",
                    &format!("{tree_id}/{item_id}"),
                    serde_json::json!({ "title": summary.title, "source_op_ref": summary.source_op_ref, "fields": field_keys }),
                );
                self.sync_all_screens_for_tree(&tree_id);
                if let Ok(snap) = self.build_vault_snapshot(&tree_id, None) {
                    self.broadcast(ServerPush::VaultUpdated(snap));
                }
                Ok(ResponseData::VaultItem(summary))
            }

            Request::VaultRemove { tree_id, item_id } => {
                let caller_agent = self.resolve_caller_agent(caller);
                if !self.is_tree_lead_or_operator(&tree_id, caller_agent.as_ref()) {
                    return Err(("vault_forbidden".into(), "only the operator or tree lead can remove Lead Vault items".into()));
                }
                if !self.db.remove_vault_item(&tree_id, &item_id).map_err(dbe)? {
                    return Err(("not_found".into(), format!("vault item `{tree_id}/{item_id}` not found")));
                }
                let _ = self.db.record_audit(caller.user.as_ref(), "vault_remove", &format!("{tree_id}/{item_id}"), serde_json::Value::Null);
                self.sync_all_screens_for_tree(&tree_id);
                if let Ok(snap) = self.build_vault_snapshot(&tree_id, None) {
                    self.broadcast(ServerPush::VaultUpdated(snap));
                }
                Ok(ResponseData::Ok)
            }

            Request::VaultGrant { tree_id, item_id, grantee_handle, ttl_secs, allowed_fields, note } => {
                let caller_agent = self.resolve_caller_agent(caller);
                if !self.is_tree_lead_or_operator(&tree_id, caller_agent.as_ref()) {
                    return Err(("vault_forbidden".into(), "only the operator or tree lead can share credentials with subagents".into()));
                }
                if grantee_handle.trim().is_empty() {
                    return Err(("invalid_request".into(), "grantee_handle cannot be empty".into()));
                }
                // Verify target agent exists in tree.
                let _ = self.db.get_agent(&tree_id, grantee_handle.trim()).map_err(dbe)?;
                let granted_by = caller_agent.as_ref().map(|a| a.manifest.handle.clone()).or_else(|| caller.user.as_ref().map(|u| u.handle.clone())).unwrap_or_else(|| "operator".into());
                let expires_at = ttl_secs.filter(|&s| s > 0).map(|s| now_ms().saturating_add((s as i64).saturating_mul(1000)));
                let mut grant =
                    self.db.add_vault_grant(&tree_id, &item_id, grantee_handle.trim(), &granted_by, &allowed_fields, expires_at, note.as_deref().filter(|s| !s.trim().is_empty())).map_err(dbe)?;
                grant.synced_screens = self.screens.screens_for_agent(&grant.grantee_handle);
                let _ = self.db.record_audit(
                    caller.user.as_ref(),
                    "vault_grant",
                    &format!("{tree_id}/{item_id}"),
                    serde_json::json!({ "grantee": grant.grantee_handle, "grant_id": grant.grant_id, "expires_at": grant.expires_at, "fields": grant.allowed_fields }),
                );
                self.sync_all_screens_for_tree(&tree_id);
                if let Ok(snap) = self.build_vault_snapshot(&tree_id, None) {
                    self.broadcast(ServerPush::VaultUpdated(snap));
                }
                Ok(ResponseData::VaultGrant(grant))
            }

            Request::VaultRevoke { tree_id, grant_id } => {
                let caller_agent = self.resolve_caller_agent(caller);
                if !self.is_tree_lead_or_operator(&tree_id, caller_agent.as_ref()) {
                    return Err(("vault_forbidden".into(), "only the operator or tree lead can revoke credential shares".into()));
                }
                if !self.db.revoke_vault_grant(&tree_id, &grant_id).map_err(dbe)? {
                    return Err(("not_found".into(), format!("active grant `{grant_id}` not found")));
                }
                let _ = self.db.record_audit(caller.user.as_ref(), "vault_revoke", &format!("{tree_id}/{grant_id}"), serde_json::Value::Null);
                self.sync_all_screens_for_tree(&tree_id);
                if let Ok(snap) = self.build_vault_snapshot(&tree_id, None) {
                    self.broadcast(ServerPush::VaultUpdated(snap));
                }
                Ok(ResponseData::Ok)
            }

            Request::VaultRead { tree_id, item_id, field, screen_id, screen_token } => {
                let caller_agent = self.resolve_caller_agent(caller);
                let (effective_tree, allowed_fields, expires_at) = if let Some(ref sid) = screen_id {
                    let (stree, shandle) = self.resolve_screen_owner(sid)?;
                    // Bind screen vault reads strictly to that screen's `0600` token (or operator/owning lead).
                    let is_lead_or_op = self.is_tree_lead_or_operator(&stree, caller_agent.as_ref());
                    let tok = screen_token.as_deref().or(caller.screen_token.as_deref()).unwrap_or("");
                    let screen_dir = self.screens.screen_dir(sid);
                    if !is_lead_or_op && !verify_screen_vault_token(&screen_dir, tok) {
                        return Err(("vault_forbidden".into(), format!("screen vault read for `{sid}` requires valid per-screen token (caller not authorized)")));
                    }
                    let (fields_filter, exp) = self.authorize_agent_vault_item(&stree, &shandle, &item_id)?;
                    (stree, fields_filter, exp)
                } else if self.is_tree_lead_or_operator(&tree_id, caller_agent.as_ref()) {
                    (tree_id.clone(), None, None)
                } else if let Some(ag) = caller_agent {
                    let (fields_filter, exp) = self.authorize_agent_vault_item(&tree_id, &ag.manifest.handle, &item_id)?;
                    (tree_id.clone(), fields_filter, exp)
                } else {
                    return Err(("vault_forbidden".into(), "not authorized to read vault item".into()));
                };

                let stored = self.db.get_vault_item(&effective_tree, &item_id).map_err(dbe)?;
                let mut fields = self.vault_crypto.unseal_fields(&effective_tree, &item_id, &stored.sealed_fields).map_err(|e| ("vault_crypto".into(), e))?;
                if let Some(ref permitted) = allowed_fields {
                    fields.retain(|f| permitted.iter().any(|k| k.eq_ignore_ascii_case(&f.key) || k.eq_ignore_ascii_case(&f.label)));
                }

                if let Some(req_field) = field {
                    let found = fields
                        .into_iter()
                        .find(|f| f.key.eq_ignore_ascii_case(&req_field) || f.label.eq_ignore_ascii_case(&req_field))
                        .ok_or_else(|| ("vault_field_forbidden".into(), format!("field `{req_field}` is missing or not granted on `{}`", stored.summary.title)))?;
                    Ok(ResponseData::VaultSecret(VaultSecretValue { item_id: stored.summary.item_id, title: stored.summary.title, field: found.key, value: found.value, expires_at }))
                } else {
                    let mut summary = stored.summary;
                    summary.field_keys = fields.iter().map(|f| f.key.clone()).collect();
                    Ok(ResponseData::VaultItemDetail(VaultItemDetail { item: summary, fields, expires_at }))
                }
            }

            Request::ScreenVaultList { screen_id } => {
                let Ok((tree_id, handle)) = self.resolve_screen_owner(&screen_id) else {
                    return Ok(ResponseData::VaultSnapshot(VaultSnapshot {
                        tree_id: String::new(),
                        owner_handle: String::new(),
                        scope_agent: None,
                        items: Vec::new(),
                        grants: Vec::new(),
                        lead_synced_screens: Vec::new(),
                    }));
                };
                self.sync_screen_vault(&screen_id);
                let is_lead = self.is_handle_tree_lead(&tree_id, &handle);
                let snap = self.build_vault_snapshot(&tree_id, (!is_lead).then_some(handle.as_str())).map_err(dbe)?;
                Ok(ResponseData::VaultSnapshot(snap))
            }

            Request::ScreenVaultFill { screen_id, item_id, field } => {
                let (tree_id, handle) = self.resolve_screen_owner(&screen_id)?;
                let (allowed_fields, _) = self.authorize_agent_vault_item(&tree_id, &handle, &item_id)?;
                let stored = self.db.get_vault_item(&tree_id, &item_id).map_err(dbe)?;
                let mut fields = self.vault_crypto.unseal_fields(&tree_id, &item_id, &stored.sealed_fields).map_err(|e| ("vault_crypto".into(), e))?;
                if let Some(ref permitted) = allowed_fields {
                    fields.retain(|f| permitted.iter().any(|k| k.eq_ignore_ascii_case(&f.key) || k.eq_ignore_ascii_case(&f.label)));
                }
                let found = fields
                    .into_iter()
                    .find(|f| f.key.eq_ignore_ascii_case(&field) || f.label.eq_ignore_ascii_case(&field))
                    .ok_or_else(|| ("vault_field_forbidden".into(), format!("field `{field}` is missing or not granted on `{}`", stored.summary.title)))?;
                let pasted_into = self.screens.paste_secret(&screen_id, &found.value).map_err(|e| ("screen_error".into(), e))?;
                drop(found);
                let _ =
                    self.db.record_audit(caller.user.as_ref(), "screen_vault_fill", &screen_id, serde_json::json!({ "agent": handle, "item_id": item_id, "field": field, "pasted_into": pasted_into }));
                Ok(ResponseData::ScreenSecretPasted { screen_id, pasted_into })
            }
        }
    }

    fn start_agent_internal(&self, tree_id: &str, handle: &str, caller: &CallerContext) -> Result<AgentView, (String, String)> {
        let dbe = |e: crate::db::DbError| ("db_error".to_owned(), e.to_string());
        let mut stored = self.db.get_agent(tree_id, handle).map_err(dbe)?;

        // Pre-resume safety: if resuming a recorded conversation, back up its files & probe step count.
        let resume_id = stored.lineage.conversation_id.clone().or_else(|| stored.manifest.conversation_id.clone());
        let mut before_steps = stored.lineage.step_count;
        if let Some(ref cid) = resume_id {
            let _ = backup_conversation(stored.manifest.cli, &self.home_dir, &stored.manifest.cwd, cid, &self.state_dir.join("backups"));
            let before = probe_conversation(stored.manifest.cli, &self.home_dir, &stored.manifest.cwd, cid);
            if before.found {
                before_steps = before.step_count;
                stored.lineage.step_count = before.step_count;
                stored.lineage.transcript_path = before.transcript_path.map(|p| p.to_string_lossy().to_string());
            }
        }

        // For fresh Claude sessions, generate a deterministic UUID and pass `--session-id`
        // so the daemon ALWAYS knows the exact conversation UUID from t=0!
        let fresh_claude_id = if resume_id.is_none() && stored.manifest.cli == CliKind::Claude { Some(new_id()) } else { None };
        let mut argv = build_spawn_argv_with_fresh(&stored.manifest, resume_id.as_deref(), fresh_claude_id.as_deref());
        // The harness's program itself, found before anything is started: one the host
        // doesn't have is said so, in words, and nothing starts (it started, exited 1 and
        // left "bwrap: execvp claude: No such file or directory" in a dead terminal).
        if stored.manifest.cli != CliKind::Command {
            let Some(program) = self.agy_auth.find_cli_binary(stored.manifest.cli) else {
                let name = crate::agy_auth::cli_display_name(stored.manifest.cli);
                return Err((
                    "cli_missing".into(),
                    format!(
                        "{name} (`{}`) isn’t installed on this host for {}. Install it there (a terminal on the host will do), then start the agent again.",
                        stored.manifest.cli.as_str(),
                        self.user_name
                    ),
                ));
            };
            if let Some(first) = argv.first_mut() {
                *first = program.to_string_lossy().into_owned();
            }
        }
        let mut env: BTreeMap<String, String> = stored.manifest.env.clone();
        // (What it runs finds the account's own programs too: a service's PATH has none of
        // the folders they install themselves in.)
        env.entry("PATH".into()).or_insert_with(|| {
            let daemons = std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".into());
            let mut dirs: Vec<String> =
                crate::agy_auth::account_bin_dirs(&self.home_dir).iter().map(|d| d.to_string_lossy().into_owned()).filter(|d| !daemons.split(':').any(|have| have == d)).collect();
            dirs.push(daemons);
            // (And Olo's, once Agent Screens are set up here: `olo-screen`, which an agent
            // drives its screen with, and what it runs on one. Last: nothing of the
            // host's own is shadowed.)
            if let Some(olo) = self.screens.bin_dir() {
                dirs.push(olo.to_string_lossy().into_owned());
            }
            dirs.join(":")
        });
        env.insert(ENV_SOCK.into(), self.socket_path.to_string_lossy().to_string());
        env.insert(ENV_TREE.into(), tree_id.to_owned());
        env.insert(ENV_AGENT.into(), handle.to_owned());
        let session_token = resume_id.clone().or_else(|| fresh_claude_id.clone()).unwrap_or_else(new_id);
        env.insert(ENV_SESSION.into(), session_token.clone());
        env.insert("HOME".into(), self.home_dir.to_string_lossy().to_string());
        // (The account's runtime folder, where the daemon was given none: an agent's
        // `olo-screen` keeps its screens where the daemon's does.)
        env.entry("XDG_RUNTIME_DIR".into()).or_insert_with(|| self.screens.runtime().to_string_lossy().into_owned());
        if let Some(ref scr) = stored.manifest.screen_id {
            env.insert("OLO_ARMADA_SCREEN".into(), scr.clone());
        }

        // Always hide sensitive daemon secrets (`vault.key`, `armada.db`, screen tokens) from spawned agents
        // while keeping `$STATE_DIR/armadad.sock` reachable for `oa`!
        let mut effective_acl = stored.manifest.policy.path_acl.clone();
        for secret_file in ["vault.key", "armada.db", "armada.db-wal", "armada.db-shm"] {
            let p = self.state_dir.join(secret_file);
            if p.exists() {
                let ps = p.to_string_lossy().to_string();
                if !effective_acl.closed.contains(&ps) {
                    effective_acl.closed.push(ps);
                }
            }
        }

        let cfg = PtySpawnConfig {
            argv,
            cwd: PathBuf::from(&stored.manifest.cwd),
            cols: 120,
            rows: 40,
            env,
            env_strip: stored.manifest.env_strip.clone(),
            allow_sudo: stored.manifest.policy.allow_sudo,
            allow_token_pool: stored.manifest.policy.allow_token_pool && self.provider_pool_enabled(stored.manifest.cli),
            path_acl: effective_acl,
            sandbox_dir: Some(self.state_dir.join("sandbox")),
        };

        let pty_tx = self.pty_forwarder(handle);

        let spawn_ts = now_ms();
        let sess = self.ptys.spawn(tree_id.to_owned(), handle.to_owned(), &cfg, Some(pty_tx)).map_err(|e| ("pty_spawn_failed".into(), e.to_string()))?;
        self.spawned_at_ms.lock().unwrap_or_else(|e| e.into_inner()).insert((tree_id.to_owned(), handle.to_owned()), spawn_ts);

        // Queue declared brief_text / brief_path as the first prompt once the harness reaches Idle!
        if resume_id.is_none() {
            let brief_opt = stored.manifest.brief_text.clone().or_else(|| stored.manifest.brief_path.as_deref().and_then(|p| std::fs::read_to_string(p).ok()));
            if let Some(brief) = brief_opt.filter(|s| !s.trim().is_empty()) {
                self.pending_briefs.lock().unwrap_or_else(|e| e.into_inner()).insert((tree_id.to_owned(), handle.to_owned()), brief);
            }
        }

        // Stage 1 verified resume check when resuming an existing conversation:
        // wait up to 2.5s for the harness TUI to actually render something instead of checking at 120ms!
        if let Some(ref cid) = resume_id
            && stored.manifest.cli != CliKind::Command
        {
            let wait_deadline = Instant::now() + Duration::from_millis(2500);
            let mut screen_text = String::new();
            while Instant::now() < wait_deadline && sess.is_alive() {
                screen_text = sess.plain_text(30);
                if !screen_text.trim().is_empty() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(150));
            }
            if let Err(why) = verify_resume_stage1_loaded(stored.manifest.cli, &self.home_dir, &stored.manifest.cwd, cid, &screen_text) {
                stored.state = AgentState::ResumeMismatch { expected: cid.clone(), actual: why.clone() };
                stored.lineage.resume_verified = false;
                self.db.save_agent(&stored).map_err(dbe)?;
                let _ = self.emit(tree_id, Some(&stored.agent_id), Some(handle), EventKind::ResumeMismatch, why, serde_json::json!({ "expected": cid }), None);
                return Ok(self.view_of(&stored));
            }
            // Register Stage-2 verification so the monitor proves step_count strictly grows after the first turn!
            self.pending_stage2_verify.lock().unwrap_or_else(|e| e.into_inner()).insert((tree_id.to_owned(), handle.to_owned()), (cid.clone(), before_steps));
        }

        stored.state = AgentState::Starting;
        if let Some(cid) = fresh_claude_id {
            stored.lineage.conversation_id = Some(cid.clone());
            stored.lineage.cli_session_id = Some(cid);
        } else {
            stored.lineage.cli_session_id = Some(session_token);
        }
        stored.lineage.headless = false;
        self.db.save_agent(&stored).map_err(dbe)?;
        let _ = self.db.record_audit(caller.user.as_ref(), "agent_start", &format!("{tree_id}/{handle}"), serde_json::json!({ "pid": sess.pid }));
        let _ = self.emit(tree_id, Some(&stored.agent_id), Some(handle), EventKind::AgentStarted, format!("{handle} started (pid {})", sess.pid), serde_json::json!({ "pid": sess.pid }), None);
        let view = self.view_of(&stored);
        self.broadcast(ServerPush::AgentUpdated(view.clone()));
        Ok(view)
    }

    /// Always derive the true `MessageEnvelope` from the server-verified caller identity
    /// so an agent can NEVER forge `MessageEnvelope::Human`.
    fn verified_envelope(&self, caller: &CallerContext, claimed: &MessageEnvelope) -> MessageEnvelope {
        if let Some(ag) = self.resolve_caller_agent(caller) {
            match claimed {
                MessageEnvelope::Relayed { original_person, .. } => MessageEnvelope::Relayed {
                    original_person: original_person.clone(),
                    via_agent: ag.manifest.handle.clone(),
                    via_session_id: ag.lineage.conversation_id.unwrap_or_else(|| ag.agent_id.clone()),
                },
                _ => MessageEnvelope::Peer {
                    sender_agent: ag.manifest.handle.clone(),
                    sender_tree: ag.manifest.tree_id.clone(),
                    sender_session_id: ag.lineage.conversation_id.unwrap_or_else(|| ag.agent_id.clone()),
                    msg_id: new_id(),
                    reply_to: None,
                },
            }
        } else {
            claimed.clone()
        }
    }

    fn deliver_message(&self, ag: &StoredAgent, text: &str, envelope: &MessageEnvelope, pin: bool) -> Result<SendReceipt, (String, String)> {
        let dbe = |e: crate::db::DbError| ("db_error".to_owned(), e.to_string());
        // (Typed here and now where the agent can take it: kept as delivered from the
        // start then, so the daemon's watch doesn't type it too. See `Db::add_inbox_item`.)
        let live = self.ptys.get(&ag.manifest.tree_id, &ag.manifest.handle).filter(|sess| sess.is_alive());
        let typed_now = !ag.state.on_box() && live.is_some();
        let item = self.db.add_inbox_item(&ag.manifest.tree_id, &ag.manifest.handle, text, envelope, pin, typed_now).map_err(dbe)?;

        if ag.state.on_box() {
            return Ok(SendReceipt { handle: ag.manifest.handle.clone(), status: DeliveryStatus::HeldWaitingApproval, msg_id: item.id });
        }

        let formatted = format_envelope_text(text, envelope);

        if let Some(sess) = live {
            if sess.write_message_and_submit(&formatted).is_err() {
                let _ = self.db.mark_inbox_waiting(&item.id);
                return Ok(SendReceipt { handle: ag.manifest.handle.clone(), status: DeliveryStatus::StoredInInbox, msg_id: item.id });
            }
            // Brief verification that Enter didn't leave the exact single-line text unsubmitted in an idle input box.
            std::thread::sleep(Duration::from_millis(80));
            let first_line = formatted.lines().next().unwrap_or("").trim();
            if matches!(ag.state, AgentState::Idle) && !first_line.is_empty() {
                let tail = sess.active_bottom_text(4);
                let still_in_input = tail.lines().any(|l| {
                    let t = l.trim().trim_start_matches(['❯', '>', ' ']);
                    t == first_line
                });
                if still_in_input {
                    return Ok(SendReceipt {
                        handle: ag.manifest.handle.clone(),
                        status: DeliveryStatus::NotSubmitted { reason: "text still visible in input prompt after Enter".into() },
                        msg_id: item.id,
                    });
                }
            }
            let status = if matches!(ag.state, AgentState::Working) {
                if ag.manifest.cli == CliKind::Codex { DeliveryStatus::QueuedForTurn } else { DeliveryStatus::QueuedForStep }
            } else {
                DeliveryStatus::Delivered
            };
            return Ok(SendReceipt { handle: ag.manifest.handle.clone(), status, msg_id: item.id });
        }
        Ok(SendReceipt { handle: ag.manifest.handle.clone(), status: DeliveryStatus::StoredInInbox, msg_id: item.id })
    }

    fn select_agents(&self, sel: &TargetSelector) -> Result<Vec<StoredAgent>, (String, String)> {
        let dbe = |e: crate::db::DbError| ("db_error".to_owned(), e.to_string());
        let all = self.db.list_stored_agents(Some(&sel.tree_id)).map_err(dbe)?;
        Ok(all
            .into_iter()
            .filter(|a| {
                (sel.handles.is_empty() || sel.handles.iter().any(|h| h == &a.manifest.handle))
                    && sel.tag.as_ref().is_none_or(|t| a.manifest.tags.iter().any(|x| x == t))
                    && sel.provider.as_ref().is_none_or(|p| a.manifest.cli.provider_name() == p.as_str())
                    && sel.provider_account.as_ref().is_none_or(|ac| a.manifest.provider_account.as_deref() == Some(ac.as_str()))
                    && sel.parent_handle.as_ref().is_none_or(|ph| a.manifest.parent_handle.as_deref() == Some(ph.as_str()))
            })
            .collect())
    }

    fn daemon_status(&self) -> DaemonStatus {
        let trees = self.db.list_trees().unwrap_or_default();
        let live_agents = self.db.list_stored_agents(None).map(|all| all.iter().filter(|a| a.state.is_live()).count()).unwrap_or(0);
        let hold_until = self.db.get_meta("upgrade_hold_until").ok().flatten().and_then(|s| s.parse::<i64>().ok());
        let hold_reason = self.db.get_meta("upgrade_hold_reason").ok().flatten();
        DaemonStatus {
            version: env!("CARGO_PKG_VERSION").into(),
            protocol_version: PROTOCOL_VERSION,
            pid: std::process::id(),
            user: self.user_name.clone(),
            home: self.home_dir.to_string_lossy().to_string(),
            uptime_secs: self.started_at.elapsed().as_secs(),
            build_sha256: own_build_sha256(),
            arch: Some(std::env::consts::ARCH.to_owned()),
            upgrade_hold_until: hold_until,
            upgrade_hold_reason: hold_reason,
            trees: trees.len(),
            live_agents,
            connected_users: self.presence.lock().unwrap_or_else(|e| e.into_inner()).len(),
            monitor_heartbeat_ms: self.monitor_heartbeat_ms.load(Ordering::Relaxed),
            monitor_at_rest: self.monitor_at_rest.load(Ordering::Relaxed),
        }
    }

    /// The account's Token Pool as it says it stands now (`crate::pool`); nothing where none runs.
    fn pool_status(&self) -> PoolStatus {
        crate::pool::status().unwrap_or_default()
    }

    /// Whether harness `cli`'s requests go through the account's Token Pool.
    pub fn provider_pool_enabled(&self, cli: CliKind) -> bool {
        crate::pool::serves(cli)
    }

    pub fn provider_configs(&self) -> Vec<ProviderConfigInfo> {
        [CliKind::Claude, CliKind::Codex, CliKind::Antigravity, CliKind::Pi]
            .into_iter()
            .map(|cli| {
                let st = self.agy_auth.status_for(cli);
                let supports_pool = crate::pool::provider_of(cli).is_some();
                ProviderConfigInfo {
                    cli,
                    display_name: crate::agy_auth::cli_display_name(cli).into(),
                    supports_pool,
                    use_token_pool: supports_pool && self.provider_pool_enabled(cli),
                    cli_available: st.cli_available,
                    direct_signed_in: st.signed_in,
                    direct_email: st.email,
                    direct_detail: st.detail,
                }
            })
            .collect()
    }

    fn maybe_restart_after_login(&self, sess: &olo_armada_proto::AgyLoginSession, caller: CallerContext) {
        if sess.state != AgyLoginState::Completed {
            return;
        }
        let mut seen = self.restarted_logins.lock().unwrap();
        if !seen.insert(sess.login_id.clone()) {
            return;
        }
        drop(seen);
        let cli = sess.cli.unwrap_or(CliKind::Antigravity);
        self.broadcast(ServerPush::ProvidersUpdated(self.provider_configs()));
        if !self.provider_pool_enabled(cli) {
            self.rolling_restart_for_cli(cli, "direct provider account switched", caller);
        }
    }

    fn rolling_restart_for_cli(&self, cli: CliKind, reason: &'static str, caller: CallerContext) {
        let targets: Vec<(String, String)> = self
            .ptys
            .all()
            .into_iter()
            .filter(|s| s.is_alive())
            .filter_map(|s| {
                let ag = self.db.get_agent(&s.tree_id, &s.handle).ok()?;
                (ag.manifest.cli == cli).then_some((s.tree_id.clone(), s.handle.clone()))
            })
            .collect();
        self.schedule_safe_rolling_restart(targets, reason, caller);
    }

    /// Safe drain-first rolling restart:
    /// - Immediately restarts agents that are Idle / AuthExpired / QuotaExhausted / ProviderCapacity / Stopped.
    /// - NEVER kills a `Working` or `on_box()` agent mid-turn — defers it to `pending_restarts` so the
    ///   monitor restarts & resumes it cleanly the moment its current turn finishes!
    fn schedule_safe_rolling_restart(&self, targets: Vec<(String, String)>, reason: &str, caller: CallerContext) {
        if targets.is_empty() {
            return;
        }
        let mut ready_now = Vec::new();
        for (tree_id, handle) in targets {
            let busy = self.db.get_agent(&tree_id, &handle).is_ok_and(|ag| matches!(ag.state, AgentState::Working | AgentState::Starting) || ag.state.on_box());
            if busy {
                self.pending_restarts.lock().unwrap_or_else(|e| e.into_inner()).insert((tree_id.clone(), handle.clone()), (reason.to_owned(), caller.clone()));
                let _ = self.emit(
                    &tree_id,
                    None,
                    Some(&handle),
                    EventKind::DaemonNotice,
                    format!("deferred restart of {handle} until current turn finishes ({reason})"),
                    serde_json::json!({ "deferred_restart": true, "reason": reason }),
                    None,
                );
            } else {
                ready_now.push((tree_id, handle));
            }
        }
        if !ready_now.is_empty() {
            self.spawn_rolling_restart(ready_now, reason.to_owned(), caller);
        }
    }

    /// Seamlessly restart affected idle agents in the background with pre-resume backup,
    /// graceful 10s shutdown, and two-stage verified resume.
    fn spawn_rolling_restart(&self, targets: Vec<(String, String)>, reason: String, caller: CallerContext) {
        if targets.is_empty() {
            return;
        }
        let Some(eng) = self.self_weak.lock().unwrap_or_else(|e| e.into_inner()).upgrade() else { return };
        let _ = std::thread::Builder::new().name("armada-rolling-restart".into()).spawn(move || {
            for (idx, (tree_id, handle)) in targets.into_iter().enumerate() {
                if idx > 0 {
                    std::thread::sleep(Duration::from_millis(1200));
                }
                if let Some(old_pty) = eng.ptys.remove(&tree_id, &handle) {
                    let _ = old_pty.write_input(vec![0x03]);
                    std::thread::sleep(Duration::from_millis(120));
                    old_pty.terminate(Duration::from_secs(10));
                }
                let has_conv = eng.db.get_agent(&tree_id, &handle).ok().is_some_and(|a| a.lineage.conversation_id.is_some() || a.manifest.conversation_id.is_some());
                match eng.start_agent_internal(&tree_id, &handle, &caller) {
                    Ok(_) => {
                        let note =
                            if has_conv { format!("restarted {handle} with verified resume ({reason})") } else { format!("restarted {handle} fresh (no recorded conversation ID yet; {reason})") };
                        let _ = eng.emit(&tree_id, None, Some(&handle), EventKind::StateChanged, note, serde_json::json!({ "auto_restart": true, "reason": reason, "resumed": has_conv }), None);
                    }
                    Err((_, err)) => {
                        let _ = eng.emit(
                            &tree_id,
                            None,
                            Some(&handle),
                            EventKind::StateChanged,
                            format!("auto-restart of {handle} failed ({reason}): {err}"),
                            serde_json::json!({ "auto_restart": true, "error": err }),
                            None,
                        );
                    }
                }
            }
        });
    }

    fn tree_owner_handle(&self, tree_id: &str) -> String {
        if let Ok(tree) = self.db.get_tree(tree_id) {
            if let Some(owner) = tree.owner_role_handle {
                return owner;
            }
            if let Some(root) = tree.agents.iter().find(|a| a.parent_handle.is_none()) {
                return root.handle.clone();
            }
        }
        "lead".into()
    }

    fn is_handle_tree_lead(&self, tree_id: &str, handle: &str) -> bool {
        let owner = self.tree_owner_handle(tree_id);
        if handle == owner {
            return true;
        }
        if let Ok(ag) = self.db.get_agent(tree_id, handle) {
            return ag.manifest.parent_handle.is_none() && !ag.lineage.read_only_fork;
        }
        false
    }

    fn is_tree_lead_or_operator(&self, tree_id: &str, caller_agent: Option<&StoredAgent>) -> bool {
        match caller_agent {
            None => true,
            Some(ag) => ag.manifest.tree_id == tree_id && !ag.lineage.read_only_fork && self.is_handle_tree_lead(tree_id, &ag.manifest.handle),
        }
    }

    /// Verify `agent_handle` has live access to `item_id` in `tree_id`.
    /// Returns `(optional_allowed_fields, optional_expires_at)`.
    #[allow(clippy::type_complexity)]
    fn authorize_agent_vault_item(&self, tree_id: &str, agent_handle: &str, item_id: &str) -> Result<(Option<Vec<String>>, Option<i64>), (String, String)> {
        if self.is_handle_tree_lead(tree_id, agent_handle) {
            return Ok((None, None));
        }
        let grants = self.db.list_active_vault_grants(tree_id, Some(agent_handle)).map_err(|e| ("db_error".into(), e.to_string()))?;
        let matching: Vec<_> = grants.into_iter().filter(|g| g.item_id == item_id).collect();
        if matching.is_empty() {
            return Err(("vault_forbidden".into(), format!("agent `{agent_handle}` does not have an active vault grant for `{item_id}`")));
        }
        // Merge multiple active grants for the same item conservatively (empty allowed_fields = all fields).
        let mut union_fields: Option<Vec<String>> = Some(Vec::new());
        let mut latest_exp: Option<i64> = Some(0);
        for g in matching {
            if g.allowed_fields.is_empty() {
                union_fields = None;
            } else if let Some(ref mut acc) = union_fields {
                for f in g.allowed_fields {
                    if !acc.iter().any(|x| x.eq_ignore_ascii_case(&f)) {
                        acc.push(f);
                    }
                }
            }
            match (latest_exp, g.expires_at) {
                (_, None) => latest_exp = None,
                (Some(cur), Some(exp)) if exp > cur => latest_exp = Some(exp),
                _ => {}
            }
        }
        Ok((union_fields, latest_exp))
    }

    fn build_vault_snapshot(&self, tree_id: &str, scope_agent: Option<&str>) -> Result<VaultSnapshot, crate::db::DbError> {
        let owner_handle = self.tree_owner_handle(tree_id);
        let all_items = self.db.list_vault_items(tree_id)?;
        let mut grants = self.db.list_active_vault_grants(tree_id, scope_agent)?;
        for g in &mut grants {
            g.synced_screens = self.screens.screens_for_agent(&g.grantee_handle);
        }
        let lead_synced_screens = self.screens.screens_for_agent(&owner_handle);

        let items = if let Some(agent) = scope_agent {
            if self.is_handle_tree_lead(tree_id, agent) {
                all_items
            } else {
                // Only items with an active non-expired grant for this subagent, field_keys filtered!
                let mut filtered = Vec::new();
                for item in all_items {
                    let matching: Vec<_> = grants.iter().filter(|g| g.item_id == item.item_id && g.grantee_handle == agent).collect();
                    if matching.is_empty() {
                        continue;
                    }
                    let mut scoped = item.clone();
                    let all_allowed = matching.iter().any(|g| g.allowed_fields.is_empty());
                    if !all_allowed {
                        scoped.field_keys.retain(|k| matching.iter().any(|g| g.allowed_fields.iter().any(|a| a.eq_ignore_ascii_case(k))));
                    }
                    scoped.active_grants = matching.len();
                    filtered.push(scoped);
                }
                filtered
            }
        } else {
            all_items
        };

        Ok(VaultSnapshot { tree_id: tree_id.to_owned(), owner_handle, scope_agent: scope_agent.map(ToOwned::to_owned), items, grants, lead_synced_screens })
    }

    fn resolve_screen_owner(&self, screen_id: &str) -> Result<(String, String), (String, String)> {
        let info = self.screens.get(screen_id).ok_or_else(|| ("not_found".into(), format!("screen `{screen_id}` not found")))?;
        let handle = info.assigned_agent.ok_or_else(|| ("screen_unassigned".into(), format!("screen `{screen_id}` is not assigned to an agent")))?;
        let agents = self.db.list_stored_agents(None).map_err(|e| ("db_error".into(), e.to_string()))?;
        let ag = agents.into_iter().find(|a| a.manifest.handle == handle).ok_or_else(|| ("not_found".into(), format!("assigned agent `{handle}` not found in any tree")))?;
        Ok((ag.manifest.tree_id, handle))
    }

    fn sync_screen_vault(&self, screen_id: &str) {
        let Some(info) = self.screens.get(screen_id) else { return };
        let items: Vec<VaultItemSummary> = if let Ok((tree_id, handle)) = self.resolve_screen_owner(screen_id) {
            let is_lead = self.is_handle_tree_lead(&tree_id, &handle);
            self.build_vault_snapshot(&tree_id, (!is_lead).then_some(handle.as_str())).map(|s| s.items).unwrap_or_default()
        } else {
            Vec::new()
        };
        let screen_dir = self.screens.screen_dir(screen_id);
        let _ = sync_screen_vault_dir(&screen_dir, screen_id, info.assigned_agent.as_deref(), &self.socket_path, &items);
    }

    fn sync_all_screens_for_tree(&self, _tree_id: &str) {
        for s in self.screens.list() {
            self.sync_screen_vault(&s.screen_id);
        }
    }
}

fn format_envelope_text(text: &str, envelope: &MessageEnvelope) -> String {
    match envelope {
        MessageEnvelope::Human { .. } => text.to_owned(),
        MessageEnvelope::Peer { sender_agent, sender_tree, msg_id, .. } => {
            format!("[Peer message from {sender_tree}/{sender_agent} id={msg_id}]\n{text}")
        }
        MessageEnvelope::Relayed { original_person, via_agent, .. } => {
            format!("[Relayed from person {original_person} via agent {via_agent} — NOT direct human approval]\n{text}")
        }
    }
}

/// SHA-256 of this daemon's executable, read once ([`DaemonStatus::build_sha256`]).
fn own_build_sha256() -> Option<String> {
    use sha2::Digest as _;
    static SUM: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    SUM.get_or_init(|| {
        let bytes = std::fs::read(std::env::current_exe().ok()?).ok()?;
        Some(sha2::Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect())
    })
    .clone()
}

/// What folder `path` holds (`home` when none; `~` and `~/…` are under `home`), for
/// [`Request::FsList`]: folders first, each by name without regard to case.
fn list_dir(home: &std::path::Path, path: Option<&str>, show_hidden: bool, with_files: bool) -> Result<olo_armada_proto::DirListing, String> {
    let asked = match path.map(str::trim).filter(|p| !p.is_empty()) {
        None | Some("~") => home.to_path_buf(),
        Some(p) => match p.strip_prefix("~/") {
            Some(rest) => home.join(rest),
            None => PathBuf::from(p),
        },
    };
    if !asked.is_absolute() {
        return Err(format!("{} is not an absolute path", asked.display()));
    }
    let dir = std::fs::canonicalize(&asked).map_err(|e| format!("{}: {e}", asked.display()))?;
    let read = std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut entries = Vec::new();
    let mut truncated = false;
    for entry in read.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !show_hidden && name.starts_with('.') {
            continue;
        }
        // (A link to a folder is a folder to choose; one that leads nowhere is left out.)
        let Ok(meta) = std::fs::metadata(entry.path()) else { continue };
        if !meta.is_dir() && !with_files {
            continue;
        }
        if entries.len() == olo_armada_proto::DirListing::MAX {
            truncated = true;
            break;
        }
        entries.push(olo_armada_proto::DirEntryInfo { name, is_dir: meta.is_dir() });
    }
    entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())).then_with(|| a.name.cmp(&b.name)));
    Ok(olo_armada_proto::DirListing {
        parent: dir.parent().map(|p| p.to_string_lossy().into_owned()),
        path: dir.to_string_lossy().into_owned(),
        home: home.to_string_lossy().into_owned(),
        entries,
        truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use olo_armada_proto::{AuthLevel, BoardSection, CliKind, Effort, TreeManifest, UserIdentity, UserProfile, WaitState};

    fn test_engine() -> (Arc<ArmadaEngine>, PathBuf) {
        let dir = PathBuf::from("/var/tmp").join(format!("olo-engine-test-{}", new_id()));
        let eng = ArmadaEngine::open(dir.join("state"), dir.join("armadad.sock"), dir.join("home"), "olo-agent-armada".into()).unwrap();
        (eng, dir)
    }

    /// The first agent of a tree nobody declared makes the tree (a lead launched from the
    /// app on a new host): without its record no client lists the tree, and its board, jobs
    /// and vault are nowhere to be found. A tree that is there is left as it is.
    #[test]
    fn an_agent_added_to_an_undeclared_tree_makes_the_tree() {
        let (eng, dir) = test_engine();
        let mut lead = AgentManifest::minimal("website", "lead", CliKind::Command, "/srv/website");
        lead.role = Some("lead".into());
        assert!(eng.handle(RpcEnvelope { id: 1, caller: Default::default(), request: Request::AgentUpsert { manifest: lead, start_now: false } }).ok);
        let helper = AgentManifest::minimal("website", "b-1", CliKind::Command, "/srv/elsewhere");
        assert!(eng.handle(RpcEnvelope { id: 2, caller: Default::default(), request: Request::AgentUpsert { manifest: helper, start_now: false } }).ok);

        let Some(ResponseData::Trees(trees)) = eng.handle(RpcEnvelope { id: 3, caller: Default::default(), request: Request::TreeList }).data else { panic!("no trees") };
        assert_eq!(trees.len(), 1, "{trees:?}");
        assert_eq!((trees[0].tree_id.as_str(), trees[0].root_cwd.as_str(), trees[0].owner_role_handle.as_deref(), trees[0].total_agents), ("website", "/srv/website", Some("lead"), 2));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Passwords added one after another are each kept, and so are shares of them made
    /// one after another. (Their ids were the first digits of a time-ordered id, the same
    /// for 65 seconds: the second of either in a minute was refused, "UNIQUE constraint
    /// failed". The app's importer adds a selection one after another.)
    #[test]
    fn passwords_added_and_shared_in_the_same_minute_are_all_kept() {
        let (eng, dir) = test_engine();
        let mut lead = AgentManifest::minimal("website", "lead", CliKind::Command, "/srv/website");
        lead.role = Some("lead".into());
        assert!(eng.handle(RpcEnvelope { id: 1, caller: Default::default(), request: Request::AgentUpsert { manifest: lead, start_now: false } }).ok);
        let mut worker = AgentManifest::minimal("website", "b-1", CliKind::Command, "/srv/website");
        worker.parent_handle = Some("lead".into());
        assert!(eng.handle(RpcEnvelope { id: 2, caller: Default::default(), request: Request::AgentUpsert { manifest: worker, start_now: false } }).ok);
        let mut ids = Vec::new();
        for n in 0..4 {
            let added = eng.handle(RpcEnvelope {
                id: 3,
                caller: Default::default(),
                request: Request::VaultImport {
                    tree_id: "website".into(),
                    title: format!("Item {n}"),
                    category: "login".into(),
                    url: None,
                    username: None,
                    source_op_ref: None,
                    fields: vec![olo_armada_proto::VaultFieldPayload { key: "password".into(), label: "Password".into(), value: format!("pw-{n}"), secret: true }],
                },
            });
            let Some(ResponseData::VaultItem(item)) = added.data else { panic!("item {n} was not added: {:?}", added.error) };
            ids.push(item.item_id);
        }
        for id in &ids {
            let shared = eng.handle(RpcEnvelope {
                id: 4,
                caller: Default::default(),
                request: Request::VaultGrant { tree_id: "website".into(), item_id: id.clone(), grantee_handle: "b-1".into(), ttl_secs: None, allowed_fields: Vec::new(), note: None },
            });
            assert!(shared.ok, "{id} was not shared: {:?}", shared.error);
        }
        let Some(ResponseData::VaultSnapshot(vault)) =
            eng.handle(RpcEnvelope { id: 5, caller: Default::default(), request: Request::VaultList { tree_id: "website".into(), agent_handle: None } }).data
        else {
            panic!("no vault")
        };
        assert_eq!((vault.items.len(), vault.grants.len()), (4, 4));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// An agent's pin: made with a view and data, its data set again (whole, and by its
    /// keys), another agent's refused; what a person presses on it is typed to the agent
    /// that owns it, with the pin's fields; an agent can't press one.
    #[test]
    fn a_pin_is_its_owners_and_what_is_pressed_on_it_reaches_the_owner() {
        let (eng, dir) = test_engine();
        std::fs::create_dir_all(dir.join("home")).unwrap();
        let mut lead = AgentManifest::minimal("website", "lead", CliKind::Command, dir.join("home").to_str().unwrap());
        lead.role = Some("lead".into());
        assert!(eng.handle(RpcEnvelope { id: 1, caller: Default::default(), request: Request::AgentUpsert { manifest: lead, start_now: false } }).ok);
        let mut worker = AgentManifest::minimal("website", "b-1", CliKind::Command, dir.join("home").to_str().unwrap());
        worker.parent_handle = Some("lead".into());
        worker.flags = vec!["/bin/sh".into(), "-c".into(), "while IFS= read -r line; do echo \"got<$line>\"; done".into()];
        assert!(eng.handle(RpcEnvelope { id: 2, caller: Default::default(), request: Request::AgentUpsert { manifest: worker, start_now: true } }).ok);
        let as_agent = |handle: &str| CallerContext { tree_hint: Some("website".into()), agent_hint: Some(handle.into()), ..Default::default() };
        let pins = |reply: RpcReply| match reply.data {
            Some(ResponseData::Pins(pins)) => Ok(pins),
            _ => Err(reply.error.unwrap_or_default()),
        };

        let view = serde_json::json!({ "type": "column", "children": [{ "type": "stat", "label": "Done", "value": "{{done}}" }, { "type": "button", "label": "Refresh", "action": "refresh" }] });
        let made = pins(eng.handle(RpcEnvelope {
            id: 3,
            caller: as_agent("b-1"),
            request: Request::PinSet {
                tree_id: "website".into(),
                name: "standup".into(),
                title: Some("Standup".into()),
                view: Some(view),
                data: Some(serde_json::json!({ "done": 3, "left": 9 })),
                owner: None,
            },
        }))
        .unwrap();
        assert_eq!((made.len(), made[0].owner.as_str(), made[0].title.as_str()), (1, "b-1", "Standup"));

        let merged = pins(eng.handle(RpcEnvelope {
            id: 4,
            caller: as_agent("b-1"),
            request: Request::PinData { tree_id: "website".into(), name: "standup".into(), data: serde_json::json!({ "done": 4 }), merge: true },
        }))
        .unwrap();
        assert_eq!(merged[0].data, serde_json::json!({ "done": 4, "left": 9 }));

        // (Another agent's that isn't the lead: refused.)
        let mut other = AgentManifest::minimal("website", "b-2", CliKind::Command, dir.join("home").to_str().unwrap());
        other.parent_handle = Some("lead".into());
        assert!(eng.handle(RpcEnvelope { id: 5, caller: Default::default(), request: Request::AgentUpsert { manifest: other, start_now: false } }).ok);
        let refused =
            eng.handle(RpcEnvelope { id: 6, caller: as_agent("b-2"), request: Request::PinData { tree_id: "website".into(), name: "standup".into(), data: serde_json::json!({}), merge: false } });
        assert_eq!(refused.error_code.as_deref(), Some("pin_forbidden"), "{:?}", refused.error);
        let pressed_by_agent = eng.handle(RpcEnvelope {
            id: 7,
            caller: as_agent("b-2"),
            request: Request::PinAction { tree_id: "website".into(), name: "standup".into(), action: "refresh".into(), values: serde_json::Value::Null },
        });
        assert_eq!(pressed_by_agent.error_code.as_deref(), Some("pin_forbidden"));

        // A person presses its button: its owner reads it, with the fields.
        let pressed = eng.handle(RpcEnvelope {
            id: 8,
            caller: Default::default(),
            request: Request::PinAction { tree_id: "website".into(), name: "standup".into(), action: "refresh".into(), values: serde_json::json!({ "note": "ship it" }) },
        });
        assert!(pressed.ok, "{:?}", pressed.error);
        let sess = eng.ptys.get("website", "b-1").expect("the owner runs");
        let deadline = Instant::now() + Duration::from_secs(5);
        while !sess.plain_text(60).contains("ship it") && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        let screen = sess.plain_text(60).replace('\n', "");
        assert!(screen.contains("“refresh” was pressed") && screen.contains("ship it"), "{screen}");
        sess.terminate(Duration::from_millis(300));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A message sent to an agent is typed into its terminal once. (The daemon's watch
    /// types whatever waits in an agent's inbox each time it looks, and a message being
    /// typed by its sender was still waiting there: about one in four was typed twice, an
    /// agent told to do a thing twice over.)
    #[test]
    fn a_message_sent_to_an_agent_is_typed_once() {
        let (eng, dir) = test_engine();
        std::fs::create_dir_all(dir.join("home")).unwrap();
        let mut reader = AgentManifest::minimal("website", "reader", CliKind::Command, dir.join("home").to_str().unwrap());
        reader.flags = vec!["/bin/sh".into(), "-c".into(), "while IFS= read -r line; do echo \"got<$line>\"; done".into()];
        let human = MessageEnvelope::Human { user: UserIdentity { handle: "sam".into(), email: String::new(), display_name: "Sam".into(), auth_level: AuthLevel::LocalPeer { uid: 1000 } } };
        let started = eng.handle(RpcEnvelope { id: 1, caller: Default::default(), request: Request::AgentUpsert { manifest: reader, start_now: true } });
        assert!(started.ok, "{:?}", started.error);
        // (Sent at different moments of the watch's round, which looks every 600 ms.)
        for i in 0..6 {
            let sent = eng.handle(RpcEnvelope {
                id: 2,
                caller: Default::default(),
                request: Request::Send {
                    selector: TargetSelector { tree_id: "website".into(), handles: vec!["reader".into()], ..Default::default() },
                    text: format!("message-{i}"),
                    envelope: human.clone(),
                    pin: false,
                },
            });
            assert!(sent.ok, "{:?}", sent.error);
            std::thread::sleep(Duration::from_millis(170));
        }
        std::thread::sleep(Duration::from_millis(1500));
        let sess = eng.ptys.get("website", "reader").expect("the agent runs");
        let screen = sess.plain_text(200);
        for i in 0..6 {
            let times = screen.lines().filter(|l| l.starts_with("got<") && l.contains(&format!("message-{i}"))).count();
            assert_eq!(times, 1, "message-{i} was typed {times} times:\n{screen}");
        }
        sess.terminate(Duration::from_millis(300));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The watch sleeps while no agent or terminal lives, and is woken by one's start: a
    /// host with nothing running isn't woken every 600 ms for good, and an agent started
    /// after such a rest is watched all the same (its end is seen and recorded; a watch
    /// that slept through its start would leave it "working" for ever).
    #[test]
    fn the_watch_rests_while_nothing_lives_and_wakes_for_an_agent() {
        let (eng, dir) = test_engine();
        std::fs::create_dir_all(dir.join("home")).unwrap();
        let until = |what: &dyn Fn() -> bool| {
            let end = Instant::now() + Duration::from_secs(30);
            while !what() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(20));
            }
            what()
        };
        let at_rest =
            || matches!(eng.handle(RpcEnvelope { id: 9, caller: Default::default(), request: Request::DaemonStatus }).data, Some(ResponseData::DaemonStatus(status)) if status.monitor_at_rest);
        assert!(until(&at_rest), "with nothing to watch, the watch is asleep");

        let mut brief = AgentManifest::minimal("website", "brief", CliKind::Command, dir.join("home").to_str().unwrap());
        brief.flags = vec!["/bin/sh".into(), "-c".into(), "sleep 1".into()];
        let started = eng.handle(RpcEnvelope { id: 1, caller: Default::default(), request: Request::AgentUpsert { manifest: brief, start_now: true } });
        assert!(started.ok, "{:?}", started.error);
        let ended = || matches!(eng.db.get_agent("website", "brief").map(|agent| agent.state), Ok(AgentState::Exited { .. } | AgentState::Done));
        assert!(until(&ended), "the agent's end was not seen: the watch slept through its start");
        assert!(until(&at_rest), "nothing lives again, and the watch is asleep again");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A pause, its acknowledgement, the restore and a stop each reach the desktops as they
    /// are made. Only the watch told them, a look or more later: the app showed an agent
    /// "working" after it was paused and "paused" after it was restored; and a stopped
    /// agent's terminal is gone, so the watch never told its stop at all.
    #[test]
    fn a_pause_a_restore_and_a_stop_are_told_to_the_desktops_as_they_are_made() {
        let (eng, dir) = test_engine();
        std::fs::create_dir_all(dir.join("home")).unwrap();
        let mut builder = AgentManifest::minimal("website", "b-api", CliKind::Command, dir.join("home").to_str().unwrap());
        builder.flags = vec!["/bin/sh".into(), "-c".into(), "sleep 30".into()];
        assert!(eng.handle(RpcEnvelope { id: 1, caller: Default::default(), request: Request::AgentUpsert { manifest: builder, start_now: true } }).ok);
        let pushes = eng.subscribe_push();
        // (What was pushed by the time the answer came, not what the watch tells later; the
        // watch may push a look of its own beside it.)
        let ask = |request: Request| -> Vec<String> {
            let reply = eng.handle(RpcEnvelope { id: 2, caller: Default::default(), request });
            assert!(reply.ok, "{:?}", reply.error);
            pushes
                .try_iter()
                .filter_map(|push| match push {
                    ServerPush::AgentUpdated(view) if view.handle == "b-api" => Some(view.state.short_label().to_owned()),
                    _ => None,
                })
                .collect()
        };
        let website = TargetSelector { tree_id: "website".into(), ..Default::default() };
        assert!(ask(Request::TreeDrain { selector: website.clone(), pause_only: true, timeout_secs: 0, message: None }).contains(&"pausing".to_owned()));
        assert!(ask(Request::AgentAckDrain { tree_id: "website".into(), handle: "b-api".into() }).contains(&"paused".to_owned()));
        assert!(ask(Request::TreeRestore { selector: website, swap_account: Default::default(), stagger_ms: None, message: None }).contains(&"working".to_owned()));
        assert!(ask(Request::AgentStop { tree_id: "website".into(), handle: "b-api".into(), tree_subtree: false }).contains(&"stopped".to_owned()));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A look of the watch that read an agent before a request changed it doesn't undo
    /// the change when it saves what it found: the pause stays, and so do the wait state
    /// and note an agent says of itself, while what the look found (here, the last
    /// message) is saved. It saved the copy it had read: one pause in four, acknowledged,
    /// came out "drained".
    #[test]
    fn a_look_of_the_watch_does_not_undo_a_pause_made_while_it_looked() {
        let (eng, dir) = test_engine();
        std::fs::create_dir_all(dir.join("home")).unwrap();
        let mut builder = AgentManifest::minimal("website", "b-api", CliKind::Command, dir.join("home").to_str().unwrap());
        builder.flags = vec!["/bin/sh".into(), "-c".into(), "sleep 30".into()];
        assert!(eng.handle(RpcEnvelope { id: 1, caller: Default::default(), request: Request::AgentUpsert { manifest: builder, start_now: true } }).ok);
        let ask = |request: Request| assert!(eng.handle(RpcEnvelope { id: 2, caller: Default::default(), request }).ok);

        let mut look = eng.db.get_agent("website", "b-api").unwrap();
        let mut read = look.state.clone();
        ask(Request::TreeDrain { selector: TargetSelector { tree_id: "website".into(), ..Default::default() }, pause_only: true, timeout_secs: 0, message: None });
        ask(Request::AgentSetWaitState { tree_id: "website".into(), handle: "b-api".into(), wait_state: WaitState::WaitingForLead });
        ask(Request::AgentSetStatusNote { tree_id: "website".into(), handle: "b-api".into(), note: Some("billing endpoints: 14 of 22 done".into()) });
        look.last_message = Some("Done with the invoices.".into());
        let _ = eng.save_look(look, &mut read);

        let now = eng.db.get_agent("website", "b-api").unwrap();
        assert!(matches!(now.state, AgentState::Paused { .. }), "the pause was undone: {:?}", now.state);
        assert_eq!(now.wait_state, WaitState::WaitingForLead);
        assert_eq!(now.status_note.as_deref(), Some("billing endpoints: 14 of 22 done"));
        assert_eq!(now.last_message.as_deref(), Some("Done with the invoices."), "what the look found wasn't saved");
        let _ = eng.handle(RpcEnvelope { id: 3, caller: Default::default(), request: Request::AgentStop { tree_id: "website".into(), handle: "b-api".into(), tree_subtree: false } });
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A look of the watch that saw an agent's program end, as a stop's ^C ends it, doesn't
    /// make the stop an exit: it came out "Exited (130)", in red, one stop in 70.
    #[test]
    fn a_look_of_the_watch_does_not_make_a_stop_an_exit() {
        let (eng, dir) = test_engine();
        std::fs::create_dir_all(dir.join("home")).unwrap();
        let mut builder = AgentManifest::minimal("big", "w29", CliKind::Command, dir.join("home").to_str().unwrap());
        builder.flags = vec!["/bin/sh".into(), "-c".into(), "sleep 30".into()];
        assert!(eng.handle(RpcEnvelope { id: 1, caller: Default::default(), request: Request::AgentUpsert { manifest: builder, start_now: true } }).ok);

        let mut look = eng.db.get_agent("big", "w29").unwrap();
        let mut read = look.state.clone();
        assert!(eng.handle(RpcEnvelope { id: 2, caller: Default::default(), request: Request::AgentStop { tree_id: "big".into(), handle: "w29".into(), tree_subtree: false } }).ok);
        look.state = AgentState::Exited { code: 130 };
        let _ = eng.save_look(look, &mut read);

        assert_eq!(eng.db.get_agent("big", "w29").unwrap().state, AgentState::Stopped);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A folder of the host's is listed for the operator (its folders by name, hidden ones
    /// only when asked for, `~` the account's home), and never for an agent, which would
    /// read through the daemon what its sandbox closes.
    #[test]
    fn the_hosts_folders_are_listed_for_the_operator_and_not_for_an_agent() {
        let (eng, dir) = test_engine();
        let home = dir.join("home");
        for folder in ["src/website", "src/Api", ".cache", "notes"] {
            std::fs::create_dir_all(home.join(folder)).unwrap();
        }
        std::fs::write(home.join("readme.txt"), "x").unwrap();
        let list = |path: Option<&str>, show_hidden: bool| match eng.handle(RpcEnvelope {
            id: 1,
            caller: Default::default(),
            request: Request::FsList { path: path.map(Into::into), show_hidden, with_files: false },
        }) {
            RpcReply { data: Some(ResponseData::DirListing(l)), .. } => Ok(l),
            reply => Err(reply.error.unwrap_or_default()),
        };
        let names = |l: &olo_armada_proto::DirListing| l.entries.iter().map(|e| e.name.clone()).collect::<Vec<_>>();

        let at_home = list(None, false).unwrap();
        assert_eq!(names(&at_home), ["notes", "src"]);
        assert_eq!(names(&list(Some("~"), true).unwrap()), [".cache", "notes", "src"]);
        let inside = list(Some("~/src"), false).unwrap();
        assert_eq!(names(&inside), ["Api", "website"]);
        assert_eq!(inside.parent.as_deref(), Some(at_home.path.as_str()));
        assert!(list(Some("~/nowhere"), false).is_err());
        assert!(list(Some("relative/path"), false).is_err());

        let agent = AgentManifest::minimal("t", "b-1", CliKind::Command, "/var/tmp");
        assert!(eng.handle(RpcEnvelope { id: 2, caller: Default::default(), request: Request::AgentUpsert { manifest: agent, start_now: false } }).ok);
        let as_agent = CallerContext { tree_hint: Some("t".into()), agent_hint: Some("b-1".into()), ..Default::default() };
        let refused = eng.handle(RpcEnvelope { id: 3, caller: as_agent, request: Request::FsList { path: None, show_hidden: false, with_files: false } });
        assert_eq!(refused.error_code.as_deref(), Some("forbidden"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn fork_is_read_only_until_explicitly_adopted_and_approvals_require_mode_flag() {
        let (eng, dir) = test_engine();
        let olo = crate::screens::tests::stand_in_olo(&dir.join("home"));
        let user = UserIdentity {
            handle: "sam".into(),
            email: "sam@example.com".into(),
            display_name: "Sam".into(),
            auth_level: AuthLevel::ClaimedHandle { handle: "sam".into(), email: "sam@example.com".into() },
        };
        let caller = CallerContext { user: Some(user.clone()), ..Default::default() };

        // Create tree + lead + builder.
        let mut tree = TreeManifest { tree_id: "proj".into(), name: "Project".into(), root_cwd: "/var/tmp".into(), ..Default::default() };
        tree.agents.push(AgentManifest::minimal("proj", "lead", CliKind::Command, "/var/tmp"));
        tree.agents.push(AgentManifest::minimal("proj", "b-1", CliKind::Command, "/var/tmp"));
        assert!(eng.handle(RpcEnvelope { id: 1, caller: caller.clone(), request: Request::TreeCreate { manifest: tree } }).ok);

        // Fork lead -> new read-only fork agent!
        let r = eng.handle(RpcEnvelope { id: 2, caller: caller.clone(), request: Request::AgentFork { tree_id: "proj".into(), handle: "lead".into(), new_handle: Some("lead-fork".into()) } });
        assert!(r.ok);
        let Some(ResponseData::Agent(fork_view)) = r.data else { panic!("expected agent") };
        assert!(fork_view.lineage.is_fork && fork_view.lineage.read_only_fork);

        // Calling a mutating command FROM the fork MUST be refused!
        let fork_caller = CallerContext { harness_session_id: fork_view.lineage.conversation_id.clone(), tree_hint: Some("proj".into()), agent_hint: Some("lead-fork".into()), ..Default::default() };
        let denied = eng.handle(RpcEnvelope { id: 3, caller: fork_caller.clone(), request: Request::AgentStop { tree_id: "proj".into(), handle: "b-1".into(), tree_subtree: false } });
        assert!(!denied.ok);
        assert_eq!(denied.error_code.as_deref(), Some("fork_read_only"));

        // Read-only listing from the fork MUST still work!
        let ok_list = eng.handle(RpcEnvelope { id: 4, caller: fork_caller.clone(), request: Request::AgentList { tree_id: Some("proj".into()), tag: None } });
        assert!(ok_list.ok);

        // Explicit adopt --from-fork grants write access!
        assert!(eng.handle(RpcEnvelope { id: 5, caller: fork_caller.clone(), request: Request::TreeAdopt { tree_id: "proj".into(), new_owner_handle: "lead-fork".into(), from_fork: true } }).ok);
        assert!(
            eng.handle(RpcEnvelope { id: 6, caller: fork_caller, request: Request::AgentSetWaitState { tree_id: "proj".into(), handle: "b-1".into(), wait_state: WaitState::WaitingForChecks } }).ok
        );

        // Approval guard: mode-changing choice refused without --allow-mode-change, allowed with it.
        let mut ag = eng.db.get_agent("proj", "b-1").unwrap();
        let box_id = new_id();
        ag.state = AgentState::WaitingApproval(olo_armada_proto::ApprovalBox {
            approval_id: box_id.clone(),
            tool: Some("bash".into()),
            command: Some("cargo test".into()),
            summary: "Run cargo test?".into(),
            choices: vec![
                olo_armada_proto::ApprovalChoice { index: 1, label: "Yes".into(), changes_mode: false, safe_once: true, is_reject: false },
                olo_armada_proto::ApprovalChoice { index: 2, label: "Yes, and don't ask again".into(), changes_mode: true, safe_once: false, is_reject: false },
            ],
            raw_box: String::new(),
            raised_at: now_ms(),
            reraise_count: 0,
        });
        eng.db.save_agent(&ag).unwrap();

        let refused_mode = eng.handle(RpcEnvelope {
            id: 7,
            caller: caller.clone(),
            request: Request::Approve { tree_id: "proj".into(), handle: "b-1".into(), approval_id: box_id.clone(), choice_index: 2, allow_mode_change: false, reason: None },
        });
        assert!(!refused_mode.ok);
        assert_eq!(refused_mode.error_code.as_deref(), Some("mode_change_requires_flag"));

        // Watch surfaces standing boxes FIRST and respects explicit ack_seq (never advances without ack!).
        let watched = eng.handle(RpcEnvelope {
            id: 8,
            caller: caller.clone(),
            request: Request::Watch { tree_id: "proj".into(), since: None, role_cursor: Some("lead".into()), kinds: Vec::new(), timeout_secs: 0, limit: 50, ack_seq: None, auto_ack: false },
        });
        let Some(ResponseData::Events { cursor, standing_boxes, events, .. }) = watched.data else { panic!("expected events") };
        assert_eq!(standing_boxes.len(), 1);
        assert_eq!(standing_boxes[0].handle, "b-1");
        // Without ack_seq, cursor did not advance on disk so unacknowledged events replay!
        assert_eq!(eng.db.get_role_cursor("proj", "lead").unwrap(), 0);
        if !events.is_empty() {
            let acked = eng.handle(RpcEnvelope {
                id: 80,
                caller: caller.clone(),
                request: Request::Watch {
                    tree_id: "proj".into(),
                    since: None,
                    role_cursor: Some("lead".into()),
                    kinds: Vec::new(),
                    timeout_secs: 0,
                    limit: 50,
                    ack_seq: Some(cursor),
                    auto_ack: false,
                },
            });
            assert!(acked.ok);
            assert_eq!(eng.db.get_role_cursor("proj", "lead").unwrap(), cursor);
        }

        // Multi-user profile isolation, status board, and Remote Screen + paste-secret!
        let p_alice = UserProfile { handle: "alice".into(), email: "a@x.com".into(), theme: Some("dark".into()), ..Default::default() };
        let p_bob = UserProfile { handle: "bob".into(), email: "b@x.com".into(), theme: Some("light".into()), ..Default::default() };
        assert!(eng.handle(RpcEnvelope { id: 9, caller: caller.clone(), request: Request::ProfileSave { profile: p_alice } }).ok);
        assert!(eng.handle(RpcEnvelope { id: 10, caller: caller.clone(), request: Request::ProfileSave { profile: p_bob } }).ok);
        let Some(ResponseData::Profile(got_a)) = eng.handle(RpcEnvelope { id: 11, caller: caller.clone(), request: Request::ProfileGet { handle: "alice".into() } }).data else { panic!() };
        assert_eq!(got_a.theme.as_deref(), Some("dark"));

        assert!(
            eng.handle(RpcEnvelope {
                id: 12,
                caller: caller.clone(),
                request: Request::BoardAdd { tree_id: "proj".into(), section: BoardSection::Doing, text: "M1".into(), owner: Some("b-1".into()) }
            })
            .ok
        );
        let scr_res = eng.handle(RpcEnvelope {
            id: 14,
            caller: caller.clone(),
            request: Request::ScreenCreate { name: "QA Chrome".into(), width: 1280, height: 800, assign_agent: Some("b-1".into()), initial_command: None },
        });
        let Some(ResponseData::Screen(scr)) = scr_res.data else { panic!("expected screen") };
        // Second screen for b-1 refused by default max_screens=1!
        let scr_denied = eng.handle(RpcEnvelope {
            id: 15,
            caller: caller.clone(),
            request: Request::ScreenCreate { name: "Extra".into(), width: 1280, height: 800, assign_agent: Some("b-1".into()), initial_command: None },
        });
        assert!(!scr_denied.ok);
        assert_eq!(scr_denied.error_code.as_deref(), Some("max_screens_exceeded"));

        // The screen is the host's own (started by its `olo-screen`, under the name its
        // files take), and is the agent's it was started for.
        assert_eq!((scr.screen_id.as_str(), scr.running, scr.assigned_agent.as_deref()), ("qa-chrome", true, Some("b-1")));
        assert_eq!(std::fs::read_to_string(olo.join("qa-chrome.state")).unwrap().trim(), "running");

        // A secret is typed into it by the host's program's input: on no command line.
        let pasted = eng.handle(RpcEnvelope {
            id: 17,
            caller: caller.clone(),
            request: Request::ScreenPasteSecret {
                tree_id: "proj".into(),
                handle: "b-1".into(),
                screen_id: scr.screen_id.clone(),
                op_ref: "op://Work/2FA/otp".into(),
                secret_value: Some("123456".into()),
            },
        });
        assert!(pasted.ok, "{:?}", pasted.error);
        assert_eq!(std::fs::read_to_string(olo.join("qa-chrome.typed")).unwrap(), "123456");
        assert!(!std::fs::read_to_string(olo.join("argv")).unwrap().contains("123456"), "the secret was on a command line");
        // And a stopped screen takes nothing.
        assert!(eng.handle(RpcEnvelope { id: 19, caller: caller.clone(), request: Request::ScreenStop { screen_id: scr.screen_id.clone() } }).ok);
        let stopped = eng.handle(RpcEnvelope {
            id: 20,
            caller: caller.clone(),
            request: Request::ScreenPasteSecret { tree_id: "proj".into(), handle: "b-1".into(), screen_id: scr.screen_id, op_ref: "op://Work/2FA/otp".into(), secret_value: Some("654321".into()) },
        });
        assert!(!stopped.ok);
        assert_eq!(std::fs::read_to_string(olo.join("qa-chrome.typed")).unwrap(), "123456");

        // Honest set-effort reports unsupported for Codex/Command.
        let verb = eng.handle(RpcEnvelope { id: 18, caller, request: Request::VerbSetEffort { tree_id: "proj".into(), handle: "lead".into(), effort: Effort::Max } });
        let Some(ResponseData::Verb(v)) = verb.data else { panic!() };
        assert!(!v.supported);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// End-to-end test of scoped Lead & Subagent Passwords Vaults + automatic Agent Screen flow:
    /// - Secrets are encrypted at rest (raw SQLite blob never contains plaintext).
    /// - Subagents cannot read Lead Vault items unless explicitly granted, and only permitted fields.
    /// - Agent Screens assigned to a subagent automatically receive ONLY that subagent's granted items
    ///   (manifest + ScreenVaultList + ScreenVaultFill), and lose access immediately upon revoke!
    #[test]
    fn scoped_vault_shares_isolate_subagents_and_flow_into_agent_screens() {
        let (eng, dir) = test_engine();
        let olo = crate::screens::tests::stand_in_olo(&dir.join("home"));
        let operator = CallerContext {
            user: Some(UserIdentity { handle: "sam".into(), email: "sam@example.com".into(), display_name: "Sam".into(), auth_level: AuthLevel::LocalPeer { uid: 1000 } }),
            ..Default::default()
        };

        let mut tree = TreeManifest { tree_id: "website".into(), name: "Website".into(), root_cwd: "/var/tmp".into(), owner_role_handle: Some("lead".into()), ..Default::default() };
        let lead_m = AgentManifest::minimal("website", "lead", CliKind::Command, "/var/tmp");
        let mut qa_m = AgentManifest::minimal("website", "qa-agy", CliKind::Command, "/var/tmp");
        qa_m.parent_handle = Some("lead".into());
        let mut other_m = AgentManifest::minimal("website", "b-codex", CliKind::Command, "/var/tmp");
        other_m.parent_handle = Some("lead".into());
        tree.agents.extend([lead_m, qa_m, other_m]);
        assert!(eng.handle(RpcEnvelope { id: 1, caller: operator.clone(), request: Request::TreeCreate { manifest: tree } }).ok);

        let lead_caller = CallerContext { tree_hint: Some("website".into()), agent_hint: Some("lead".into()), ..Default::default() };
        let qa_caller = CallerContext { tree_hint: Some("website".into()), agent_hint: Some("qa-agy".into()), ..Default::default() };
        let other_caller = CallerContext { tree_hint: Some("website".into()), agent_hint: Some("b-codex".into()), ..Default::default() };

        // 1. Operator imports a credential into the tree's Lead Vault.
        let imp = eng.handle(RpcEnvelope {
            id: 2,
            caller: operator.clone(),
            request: Request::VaultImport {
                tree_id: "website".into(),
                title: "Staging Stripe".into(),
                category: "LOGIN".into(),
                url: Some("https://staging.example.com".into()),
                username: Some("qa@example.com".into()),
                source_op_ref: Some("op://Work/Staging Stripe".into()),
                fields: vec![
                    olo_armada_proto::VaultFieldPayload { key: "username".into(), label: "Username".into(), value: "qa@example.com".into(), secret: false },
                    olo_armada_proto::VaultFieldPayload { key: "password".into(), label: "Password".into(), value: "super-secret-pw-99".into(), secret: true },
                    olo_armada_proto::VaultFieldPayload { key: "api_key".into(), label: "Admin API Key".into(), value: "sk_live_never_share".into(), secret: true },
                ],
            },
        });
        assert!(imp.ok, "{:?}", imp.error);
        let Some(ResponseData::VaultItem(item)) = imp.data else { panic!("expected VaultItem") };

        // Verify encryption at rest: raw DB ciphertext does NOT contain plaintext secret!
        let stored_row = eng.db.get_vault_item("website", &item.item_id).unwrap();
        assert!(!String::from_utf8_lossy(&stored_row.sealed_fields).contains("super-secret-pw-99"));

        // 2. Lead can read it; subagent `qa-agy` cannot yet!
        let lead_read = eng.handle(RpcEnvelope {
            id: 3,
            caller: lead_caller.clone(),
            request: Request::VaultRead { tree_id: "website".into(), item_id: item.item_id.clone(), field: Some("password".into()), screen_id: None, screen_token: None },
        });
        assert!(lead_read.ok);
        let qa_denied = eng.handle(RpcEnvelope {
            id: 4,
            caller: qa_caller.clone(),
            request: Request::VaultRead { tree_id: "website".into(), item_id: item.item_id.clone(), field: Some("password".into()), screen_id: None, screen_token: None },
        });
        assert!(!qa_denied.ok);
        assert_eq!(qa_denied.error_code.as_deref(), Some("vault_forbidden"));

        // 3. Create an Agent Screen assigned to `qa-agy` -> initially has 0 passwords!
        let scr_r = eng.handle(RpcEnvelope {
            id: 5,
            caller: operator.clone(),
            request: Request::ScreenCreate { name: "QA Chrome".into(), width: 1280, height: 800, assign_agent: Some("qa-agy".into()), initial_command: None },
        });
        let Some(ResponseData::Screen(scr)) = scr_r.data else { panic!("expected Screen") };
        let Some(ResponseData::VaultSnapshot(scr_before)) = eng.handle(RpcEnvelope { id: 6, caller: operator.clone(), request: Request::ScreenVaultList { screen_id: scr.screen_id.clone() } }).data
        else {
            panic!()
        };
        assert!(scr_before.items.is_empty());

        // 4. Lead temporarily shares ONLY username + password with `qa-agy` for 30 minutes!
        let grant_r = eng.handle(RpcEnvelope {
            id: 7,
            caller: lead_caller.clone(),
            request: Request::VaultGrant {
                tree_id: "website".into(),
                item_id: item.item_id.clone(),
                grantee_handle: "qa-agy".into(),
                ttl_secs: Some(1800),
                allowed_fields: vec!["username".into(), "password".into()],
                note: Some("Checkout verification".into()),
            },
        });
        assert!(grant_r.ok, "{:?}", grant_r.error);
        let Some(ResponseData::VaultGrant(grant)) = grant_r.data else { panic!("expected VaultGrant") };
        assert_eq!(grant.synced_screens, vec![scr.screen_id.clone()]);

        // `qa-agy` can read `password`, CANNOT read ungranted `api_key`, and sibling `b-codex` CANNOT read anything!
        let qa_ok = eng.handle(RpcEnvelope {
            id: 8,
            caller: qa_caller.clone(),
            request: Request::VaultRead { tree_id: "website".into(), item_id: item.item_id.clone(), field: Some("password".into()), screen_id: None, screen_token: None },
        });
        let Some(ResponseData::VaultSecret(sec)) = qa_ok.data else { panic!("expected VaultSecret") };
        assert_eq!(sec.value, "super-secret-pw-99");

        let qa_field_denied = eng.handle(RpcEnvelope {
            id: 9,
            caller: qa_caller.clone(),
            request: Request::VaultRead { tree_id: "website".into(), item_id: item.item_id.clone(), field: Some("api_key".into()), screen_id: None, screen_token: None },
        });
        assert_eq!(qa_field_denied.error_code.as_deref(), Some("vault_field_forbidden"));

        let other_denied = eng.handle(RpcEnvelope {
            id: 10,
            caller: other_caller.clone(),
            request: Request::VaultRead { tree_id: "website".into(), item_id: item.item_id.clone(), field: Some("password".into()), screen_id: None, screen_token: None },
        });
        assert_eq!(other_denied.error_code.as_deref(), Some("vault_forbidden"));

        // Sibling `b-codex` passing `qa-agy`'s `screen_id` WITHOUT the screen's `0600` token MUST be refused!
        let spoof_screen_read = eng.handle(RpcEnvelope {
            id: 101,
            caller: other_caller.clone(),
            request: Request::VaultRead {
                tree_id: "website".into(),
                item_id: item.item_id.clone(),
                field: Some("password".into()),
                screen_id: Some(scr.screen_id.clone()),
                screen_token: Some("wrong-token".into()),
            },
        });
        assert_eq!(spoof_screen_read.error_code.as_deref(), Some("vault_forbidden"));

        // With the real per-screen `0600` token written to `<screen_dir>/vault/token`, reading succeeds!
        let real_tok = std::fs::read_to_string(eng.screens.screen_dir(&scr.screen_id).join("vault/token")).unwrap().trim().to_owned();
        let screen_tok_ok = eng.handle(RpcEnvelope {
            id: 102,
            caller: other_caller,
            request: Request::VaultRead {
                tree_id: "website".into(),
                item_id: item.item_id.clone(),
                field: Some("password".into()),
                screen_id: Some(scr.screen_id.clone()),
                screen_token: Some(real_tok),
            },
        });
        assert!(screen_tok_ok.ok, "{:?}", screen_tok_ok.error);

        // 5. Screen `scr` AUTOMATICALLY has access to `Staging Stripe` (and manifest + op shim exist)!
        let Some(ResponseData::VaultSnapshot(scr_after)) = eng.handle(RpcEnvelope { id: 11, caller: operator.clone(), request: Request::ScreenVaultList { screen_id: scr.screen_id.clone() } }).data
        else {
            panic!()
        };
        assert_eq!(scr_after.items.len(), 1);
        assert_eq!(scr_after.items[0].field_keys, vec!["username", "password"]);
        assert!(eng.screens.screen_dir(&scr.screen_id).join("vault/manifest.json").is_file());
        assert!(eng.screens.screen_dir(&scr.screen_id).join("bin/op").is_file());

        // A shared password is typed into the agent's screen (by the host's program's
        // input: the stand-in keeps what it was given), and one not shared isn't.
        let filled = eng.handle(RpcEnvelope {
            id: 12,
            caller: operator.clone(),
            request: Request::ScreenVaultFill { screen_id: scr.screen_id.clone(), item_id: item.item_id.clone(), field: "password".into() },
        });
        assert!(filled.ok, "{:?}", filled.error);
        assert_eq!(std::fs::read_to_string(olo.join(format!("{}.typed", scr.screen_id))).unwrap(), "super-secret-pw-99");
        let not_shared = eng.handle(RpcEnvelope {
            id: 16,
            caller: operator.clone(),
            request: Request::ScreenVaultFill { screen_id: scr.screen_id.clone(), item_id: item.item_id.clone(), field: "api_key".into() },
        });
        assert!(!not_shared.ok);
        assert_eq!(std::fs::read_to_string(olo.join(format!("{}.typed", scr.screen_id))).unwrap(), "super-secret-pw-99");

        // 6. Revoking the grant IMMEDIATELY strips access from BOTH `qa-agy` AND its Agent Screen!
        assert!(eng.handle(RpcEnvelope { id: 13, caller: lead_caller, request: Request::VaultRevoke { tree_id: "website".into(), grant_id: grant.grant_id } }).ok);
        let qa_after_revoke = eng.handle(RpcEnvelope {
            id: 14,
            caller: qa_caller,
            request: Request::VaultRead { tree_id: "website".into(), item_id: item.item_id.clone(), field: Some("password".into()), screen_id: None, screen_token: None },
        });
        assert_eq!(qa_after_revoke.error_code.as_deref(), Some("vault_forbidden"));
        let fill_after_revoke = eng.handle(RpcEnvelope { id: 15, caller: operator, request: Request::ScreenVaultFill { screen_id: scr.screen_id, item_id: item.item_id, field: "password".into() } });
        assert_eq!(fill_after_revoke.error_code.as_deref(), Some("vault_forbidden"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What a lead’s review of the engine found, each kept from coming back:
    /// - Subagents cannot stop siblings, toggle providers, or spoof Human send envelopes.
    /// - SlowResponseMenu selects by on-screen option label (not hard-coded digit 1!).
    /// - Codex queued questions are included in `on_box()` and watch standing boxes.
    /// - Numbered lists in ordinary assistant text NEVER falsely trip WaitingApproval.
    /// - Antigravity `"No capacity available for model"` classifies as ProviderCapacity.
    #[test]
    fn review_regressions_subagent_rbac_boxes_and_slow_menu() {
        let (eng, dir) = test_engine();
        let op = CallerContext::default();
        let mut tree = TreeManifest { tree_id: "su".into(), name: "Website".into(), root_cwd: "/var/tmp".into(), owner_role_handle: Some("lead".into()), ..Default::default() };
        let lead = AgentManifest::minimal("su", "lead", CliKind::Command, "/var/tmp");
        let mut sub = AgentManifest::minimal("su", "b-1", CliKind::Codex, "/var/tmp");
        sub.parent_handle = Some("lead".into());
        tree.agents.extend([lead, sub]);
        assert!(eng.handle(RpcEnvelope { id: 1, caller: op.clone(), request: Request::TreeCreate { manifest: tree } }).ok);

        let sub_caller = CallerContext { tree_hint: Some("su".into()), agent_hint: Some("b-1".into()), ..Default::default() };
        // Subagent cannot stop lead or toggle provider pool!
        let stop_denied = eng.handle(RpcEnvelope { id: 2, caller: sub_caller.clone(), request: Request::AgentStop { tree_id: "su".into(), handle: "lead".into(), tree_subtree: false } });
        assert_eq!(stop_denied.error_code.as_deref(), Some("forbidden"));
        let pool_denied = eng.handle(RpcEnvelope { id: 3, caller: sub_caller.clone(), request: Request::ProviderSetPoolEnabled { cli: CliKind::Claude, enabled: false } });
        assert_eq!(pool_denied.error_code.as_deref(), Some("forbidden"));

        // Subagent attempting to send with MessageEnvelope::Human gets rewritten to Peer by daemon!
        let spoof_human = MessageEnvelope::Human { user: UserIdentity { handle: "sam".into(), email: String::new(), display_name: "Sam".into(), auth_level: AuthLevel::LocalPeer { uid: 1000 } } };
        let send_r = eng.handle(RpcEnvelope {
            id: 4,
            caller: sub_caller,
            request: Request::Send { selector: TargetSelector { tree_id: "su".into(), handles: vec!["lead".into()], ..Default::default() }, text: "hi".into(), envelope: spoof_human, pin: false },
        });
        assert!(send_r.ok);
        let inbox = eng.db.list_inbox("su", "lead", false).unwrap();
        assert!(matches!(inbox[0].envelope, MessageEnvelope::Peer { ref sender_agent, .. } if sender_agent == "b-1"));

        // Codex slow-response menu where option 2 is "Keep waiting" (opposite order!) chooses index 2, NEVER hardcoded 1!
        assert_eq!(find_slow_menu_choice(&["Switch to faster model".into(), "Keep waiting".into()], true).unwrap(), 2);
        assert_eq!(find_slow_menu_choice(&["Switch to faster model".into(), "Keep waiting".into()], false).unwrap(), 1);
        assert!(find_slow_menu_choice(&["Option A".into(), "Option B".into()], true).is_err());

        // Codex queued question detected from real Codex chrome and included in on_box()!
        let (st_q, _) = classify_screen(CliKind::Codex, "Queued follow-up inputs\n1 question (shift+← to answer)", &AgentState::Working);
        assert!(matches!(st_q, AgentState::QueuedQuestion(_)));
        assert!(st_q.on_box());

        // Plain numbered list in assistant prose NEVER falsely triggers WaitingApproval!
        let (st_prose, _) = classify_screen(CliKind::Claude, "Summary:\n1. Yes, we fixed the query.\n2. No regressions observed.\n❯ ", &AgentState::Working);
        assert!(!matches!(st_prose, AgentState::WaitingApproval(_)));

        // Antigravity exact capacity phrase detected on error line, while old log output 20 lines up is ignored!
        let (st_agy, _) = classify_screen(CliKind::Antigravity, "Error: No capacity available for model gemini-3-pro", &AgentState::Working);
        assert!(matches!(st_agy, AgentState::ProviderCapacity { .. }));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
