//! Owner-only SQLite (WAL) durable store for Olo Agent Armada.
//!
//! Stores project-owned trees, agent manifests & live states, monotonic event
//! log, role-bound watch cursors, per-agent durable inboxes (with pinned items),
//! status boards, daemon jobs, resource slots, per-user view profiles, offline
//! notification queues, audit records, Token Pool accounts, and remote screens.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use olo_armada_proto::{
    AgentManifest, AgentState, AgentView, ArmadaEvent, BoardEntry, BoardSection, DeliveryRoad, EventKind, InboxItem, InboxKind, JobRecord, MessageEnvelope, QueuedNotification, RemoteScreenInfo, ResourceStats, SessionLineage,
    SlotInfo, TreeManifest, TreeSummary, UsageStats, UserIdentity, UserProfile, VaultItemSummary, WaitState, new_id, now_ms,
};
use olo_sync::Mutex;
use rusqlite::{Connection, OptionalExtension, params};

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("sqlite error: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("already there: {0}")]
    Exists(String),
}

pub struct Db {
    path: PathBuf,
    conn: Mutex<Connection>,
    /// The time the last agent was saved at: each save's is later than the last (two in one
    /// millisecond had one time, and which was newer couldn't be told).
    last_saved: std::sync::atomic::AtomicI64,
}

/// Persisted encrypted Passwords Vault item row (metadata + XChaCha20-Poly1305 ciphertext).
#[derive(Clone, Debug)]
pub struct StoredVaultItem {
    pub summary: VaultItemSummary,
    pub sealed_fields: Vec<u8>,
    /// The agent that added it, by its id (none: a person, or a daemon from before this
    /// was kept): it may remove it, as a person may.
    pub created_by_agent: Option<String>,
}

/// Persisted full agent row (manifest + live state + lineage + telemetry).
#[derive(Clone, Debug)]
pub struct StoredAgent {
    pub agent_id: String,
    pub manifest: AgentManifest,
    pub state: AgentState,
    pub wait_state: WaitState,
    pub status_note: Option<String>,
    pub lineage: SessionLineage,
    pub usage: UsageStats,
    pub resources: ResourceStats,
    pub last_message: Option<String>,
    pub updated_at: i64,
    /// What auto mode's check refused it this turn, kept over a daemon's update (its own
    /// column: a build before reads the columns it names, and doesn't know this one).
    /// Written by [`Db::change_refused`] alone: a whole record saved back from a read
    /// made before a refusal came (a look's) would lose it, or bring one cleared back.
    pub refused: Option<olo_armada_proto::AutoModeRefused>,
}

impl Db {
    /// Open or create the SQLite WAL database with strict owner-only permissions (`0700`/`0600`).
    pub fn open(path: impl AsRef<Path>) -> Result<Self, DbError> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
        let conn = Connection::open(&path)?;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        init_schema(&conn)?;
        let mut conn = conn;
        forget_marked_pruned(&mut conn)?;
        // (From the latest time already saved: a clock set back before the daemon started
        // again gave its first saves times older than what an app was showing.)
        let last_saved: i64 = conn.query_row("SELECT COALESCE(MAX(updated_at), 0) FROM agents", [], |r| r.get(0))?;
        Ok(Self { path, conn: Mutex::new(conn), last_saved: std::sync::atomic::AtomicI64::new(last_saved) })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    // ---- Daemon metadata ----

    pub fn get_meta(&self, key: &str) -> Result<Option<String>, DbError> {
        let c = self.conn.lock().unwrap();
        Ok(c.query_row("SELECT value FROM daemon_meta WHERE key = ?1", params![key], |r| r.get(0)).optional()?)
    }

    pub fn set_meta(&self, key: &str, value: Option<&str>) -> Result<(), DbError> {
        let c = self.conn.lock().unwrap();
        match value {
            Some(v) => {
                c.execute("INSERT INTO daemon_meta(key, value) VALUES(?1, ?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value", params![key, v])?;
            }
            None => {
                c.execute("DELETE FROM daemon_meta WHERE key = ?1", params![key])?;
            }
        }
        Ok(())
    }

    // ---- Trees ----

    pub fn upsert_tree(&self, manifest: &TreeManifest) -> Result<(), DbError> {
        let now = now_ms();
        let json = serde_json::to_string(manifest)?;
        let c = self.conn.lock().unwrap();
        c.execute(
            "INSERT INTO trees(tree_id, name, root_cwd, manifest_json, updated_at) VALUES(?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(tree_id) DO UPDATE SET name=excluded.name, root_cwd=excluded.root_cwd, manifest_json=excluded.manifest_json, updated_at=excluded.updated_at",
            params![manifest.tree_id, manifest.name, manifest.root_cwd, json, now],
        )?;
        Ok(())
    }

    pub fn get_tree(&self, tree_id: &str) -> Result<TreeManifest, DbError> {
        let c = self.conn.lock().unwrap();
        let json: Option<String> = c.query_row("SELECT manifest_json FROM trees WHERE tree_id = ?1", params![tree_id], |r| r.get(0)).optional()?;
        let json = json.ok_or_else(|| DbError::NotFound(format!("tree `{tree_id}`")))?;
        let mut tree: TreeManifest = serde_json::from_str(&json)?;
        // Refresh agents from the authoritative agents table.
        drop(c);
        tree.agents = self.list_stored_agents(Some(tree_id))?.into_iter().map(|a| a.manifest).collect();
        Ok(tree)
    }

    pub fn list_trees(&self) -> Result<Vec<TreeSummary>, DbError> {
        let c = self.conn.lock().unwrap();
        let mut stmt = c.prepare("SELECT tree_id, name, root_cwd, manifest_json FROM trees ORDER BY name")?;
        let rows: Vec<(String, String, String, String)> = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<Result<_, _>>()?;
        drop(stmt);
        drop(c);

        let mut out = Vec::with_capacity(rows.len());
        for (tree_id, name, root_cwd, mjson) in rows {
            let owner_role_handle = serde_json::from_str::<TreeManifest>(&mjson).ok().and_then(|t| t.owner_role_handle);
            let agents = self.list_stored_agents(Some(&tree_id))?;
            let total_agents = agents.len();
            let live_agents = agents.iter().filter(|a| a.state.is_live()).count();
            let attention_count = agents.iter().filter(|a| a.state.needs_attention()).count();
            out.push(TreeSummary { tree_id, name, root_cwd, owner_role_handle, total_agents, live_agents, attention_count });
        }
        Ok(out)
    }

    // ---- Agents ----

    pub fn upsert_agent(&self, manifest: &AgentManifest) -> Result<StoredAgent, DbError> {
        self.put_agent(manifest, SessionLineage::default(), false)
    }

    /// [`Self::upsert_agent`], marking it a person's terminal if `persons_terminal` and it is
    /// made now (one already there keeps the mark it was made with), under the one lock.
    pub fn upsert_agent_made(&self, manifest: &AgentManifest, persons_terminal: bool) -> Result<StoredAgent, DbError> {
        self.put_agent(manifest, SessionLineage { opened_by_person: persons_terminal, ..Default::default() }, false)
    }

    /// A new agent only: [`DbError::Exists`] where one of its name is there, looked at under
    /// the lock it is written under (a fork checked, then wrote, over one made between).
    pub fn insert_agent(&self, manifest: &AgentManifest) -> Result<StoredAgent, DbError> {
        self.put_agent(manifest, SessionLineage::default(), true)
    }

    /// [`Self::insert_agent`], made with lineage `lineage` in the same step (a fork, read-only
    /// from the first: made, then marked, it could be started in between as a writer).
    pub fn insert_agent_as(&self, manifest: &AgentManifest, lineage: SessionLineage) -> Result<StoredAgent, DbError> {
        self.put_agent(manifest, lineage, true)
    }

    /// `manifest` written (only where none is there: `only_new`); one made is given lineage
    /// `made`.
    fn put_agent(&self, manifest: &AgentManifest, made: SessionLineage, only_new: bool) -> Result<StoredAgent, DbError> {
        let c = self.conn.lock().unwrap();
        let now = self.save_time();
        type ExistingAgentRow = (String, String, String, Option<String>, String, String, String, Option<String>, Option<String>);
        let existing: Option<ExistingAgentRow> = c
            .query_row(
                "SELECT agent_id, state_json, wait_state_json, status_note, lineage_json, usage_json, resources_json, last_message, refused_json
                 FROM agents WHERE tree_id = ?1 AND handle = ?2",
                params![manifest.tree_id, manifest.handle],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?)),
            )
            .optional()?;
        if only_new && existing.is_some() {
            return Err(DbError::Exists(format!("agent `{}/{}`", manifest.tree_id, manifest.handle)));
        }

        let (agent_id, state, wait_state, status_note, mut lineage, usage, resources, last_message, refused) = match existing {
            Some((id, st, ws, note, lin, usg, res, lm, refused)) => (
                id,
                serde_json::from_str(&st).unwrap_or_default(),
                serde_json::from_str(&ws).unwrap_or_default(),
                note,
                serde_json::from_str(&lin).unwrap_or_default(),
                serde_json::from_str(&usg).unwrap_or_default(),
                serde_json::from_str(&res).unwrap_or_default(),
                lm,
                refused.and_then(|r| serde_json::from_str(&r).ok()),
            ),
            None => (
                new_id(),
                AgentState::Stopped,
                WaitState::Working,
                None,
                SessionLineage { conversation_id: made.conversation_id.clone().or_else(|| manifest.conversation_id.clone()), ..made },
                UsageStats::default(),
                ResourceStats::default(),
                None,
                None,
            ),
        };
        if lineage.conversation_id.is_none() && manifest.conversation_id.is_some() {
            lineage.conversation_id = manifest.conversation_id.clone();
            // (Begun elsewhere: none of this agent's starts gave it its rules.)
            lineage.begun_with_rules = None;
        }
        c.execute(
            "INSERT INTO agents(tree_id, handle, agent_id, manifest_json, state_json, wait_state_json, status_note, lineage_json, usage_json, resources_json, last_message, updated_at, pruned)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 0)
             ON CONFLICT(tree_id, handle) DO UPDATE SET manifest_json=excluded.manifest_json, lineage_json=excluded.lineage_json, updated_at=excluded.updated_at, pruned=0",
            params![
                manifest.tree_id,
                manifest.handle,
                agent_id,
                serde_json::to_string(manifest)?,
                serde_json::to_string(&state)?,
                serde_json::to_string(&wait_state)?,
                status_note,
                serde_json::to_string(&lineage)?,
                serde_json::to_string(&usage)?,
                serde_json::to_string(&resources)?,
                last_message,
                now,
            ],
        )?;
        Ok(StoredAgent { agent_id, manifest: manifest.clone(), state, wait_state, status_note, lineage, usage, resources, last_message, updated_at: now, refused })
    }

    /// `agent` saved, its `updated_at` the time it was saved at. (Left with the time it was
    /// read at, what was told of it from there looked no newer than a list read before the
    /// change, and an app kept the list.)
    pub fn save_agent(&self, agent: &mut StoredAgent) -> Result<(), DbError> {
        let c = self.conn.lock().unwrap();
        agent.updated_at = write_agent(&c, agent, self.save_time())?;
        Ok(())
    }

    /// A time for an agent's save, later than every one before, in this run and the ones
    /// before it. (Asked with the connection held: one save at a time. The daemon alone
    /// writes the database: `oa` asks it.)
    fn save_time(&self) -> i64 {
        use std::sync::atomic::Ordering;
        let at = now_ms().max(self.last_saved.load(Ordering::Relaxed) + 1);
        self.last_saved.store(at, Ordering::Relaxed);
        at
    }

    /// Changes what auto mode refused agent `handle` of `tree_id` this turn, under the
    /// database's lock: its record's column alone ([`StoredAgent::refused`]). Answers what
    /// `change` answers.
    pub fn change_refused<T>(&self, tree_id: &str, handle: &str, change: impl FnOnce(&mut Option<olo_armada_proto::AutoModeRefused>) -> T) -> Result<T, DbError> {
        let c = self.conn.lock().unwrap();
        let held: Option<String> = c.query_row("SELECT refused_json FROM agents WHERE tree_id = ?1 AND handle = ?2", params![tree_id, handle], |r| r.get(0))?;
        let mut refused = held.as_deref().and_then(|s| serde_json::from_str(s).ok());
        let was = refused.clone();
        let out = change(&mut refused);
        if refused != was {
            let json = refused.as_ref().map(serde_json::to_string).transpose()?;
            c.execute("UPDATE agents SET refused_json = ?1, updated_at = ?2 WHERE tree_id = ?3 AND handle = ?4", params![json, now_ms(), tree_id, handle])?;
        }
        Ok(out)
    }

    /// Reads an agent, has `change` change it and saves it, as one step: nothing else of
    /// this daemon reads or writes the database in between. (A `get_agent`, work, then a
    /// `save_agent` puts back whatever another thread saved of the agent meanwhile.)
    pub fn update_agent(&self, tree_id: &str, handle: &str, change: impl FnOnce(&mut StoredAgent)) -> Result<StoredAgent, DbError> {
        let c = self.conn.lock().unwrap();
        let mut agent = read_agent(&c, tree_id, handle)?;
        change(&mut agent);
        // (As saved, its time too: told with the time it had, a list read before the change
        // looked as new as it, and an app took that for the latest.)
        agent.updated_at = write_agent(&c, &agent, self.save_time())?;
        Ok(agent)
    }

    pub fn get_agent(&self, tree_id: &str, handle: &str) -> Result<StoredAgent, DbError> {
        read_agent(&self.conn.lock().unwrap(), tree_id, handle)
    }

    /// Find an agent across all trees by live harness conversation/session ID (or prior lineage ID).
    pub fn find_agent_by_session(&self, session_id: &str) -> Result<Option<StoredAgent>, DbError> {
        let all = self.list_stored_agents(None)?;
        Ok(all.into_iter().find(|a| {
            a.lineage.conversation_id.as_deref() == Some(session_id) || a.lineage.cli_session_id.as_deref() == Some(session_id) || a.lineage.prior_session_ids.iter().any(|p| p == session_id)
        }))
    }

    pub fn list_stored_agents(&self, tree_id: Option<&str>) -> Result<Vec<StoredAgent>, DbError> {
        let c = self.conn.lock().unwrap();
        let sql = match tree_id {
            Some(_) => {
                "SELECT agent_id, manifest_json, state_json, wait_state_json, status_note, lineage_json, usage_json, resources_json, last_message, updated_at, refused_json
                 FROM agents WHERE tree_id = ?1 AND pruned = 0 ORDER BY handle"
            }
            None => {
                "SELECT agent_id, manifest_json, state_json, wait_state_json, status_note, lineage_json, usage_json, resources_json, last_message, updated_at, refused_json
                 FROM agents WHERE pruned = 0 ORDER BY tree_id, handle"
            }
        };
        let mut stmt = c.prepare(sql)?;
        let rows = match tree_id {
            Some(tid) => stmt.query_map(params![tid], row_to_stored_agent)?.collect::<Result<Vec<_>, _>>()?,
            None => stmt.query_map([], row_to_stored_agent)?.collect::<Result<Vec<_>, _>>()?,
        };
        Ok(rows)
    }

    /// The agent `agent_id`, if it is still kept.
    pub fn get_agent_by_id(&self, agent_id: &str) -> Result<StoredAgent, DbError> {
        let c = self.conn.lock().unwrap();
        c.query_row(
            "SELECT agent_id, manifest_json, state_json, wait_state_json, status_note, lineage_json, usage_json, resources_json, last_message, updated_at, refused_json
             FROM agents WHERE agent_id = ?1 AND pruned = 0",
            params![agent_id],
            row_to_stored_agent,
        )
        .optional()?
        .ok_or_else(|| DbError::NotFound(format!("agent `{agent_id}`")))
    }

    /// Explicit prune only (`stop` NEVER prunes automatically). The agent is gone for good,
    /// and with it all it was given: what was shared with it is taken back, and a tree it
    /// owned has no owner (an agent made later with the same name is a new one, given
    /// nothing of the old one's).
    pub fn prune_agent(&self, tree_id: &str, handle: &str) -> Result<bool, DbError> {
        let mut c = self.conn.lock().unwrap();
        let tx = c.transaction()?;
        let n = forget_agent(&tx, tree_id, handle)?;
        tx.commit()?;
        Ok(n > 0)
    }

    pub fn to_agent_view(&self, a: &StoredAgent, pty_id: Option<String>, pid: Option<u32>) -> AgentView {
        let pinned_inbox_count = self.count_pinned_inbox(&a.manifest.tree_id, &a.manifest.handle).unwrap_or(0);
        AgentView {
            agent_id: a.agent_id.clone(),
            handle: a.manifest.handle.clone(),
            tree_id: a.manifest.tree_id.clone(),
            parent_handle: a.manifest.parent_handle.clone(),
            role: a.manifest.role.clone(),
            tags: a.manifest.tags.clone(),
            cli: a.manifest.cli,
            model: a.manifest.model.clone(),
            effort: a.manifest.effort,
            cwd: a.manifest.cwd.clone(),
            provider_account: a.manifest.provider_account.clone(),
            state: a.state.clone(),
            wait_state: a.wait_state.clone(),
            status_note: a.status_note.clone(),
            lineage: a.lineage.clone(),
            usage: a.usage.clone(),
            resources: a.resources.clone(),
            lane: a.manifest.lane.clone(),
            owner_label: a.manifest.owner_label.clone(),
            has_pty: pty_id.is_some(),
            pty_id,
            pid,
            screen_id: a.manifest.screen_id.clone(),
            last_message: a.last_message.clone(),
            pinned_inbox_count,
            auto_approve: a.manifest.policy.auto_approve,
            keep_going: a.manifest.policy.keep_going,
            full_permissions: a.manifest.policy.full_permissions,
            keep_going_message: a.manifest.policy.keep_going_message.clone(),
            keep_going_by: a.manifest.policy.keep_going_by.clone(),
            keep_going_after_minutes: Some(a.manifest.policy.keep_going_after_minutes),
            keep_going_in_a_row: Some(a.manifest.policy.keep_going_in_a_row),
            // (The engine's to say: `view_of`.)
            keep_going_rested: None,
            auto_approve_after_secs: Some(a.manifest.policy.auto_approve_after_secs),
            kept_prompt: Some(a.manifest.policy.kept_prompt),
            auto_answer: None,
            allow_token_pool: a.manifest.policy.allow_token_pool,
            // (Running with other settings for its next start than it started with.)
            restart_pending: pid.is_some() && a.lineage.started_with.as_ref().is_some_and(|s| s.model != a.manifest.model || s.allow_token_pool != a.manifest.policy.allow_token_pool),
            // (The engine's word: it knows how its agents are started.)
            delivers_natively: false,
            account_mcp: a.manifest.policy.account_mcp,
            account_mcp_always: !crate::harness::account_mcp_switch(a.manifest.cli),
            // (The engine's word: it holds the starts that wait.)
            start_waits: None,
            // (Said while the run they were refused in runs: its end, however it ends, ends
            // them too; a start clears them in the record.)
            refused: a.refused.clone().filter(|r| pid.is_some() && r.count > 0),
            updated_at: a.updated_at,
        }
    }

    // ---- Durable Event Inbox & Role Cursors ----

    #[allow(clippy::too_many_arguments)]
    pub fn append_event(
        &self,
        tree_id: &str,
        agent_id: Option<&str>,
        handle: Option<&str>,
        kind: EventKind,
        summary: impl Into<String>,
        payload: serde_json::Value,
        last_message: Option<String>,
    ) -> Result<ArmadaEvent, DbError> {
        let ts = now_ms();
        let summary = summary.into();
        let kind_str = serde_json::to_string(&kind)?;
        let payload_json = serde_json::to_string(&payload)?;
        let c = self.conn.lock().unwrap();
        c.execute(
            "INSERT INTO events(ts, tree_id, agent_id, handle, kind, summary, payload_json, last_message)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![ts, tree_id, agent_id, handle, kind_str, summary, payload_json, last_message],
        )?;
        let seq = c.last_insert_rowid() as u64;
        Ok(ArmadaEvent { seq, ts, tree_id: tree_id.to_owned(), agent_id: agent_id.map(str::to_owned), handle: handle.map(str::to_owned), kind, summary, payload, last_message })
    }

    pub fn list_events_since(&self, tree_id: &str, since_seq: u64, kinds: &[EventKind], limit: usize) -> Result<Vec<ArmadaEvent>, DbError> {
        let c = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let limit = if limit == 0 { 200 } else { limit.min(1000) } as i64;
        if kinds.is_empty() {
            let mut stmt = c.prepare(
                "SELECT seq, ts, tree_id, agent_id, handle, kind, summary, payload_json, last_message
                 FROM events WHERE tree_id = ?1 AND seq > ?2 ORDER BY seq ASC LIMIT ?3",
            )?;
            let rows = stmt
                .query_map(params![tree_id, since_seq as i64, limit], |r| {
                    let kind_s: String = r.get(5)?;
                    let payload_s: String = r.get(7)?;
                    Ok(ArmadaEvent {
                        seq: r.get::<_, i64>(0)? as u64,
                        ts: r.get(1)?,
                        tree_id: r.get(2)?,
                        agent_id: r.get(3)?,
                        handle: r.get(4)?,
                        kind: serde_json::from_str(&kind_s).unwrap_or(EventKind::DaemonNotice),
                        summary: r.get(6)?,
                        payload: serde_json::from_str(&payload_s).unwrap_or(serde_json::Value::Null),
                        last_message: r.get(8)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            return Ok(rows);
        }

        // Filter `kinds` directly inside SQL BEFORE LIMIT so cursor progression can never stall.
        let mut kind_strs: Vec<String> = Vec::with_capacity(kinds.len());
        for k in kinds {
            kind_strs.push(serde_json::to_string(k)?);
        }
        let placeholders: Vec<String> = (0..kind_strs.len()).map(|i| format!("?{}", i + 3)).collect();
        let limit_idx = kind_strs.len() + 3;
        let sql = format!(
            "SELECT seq, ts, tree_id, agent_id, handle, kind, summary, payload_json, last_message
             FROM events WHERE tree_id = ?1 AND seq > ?2 AND kind IN ({}) ORDER BY seq ASC LIMIT ?{limit_idx}",
            placeholders.join(",")
        );
        let mut param_vals: Vec<rusqlite::types::Value> = Vec::with_capacity(kind_strs.len() + 3);
        param_vals.push(rusqlite::types::Value::Text(tree_id.to_owned()));
        param_vals.push(rusqlite::types::Value::Integer(since_seq as i64));
        for ks in kind_strs {
            param_vals.push(rusqlite::types::Value::Text(ks));
        }
        param_vals.push(rusqlite::types::Value::Integer(limit));
        let mut stmt = c.prepare(&sql)?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(param_vals), |r| {
                let kind_s: String = r.get(5)?;
                let payload_s: String = r.get(7)?;
                Ok(ArmadaEvent {
                    seq: r.get::<_, i64>(0)? as u64,
                    ts: r.get(1)?,
                    tree_id: r.get(2)?,
                    agent_id: r.get(3)?,
                    handle: r.get(4)?,
                    kind: serde_json::from_str(&kind_s).unwrap_or(EventKind::DaemonNotice),
                    summary: r.get(6)?,
                    payload: serde_json::from_str(&payload_s).unwrap_or(serde_json::Value::Null),
                    last_message: r.get(8)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn latest_seq(&self, tree_id: &str) -> Result<u64, DbError> {
        let c = self.conn.lock().unwrap();
        let seq: Option<i64> = c.query_row("SELECT MAX(seq) FROM events WHERE tree_id = ?1", params![tree_id], |r| r.get(0)).optional()?.flatten();
        Ok(seq.unwrap_or(0) as u64)
    }

    pub fn get_role_cursor(&self, tree_id: &str, role: &str) -> Result<u64, DbError> {
        let c = self.conn.lock().unwrap();
        let seq: Option<i64> = c.query_row("SELECT last_seq FROM cursors WHERE tree_id = ?1 AND role = ?2", params![tree_id, role], |r| r.get(0)).optional()?;
        Ok(seq.unwrap_or(0) as u64)
    }

    pub fn set_role_cursor(&self, tree_id: &str, role: &str, seq: u64) -> Result<(), DbError> {
        let c = self.conn.lock().unwrap();
        c.execute(
            "INSERT INTO cursors(tree_id, role, last_seq, updated_at) VALUES(?1, ?2, ?3, ?4)
             ON CONFLICT(tree_id, role) DO UPDATE SET last_seq=excluded.last_seq, updated_at=excluded.updated_at",
            params![tree_id, role, seq as i64, now_ms()],
        )?;
        Ok(())
    }

    // ---- Per-Agent Durable Inbox (with Pinned Items) ----

    /// An inbox entry of `kind` for an agent, kept; or, `given`, given now by that road
    /// (whoever adds it is giving it now).
    #[allow(clippy::too_many_arguments)]
    pub fn add_inbox_entry(&self, tree_id: &str, handle: &str, body: &str, envelope: &MessageEnvelope, pinned: bool, kind: InboxKind, given: Option<DeliveryRoad>) -> Result<InboxItem, DbError> {
        self.add_entry_of(tree_id, handle, body, envelope, pinned, kind, given, &EntryOf::default())
    }

    /// [`Db::add_inbox_entry`], with what an entry that isn't a plain message is ([`EntryOf`]).
    #[allow(clippy::too_many_arguments)]
    pub fn add_entry_of(&self, tree_id: &str, handle: &str, body: &str, envelope: &MessageEnvelope, pinned: bool, kind: InboxKind, given: Option<DeliveryRoad>, of: &EntryOf) -> Result<InboxItem, DbError> {
        let created_at = now_ms();
        let item = InboxItem {
            id: new_id(),
            tree_id: tree_id.to_owned(),
            agent_handle: handle.to_owned(),
            pinned,
            body: body.to_owned(),
            envelope: envelope.clone(),
            created_at,
            delivered_at: (given.is_some() || of.kept_only).then_some(created_at),
            consumed_at: None,
            last_given_at: None,
            edited_at: None,
            kind,
            via: given,
            reminder_of: of.reminder_of.clone(),
            after_compaction: of.after_compaction,
            words_by: of.words_by.clone(),
        };
        let c = self.conn.lock().unwrap();
        // (Its place in the queue is its row's: entries made in one millisecond keep the
        // order they were made in, `ORDER BY created_at, rowid`.)
        c.execute(
            "INSERT INTO inbox(id, tree_id, agent_handle, pinned, body, envelope_json, created_at, delivered_at, consumed_at, kind, via, reminder_of, after_compaction, words_by)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, ?9, ?10, ?11, ?12, ?13)",
            params![
                item.id,
                item.tree_id,
                item.agent_handle,
                if pinned { 1 } else { 0 },
                item.body,
                serde_json::to_string(&item.envelope)?,
                item.created_at,
                item.delivered_at,
                inbox_kind_str(kind),
                given.map(DeliveryRoad::as_str),
                item.reminder_of,
                if item.after_compaction { 1 } else { 0 },
                item.words_by.as_ref().map(serde_json::to_string).transpose()?
            ],
        )?;
        Ok(item)
    }

    /// What a road takes from the head of `handle`'s queue, marked as given by it in the
    /// same transaction: every entry kept, in the order sent, as far as `may(entry)` allows
    /// (an entry the road can't give stops it there: nothing behind it goes first). Two
    /// roads asking at once take each entry once.
    pub fn take_kept(&self, tree_id: &str, handle: &str, road: DeliveryRoad, may: impl Fn(&InboxItem) -> bool) -> Result<Vec<InboxItem>, DbError> {
        let mut c = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = c.transaction()?;
        let kept = {
            let mut stmt = tx.prepare(&format!("SELECT {INBOX_COLUMNS} FROM inbox WHERE tree_id = ?1 AND agent_handle = ?2 AND delivered_at IS NULL ORDER BY created_at ASC, rowid ASC"))?;
            stmt.query_map(params![tree_id, handle], |r| inbox_row(r, unknown_sender))?.collect::<Result<Vec<_>, _>>()?
        };
        let now = now_ms();
        let mut taken = Vec::new();
        for mut item in kept {
            if !may(&item) {
                break;
            }
            tx.execute("UPDATE inbox SET delivered_at = ?1, via = ?2, handing = 1 WHERE id = ?3", params![now, road.as_str(), item.id])?;
            item.delivered_at = Some(now);
            item.via = Some(road);
            taken.push(item);
        }
        tx.commit()?;
        Ok(taken)
    }

    /// Entries given by a road put back in the queue, where they were (what was handed
    /// over wasn't taken: a typed line its hook never answered, a waiter ended first).
    pub fn put_back(&self, ids: &[String]) -> Result<(), DbError> {
        let c = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        for id in ids {
            c.execute("UPDATE inbox SET delivered_at = NULL, via = NULL, handing = 0 WHERE id = ?1", params![id])?;
        }
        Ok(())
    }

    /// Entries a road took known given ([`Self::take_kept`]): no longer put back by a daemon
    /// that starts after this one ends.
    pub fn confirm_given(&self, ids: &[String]) -> Result<(), DbError> {
        let c = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        for id in ids {
            c.execute("UPDATE inbox SET handing = 0 WHERE id = ?1", params![id])?;
        }
        Ok(())
    }

    /// What a road had taken and an earlier daemon never knew given (it ended between: a
    /// hook's answer not yet written, a line typed and not yet seen taken), put back in the
    /// queue where it was: the agents it was for, each once.
    pub fn put_back_unconfirmed(&self) -> Result<Vec<(String, String)>, DbError> {
        let c = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let agents = {
            let mut stmt = c.prepare("SELECT DISTINCT tree_id, agent_handle FROM inbox WHERE handing = 1")?;
            stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.collect::<Result<Vec<_>, _>>()?
        };
        c.execute("UPDATE inbox SET delivered_at = NULL, via = NULL, handing = 0 WHERE handing = 1", [])?;
        Ok(agents)
    }

    /// The entries of these ids, as they are now, in the queue's order.
    pub fn list_inbox_ids(&self, ids: &[String]) -> Result<Vec<InboxItem>, DbError> {
        let c = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = c.prepare(&format!("SELECT {INBOX_COLUMNS} FROM inbox WHERE id = ?1"))?;
        let mut found = Vec::new();
        for id in ids {
            if let Some(item) = stmt.query_row(params![id], |r| inbox_row(r, unknown_sender)).optional()? {
                found.push(item);
            }
        }
        found.sort_by_key(|i| i.created_at);
        Ok(found)
    }

    pub fn list_undelivered_inbox(&self, tree_id: &str, handle: &str) -> Result<Vec<InboxItem>, DbError> {
        let c = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = c.prepare(&format!("SELECT {INBOX_COLUMNS} FROM inbox WHERE tree_id = ?1 AND agent_handle = ?2 AND delivered_at IS NULL ORDER BY created_at ASC, rowid ASC"))?;
        let rows = stmt.query_map(params![tree_id, handle], |r| inbox_row(r, unknown_sender))?.collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get_job(&self, job_id: &str) -> Result<Option<JobRecord>, DbError> {
        let c = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let raw: Option<String> = c.query_row("SELECT record_json FROM jobs WHERE job_id = ?1", params![job_id], |r| r.get(0)).optional()?;
        Ok(raw.and_then(|s| serde_json::from_str(&s).ok()))
    }

    pub fn list_inbox(&self, tree_id: &str, handle: &str, pinned_only: bool) -> Result<Vec<InboxItem>, DbError> {
        let c = self.conn.lock().unwrap();
        let sql = if pinned_only {
            format!("SELECT {INBOX_COLUMNS} FROM inbox WHERE tree_id = ?1 AND agent_handle = ?2 AND pinned = 1 ORDER BY created_at ASC, rowid ASC")
        } else {
            format!("SELECT {INBOX_COLUMNS} FROM inbox WHERE tree_id = ?1 AND agent_handle = ?2 ORDER BY pinned DESC, created_at DESC, rowid DESC LIMIT 200")
        };
        let mut stmt = c.prepare(&sql)?;
        let rows = stmt.query_map(params![tree_id, handle], |r| inbox_row(r, unknown_sender))?.collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// A reminder no longer one; and a copy of it waiting in the queue, given again and not
    /// yet taken by any road, taken back with it (a person's Remove after a compaction gave
    /// its words still).
    pub fn unpin_inbox(&self, tree_id: &str, handle: &str, item_id: &str) -> Result<bool, DbError> {
        let c = self.conn.lock().unwrap();
        let n = c.execute("UPDATE inbox SET pinned = 0 WHERE tree_id = ?1 AND agent_handle = ?2 AND id = ?3", params![tree_id, handle, item_id])?;
        if n > 0 {
            c.execute(
                "DELETE FROM inbox WHERE tree_id = ?1 AND agent_handle = ?2 AND reminder_of = ?3 AND delivered_at IS NULL AND handing = 0",
                params![tree_id, handle, item_id],
            )?;
        }
        Ok(n > 0)
    }

    /// Agent `handle`'s reminder `item_id` (a kept inbox item), if it has one by that id.
    pub fn get_reminder(&self, tree_id: &str, handle: &str, item_id: &str) -> Result<Option<InboxItem>, DbError> {
        let c = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        Ok(c.query_row(
            &format!("SELECT {INBOX_COLUMNS} FROM inbox WHERE tree_id = ?1 AND agent_handle = ?2 AND id = ?3 AND pinned = 1"),
            params![tree_id, handle, item_id],
            |r| inbox_row(r, unknown_sender),
        )
        .optional()?)
    }

    /// A reminder's words changed, by `envelope`'s sender, whose they are now (whether
    /// there was one by that id).
    pub fn edit_reminder(&self, tree_id: &str, handle: &str, item_id: &str, body: &str, envelope: &MessageEnvelope) -> Result<bool, DbError> {
        let c = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let env = serde_json::to_string(envelope)?;
        let n = c.execute(
            "UPDATE inbox SET body = ?4, envelope_json = ?5, edited_at = ?6 WHERE tree_id = ?1 AND agent_handle = ?2 AND id = ?3 AND pinned = 1",
            params![tree_id, handle, item_id, body, env, now_ms()],
        )?;
        Ok(n > 0)
    }

    /// Reminders `ids` were given again now.
    pub fn mark_reminders_given(&self, ids: &[String]) -> Result<(), DbError> {
        let c = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let now = now_ms();
        for id in ids {
            c.execute("UPDATE inbox SET last_given_at = ?2 WHERE id = ?1", params![id, now])?;
        }
        Ok(())
    }

    fn count_pinned_inbox(&self, tree_id: &str, handle: &str) -> Result<usize, DbError> {
        let c = self.conn.lock().unwrap();
        let n: i64 = c.query_row("SELECT COUNT(*) FROM inbox WHERE tree_id = ?1 AND agent_handle = ?2 AND pinned = 1", params![tree_id, handle], |r| r.get(0))?;
        Ok(n as usize)
    }

    // ---- Tree Status Board ----

    pub fn list_board(&self, tree_id: &str) -> Result<Vec<BoardEntry>, DbError> {
        let c = self.conn.lock().unwrap();
        let mut stmt = c.prepare("SELECT id, tree_id, section, text, owner, updated_by, updated_at FROM board WHERE tree_id = ?1 ORDER BY updated_at DESC")?;
        let rows = stmt
            .query_map(params![tree_id], |r| {
                let sec_s: String = r.get(2)?;
                Ok(BoardEntry {
                    id: r.get(0)?,
                    tree_id: r.get(1)?,
                    section: BoardSection::parse(&sec_s).unwrap_or(BoardSection::Doing),
                    text: r.get(3)?,
                    owner: r.get(4)?,
                    updated_by: r.get(5)?,
                    updated_at: r.get(6)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn add_board_entry(&self, tree_id: &str, section: BoardSection, text: &str, owner: Option<&str>, updated_by: &str) -> Result<BoardEntry, DbError> {
        let entry = BoardEntry { id: new_id(), tree_id: tree_id.to_owned(), section, text: text.to_owned(), owner: owner.map(str::to_owned), updated_by: updated_by.to_owned(), updated_at: now_ms() };
        let c = self.conn.lock().unwrap();
        c.execute(
            "INSERT INTO board(id, tree_id, section, text, owner, updated_by, updated_at) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![entry.id, entry.tree_id, entry.section.as_str(), entry.text, entry.owner, entry.updated_by, entry.updated_at],
        )?;
        Ok(entry)
    }

    /// (Of its tree only: an entry's id is no leave to remove another tree's.)
    pub fn remove_board_entry(&self, tree_id: &str, entry_id: &str) -> Result<bool, DbError> {
        let c = self.conn.lock().unwrap();
        let n = c.execute("DELETE FROM board WHERE id = ?1 AND tree_id = ?2", params![entry_id, tree_id])?;
        Ok(n > 0)
    }

    /// An entry of `tree_id` put in `section`, and given `owner` where one is said.
    pub fn move_board_entry(&self, tree_id: &str, entry_id: &str, section: BoardSection, owner: Option<Option<&str>>, updated_by: &str) -> Result<bool, DbError> {
        let c = self.conn.lock().unwrap();
        let n = match owner {
            Some(owner) => c.execute(
                "UPDATE board SET section = ?1, owner = ?2, updated_by = ?3, updated_at = ?4 WHERE id = ?5 AND tree_id = ?6",
                params![section.as_str(), owner, updated_by, now_ms(), entry_id, tree_id],
            )?,
            None => c.execute("UPDATE board SET section = ?1, updated_by = ?2, updated_at = ?3 WHERE id = ?4 AND tree_id = ?5", params![section.as_str(), updated_by, now_ms(), entry_id, tree_id])?,
        };
        Ok(n > 0)
    }

    // ---- Agent Pins ----

    /// A tree's pins, in the order they were made.
    pub fn list_pins(&self, tree_id: &str) -> Result<Vec<olo_armada_proto::PinInfo>, DbError> {
        let c = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = c.prepare("SELECT pin_json FROM pins WHERE tree_id = ?1 ORDER BY created_at, name")?;
        let rows = stmt.query_map(params![tree_id], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
        Ok(rows.iter().filter_map(|json| serde_json::from_str(json).ok()).collect())
    }

    pub fn get_pin(&self, tree_id: &str, name: &str) -> Result<Option<olo_armada_proto::PinInfo>, DbError> {
        let c = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = c.prepare("SELECT pin_json FROM pins WHERE tree_id = ?1 AND name = ?2")?;
        let mut rows = stmt.query_map(params![tree_id, name], |r| r.get::<_, String>(0))?;
        Ok(match rows.next() {
            Some(json) => serde_json::from_str(&json?).ok(),
            None => None,
        })
    }

    pub fn save_pin(&self, pin: &olo_armada_proto::PinInfo) -> Result<(), DbError> {
        let c = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        c.execute(
            "INSERT INTO pins(tree_id, name, pin_json, created_at) VALUES(?1, ?2, ?3, ?4)
             ON CONFLICT(tree_id, name) DO UPDATE SET pin_json = excluded.pin_json",
            params![pin.tree_id, pin.name, serde_json::to_string(pin)?, pin.created_at],
        )?;
        Ok(())
    }

    pub fn remove_pin(&self, tree_id: &str, name: &str) -> Result<bool, DbError> {
        let c = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        Ok(c.execute("DELETE FROM pins WHERE tree_id = ?1 AND name = ?2", params![tree_id, name])? > 0)
    }

    // ---- What agents sent the people of their tree (`crate::files`) ----

    pub fn save_delivery(&self, d: &olo_armada_proto::files::Delivery) -> Result<(), DbError> {
        let c = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        c.execute(
            "INSERT INTO deliveries(item_id, tree_id, at_ms, size, delivery_json) VALUES(?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(item_id) DO UPDATE SET delivery_json = excluded.delivery_json",
            params![d.item_id, d.tree_id, d.at_ms, d.size as i64, serde_json::to_string(d)?],
        )?;
        Ok(())
    }

    /// A tree's items, newest first; every tree's where `tree_id` is none.
    pub fn list_deliveries(&self, tree_id: Option<&str>) -> Result<Vec<olo_armada_proto::files::Delivery>, DbError> {
        let c = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let rows = match tree_id {
            Some(tree_id) => {
                let mut stmt = c.prepare("SELECT delivery_json FROM deliveries WHERE tree_id = ?1 ORDER BY at_ms DESC, item_id DESC")?;
                stmt.query_map(params![tree_id], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?
            }
            None => {
                let mut stmt = c.prepare("SELECT delivery_json FROM deliveries ORDER BY at_ms DESC, item_id DESC")?;
                stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?
            }
        };
        Ok(rows.iter().filter_map(|json| serde_json::from_str(json).ok()).collect())
    }

    /// Whether item `item_id` has a row, whether this build reads it or not (one of a newer
    /// build's is still an item: its bytes are kept).
    pub fn delivery_kept(&self, item_id: &str) -> Result<bool, DbError> {
        let c = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        Ok(c.query_row("SELECT 1 FROM deliveries WHERE item_id = ?1", params![item_id], |_| Ok(())).optional()?.is_some())
    }

    /// Every item's id and tree, whether this build reads its row or not.
    pub fn delivery_ids(&self) -> Result<Vec<(String, String)>, DbError> {
        let c = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = c.prepare("SELECT item_id, tree_id FROM deliveries")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// How many items a tree has, and their bytes, every row counted (a newer build's too).
    pub fn delivery_room(&self, tree_id: &str) -> Result<(usize, u64), DbError> {
        let c = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let (n, bytes): (i64, i64) = c.query_row("SELECT COUNT(*), COALESCE(SUM(size), 0) FROM deliveries WHERE tree_id = ?1", params![tree_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok((usize::try_from(n).unwrap_or(0), u64::try_from(bytes).unwrap_or(0)))
    }

    /// The tree of agent `agent_id` where it is kept (not pruned); none where it isn't.
    pub fn agent_tree(&self, agent_id: &str) -> Result<Option<String>, DbError> {
        let c = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        Ok(c.query_row("SELECT tree_id FROM agents WHERE agent_id = ?1 AND pruned = 0", params![agent_id], |r| r.get(0)).optional()?)
    }

    pub fn get_delivery(&self, tree_id: &str, item_id: &str) -> Result<Option<olo_armada_proto::files::Delivery>, DbError> {
        let c = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = c.prepare("SELECT delivery_json FROM deliveries WHERE tree_id = ?1 AND item_id = ?2")?;
        let mut rows = stmt.query_map(params![tree_id, item_id], |r| r.get::<_, String>(0))?;
        Ok(match rows.next() {
            Some(json) => serde_json::from_str(&json?).ok(),
            None => None,
        })
    }

    pub fn remove_delivery(&self, item_id: &str) -> Result<bool, DbError> {
        let c = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        Ok(c.execute("DELETE FROM deliveries WHERE item_id = ?1", params![item_id])? > 0)
    }

    // ---- Jobs & Resource Slots ----

    pub fn save_job(&self, job: &JobRecord) -> Result<(), DbError> {
        let c = self.conn.lock().unwrap();
        c.execute(
            "INSERT INTO jobs(job_id, tree_id, record_json, updated_at) VALUES(?1, ?2, ?3, ?4)
             ON CONFLICT(job_id) DO UPDATE SET record_json=excluded.record_json, updated_at=excluded.updated_at",
            params![job.job_id, job.tree_id, serde_json::to_string(job)?, now_ms()],
        )?;
        Ok(())
    }

    pub fn list_jobs(&self, tree_id: &str) -> Result<Vec<JobRecord>, DbError> {
        let c = self.conn.lock().unwrap();
        let mut stmt = c.prepare("SELECT record_json FROM jobs WHERE tree_id = ?1 ORDER BY updated_at DESC LIMIT 200")?;
        let rows = stmt.query_map(params![tree_id], |r| r.get::<_, String>(0))?.filter_map(|r| r.ok().and_then(|s| serde_json::from_str::<JobRecord>(&s).ok())).collect();
        Ok(rows)
    }

    pub fn save_slot(&self, slot: &SlotInfo) -> Result<(), DbError> {
        let c = self.conn.lock().unwrap();
        c.execute(
            "INSERT INTO slots(name, capacity, held_json, queued_json) VALUES(?1, ?2, ?3, ?4)
             ON CONFLICT(name) DO UPDATE SET capacity=excluded.capacity, held_json=excluded.held_json, queued_json=excluded.queued_json",
            params![slot.name, slot.capacity as i64, serde_json::to_string(&slot.held_by)?, serde_json::to_string(&slot.queued)?],
        )?;
        Ok(())
    }

    pub fn list_slots(&self) -> Result<Vec<SlotInfo>, DbError> {
        let c = self.conn.lock().unwrap();
        let mut stmt = c.prepare("SELECT name, capacity, held_json, queued_json FROM slots ORDER BY name")?;
        let rows = stmt
            .query_map([], |r| {
                let held_s: String = r.get(2)?;
                let q_s: String = r.get(3)?;
                Ok(SlotInfo {
                    name: r.get(0)?,
                    capacity: r.get::<_, i64>(1)? as u32,
                    held_by: serde_json::from_str(&held_s).unwrap_or_default(),
                    queued: serde_json::from_str(&q_s).unwrap_or_default(),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    // ---- Multi-User Profiles & Offline Notifications ----

    pub fn get_or_create_profile(&self, user: &UserIdentity) -> Result<UserProfile, DbError> {
        let c = self.conn.lock().unwrap();
        if let Some(json) = c.query_row("SELECT profile_json FROM user_profiles WHERE handle = ?1", params![user.handle], |r| r.get::<_, String>(0)).optional()?
            && let Ok(p) = serde_json::from_str::<UserProfile>(&json)
        {
            return Ok(p);
        }
        drop(c);
        let profile = UserProfile {
            handle: user.handle.clone(),
            email: user.email.clone(),
            display_name: if user.display_name.is_empty() { user.handle.clone() } else { user.display_name.clone() },
            layout_mode: "split".into(),
            updated_at: now_ms(),
            ..Default::default()
        };
        self.save_profile(&profile)?;
        Ok(profile)
    }

    pub fn get_profile(&self, handle: &str) -> Result<Option<UserProfile>, DbError> {
        let c = self.conn.lock().unwrap();
        let json: Option<String> = c.query_row("SELECT profile_json FROM user_profiles WHERE handle = ?1", params![handle], |r| r.get(0)).optional()?;
        Ok(json.and_then(|s| serde_json::from_str(&s).ok()))
    }

    pub fn save_profile(&self, profile: &UserProfile) -> Result<(), DbError> {
        let mut p = profile.clone();
        p.updated_at = now_ms();
        let c = self.conn.lock().unwrap();
        c.execute(
            "INSERT INTO user_profiles(handle, profile_json, updated_at) VALUES(?1, ?2, ?3)
             ON CONFLICT(handle) DO UPDATE SET profile_json=excluded.profile_json, updated_at=excluded.updated_at",
            params![p.handle, serde_json::to_string(&p)?, p.updated_at],
        )?;
        Ok(())
    }

    pub fn list_known_user_handles(&self) -> Result<Vec<String>, DbError> {
        let c = self.conn.lock().unwrap();
        let mut stmt = c.prepare("SELECT handle FROM user_profiles ORDER BY handle")?;
        let rows = stmt.query_map([], |r| r.get(0))?.collect::<Result<Vec<String>, _>>()?;
        Ok(rows)
    }

    pub fn queue_notification(&self, user_handle: &str, tree_id: &str, handle: Option<&str>, title: &str, body: &str, urgent: bool) -> Result<QueuedNotification, DbError> {
        let ts = now_ms();
        let c = self.conn.lock().unwrap();
        c.execute(
            "INSERT INTO notifications(user_handle, ts, tree_id, handle, title, body, urgent, delivered) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, 0)",
            params![user_handle, ts, tree_id, handle, title, body, if urgent { 1 } else { 0 }],
        )?;
        let id = c.last_insert_rowid() as u64;
        Ok(QueuedNotification { id, ts, tree_id: tree_id.to_owned(), handle: handle.map(str::to_owned), title: title.to_owned(), body: body.to_owned(), urgent })
    }

    pub fn drain_notifications(&self, user_handle: &str) -> Result<Vec<QueuedNotification>, DbError> {
        let c = self.conn.lock().unwrap();
        let mut stmt = c.prepare("SELECT id, ts, tree_id, handle, title, body, urgent FROM notifications WHERE user_handle = ?1 AND delivered = 0 ORDER BY id ASC LIMIT 200")?;
        let items = stmt
            .query_map(params![user_handle], |r| {
                Ok(QueuedNotification { id: r.get::<_, i64>(0)? as u64, ts: r.get(1)?, tree_id: r.get(2)?, handle: r.get(3)?, title: r.get(4)?, body: r.get(5)?, urgent: r.get::<_, i64>(6)? != 0 })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);
        c.execute("UPDATE notifications SET delivered = 1 WHERE user_handle = ?1 AND delivered = 0", params![user_handle])?;
        Ok(items)
    }

    // ---- Audit Log ----

    /// What the audit kept of each `action`, oldest first (as a person reading it has it).
    #[cfg(test)]
    pub fn audit_details(&self, action: &str) -> Vec<serde_json::Value> {
        let c = self.conn.lock().unwrap();
        let mut st = c.prepare("SELECT detail_json FROM audit_log WHERE action = ?1 ORDER BY rowid").unwrap();
        st.query_map(params![action], |r| r.get::<_, String>(0)).unwrap().filter_map(|r| serde_json::from_str(&r.ok()?).ok()).collect()
    }

    pub fn record_audit(&self, actor: Option<&UserIdentity>, action: &str, target: &str, detail: serde_json::Value) -> Result<(), DbError> {
        let c = self.conn.lock().unwrap();
        let actor_json = serde_json::to_string(&actor)?;
        c.execute("INSERT INTO audit_log(ts, actor_json, action, target, detail_json) VALUES(?1, ?2, ?3, ?4, ?5)", params![now_ms(), actor_json, action, target, serde_json::to_string(&detail)?])?;
        Ok(())
    }

    // ---- Remote Screens ----

    pub fn upsert_screen(&self, info: &RemoteScreenInfo) -> Result<(), DbError> {
        let c = self.conn.lock().unwrap();
        c.execute(
            "INSERT INTO screens(screen_id, info_json, updated_at) VALUES(?1, ?2, ?3)
             ON CONFLICT(screen_id) DO UPDATE SET info_json=excluded.info_json, updated_at=excluded.updated_at",
            params![info.screen_id, serde_json::to_string(info)?, now_ms()],
        )?;
        Ok(())
    }

    pub fn list_screens(&self) -> Result<Vec<RemoteScreenInfo>, DbError> {
        let c = self.conn.lock().unwrap();
        let mut stmt = c.prepare("SELECT info_json FROM screens ORDER BY updated_at DESC")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?.filter_map(|r| r.ok().and_then(|s| serde_json::from_str(&s).ok())).collect();
        Ok(rows)
    }

    pub fn remove_screen(&self, screen_id: &str) -> Result<bool, DbError> {
        let c = self.conn.lock().unwrap();
        Ok(c.execute("DELETE FROM screens WHERE screen_id = ?1", params![screen_id])? > 0)
    }

    // ---- A project's Vault: what every agent of the project can read and use ----

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_vault_item(
        &self,
        item_id: &str,
        tree_id: &str,
        title: &str,
        category: &str,
        url: Option<&str>,
        username: Option<&str>,
        source_op_ref: Option<&str>,
        field_keys: &[String],
        sealed_fields: &[u8],
        (created_by, created_by_agent): (&str, Option<&str>),
    ) -> Result<VaultItemSummary, DbError> {
        let now = now_ms();
        let keys_json = serde_json::to_string(field_keys)?;
        let c = self.conn.lock().unwrap();
        c.execute(
            "INSERT INTO vault_items(item_id, tree_id, title, category, url, username, source_op_ref, field_keys_json, enc_fields, created_by, created_at, updated_at, created_by_agent)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11, ?12)
             ON CONFLICT(item_id) DO UPDATE SET
               title=excluded.title, category=excluded.category, url=excluded.url,
               username=excluded.username, source_op_ref=excluded.source_op_ref,
               field_keys_json=excluded.field_keys_json, enc_fields=excluded.enc_fields,
               updated_at=excluded.updated_at",
            params![item_id, tree_id, title, category, url, username, source_op_ref, keys_json, sealed_fields, created_by, now, created_by_agent],
        )?;
        drop(c);
        self.get_vault_item(tree_id, item_id).map(|s| s.summary)
    }

    pub fn get_vault_item(&self, tree_id: &str, item_id: &str) -> Result<StoredVaultItem, DbError> {
        let c = self.conn.lock().unwrap();
        let row: Option<StoredVaultItem> = c
            .query_row(
                "SELECT item_id, tree_id, title, category, url, username, source_op_ref, field_keys_json, created_by, created_at, updated_at, enc_fields, created_by_agent
                 FROM vault_items WHERE tree_id = ?1 AND item_id = ?2",
                params![tree_id, item_id],
                |r| Ok(StoredVaultItem { summary: vault_item_of(r)?, sealed_fields: r.get(11)?, created_by_agent: r.get(12)? }),
            )
            .optional()?;
        row.ok_or_else(|| DbError::NotFound(format!("vault item `{tree_id}/{item_id}`")))
    }

    pub fn list_vault_items(&self, tree_id: &str) -> Result<Vec<VaultItemSummary>, DbError> {
        let c = self.conn.lock().unwrap();
        let mut stmt = c.prepare(
            "SELECT item_id, tree_id, title, category, url, username, source_op_ref, field_keys_json, created_by, created_at, updated_at, created_by_agent
             FROM vault_items WHERE tree_id = ?1 ORDER BY updated_at DESC, title ASC",
        )?;
        let rows = stmt.query_map(params![tree_id], vault_item_of)?.collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn remove_vault_item(&self, tree_id: &str, item_id: &str) -> Result<bool, DbError> {
        let c = self.conn.lock().unwrap();
        let _ = c.execute("DELETE FROM vault_grants WHERE tree_id = ?1 AND item_id = ?2", params![tree_id, item_id])?;
        Ok(c.execute("DELETE FROM vault_items WHERE tree_id = ?1 AND item_id = ?2", params![tree_id, item_id])? > 0)
    }

    /// Whether the update that made every project's Vault its agents' has been made here
    /// ([`Self::record_vault_shared`]): once, at the first start of a build since.
    pub fn vault_sharing_recorded(&self) -> Result<bool, DbError> {
        Ok(self.get_meta(VAULT_SHARED_AT)?.is_some())
    }

    /// Every item kept, as (project, item), and whether only its project's lead could use it
    /// before the Vault was the whole project's: no agent had a share of it then that was
    /// still in force. (The shares themselves are kept as they were, and never read again
    /// but for this: a daemon of before, put back, finds them.)
    pub fn vault_items_before_sharing(&self) -> Result<Vec<(String, String, bool)>, DbError> {
        let now = now_ms();
        let c = self.conn.lock().unwrap();
        let mut stmt = c.prepare(
            "SELECT i.tree_id, i.item_id, NOT EXISTS (SELECT 1 FROM vault_grants g WHERE g.tree_id = i.tree_id AND g.item_id = i.item_id AND g.revoked_at IS NULL AND (g.expires_at IS NULL OR g.expires_at > ?1))
             FROM vault_items i ORDER BY i.tree_id",
        )?;
        let rows = stmt.query_map(params![now], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// The update made, at `at`: for each project that had items then, how many only its
    /// lead could use and how many of those were SSH keys. All at once, with the mark that
    /// it was made, so it is made once.
    pub fn record_vault_shared(&self, at: i64, projects: &[(String, u32, u32)]) -> Result<(), DbError> {
        let mut c = self.conn.lock().unwrap();
        let tx = c.transaction()?;
        for (tree_id, items, keys) in projects {
            tx.execute("INSERT OR IGNORE INTO vault_became_shared(tree_id, items, keys, at) VALUES(?1, ?2, ?3, ?4)", params![tree_id, items, keys, at])?;
        }
        tx.execute("INSERT INTO daemon_meta(key, value) VALUES(?1, ?2) ON CONFLICT(key) DO NOTHING", params![VAULT_SHARED_AT, at.to_string()])?;
        tx.commit()?;
        Ok(())
    }

    /// What the update changed for `tree_id`, where it had items then.
    pub fn vault_became_shared(&self, tree_id: &str) -> Result<Option<olo_armada_proto::BecameShared>, DbError> {
        let c = self.conn.lock().unwrap();
        Ok(c.query_row("SELECT items, keys, at, shell_told FROM vault_became_shared WHERE tree_id = ?1", params![tree_id], became_shared_of).optional()?)
    }

    /// [`Self::vault_became_shared`] for a person's `oa vault list`, which says it once: as
    /// it was (`shell_told`: said before), and from now on said.
    pub fn vault_became_shared_for_shell(&self, tree_id: &str) -> Result<Option<olo_armada_proto::BecameShared>, DbError> {
        let c = self.conn.lock().unwrap();
        let was = c.query_row("SELECT items, keys, at, shell_told FROM vault_became_shared WHERE tree_id = ?1", params![tree_id], became_shared_of).optional()?;
        if was.as_ref().is_some_and(|b| !b.shell_told) {
            c.execute("UPDATE vault_became_shared SET shell_told = 1 WHERE tree_id = ?1", params![tree_id])?;
        }
        Ok(was)
    }

    /// The projects whose event for the update hasn't been raised yet.
    pub fn vault_became_shared_unannounced(&self) -> Result<Vec<(String, olo_armada_proto::BecameShared)>, DbError> {
        let c = self.conn.lock().unwrap();
        let mut stmt = c.prepare("SELECT items, keys, at, shell_told, tree_id FROM vault_became_shared WHERE announced = 0 ORDER BY tree_id")?;
        let rows = stmt.query_map([], |r| Ok((r.get(4)?, became_shared_of(r)?)))?.collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// The update's event raised for `tree_id`.
    pub fn vault_became_shared_announced(&self, tree_id: &str) -> Result<(), DbError> {
        let c = self.conn.lock().unwrap();
        c.execute("UPDATE vault_became_shared SET announced = 1 WHERE tree_id = ?1", params![tree_id])?;
        Ok(())
    }

    /// Purge events & delivered notifications older than `retention_days`.
    pub fn purge_retention(&self, retention_days: u32) -> Result<usize, DbError> {
        if retention_days == 0 {
            return Ok(0);
        }
        let cutoff = now_ms().saturating_sub((retention_days as i64) * 86_400_000);
        let c = self.conn.lock().unwrap();
        let n1 = c.execute("DELETE FROM events WHERE ts < ?1", params![cutoff])?;
        let n2 = c.execute("DELETE FROM notifications WHERE delivered = 1 AND ts < ?1", params![cutoff])?;
        Ok(n1 + n2)
    }
}

/// The meta key that says the update making every project's Vault its agents' was made.
const VAULT_SHARED_AT: &str = "vault_shared_with_project_at";

/// An item as listed, from a row whose first eleven columns are
/// `item_id, tree_id, title, category, url, username, source_op_ref, field_keys_json,
/// created_by, created_at, updated_at`, and which has `created_by_agent`.
fn vault_item_of(r: &rusqlite::Row<'_>) -> rusqlite::Result<VaultItemSummary> {
    let keys_s: String = r.get(7)?;
    Ok(VaultItemSummary {
        item_id: r.get(0)?,
        tree_id: r.get(1)?,
        title: r.get(2)?,
        category: r.get(3)?,
        url: r.get(4)?,
        username: r.get(5)?,
        source_op_ref: r.get(6)?,
        field_keys: serde_json::from_str(&keys_s).unwrap_or_default(),
        created_by: r.get(8)?,
        created_at: r.get(9)?,
        updated_at: r.get(10)?,
        added_by_agent: r.get::<_, Option<String>>("created_by_agent")?.is_some(),
    })
}

/// What the update changed for a project, from `items, keys, at, shell_told`.
fn became_shared_of(r: &rusqlite::Row<'_>) -> rusqlite::Result<olo_armada_proto::BecameShared> {
    Ok(olo_armada_proto::BecameShared { items: r.get(0)?, keys: r.get(1)?, at: r.get(2)?, shell_told: r.get(3)? })
}

fn read_agent(c: &Connection, tree_id: &str, handle: &str) -> Result<StoredAgent, DbError> {
    c.query_row(
        "SELECT agent_id, manifest_json, state_json, wait_state_json, status_note, lineage_json, usage_json, resources_json, last_message, updated_at, refused_json
         FROM agents WHERE tree_id = ?1 AND handle = ?2 AND pruned = 0",
        params![tree_id, handle],
        row_to_stored_agent,
    )
    .optional()?
    .ok_or_else(|| DbError::NotFound(format!("agent `{tree_id}/{handle}`")))
}

/// `agent` saved, at time `now`, which it returns.
fn write_agent(c: &Connection, agent: &StoredAgent, now: i64) -> Result<i64, DbError> {
    c.execute(
        "UPDATE agents SET manifest_json=?1, state_json=?2, wait_state_json=?3, status_note=?4, lineage_json=?5, usage_json=?6, resources_json=?7, last_message=?8, updated_at=?9
         WHERE tree_id=?10 AND handle=?11",
        params![
            serde_json::to_string(&agent.manifest)?,
            serde_json::to_string(&agent.state)?,
            serde_json::to_string(&agent.wait_state)?,
            agent.status_note,
            serde_json::to_string(&agent.lineage)?,
            serde_json::to_string(&agent.usage)?,
            serde_json::to_string(&agent.resources)?,
            agent.last_message,
            now,
            agent.manifest.tree_id,
            agent.manifest.handle,
        ],
    )?;
    Ok(now)
}

fn row_to_stored_agent(r: &rusqlite::Row<'_>) -> rusqlite::Result<StoredAgent> {
    let manifest_s: String = r.get(1)?;
    let state_s: String = r.get(2)?;
    let ws_s: String = r.get(3)?;
    let lin_s: String = r.get(5)?;
    let usg_s: String = r.get(6)?;
    let res_s: String = r.get(7)?;
    Ok(StoredAgent {
        agent_id: r.get(0)?,
        manifest: serde_json::from_str(&manifest_s).map_err(|e| rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, Box::new(e)))?,
        state: serde_json::from_str(&state_s).unwrap_or_default(),
        wait_state: serde_json::from_str(&ws_s).unwrap_or_default(),
        status_note: r.get(4)?,
        lineage: serde_json::from_str(&lin_s).unwrap_or_default(),
        usage: serde_json::from_str(&usg_s).unwrap_or_default(),
        resources: serde_json::from_str(&res_s).unwrap_or_default(),
        last_message: r.get(8)?,
        updated_at: r.get(9)?,
        refused: r.get::<_, Option<String>>(10)?.and_then(|s| serde_json::from_str(&s).ok()),
    })
}

/// Agent `handle` of `tree_id` gone for good, with all it was given ([`Db::prune_agent`]):
/// how many rows of it went. (What it added to the Vault stays: that is the project's, and
/// a person removes it.)
fn forget_agent(tx: &rusqlite::Transaction<'_>, tree_id: &str, handle: &str) -> Result<usize, DbError> {
    let now = now_ms();
    let n = tx.execute("DELETE FROM agents WHERE tree_id = ?1 AND handle = ?2", params![tree_id, handle])?;
    // (Its mail goes with it: kept by the name, a message queued while it was stopped was
    // the next one's of that name, a person's terminal's too, and typed into its shell.)
    tx.execute("DELETE FROM inbox WHERE tree_id = ?1 AND agent_handle = ?2", params![tree_id, handle])?;
    let manifest: Option<String> = tx.query_row("SELECT manifest_json FROM trees WHERE tree_id = ?1", params![tree_id], |r| r.get(0)).optional()?;
    if let Some(json) = manifest
        && let Ok(mut tree) = serde_json::from_str::<TreeManifest>(&json)
        && tree.owner_role_handle.as_deref() == Some(handle)
    {
        tree.owner_role_handle = None;
        tx.execute("UPDATE trees SET manifest_json = ?2, updated_at = ?3 WHERE tree_id = ?1", params![tree_id, serde_json::to_string(&tree)?, now])?;
    }
    Ok(n)
}

/// Agents a build from before pruned by marking them only: gone for good as a prune is now,
/// before any request is taken. (Kept, an agent made with the name took up the old one's
/// id, and what was shared with it.)
fn forget_marked_pruned(c: &mut Connection) -> Result<(), DbError> {
    let tx = c.transaction()?;
    let marked: Vec<(String, String)> = {
        let mut stmt = tx.prepare("SELECT tree_id, handle FROM agents WHERE pruned != 0")?;
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?
    };
    for (tree, handle) in &marked {
        forget_agent(&tx, tree, handle)?;
    }
    tx.commit()?;
    Ok(())
}

/// What an entry that isn't a plain message is, as its line says it
/// (`deliver::sender_line`): the reminder it gives again and why, whose words Keep It
/// Going's nudge is in; or a reminder set and kept, never handed over of itself.
#[derive(Clone, Debug, Default)]
pub struct EntryOf {
    /// A reminder given again: the reminder (a kept, pinned item's id).
    pub reminder_of: Option<String>,
    /// Given again after a compaction (else now, by Give Now).
    pub after_compaction: bool,
    /// Keep It Going's: whose words, as recorded.
    pub words_by: Option<olo_armada_proto::SetBy>,
    /// Kept and never handed over of itself: a reminder set without Give Now.
    pub kept_only: bool,
}

/// The inbox's columns as [`inbox_row`] reads them.
const INBOX_COLUMNS: &str = "id, tree_id, agent_handle, pinned, body, envelope_json, created_at, delivered_at, consumed_at, last_given_at, edited_at, kind, via, reminder_of, after_compaction, words_by";

fn inbox_kind_str(kind: InboxKind) -> &'static str {
    match kind {
        InboxKind::Message | InboxKind::Unknown => "message",
        InboxKind::Reminder => "reminder",
        InboxKind::KeepGoing => "keep_going",
    }
}

fn init_schema(c: &Connection) -> Result<(), rusqlite::Error> {
    init_tables(c)?;
    // (Added by ARMADA-HOST-1 D to an inbox an earlier build made: what an entry is, and
    // the road it was given by.)
    let has = |column: &str| -> rusqlite::Result<bool> {
        let mut stmt = c.prepare("SELECT 1 FROM pragma_table_info('inbox') WHERE name = ?1")?;
        stmt.exists(params![column])
    };
    if !has("kind")? {
        c.execute_batch("ALTER TABLE inbox ADD COLUMN kind TEXT NOT NULL DEFAULT 'message'")?;
    }
    if !has("via")? {
        c.execute_batch("ALTER TABLE inbox ADD COLUMN via TEXT")?;
    }
    // (Taken by a road and not yet known given: put back by the next daemon where this one
    // ended first. See `Db::put_back_unconfirmed`.)
    if !has("handing")? {
        c.execute_batch("ALTER TABLE inbox ADD COLUMN handing INTEGER NOT NULL DEFAULT 0")?;
    }
    // (What an entry that isn't a plain message is: the reminder it gives again and why,
    // whose words a nudge is in. See `EntryOf`.)
    if !has("reminder_of")? {
        c.execute_batch("ALTER TABLE inbox ADD COLUMN reminder_of TEXT")?;
    }
    if !has("after_compaction")? {
        c.execute_batch("ALTER TABLE inbox ADD COLUMN after_compaction INTEGER NOT NULL DEFAULT 0")?;
    }
    if !has("words_by")? {
        c.execute_batch("ALTER TABLE inbox ADD COLUMN words_by TEXT")?;
    }
    Ok(())
}

fn init_tables(c: &Connection) -> Result<(), rusqlite::Error> {
    c.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS daemon_meta (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS trees (
            tree_id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            root_cwd TEXT NOT NULL,
            manifest_json TEXT NOT NULL,
            updated_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS agents (
            tree_id TEXT NOT NULL,
            handle TEXT NOT NULL,
            agent_id TEXT NOT NULL UNIQUE,
            manifest_json TEXT NOT NULL,
            state_json TEXT NOT NULL,
            wait_state_json TEXT NOT NULL,
            status_note TEXT,
            lineage_json TEXT NOT NULL,
            usage_json TEXT NOT NULL,
            resources_json TEXT NOT NULL,
            last_message TEXT,
            updated_at INTEGER NOT NULL,
            pruned INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (tree_id, handle)
        );
        CREATE TABLE IF NOT EXISTS events (
            seq INTEGER PRIMARY KEY AUTOINCREMENT,
            ts INTEGER NOT NULL,
            tree_id TEXT NOT NULL,
            agent_id TEXT,
            handle TEXT,
            kind TEXT NOT NULL,
            summary TEXT NOT NULL,
            payload_json TEXT NOT NULL,
            last_message TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_events_tree_seq ON events(tree_id, seq);
        CREATE TABLE IF NOT EXISTS cursors (
            tree_id TEXT NOT NULL,
            role TEXT NOT NULL,
            last_seq INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            PRIMARY KEY (tree_id, role)
        );
        CREATE TABLE IF NOT EXISTS inbox (
            id TEXT PRIMARY KEY,
            tree_id TEXT NOT NULL,
            agent_handle TEXT NOT NULL,
            pinned INTEGER NOT NULL DEFAULT 0,
            body TEXT NOT NULL,
            envelope_json TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            delivered_at INTEGER,
            consumed_at INTEGER
        );
        CREATE INDEX IF NOT EXISTS idx_inbox_agent ON inbox(tree_id, agent_handle, pinned);
        CREATE TABLE IF NOT EXISTS pins (
            tree_id TEXT NOT NULL,
            name TEXT NOT NULL,
            pin_json TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            PRIMARY KEY (tree_id, name)
        );
        CREATE TABLE IF NOT EXISTS deliveries (
            item_id TEXT PRIMARY KEY,
            tree_id TEXT NOT NULL,
            at_ms INTEGER NOT NULL,
            size INTEGER NOT NULL,
            delivery_json TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_deliveries_tree ON deliveries(tree_id, at_ms);
        CREATE TABLE IF NOT EXISTS board (
            id TEXT PRIMARY KEY,
            tree_id TEXT NOT NULL,
            section TEXT NOT NULL,
            text TEXT NOT NULL,
            owner TEXT,
            updated_by TEXT NOT NULL,
            updated_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS jobs (
            job_id TEXT PRIMARY KEY,
            tree_id TEXT NOT NULL,
            record_json TEXT NOT NULL,
            updated_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS slots (
            name TEXT PRIMARY KEY,
            capacity INTEGER NOT NULL,
            held_json TEXT NOT NULL,
            queued_json TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS user_profiles (
            handle TEXT PRIMARY KEY,
            profile_json TEXT NOT NULL,
            updated_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS notifications (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            user_handle TEXT NOT NULL,
            ts INTEGER NOT NULL,
            tree_id TEXT NOT NULL,
            handle TEXT,
            title TEXT NOT NULL,
            body TEXT NOT NULL,
            urgent INTEGER NOT NULL DEFAULT 0,
            delivered INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS audit_log (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            ts INTEGER NOT NULL,
            actor_json TEXT NOT NULL,
            action TEXT NOT NULL,
            target TEXT NOT NULL,
            detail_json TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS screens (
            screen_id TEXT PRIMARY KEY,
            info_json TEXT NOT NULL,
            updated_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS vault_items (
            item_id TEXT PRIMARY KEY,
            tree_id TEXT NOT NULL,
            title TEXT NOT NULL,
            category TEXT NOT NULL,
            url TEXT,
            username TEXT,
            source_op_ref TEXT,
            field_keys_json TEXT NOT NULL,
            enc_fields BLOB NOT NULL,
            created_by TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_vault_items_tree ON vault_items(tree_id);
        CREATE TABLE IF NOT EXISTS vault_grants (
            grant_id TEXT PRIMARY KEY,
            tree_id TEXT NOT NULL,
            item_id TEXT NOT NULL,
            grantee_handle TEXT NOT NULL,
            granted_by TEXT NOT NULL,
            allowed_fields_json TEXT NOT NULL,
            granted_at INTEGER NOT NULL,
            expires_at INTEGER,
            note TEXT,
            revoked_at INTEGER
        );
        CREATE INDEX IF NOT EXISTS idx_vault_grants_lookup ON vault_grants(tree_id, grantee_handle, item_id);
        CREATE TABLE IF NOT EXISTS vault_became_shared (
            tree_id TEXT PRIMARY KEY,
            items INTEGER NOT NULL,
            keys INTEGER NOT NULL,
            at INTEGER NOT NULL,
            announced INTEGER NOT NULL DEFAULT 0,
            shell_told INTEGER NOT NULL DEFAULT 0
        );
        ",
    )?;
    // (Columns a table has gained since it was made: added to an older database, its rows
    // read as none. A Vault item's `created_by_agent`, the agent that added it by its id: a
    // daemon of before reads past it. An agent's `refused_json`, what auto mode refused it
    // this turn: the same.)
    for (table, column, kind) in [("inbox", "last_given_at", "INTEGER"), ("inbox", "edited_at", "INTEGER"), ("vault_items", "created_by_agent", "TEXT"), ("agents", "refused_json", "TEXT")] {
        let has: bool = c.prepare(&format!("SELECT 1 FROM pragma_table_info('{table}') WHERE name = ?1"))?.exists(params![column])?;
        if !has {
            c.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {kind}"))?;
        }
    }
    Ok(())
}

/// An inbox row as read by every query of it (their columns in [`inbox_row`]'s order);
/// `unreadable`, its sender where the row's can't be read.
fn inbox_row(r: &rusqlite::Row<'_>, unreadable: impl FnOnce() -> MessageEnvelope) -> rusqlite::Result<InboxItem> {
    let env_s: String = r.get(5)?;
    let kind: String = r.get(11)?;
    let via: Option<String> = r.get(12)?;
    let words_by: Option<String> = r.get(15)?;
    Ok(InboxItem {
        id: r.get(0)?,
        tree_id: r.get(1)?,
        agent_handle: r.get(2)?,
        pinned: r.get::<_, i64>(3)? != 0,
        body: r.get(4)?,
        envelope: serde_json::from_str(&env_s).unwrap_or_else(|_| unreadable()),
        created_at: r.get(6)?,
        delivered_at: r.get(7)?,
        consumed_at: r.get(8)?,
        last_given_at: r.get(9)?,
        edited_at: r.get(10)?,
        kind: serde_json::from_value(serde_json::Value::String(kind)).unwrap_or(InboxKind::Unknown),
        via: via.and_then(|v| serde_json::from_value(serde_json::Value::String(v)).ok()),
        reminder_of: r.get(13)?,
        after_compaction: r.get::<_, i64>(14)? != 0,
        words_by: words_by.and_then(|w| serde_json::from_str(&w).ok()),
    })
}

fn unknown_sender() -> MessageEnvelope {
    MessageEnvelope::Relayed { original_person: "unknown".into(), via_agent: "unknown".into(), via_session_id: String::new() }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An agent's saves are told with times each later than every one before, in this run
    /// and the ones before it, and each record handed back carries the time it was saved at:
    /// what an app keeps of an agent is the newest it was told. (A save's record kept the
    /// time it was read at, so what was told from it looked no newer than a list read before
    /// the change; and a clock set back before the daemon started again gave its first saves
    /// times older than what apps were showing.)
    #[test]
    fn each_save_of_an_agent_is_later_than_every_one_before_it_across_runs() {
        let dir = PathBuf::from("/var/tmp").join(format!("olo-db-test-{}", new_id()));
        let path = dir.join("armada.db");
        let db = Db::open(&path).unwrap();
        db.upsert_agent(&AgentManifest::minimal("website", "term", olo_armada_proto::CliKind::Command, "/")).unwrap();
        // (Saved a day ahead of this clock, as by a clock since set back a day.)
        let ahead = now_ms() + 86_400_000;
        db.conn.lock().unwrap().execute("UPDATE agents SET updated_at = ?1", params![ahead]).unwrap();
        drop(db);
        let db = Db::open(&path).unwrap();
        let mut agent = db.get_agent("website", "term").unwrap();
        let mut told = vec![agent.updated_at];
        for note in ["one", "two"] {
            agent.status_note = Some(note.into());
            db.save_agent(&mut agent).unwrap();
            told.push(agent.updated_at);
            assert_eq!(db.get_agent("website", "term").unwrap().updated_at, agent.updated_at, "a save's record was handed back with another time than it was saved at");
        }
        let changed = db.update_agent("website", "term", |a| a.status_note = Some("three".into())).unwrap();
        told.push(changed.updated_at);
        assert!(told.windows(2).all(|w| w[1] > w[0]), "an agent's saves weren't each later than the one before: {told:?}");
        let _ = std::fs::remove_dir_all(dir);
    }
}
