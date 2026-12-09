//! Daemon-owned background Job Runner with named exclusive locks and counted
//! resource slots (`at most N heavy builds at once`).
//!
//! Because jobs are direct children of `olo-armadad` rather than an agent PTY,
//! they survive `/fork`, compaction, and agent restarts cleanly and emit
//! `JobStarted` / `JobFinished` events directly into the tree's durable inbox.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::OpenOptions;
use std::os::fd::{AsRawFd as _, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Condvar, Mutex as StdMutex, mpsc::SyncSender};
use std::time::{Duration, Instant};

use olo_armada_proto::{EventKind, JobRecord, JobStatus, LockInfo, ServerPush, SlotInfo, new_id, now_ms};
use olo_armada_proto::holds::{HOLD_WAIT_DEFAULT_SECS, HOLD_WAIT_MAX_SECS, HoldKind, RECLAIM_SECS};

use crate::db::Db;

#[derive(Default)]
struct CoordState {
    /// Named exclusive locks (at most 1 holder at a time, e.g. `landing-gate`).
    locks: HashMap<String, (Option<String>, VecDeque<String>)>,
    /// Counted resource slots (`name -> (capacity, holders, queue)`).
    slots: HashMap<String, (u32, Vec<String>, VecDeque<String>)>,
    /// The process that asked for each slot an `oa slot exec` waits for or holds (slot,
    /// holder), as its connection said it (`SO_PEERPIDFD`): one that ended is taken off the
    /// queue, and what it held given back, as nothing else would (a client that gave up
    /// waiting, one killed while it held).
    askers: HashMap<(String, String), Arc<OwnedFd>>,
    /// Cancelled job IDs.
    cancelled: HashSet<String>,
    /// Live process group IDs for running jobs so `cancel()` kills them immediately.
    running_pgids: HashMap<String, libc::pid_t>,
    /// Of those, the agents' jobs: their process (their init), and whose (tree, handle).
    agents_jobs: HashMap<libc::pid_t, (String, String)>,
    /// Jobs this runner is running, from submission until all their end is done (their
    /// lock and slot given back, `JobFinished` told): a waiter on one waits for that, not
    /// for its record, saved first.
    active: HashSet<String>,
    /// What a daemon started again keeps for those who held it as the one before it went
    /// (kind, name, holder), until when: a hold's to take back as its client asks again
    /// ([`JobRunner::hold`]'s `reclaim`), a running job's as it is waited for again; given
    /// back after ([`RECLAIM_SECS`]). Its places are held all the while.
    reserved: HashMap<(HoldKind, String, String), Instant>,
    /// Who cancelled each job cancelled, where said.
    cancelled_by: HashMap<String, String>,
    /// For each job someone follows the log of, the writing ends of pipes whose readers are
    /// told it has ended (each dropped as it ends: [`JobRunner::on_end`]).
    followers: HashMap<String, Vec<std::os::fd::OwnedFd>>,
    /// Running jobs of a daemon before this one that was stopped or crashed, still running
    /// (a person's: nothing ends it with the daemon), waited for by their pidfd: not this
    /// daemon's children, never ended by it ([`JobRunner::take_up`]).
    watched: HashSet<String>,
    /// Told of each job's end, once, after its record is saved: the engine's, which tells the
    /// agent that asked for it ([`JobRunner::on_job_end`]).
    told: Option<JobEnd>,
    /// Where a change to the slots or the locks is said ([`ServerPush::SlotsChanged`]).
    push: Option<crate::engine::PushSubs>,
}

/// What is told of a job's end ([`JobRunner::on_job_end`]).
pub type JobEnd = Arc<dyn Fn(&JobRecord) + Send + Sync>;

/// How an agent's job is run: under the daemon's own program as its init (None: tests', run
/// as it is), with its agent's environment ([`crate::engine::ArmadaEngine::job_env`]).
pub struct AgentsJob {
    pub init: Option<PathBuf>,
    pub env: std::collections::BTreeMap<String, String>,
}

/// The meta key the locks held are kept under (`{name: holder}`), for a daemon started
/// again to keep them for their holders as slots' places are ([`CoordState::reserved`]).
const LOCKS_HELD: &str = "locks_held";

/// Daemon-owned job coordinator + executor.
///
/// (One order of locks everywhere: the runner's (`coord`), then the database's. Each change
/// to the slots or the locks is saved under the runner's lock, so what the database says of
/// them is in the order they were made: two ends at once saved outside it could save out of
/// order, and a start believes what was saved of holders for [`RECLAIM_SECS`].)
pub struct JobRunner {
    db: Arc<Db>,
    state_dir: PathBuf,
    coord: Arc<(StdMutex<CoordState>, Condvar)>,
    push_tx: crate::engine::PushSubs,
}

impl JobRunner {
    pub fn new(db: Arc<Db>, state_dir: PathBuf, push_tx: crate::engine::PushSubs) -> Self {
        let mut state = CoordState { push: Some(push_tx.clone()), ..CoordState::default() };
        // (`build`, sized by the computer till anyone sets it: `oa slot set build N`.)
        state.slots.insert("build".into(), (build_places_here(), Vec::new(), VecDeque::new()));
        // (What was held as the daemon before this one went is kept for its holders a while:
        // a command run under `oa slot exec` goes on across an update, and its `oa` asks for
        // its places again. A running job's are its own again as it is taken up. How long is
        // counted from [`Self::take_up`], once the daemon answers: counted from here, a slow
        // start gave every place back before any holder could ask.)
        let until = Instant::now() + Duration::from_secs(RECLAIM_SECS);
        if let Ok(saved) = db.list_slots() {
            for s in saved {
                for holder in &s.held_by {
                    state.reserved.insert((HoldKind::Slot, s.name.clone(), holder.clone()), until);
                }
                state.slots.insert(s.name, (s.capacity.max(1), s.held_by, VecDeque::new()));
            }
        }
        let locks: HashMap<String, String> = db.get_meta(LOCKS_HELD).ok().flatten().and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default();
        for (name, holder) in locks {
            state.reserved.insert((HoldKind::Lock, name.clone(), holder.clone()), until);
            state.locks.insert(name, (Some(holder), VecDeque::new()));
        }
        Self { db, state_dir, coord: Arc::new((StdMutex::new(state), Condvar::new())), push_tx }
    }

    /// What the daemon before this one left, taken up once this one answers (`run_daemon`,
    /// after its socket is bound): the jobs it ran or queued ([`Self::take_up_jobs`]), and
    /// what was held as it went, kept for its holders [`RECLAIM_SECS`] from now, then given
    /// back (at once where its holder's process has gone, or its holder is a job that had
    /// ended). The engine's [`Self::on_job_end`] is set first, so a job found ended is told.
    pub fn take_up(&self) {
        let until = Instant::now() + Duration::from_secs(RECLAIM_SECS);
        {
            let mut st = self.coord.0.lock().unwrap_or_else(|e| e.into_inner());
            for at in st.reserved.values_mut() {
                *at = until;
            }
        }
        self.take_up_jobs();
        self.give_back_unclaimed(until);
    }

    /// `told` is told of each job's end, once, after its record is saved (on the job's thread).
    pub fn on_job_end(&self, told: JobEnd) {
        self.coord.0.lock().unwrap_or_else(|e| e.into_inner()).told = Some(told);
    }

    /// Slot `name` given `capacity` places (at least 1), made where there was none, and saved
    /// under the runner's lock. Made smaller than what is held, its holders keep their places
    /// and nobody new enters till fewer hold; one waiting for more places than it now has is
    /// woken, refused in words and taken off the queue. What it had before (none, where it was
    /// made), read under the same lock, and what it is now.
    pub fn configure_slot(&self, name: &str, capacity: u32) -> (Option<u32>, SlotInfo) {
        let cap = capacity.max(1);
        let (lock, cv) = &*self.coord;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        let from = st.slots.get(name).map(|(cap, _, _)| *cap);
        let entry = st.slots.entry(name.to_owned()).or_insert_with(|| (cap, Vec::new(), VecDeque::new()));
        entry.0 = cap;
        let info = slot_info(name, entry);
        // (Saved even where it is what it was: `build`'s first size is the computer's, kept
        // in memory alone till someone sets it, and set, it stays.)
        let _ = self.db.save_slot(&info);
        if from != Some(cap) {
            slots_changed(&st);
            cv.notify_all();
        }
        (from, info)
    }

    pub fn list_slots(&self) -> Vec<SlotInfo> {
        let (lock, cv) = &*self.coord;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        if free_askers_gone(&mut st, &self.db) {
            cv.notify_all();
        }
        let mut out: Vec<SlotInfo> =
            st.slots.iter().map(|(name, (cap, held, q))| SlotInfo { name: name.clone(), capacity: *cap, held_by: held.clone(), queued: q.iter().cloned().collect() }).collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// Acquire a counted slot for an external caller (`oa slot exec NAME -- CMD`),
    /// blocking up to `timeout_secs` (0 = wait up to 3600s). `asker`: the process that asked
    /// (its pidfd), where known: once it has ended it is taken off the queue, or what it held
    /// is given back.
    pub fn acquire_external_slot(&self, slot_name: &str, holder: &str, timeout_secs: u64, asker: Option<Arc<OwnedFd>>) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(if timeout_secs == 0 { 3600 } else { timeout_secs.min(86400) });
        let (mu, cv) = &*self.coord;
        let mut st = mu.lock().unwrap_or_else(|e| e.into_inner());
        st.slots.entry(slot_name.to_owned()).or_insert_with(|| (4, Vec::new(), VecDeque::new())).2.push_back(holder.to_owned());
        if let Some(asker) = asker {
            st.askers.insert((slot_name.to_owned(), holder.to_owned()), asker);
        }
        loop {
            if free_askers_gone(&mut st, &self.db) {
                cv.notify_all();
            }
            if !st.slots.get(slot_name).is_some_and(|(_, _, q)| q.iter().any(|h| h == holder)) {
                return Err(format!("the process that asked for slot `{slot_name}` has ended"));
            }
            let can_take = st.slots.get(slot_name).is_some_and(|(cap, held, q)| (held.len() as u32) < *cap && q.front().map(String::as_str) == Some(holder));
            if can_take {
                let entry = st.slots.get_mut(slot_name).unwrap();
                entry.2.pop_front();
                entry.1.push(holder.to_owned());
                let _ = self.db.save_slot(&slot_info(slot_name, entry));
                slots_changed(&st);
                return Ok(());
            }
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                if let Some((_, _, q)) = st.slots.get_mut(slot_name) {
                    q.retain(|id| id != holder);
                }
                st.askers.remove(&(slot_name.to_owned(), holder.to_owned()));
                cv.notify_all();
                return Err(format!("timed out waiting for slot `{slot_name}`"));
            };
            let (guard, _) = cv.wait_timeout(st, rem.min(Duration::from_millis(250))).unwrap_or_else(|e| e.into_inner());
            st = guard;
        }
    }

    /// Release a slot acquired via [`Self::acquire_external_slot`].
    pub fn release_external_slot(&self, slot_name: &str, holder: &str) {
        release_slot(&self.coord, &self.db, slot_name, holder);
    }

    /// The agent (tree, handle) whose job's process, the one the daemon started, is `pid`.
    pub fn agents_job(&self, pid: libc::pid_t) -> Option<(String, String)> {
        self.coord.0.lock().unwrap_or_else(|e| e.into_inner()).agents_jobs.get(&pid).cloned()
    }

    /// Cancel a queued OR actively running job, terminating its process group. One that isn't
    /// this runner's to end (ended, or not its own: [`CoordState::watched`]) is left as it is,
    /// nothing kept of the ask.
    pub fn cancel(&self, job_id: &str) {
        let (lock, cv) = &*self.coord;
        let pgid = {
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            if !st.active.contains(job_id) || st.watched.contains(job_id) {
                return;
            }
            st.cancelled.insert(job_id.to_owned());
            st.running_pgids.get(job_id).copied()
        };
        if let Some(pgid) = pgid {
            end_group(&self.coord, job_id, pgid);
        }
        cv.notify_all();
    }

    /// Block until `job_id` reaches a terminal state (`Succeeded`/`Failed`/`Cancelled`) or `timeout_secs` elapses.
    pub fn wait_job(&self, job_id: &str, timeout_secs: u64) -> Result<JobRecord, String> {
        let deadline = Instant::now() + Duration::from_secs(if timeout_secs == 0 { 1800 } else { timeout_secs.min(86400) });
        let (mu, cv) = &*self.coord;
        loop {
            // (Ended when its record says so, unless it is one of this runner's still
            // ending: its lock, its slot and its `JobFinished` come after the record.)
            let ending = mu.lock().unwrap_or_else(|e| e.into_inner()).active.contains(job_id);
            if !ending {
                // (Not this runner's: ended, unknown, or one it never ran, whose end no one
                // here will see (the daemon was started again while it ran). Looked at
                // again and again, it held a core till the wait's end.)
                let rec = self.db.get_job(job_id).map_err(|e| e.to_string())?.ok_or_else(|| format!("job `{job_id}` not found"))?;
                if matches!(rec.status, JobStatus::Succeeded | JobStatus::Failed | JobStatus::Cancelled) {
                    return Ok(rec);
                }
                let log = rec.output_path.as_deref().map(|p| format!(" (its log: {p})")).unwrap_or_default();
                return Err(format!("job `{job_id}` ran under the daemon before this one, which was started again meanwhile: how it ended isn't known{log}"));
            }
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                return self.db.get_job(job_id).map_err(|e| e.to_string())?.ok_or_else(|| format!("job `{job_id}` not found"));
            };
            let st = mu.lock().unwrap_or_else(|e| e.into_inner());
            if !st.active.contains(job_id) {
                continue;
            }
            // (Woken as any job of this runner's ends.)
            let _ = cv.wait_timeout(st, rem);
        }
    }

    /// Resolve a safe job log path strictly inside `$STATE_DIR/jobs/` (never arbitrary host files!).
    fn safe_log_path(&self, job_id: &str, requested_output_path: Option<&str>, log_dir: Option<&Path>) -> Result<PathBuf, String> {
        let jobs_dir = log_dir.map_or_else(|| self.state_dir.join("jobs"), Path::to_path_buf);
        std::fs::create_dir_all(&jobs_dir).map_err(|e| format!("create jobs dir: {e}"))?;
        if let Some(req) = requested_output_path.filter(|s| !s.trim().is_empty()) {
            let p = Path::new(req);
            // Only allow a bare filename inside `$STATE_DIR/jobs/` or a path explicitly inside `$STATE_DIR/jobs/`.
            if p.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
                return Err("job output_path cannot contain `..` traversal".into());
            }
            if p.is_absolute() {
                if !p.starts_with(&jobs_dir) {
                    return Err(format!("job output_path must stay inside `{}`", jobs_dir.display()));
                }
                return Ok(p.to_path_buf());
            }
            return Ok(jobs_dir.join(p));
        }
        Ok(jobs_dir.join(format!("{job_id}.log")))
    }

    /// Enqueue and run a command asynchronously under `olo-armadad`, respecting
    /// optional `lock_name` (exclusive), `slot_name` (counted concurrency),
    /// and live log streaming to disk.
    /// An agent's job (`agents`) runs as its run does, under the daemon's init and with its
    /// agent's environment, its log in the agent's own folder (`log_dir`).
    #[allow(clippy::too_many_arguments)]
    pub fn submit(
        &self,
        tree_id: String,
        requested_by: Option<String>,
        name: String,
        command: Vec<String>,
        cwd: String,
        lock_name: Option<String>,
        slot_name: Option<String>,
        output_path: Option<String>,
        retry_on_capacity: bool,
        agents: Option<AgentsJob>,
        log_dir: Option<PathBuf>,
        quiet: bool,
    ) -> Result<JobRecord, String> {
        self.submit_job(tree_id, requested_by, name, command, cwd, lock_name, slot_name, output_path, retry_on_capacity, agents, log_dir, quiet, None)
    }

    /// [`Self::submit`], of a job run again: `rerun`, who ran it again (`@NAME`) and the
    /// job it runs again, on its record (`rerun_by`, `rerun_of`).
    #[allow(clippy::too_many_arguments)]
    pub fn submit_job(
        &self,
        tree_id: String,
        requested_by: Option<String>,
        name: String,
        command: Vec<String>,
        cwd: String,
        lock_name: Option<String>,
        slot_name: Option<String>,
        output_path: Option<String>,
        retry_on_capacity: bool,
        agents: Option<AgentsJob>,
        log_dir: Option<PathBuf>,
        quiet: bool,
        rerun: Option<(String, String)>,
    ) -> Result<JobRecord, String> {
        if command.is_empty() {
            return Err("job command cannot be empty".into());
        }
        let job_id = new_id();
        let log_path = self.safe_log_path(&job_id, output_path.as_deref(), log_dir.as_deref())?;
        let rec = JobRecord {
            job_id: job_id.clone(),
            tree_id: tree_id.clone(),
            requested_by,
            name,
            command,
            cwd,
            lock_name,
            slot_name,
            status: JobStatus::Queued,
            exit_code: None,
            output_path: Some(log_path.to_string_lossy().to_string()),
            summary: None,
            retry_on_capacity,
            retries: 0,
            created_at: now_ms(),
            started_at: None,
            finished_at: None,
            signal: None,
            start_error: None,
            cancelled_by: None,
            quiet,
            pid: None,
            pid_started: None,
            end_unknown: None,
            rerun_by: rerun.as_ref().map(|(by, _)| by.clone()),
            rerun_of: rerun.map(|(_, of)| of),
        };
        // (An agent's job saved only while the agent is: one asked as its agent was pruned
        // either is there when the prune reads its jobs, which refuses it, or finds the agent
        // gone and isn't run, in its sandbox, logging into a folder made again.)
        match (&agents, rec.requested_by.as_deref()) {
            (Some(_), Some(handle)) => {
                if !self.db.insert_agents_job(&rec, handle).map_err(|e| format!("job `{}` wasn’t saved: {e}", rec.name))? {
                    return Err(format!("`{handle}` is gone: its record was removed as it asked for job `{}`", rec.name));
                }
            }
            _ => {
                let _ = self.db.save_job(&rec);
            }
        }
        self.coord.0.lock().unwrap_or_else(|e| e.into_inner()).active.insert(job_id.clone());

        let db = self.db.clone();
        let coord = self.coord.clone();
        let push_tx = self.push_tx.clone();
        let mut job = rec.clone();

        std::thread::Builder::new()
            .name(format!("job-{}", &job.job_id[..8.min(job.job_id.len())]))
            .spawn(move || {
                // Acquire optional exclusive lock & counted resource slot in deterministic order.
                if let Some(ref lk) = job.lock_name
                    && !acquire_lock(&coord, &db, lk, &job.job_id)
                {
                    mark_cancelled(&coord, &db, &push_tx, &mut job);
                    return;
                }
                if let Some(ref sl) = job.slot_name {
                    if !acquire_slot(&coord, &db, &job.tree_id, sl, &job.job_id) {
                        if let Some(ref lk) = job.lock_name {
                            release_lock(&coord, &db, lk, &job.job_id);
                        }
                        mark_cancelled(&coord, &db, &push_tx, &mut job);
                        return;
                    }
                    emit_event(
                        &db,
                        &push_tx,
                        &job.tree_id,
                        job.requested_by.as_deref(),
                        EventKind::SlotAcquired,
                        format!("slot `{sl}` acquired by job `{}`", job.name),
                        serde_json::json!({"slot": sl, "job_id": job.job_id}),
                    );
                }

                job.status = JobStatus::Running;
                job.started_at = Some(now_ms());
                let _ = db.save_job(&job);
                emit_event(
                    &db,
                    &push_tx,
                    &job.tree_id,
                    job.requested_by.as_deref(),
                    EventKind::JobStarted,
                    format!("job `{}` started (log: {})", job.name, log_path.display()),
                    serde_json::to_value(&job).unwrap_or_default(),
                );

                let mut attempts = 0u32;
                // (The signal that ended it, where one did.)
                let mut signal = None;
                let (code, cancelled_flag) = loop {
                    if coord.0.lock().unwrap_or_else(|e| e.into_inner()).cancelled.contains(&job.job_id) {
                        break (-1, true);
                    }
                    attempts += 1;
                    let log_file = match open_log(&log_path, attempts == 1) {
                        Ok(f) => f,
                        Err(e) => {
                            write_log(&log_path, &format!("cannot open job log: {e}\n"));
                            break (-1, false);
                        }
                    };
                    let err_file = match log_file.try_clone() {
                        Ok(f) => f,
                        Err(e) => {
                            write_log(&log_path, &format!("clone log fd failed: {e}\n"));
                            break (-1, false);
                        }
                    };
                    let mut cmd = job_command(&job.command, &job.cwd, agents.as_ref());
                    cmd.stdout(Stdio::from(log_file)).stderr(Stdio::from(err_file));
                    match cmd.spawn() {
                        Ok(mut child) => {
                            let pid = child.id() as libc::pid_t;
                            // (Its process, by number and start: a daemon updated while it runs
                            // waits for it again, as `JobRunner::take_up_jobs` does.)
                            job.pid = Some(pid);
                            job.pid_started = proc_start(pid).map(|(at, _)| at);
                            let _ = db.save_job(&job);
                            // (Cancelled between the look above and now, while its process
                            // was being started: `cancel` found no process to end, so it is
                            // ended here. Left to run, a job cancelled as it started ran to
                            // its own end and was only then called cancelled.)
                            // (Whose, where it is an agent's: a person's is "@NAME".)
                            let agents_handle = agents.as_ref().and(job.requested_by.clone().filter(|by| !by.starts_with('@')));
                            let cancelled_meanwhile = {
                                let mut st = coord.0.lock().unwrap_or_else(|e| e.into_inner());
                                st.running_pgids.insert(job.job_id.clone(), pid);
                                if let Some(handle) = agents_handle {
                                    st.agents_jobs.insert(pid, (job.tree_id.clone(), handle));
                                }
                                st.cancelled.contains(&job.job_id)
                            };
                            if cancelled_meanwhile {
                                end_group(&coord, &job.job_id, pid);
                            }
                            let exit_code = match child.wait() {
                                Ok(st) => {
                                    let (code, sig) = exit_of(st);
                                    signal = sig;
                                    code
                                }
                                Err(_) => -1,
                            };
                            {
                                let mut st = coord.0.lock().unwrap_or_else(|e| e.into_inner());
                                st.running_pgids.remove(&job.job_id);
                                st.agents_jobs.remove(&pid);
                            }
                            let was_cancelled = coord.0.lock().unwrap_or_else(|e| e.into_inner()).cancelled.contains(&job.job_id);
                            if was_cancelled {
                                break (exit_code, true);
                            }
                            if exit_code != 0 && job.retry_on_capacity && attempts < 3 {
                                let tail_text = read_file_tail(&log_path, 4096);
                                let lower = tail_text.to_ascii_lowercase();
                                let is_capacity = lower.contains("503 service unavailable")
                                    || lower.contains("overloaded_error")
                                    || lower.contains("no capacity available for model")
                                    || lower.contains("capacity_exhausted");
                                let is_content_filter = lower.contains("content_filter") || lower.contains("blocked by safety");
                                if is_capacity && !is_content_filter {
                                    job.retries = attempts;
                                    let _ = db.save_job(&job);
                                    std::thread::sleep(Duration::from_secs(2));
                                    continue;
                                }
                            }
                            break (exit_code, false);
                        }
                        Err(e) => {
                            write_log(&log_path, &format!("spawn error: {e}\n"));
                            job.start_error = Some(start_failed(&job, &e));
                            break (-1, false);
                        }
                    }
                };

                // (No exit code where it never ran.)
                let code = (job.start_error.is_none() || code != -1).then_some(code);
                finish(&coord, &db, &push_tx, &mut job, &log_path, code, signal, cancelled_flag);
            })
            .map_err(|e| {
                self.coord.0.lock().unwrap_or_else(|e| e.into_inner()).active.remove(&job_id);
                self.coord.1.notify_all();
                e.to_string()
            })?;

        Ok(rec)
    }

    /// What each tree keeps for its own retention (`retention_days`; 0 keeps everything),
    /// removed: its jobs that ended before it, their logs with them (never one running or
    /// waiting), its events and its delivered notifications. Now, and once a day after, on a
    /// thread asleep between; each tree's removal said in one event, with its counts.
    pub fn keep_by_retention(self: &Arc<Self>) {
        let runner = Arc::downgrade(self);
        let _ = std::thread::Builder::new().name("armada-retention".into()).spawn(move || {
            while let Some(runner) = runner.upgrade() {
                runner.purge_past_retention();
                drop(runner);
                std::thread::sleep(Duration::from_secs(86_400));
            }
        });
    }

    fn purge_past_retention(&self) {
        let Ok(trees) = self.db.list_trees() else { return };
        for tree in trees {
            let Ok(manifest) = self.db.get_tree(&tree.tree_id) else { continue };
            let days = manifest.retention_days;
            if days == 0 {
                continue;
            }
            let cutoff = now_ms().saturating_sub(i64::from(days) * 86_400_000);
            let jobs = self.db.purge_jobs(&tree.tree_id, cutoff).unwrap_or_default();
            let mut logs = 0;
            for job in &jobs {
                // (Its log alone, where it is still a file: never what a link there names.)
                if let Some(path) = job.output_path.as_deref().map(Path::new)
                    && std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
                    && std::fs::remove_file(path).is_ok()
                {
                    logs += 1;
                }
            }
            let (events, notices, messages) = self.db.purge_retention(&tree.tree_id, cutoff).unwrap_or_default();
            if jobs.is_empty() && events == 0 && notices == 0 && messages == 0 {
                continue;
            }
            let n = |count: usize, one: &str| format!("{count} {one}{}", if count == 1 { "" } else { "s" });
            let summary = format!(
                "kept for {days} days, as this tree's retention says: removed {} ({}), {}, {} and {} given from before then",
                n(jobs.len(), "job"),
                n(logs, "log"),
                n(events, "event"),
                n(notices, "notification"),
                n(messages, "message"),
            );
            emit_event(
                &self.db,
                &self.push_tx,
                &tree.tree_id,
                None,
                EventKind::DaemonNotice,
                summary,
                serde_json::json!({ "retention_days": days, "jobs": jobs.len(), "logs": logs, "events": events, "notifications": notices, "messages": messages }),
            );
        }
    }

    /// Whether slot `name` is one a holder of `tree` (none: a person's, of no tree) may ask
    /// for: the host's, or its tree's own (`TREE/NAME`); refused in words where neither.
    pub fn slot_known(&self, tree: Option<&str>, name: &str) -> Result<(), String> {
        let st = self.coord.0.lock().unwrap_or_else(|e| e.into_inner());
        if !levels(&st, tree, name).is_empty() {
            return Ok(());
        }
        let mut here: Vec<&str> = st.slots.keys().map(String::as_str).filter(|k| !k.contains('/') || tree.is_some_and(|t| k.strip_prefix(t).is_some_and(|r| r.starts_with('/')))).collect();
        here.sort_unstable();
        Err(format!(
            "there is no slot `{name}` here (its slots: {}). A person makes one with `oa slot set NAME N`; a tree's lead one for its own tree's agents with `oa slot set NAME N --tree TREE`",
            here.join(", ")
        ))
    }

    /// Tree `tree`'s own slot `name`, of `capacity` places: at most that many of its agents (and
    /// its people's jobs) at once, and within the host's slot of that name where there is one.
    /// 0 takes it away, while nobody holds or waits for it. Saved under the runner's lock, and
    /// told (pushed, waiters woken) only where it changed: what it had before (none, where it
    /// was made), read under the same lock, and how many hold it now.
    pub fn configure_tree_slot(&self, tree: &str, name: &str, capacity: u32) -> Result<(Option<u32>, usize), String> {
        if name.is_empty() || name.contains('/') || tree.contains('/') {
            return Err("a slot's name and its tree's have no `/`".into());
        }
        let full = format!("{tree}/{name}");
        let (mu, cv) = &*self.coord;
        let mut st = mu.lock().unwrap_or_else(|e| e.into_inner());
        let from = st.slots.get(&full).map(|(cap, _, _)| *cap);
        let held = if capacity == 0 {
            let Some((_, held, q)) = st.slots.get(&full) else { return Err(format!("tree `{tree}` has no slot `{name}` of its own")) };
            if !held.is_empty() || !q.is_empty() {
                return Err(format!("slot `{full}` is held or waited for ({}): it can be taken away once nobody holds or waits for it", distinct(held.iter().chain(q.iter())).join(", ")));
            }
            st.slots.remove(&full);
            self.db.remove_slot(&full).map_err(|e| e.to_string())?;
            0
        } else {
            let entry = st.slots.entry(full.clone()).or_insert_with(|| (capacity, Vec::new(), VecDeque::new()));
            entry.0 = capacity;
            let info = slot_info(&full, entry);
            let _ = self.db.save_slot(&info);
            info.held_by.len()
        };
        if from != (capacity > 0).then_some(capacity) {
            slots_changed(&st);
            cv.notify_all();
        }
        Ok((from, held))
    }

    /// Who holds each lock, and who waits.
    pub fn list_locks(&self) -> Vec<LockInfo> {
        let st = self.coord.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<LockInfo> = st
            .locks
            .iter()
            .filter(|(_, (held, q))| held.is_some() || !q.is_empty())
            .map(|(name, (held, q))| LockInfo { name: name.clone(), held_by: held.clone(), queued: q.iter().cloned().collect() })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// A pipe's reading end that reads as ended once job `job_id` has ended: none where it
    /// isn't running or waiting under this runner.
    pub fn on_end(&self, job_id: &str) -> Option<std::os::fd::OwnedFd> {
        use std::os::fd::FromRawFd as _;
        let mut st = self.coord.0.lock().unwrap_or_else(|e| e.into_inner());
        if !st.active.contains(job_id) {
            return None;
        }
        let mut ends = [0; 2];
        // SAFETY: a new pipe into an array of ours.
        if unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            return None;
        }
        // SAFETY: both just made, ours alone.
        let (read, write) = unsafe { (std::os::fd::OwnedFd::from_raw_fd(ends[0]), std::os::fd::OwnedFd::from_raw_fd(ends[1])) };
        st.followers.entry(job_id.to_owned()).or_default().push(write);
        Some(read)
    }

    /// A cancel by `by` (an agent's handle, or `@NAME`), where named: said in the job's
    /// record. Refused in words for a job of a daemon before this one that runs on, not this
    /// one's to end.
    pub fn cancel_by(&self, job_id: &str, by: Option<&str>) -> Result<(), String> {
        {
            let mut st = self.coord.0.lock().unwrap_or_else(|e| e.into_inner());
            if st.watched.contains(job_id) {
                return Err(format!(
                    "job `{job_id}` was started by the daemon before this one, which was stopped or crashed, and runs on: it isn't this daemon's to end (its process is no child of it). Its places and lock are its own till it ends, and its end is told"
                ));
            }
            if !st.active.contains(job_id) {
                return Ok(());
            }
            if let Some(by) = by {
                st.cancelled_by.insert(job_id.to_owned(), by.to_owned());
            }
        }
        self.cancel(job_id);
        Ok(())
    }

    /// Holds `ask`'s places of a slot (its tree's own first, where `tree` has one, then the
    /// host's) or its lock for `holder`, for as long as `conn` is open: its close, however its
    /// client ended (SIGKILL too), gives them back at once, or takes it off the queue while it
    /// waits. `say` is told how it stands (queued, held, or why not) and answers whether it
    /// could say it. Returns once it is over, everything given back. Nothing wakes while it
    /// waits or holds but a change to what it waits for, or its connection's close.
    pub fn hold(&self, ask: &olo_armada_proto::holds::HoldAsk, tree: Option<&str>, holder: &str, conn: &std::os::unix::net::UnixStream, say: &mut dyn FnMut(olo_armada_proto::holds::HoldSaid) -> bool) {
        use olo_armada_proto::holds::HoldSaid;
        use std::sync::atomic::{AtomicBool, Ordering};
        let refused = |say: &mut dyn FnMut(HoldSaid) -> bool, why: String| {
            say(HoldSaid::Refused { why });
        };
        if ask.places == 0 {
            return refused(say, "no places asked for (--places is 1 or more)".into());
        }
        let names = match ask.kind {
            HoldKind::Slot => {
                let st = self.coord.0.lock().unwrap_or_else(|e| e.into_inner());
                let names = levels(&st, tree, &ask.name);
                let small = names.iter().filter_map(|n| st.slots.get(n).map(|e| (n.clone(), e.0))).find(|(_, cap)| ask.places > *cap);
                drop(st);
                if names.is_empty() {
                    return refused(say, self.slot_known(tree, &ask.name).err().unwrap_or_default());
                }
                if let Some((name, cap)) = small {
                    return refused(say, too_many(&name, cap, ask.places));
                }
                names
            }
            HoldKind::Lock => {
                if ask.places != 1 {
                    return refused(say, "a lock is held by one at a time (--places is a slot's)".into());
                }
                if !lock_name_ok(&ask.name) {
                    return refused(say, "a lock's name is 1 to 100 letters, digits and `-_.:`".into());
                }
                vec![ask.name.clone()]
            }
        };
        let wait = match ask.timeout_secs {
            0 => HOLD_WAIT_DEFAULT_SECS,
            s => s.min(HOLD_WAIT_MAX_SECS),
        };
        let deadline = Instant::now() + Duration::from_secs(wait);

        // (Its connection watched by a thread of its own, blocked until it closes: that is
        // the hold's end, or its wait's.)
        let gone = Arc::new(AtomicBool::new(false));
        let watcher = conn.try_clone().ok().and_then(|peer| {
            let (gone, coord) = (gone.clone(), self.coord.clone());
            std::thread::Builder::new()
                .name("armadad-hold".into())
                .spawn(move || {
                    wait_closed(&peer);
                    gone.store(true, Ordering::SeqCst);
                    // (Under the lock: a waiter between its look and its wait still hears it.)
                    let _held = coord.0.lock().unwrap_or_else(|e| e.into_inner());
                    coord.1.notify_all();
                })
                .ok()
        });
        let Some(watcher) = watcher else {
            return refused(say, "the daemon couldn't watch the connection (no thread)".into());
        };
        let stop = |_: &CoordState| gone.load(Ordering::SeqCst);

        // (Asked again after the daemon went while it held: what it held, kept for it.)
        let key = |n: &String| (ask.kind, n.clone(), holder.to_owned());
        let mut taken: Vec<String> = Vec::new();
        let kept = ask.reclaim && {
            let mut st = self.coord.0.lock().unwrap_or_else(|e| e.into_inner());
            let all = names.iter().all(|n| st.reserved.contains_key(&key(n)));
            if all {
                for n in &names {
                    st.reserved.remove(&key(n));
                }
            }
            all
        };
        let mut outcome = Waited::Taken;
        // (The slot it waits for: its tree's own, or the host's.)
        let mut at = names.first().cloned().unwrap_or_default();
        if kept {
            taken = names.clone();
        } else {
            // (Some kept and not all: those given back first, or it would wait behind its own.)
            if ask.reclaim {
                give_back(&self.coord, &self.db, names.iter().map(key).collect());
            }
            for name in &names {
                at = name.clone();
                if let Some((ahead, held_by)) = self.would_wait(ask.kind, name, ask.places)
                    && !say(HoldSaid::Waiting { ahead, held_by })
                {
                    outcome = Waited::Stopped;
                    break;
                }
                outcome = match ask.kind {
                    HoldKind::Slot => take_slot(&self.coord, &self.db, name, holder, ask.places, Some(deadline), &stop),
                    HoldKind::Lock => take_lock(&self.coord, &self.db, name, holder, Some(deadline), &stop),
                };
                if !matches!(outcome, Waited::Taken) {
                    break;
                }
                taken.push(name.clone());
            }
        }
        let held = match outcome {
            Waited::Taken => say(HoldSaid::Held { holder: holder.to_owned(), kept }),
            Waited::TimedOut => {
                say(HoldSaid::TimedOut { why: format!("{} `{at}` wasn't had in {wait} s", ask.kind.word()) });
                false
            }
            Waited::TooMany(cap) => {
                say(HoldSaid::Refused { why: format!("{} (made smaller while it waited)", too_many(&at, cap, ask.places)) });
                false
            }
            Waited::Stopped => false,
        };
        if !held {
            let _ = conn.shutdown(std::net::Shutdown::Both);
        }
        let _ = watcher.join();
        for name in taken.iter().rev() {
            match ask.kind {
                HoldKind::Slot => release_slot(&self.coord, &self.db, name, holder),
                HoldKind::Lock => release_lock(&self.coord, &self.db, name, holder),
            }
        }
    }

    /// Whether asking for `places` of slot (or lock) `name` now would wait: those asking
    /// before it, and who holds.
    fn would_wait(&self, kind: HoldKind, name: &str, places: u32) -> Option<(usize, Vec<String>)> {
        let st = self.coord.0.lock().unwrap_or_else(|e| e.into_inner());
        match kind {
            HoldKind::Slot => {
                let (cap, held, q) = st.slots.get(name)?;
                (!q.is_empty() || held.len() as u64 + u64::from(places) > u64::from(*cap)).then(|| (distinct(q.iter()).len(), distinct(held.iter())))
            }
            HoldKind::Lock => {
                let (held, q) = st.locks.get(name)?;
                held.as_ref().map(|h| (distinct(q.iter()).len(), vec![h.clone()]))
            }
        }
    }

    /// The jobs the daemon before this one left running or waiting, taken up as it starts.
    ///
    /// - Still this daemon's child (it was updated in place: the same process, the next
    ///   build): a person's is waited for again, its places and lock its own still, its end
    ///   its own. An agent's is ended, its group and all below it (its init's parent-death
    ///   signal was meant to end it with the thread that started it), and said to have ended
    ///   "as the daemon was updated".
    /// - Still running, but no child of this daemon (the daemon was stopped or crashed, and
    ///   started again: the unit's `KillMode=process` ends the daemon alone, and a person's job
    ///   has no parent-death signal): its places and lock stay its own till it ends, waited
    ///   for by its pidfd, opened and then checked against its start; nothing says it ended
    ///   before, and this daemon never ends it (its number may be another's by then). How it
    ///   ended isn't known.
    /// - Not running any more: ended "while the daemon was away", how isn't known.
    /// - Waiting its turn: it never started.
    fn take_up_jobs(&self) {
        let Ok(left) = self.db.list_unfinished_jobs() else { return };
        for mut job in left {
            let running = job.status == JobStatus::Running;
            let started = job.pid.zip(job.pid_started).filter(|_| running);
            let child = started.is_some_and(|(pid, at)| own_child(pid, at));
            let agents = job.requested_by.as_deref().is_some_and(|by| !by.starts_with('@'));
            // (Not ours, still running: its pidfd, its start checked after it was opened, so
            // the descriptor is that process's and no later one's of its number.)
            let outlived = started.filter(|_| !child).and_then(|(pid, at)| pidfd_of(pid, at));
            let mut st = self.coord.0.lock().unwrap_or_else(|e| e.into_inner());
            let theirs: Vec<(HoldKind, String, String)> = st.reserved.keys().filter(|(_, _, h)| *h == job.job_id).cloned().collect();
            for k in &theirs {
                st.reserved.remove(k);
            }
            let log_path = PathBuf::from(job.output_path.clone().unwrap_or_default());
            if child && !agents && let Some(pid) = job.pid {
                st.active.insert(job.job_id.clone());
                st.running_pgids.insert(job.job_id.clone(), pid);
                drop(st);
                let (db, coord, push_tx) = (self.db.clone(), self.coord.clone(), self.push_tx.clone());
                let started = std::thread::Builder::new().name(format!("job-{}", &job.job_id[..8.min(job.job_id.len())])).spawn(move || {
                    let (code, signal) = wait_pid(pid);
                    coord.0.lock().unwrap_or_else(|e| e.into_inner()).running_pgids.remove(&job.job_id);
                    let cancelled = coord.0.lock().unwrap_or_else(|e| e.into_inner()).cancelled.contains(&job.job_id);
                    finish(&coord, &db, &push_tx, &mut job, &log_path, code, signal, cancelled);
                });
                if started.is_err() {
                    tracing::warn!("a job taken up has no thread to wait for it");
                }
                continue;
            }
            if let Some(pidfd) = outlived {
                st.active.insert(job.job_id.clone());
                st.watched.insert(job.job_id.clone());
                drop(st);
                let (db, coord, push_tx) = (self.db.clone(), self.coord.clone(), self.push_tx.clone());
                let started = std::thread::Builder::new().name(format!("job-{}", &job.job_id[..8.min(job.job_id.len())])).spawn(move || {
                    wait_pidfd(&pidfd);
                    coord.0.lock().unwrap_or_else(|e| e.into_inner()).watched.remove(&job.job_id);
                    job.end_unknown = Some("after the daemon that started it was stopped or started again: how isn't known (its process was no child of this daemon)".into());
                    finish(&coord, &db, &push_tx, &mut job, &log_path, None, None, false);
                });
                if started.is_err() {
                    tracing::warn!("a job taken up has no thread to wait for it");
                }
                continue;
            }
            drop(st);
            for (kind, name, holder) in theirs {
                match kind {
                    HoldKind::Slot => release_slot(&self.coord, &self.db, &name, &holder),
                    HoldKind::Lock => release_lock(&self.coord, &self.db, &name, &holder),
                }
            }
            if child && let Some(pid) = job.pid {
                // (An agent's job, still our child: all of it ended, and its init waited for,
                // so nothing of a run is left behind. Its group is its init's: `setpgid(0, 0)`.)
                olo_armada_pty::tree::kill_descendants(pid);
                // SAFETY: our own child (its group, else itself), by its number and its start,
                // not yet waited for.
                unsafe {
                    if libc::kill(-pid, libc::SIGKILL) != 0 {
                        libc::kill(pid, libc::SIGKILL);
                    }
                }
                let _ = wait_pid(pid);
                job.end_unknown = Some("as the daemon was updated: an agent's job doesn't outlive an update yet, so run it again".into());
            } else if running {
                job.end_unknown = Some("while the daemon was away (stopped, or started again): how isn't known".into());
            } else {
                job.start_error = Some("the daemon went while it waited its turn (updated, stopped or started again): run it again".into());
            }
            finish(&self.coord, &self.db, &self.push_tx, &mut job, &log_path, None, None, false);
        }
    }

    /// What was kept for the holders before this start, given back: at once where its
    /// process has ended, the rest at `until` where it isn't taken back by then.
    fn give_back_unclaimed(&self, until: Instant) {
        let kept: Vec<(HoldKind, String, String)> = self.coord.0.lock().unwrap_or_else(|e| e.into_inner()).reserved.keys().cloned().collect();
        let ended: Vec<(HoldKind, String, String)> = kept
            .into_iter()
            .filter(|(_, _, holder)| {
                holder_pid(holder).is_some_and(|pid| !std::path::Path::new(&format!("/proc/{pid}")).exists())
                    // (A job that had ended as the daemon before went, its place not given back
                    // yet: saved ended, then given back, and the exec came between. Kept for it,
                    // nobody took it back, and those in turn waited 30 s.)
                    || self.db.get_job(holder).ok().flatten().is_some_and(|job| !matches!(job.status, JobStatus::Queued | JobStatus::Running))
            })
            .collect();
        give_back(&self.coord, &self.db, ended);
        if self.coord.0.lock().unwrap_or_else(|e| e.into_inner()).reserved.is_empty() {
            return;
        }
        let (coord, db) = (self.coord.clone(), self.db.clone());
        let _ = std::thread::Builder::new().name("armadad-reclaim".into()).spawn(move || {
            std::thread::sleep(until.saturating_duration_since(Instant::now()));
            let lapsed: Vec<_> = coord.0.lock().unwrap_or_else(|e| e.into_inner()).reserved.iter().filter(|(_, at)| **at <= Instant::now()).map(|(k, _)| k.clone()).collect();
            if !lapsed.is_empty() {
                tracing::info!("{} place(s) held as the daemon before this one went weren't taken back: given back", lapsed.len());
            }
            give_back(&coord, &db, lapsed);
        });
    }
}

/// What waiting for a slot's places or a lock came to.
enum Waited {
    Taken,
    /// Its job cancelled, or its connection closed.
    Stopped,
    TimedOut,
    /// More places than the slot has now, of which it has this many (made smaller while it
    /// waited): never to be had at once.
    TooMany(u32),
}

/// Why `places` of slot `name`, of `cap` places, are refused.
fn too_many(name: &str, cap: u32, places: u32) -> String {
    format!("slot `{name}` has {cap} place{}: {places} can never be had at once", if cap == 1 { "" } else { "s" })
}

/// The slots a holder of `tree` asking for `name` takes, in order: its tree's own
/// (`TREE/NAME`), then the host's; those there are.
fn levels(st: &CoordState, tree: Option<&str>, name: &str) -> Vec<String> {
    if name.is_empty() || name.contains('/') {
        return Vec::new();
    }
    let own = tree.map(|t| format!("{t}/{name}")).filter(|n| st.slots.contains_key(n));
    own.into_iter().chain(st.slots.contains_key(name).then(|| name.to_owned())).collect()
}

/// `names`, each once, in the order first met.
fn distinct<'a>(names: impl Iterator<Item = &'a String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for n in names {
        if !out.contains(n) {
            out.push(n.clone());
        }
    }
    out
}

fn slot_info(name: &str, (cap, held, q): &(u32, Vec<String>, VecDeque<String>)) -> SlotInfo {
    SlotInfo { name: name.to_owned(), capacity: *cap, held_by: held.clone(), queued: q.iter().cloned().collect() }
}

fn lock_name_ok(name: &str) -> bool {
    !name.is_empty() && name.len() <= 100 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
}

/// A connection's holder's process (`WHO:PID`), where it is one.
fn holder_pid(holder: &str) -> Option<i32> {
    holder.rsplit_once(':').and_then(|(_, pid)| pid.parse().ok()).filter(|pid| *pid > 0)
}

/// What was kept for these holders, given back.
fn give_back(coord: &Arc<(StdMutex<CoordState>, Condvar)>, db: &Db, keys: Vec<(HoldKind, String, String)>) {
    for key in keys {
        if coord.0.lock().unwrap_or_else(|e| e.into_inner()).reserved.remove(&key).is_none() {
            continue;
        }
        let (kind, name, holder) = key;
        match kind {
            HoldKind::Slot => release_slot(coord, db, &name, &holder),
            HoldKind::Lock => release_lock(coord, db, &name, &holder),
        }
    }
}

/// Blocks until the other end of `conn` has closed (or shut down its side): no wake before.
fn wait_closed(conn: &std::os::unix::net::UnixStream) {
    use std::os::fd::AsRawFd as _;
    loop {
        let mut fd = libc::pollfd { fd: conn.as_raw_fd(), events: libc::POLLRDHUP, revents: 0 };
        // SAFETY: one pollfd of ours, waited on with no time limit.
        let n = unsafe { libc::poll(&mut fd, 1, -1) };
        if n > 0 || (n < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted) {
            return;
        }
    }
}

/// When process `pid` started (`/proc/PID/stat`'s 22nd field, clock ticks since boot), and
/// its parent.
fn proc_start(pid: i32) -> Option<(u64, i32)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let fields: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
    Some((fields.get(19)?.parse().ok()?, fields.get(1)?.parse().ok()?))
}

/// Whether `pid` is this process's child, the one that started at `started`.
fn own_child(pid: i32, started: u64) -> bool {
    // SAFETY: getpid has no preconditions.
    proc_start(pid).is_some_and(|(at, parent)| at == started && parent == unsafe { libc::getpid() })
}

/// Process `pid`'s pidfd, where it is still the process that started at `started`.
fn pidfd_of(pid: i32, started: u64) -> Option<OwnedFd> {
    use std::os::fd::FromRawFd as _;
    // SAFETY: pidfd_open takes a number and no flags, and gives a descriptor of ours or -1.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    if fd < 0 {
        return None;
    }
    // SAFETY: the descriptor pidfd_open just gave, ours alone.
    let fd = unsafe { OwnedFd::from_raw_fd(fd as i32) };
    proc_start(pid).is_some_and(|(at, _)| at == started).then_some(fd)
}

/// Blocks until the process of `pidfd` has ended.
fn wait_pidfd(pidfd: &OwnedFd) {
    use std::os::fd::AsRawFd as _;
    loop {
        let mut fd = libc::pollfd { fd: pidfd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one pollfd of ours, waited on with no time limit.
        let n = unsafe { libc::poll(&mut fd, 1, -1) };
        if n > 0 || (n < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted) {
            return;
        }
    }
}

/// Waits for child `pid` to end: its exit code (128 and the signal, where one ended it), and
/// the signal; none where it can't be waited for.
fn wait_pid(pid: i32) -> (Option<i32>, Option<i32>) {
    let mut status = 0;
    loop {
        // SAFETY: a wait for a child of ours, into a status of ours.
        let r = unsafe { libc::waitpid(pid, &mut status, 0) };
        if r == pid {
            break;
        }
        if r < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        return (None, None);
    }
    if libc::WIFSIGNALED(status) {
        let sig = libc::WTERMSIG(status);
        (Some(128 + sig), Some(sig))
    } else {
        (Some(libc::WEXITSTATUS(status)), None)
    }
}

/// A child's exit code (128 and the signal, where one ended it), and the signal.
fn exit_of(st: std::process::ExitStatus) -> (i32, Option<i32>) {
    use std::os::unix::process::ExitStatusExt as _;
    match (st.code(), st.signal()) {
        (Some(code), _) => (code, None),
        (None, Some(sig)) => (128 + sig, Some(sig)),
        (None, None) => (-1, None),
    }
}

/// Takes `places` of slot `name` for `holder` once it is its turn and there is room for all
/// of them: queued until then, once for each place, served strictly in the order asked.
/// Stops as `stop` says or at `deadline`, taken off the queue.
fn take_slot(coord: &(StdMutex<CoordState>, Condvar), db: &Db, name: &str, holder: &str, places: u32, deadline: Option<Instant>, stop: &dyn Fn(&CoordState) -> bool) -> Waited {
    let (mu, cv) = coord;
    let mut st = mu.lock().unwrap_or_else(|e| e.into_inner());
    let Some(entry) = st.slots.get_mut(name) else { return Waited::Taken };
    entry.2.extend(std::iter::repeat_n(holder.to_owned(), places as usize));
    slots_changed(&st);
    loop {
        let out = |st: &mut CoordState| {
            if let Some((_, _, q)) = st.slots.get_mut(name) {
                q.retain(|h| h != holder);
            }
            slots_changed(st);
        };
        if stop(&st) {
            out(&mut st);
            cv.notify_all();
            return Waited::Stopped;
        }
        // (Made smaller while it waited, to fewer places than it asks: never to be had, and
        // at the head of the queue it held everyone behind it for its whole wait.)
        if let Some(cap) = st.slots.get(name).map(|(cap, _, _)| *cap).filter(|cap| places > *cap) {
            out(&mut st);
            cv.notify_all();
            return Waited::TooMany(cap);
        }
        let room = st.slots.get(name).is_some_and(|(cap, held, q)| q.front().map(String::as_str) == Some(holder) && held.len() as u64 + u64::from(places) <= u64::from(*cap));
        if room {
            let entry = st.slots.get_mut(name).unwrap();
            for _ in 0..places {
                entry.2.pop_front();
                entry.1.push(holder.to_owned());
            }
            let _ = db.save_slot(&slot_info(name, entry));
            slots_changed(&st);
            // (The next in turn may have room too.)
            cv.notify_all();
            return Waited::Taken;
        }
        st = match deadline {
            None => cv.wait(st).unwrap_or_else(|e| e.into_inner()),
            Some(at) => match at.checked_duration_since(Instant::now()) {
                Some(left) => cv.wait_timeout(st, left).unwrap_or_else(|e| e.into_inner()).0,
                None => {
                    out(&mut st);
                    cv.notify_all();
                    return Waited::TimedOut;
                }
            },
        };
    }
}

/// Takes lock `name` for `holder` once it is its turn and the lock is free, as [`take_slot`].
fn take_lock(coord: &(StdMutex<CoordState>, Condvar), db: &Db, name: &str, holder: &str, deadline: Option<Instant>, stop: &dyn Fn(&CoordState) -> bool) -> Waited {
    let (mu, cv) = coord;
    let mut st = mu.lock().unwrap_or_else(|e| e.into_inner());
    st.locks.entry(name.to_owned()).or_default().1.push_back(holder.to_owned());
    slots_changed(&st);
    loop {
        let out = |st: &mut CoordState| {
            if let Some((_, q)) = st.locks.get_mut(name) {
                q.retain(|h| h != holder);
            }
            slots_changed(st);
        };
        if stop(&st) {
            out(&mut st);
            cv.notify_all();
            return Waited::Stopped;
        }
        let free = st.locks.get(name).is_some_and(|(held, q)| held.is_none() && q.front().map(String::as_str) == Some(holder));
        if free {
            let entry = st.locks.get_mut(name).unwrap();
            entry.1.pop_front();
            entry.0 = Some(holder.to_owned());
            save_locks(db, &st);
            slots_changed(&st);
            return Waited::Taken;
        }
        st = match deadline {
            None => cv.wait(st).unwrap_or_else(|e| e.into_inner()),
            Some(at) => match at.checked_duration_since(Instant::now()) {
                Some(left) => cv.wait_timeout(st, left).unwrap_or_else(|e| e.into_inner()).0,
                None => {
                    out(&mut st);
                    cv.notify_all();
                    return Waited::TimedOut;
                }
            },
        };
    }
}

/// The locks held, kept for a daemon started again ([`LOCKS_HELD`]).
fn save_locks(db: &Db, st: &CoordState) {
    let held: HashMap<&String, &String> = st.locks.iter().filter_map(|(name, (holder, _))| holder.as_ref().map(|h| (name, h))).collect();
    let _ = db.set_meta(LOCKS_HELD, serde_json::to_string(&held).ok().as_deref());
}

/// A job's end, whichever way it came, done once: its record (how it ended, its last lines),
/// its slot's places and its lock given back, `JobFinished` told, and its waiters woken.
/// `code`: its exit code, none where it never ran or how it ended isn't known.
#[allow(clippy::too_many_arguments)]
fn finish(
    coord: &Arc<(StdMutex<CoordState>, Condvar)>,
    db: &Db,
    push_tx: &olo_sync::Mutex<Vec<(u64, SyncSender<ServerPush>)>>,
    job: &mut JobRecord,
    log_path: &Path,
    code: Option<i32>,
    signal: Option<i32>,
    cancelled: bool,
) {
    job.exit_code = code;
    job.signal = signal;
    job.cancelled_by = coord.0.lock().unwrap_or_else(|e| e.into_inner()).cancelled_by.remove(&job.job_id).or(job.cancelled_by.take());
    job.status = if cancelled {
        JobStatus::Cancelled
    } else if code == Some(0) && job.start_error.is_none() {
        JobStatus::Succeeded
    } else {
        JobStatus::Failed
    };
    job.finished_at = Some(now_ms());
    let tail_raw = read_file_tail(log_path, 2048);
    let tail: Vec<&str> = tail_raw.lines().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
    job.summary = Some(tail.join(" | "));
    let _ = db.save_job(job);

    if let Some(ref sl) = job.slot_name {
        for name in [format!("{}/{sl}", job.tree_id), sl.clone()] {
            release_slot(coord, db, &name, &job.job_id);
        }
        emit_event(
            db,
            push_tx,
            &job.tree_id,
            job.requested_by.as_deref(),
            EventKind::SlotReleased,
            format!("slot `{sl}` released by job `{}`", job.name),
            serde_json::json!({"slot": sl, "job_id": job.job_id}),
        );
    }
    if let Some(ref lk) = job.lock_name {
        release_lock(coord, db, lk, &job.job_id);
    }
    emit_event(db, push_tx, &job.tree_id, job.requested_by.as_deref(), EventKind::JobFinished, format!("job `{}` {}", job.name, how_it_ended(job)), serde_json::to_value(&*job).unwrap_or_default());
    ended(coord, job);
}

/// Job `job` ended, its record saved: off the runner's list, its waiters woken, its followers
/// told, and the engine told ([`JobRunner::on_job_end`]).
fn ended(coord: &(StdMutex<CoordState>, Condvar), job: &JobRecord) {
    let told = {
        let mut st = coord.0.lock().unwrap_or_else(|e| e.into_inner());
        st.active.remove(&job.job_id);
        st.followers.remove(&job.job_id);
        st.cancelled.remove(&job.job_id);
        st.told.clone()
    };
    coord.1.notify_all();
    if let Some(told) = told {
        told(job);
    }
}

/// `job` as one who may (`may_read`) or may not read its command, its folder and its log
/// sees it: for one who may not, those left out, and its last lines.
pub fn job_as_seen(mut job: JobRecord, may_read: bool) -> JobRecord {
    if !may_read {
        job.command = Vec::new();
        job.cwd = String::new();
        job.output_path = None;
        job.summary = None;
        // (Why it couldn't start names its folder or its program.)
        if job.start_error.is_some() {
            job.start_error = Some("its asker may read why".into());
        }
    }
    job
}

/// What the agent that asked for `job` is told of its end ([`JobRunner::on_job_end`]): how
/// it ended, its last lines (a terminal's escapes and control bytes taken out: they are
/// given to a model, and may be typed into its terminal), and its log.
pub fn end_words(job: &JobRecord) -> String {
    let took = match (job.started_at, job.finished_at) {
        (Some(a), Some(b)) => format!(", after {} s", (b - a).max(0) / 1000),
        _ => String::new(),
    };
    let mut out = format!("Job `{}` ({}) {}{took}.", job.name, job.job_id, how_it_ended(job));
    let log = job.output_path.as_deref().unwrap_or_default();
    let tail = plain(&read_file_tail(Path::new(log), 4096));
    let last: Vec<&str> = tail.lines().filter(|l| !l.trim().is_empty()).collect();
    let last = &last[last.len().saturating_sub(8)..];
    if !last.is_empty() {
        out.push_str("\nIts last lines:");
        for line in last {
            out.push_str("\n  ");
            out.push_str(&line.chars().take(300).collect::<String>());
        }
    }
    if !log.is_empty() {
        out.push_str(&format!("\nIts whole log: {log} (`oa job log {0}`; `oa job show {0}` for the rest).", job.job_id));
    }
    out
}

/// `text` as words alone: a terminal's escapes (CSI, OSC, strings, the rest) and control
/// bytes but tab and line ends taken out, a carriage return a line end. (A job's end as
/// told, and every string of `oa prune`'s list: words not the daemon's own, put in front of
/// a person.)
pub fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                Some('[') => {
                    for n in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&n) {
                            break;
                        }
                    }
                }
                Some(']' | 'P' | '_' | '^' | 'X') => {
                    while let Some(n) = chars.next() {
                        if n == '\u{7}' || (n == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                Some(' '..='/') => {
                    while chars.next_if(|n| (' '..='/').contains(n)).is_some() {}
                    chars.next();
                }
                _ => {}
            },
            '\r' if chars.peek() != Some(&'\n') => out.push('\n'),
            '\n' | '\t' => out.push(c),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Whether a job could start: its folder there, and its program (found on `path` where its
/// name has no `/`, else from its folder). Said in words where it couldn't; `whose_path`
/// says whose `path` is ("its agent's", "the daemon's").
pub fn start_check(cwd: &str, command: &[String], path: Option<&str>, whose_path: &str) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt as _;
    let folder = Path::new(cwd);
    if !folder.is_dir() {
        return Err(format!("its folder `{cwd}` isn't there"));
    }
    let program = command.first().map(String::as_str).unwrap_or_default();
    let runnable = |p: &Path| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    if program.contains('/') {
        if !runnable(&folder.join(program)) {
            return Err(format!("its program `{program}` isn't there, or can't be run (from its folder `{cwd}`)"));
        }
    } else if !path.unwrap_or_default().split(':').filter(|d| d.starts_with('/')).any(|d| runnable(&Path::new(d).join(program))) {
        return Err(format!("its program `{program}` isn't on {whose_path} PATH"));
    }
    Ok(())
}

/// `command` made ready to start as a job is: in `cwd`, with no input, in a process group of
/// its own, and with nothing of the daemon's open but what its caller gives it for its
/// output (a job started while the daemon handed itself over took every terminal and
/// socket it had). An agent's (`agents`) is started under the daemon's init with its
/// agent's environment alone, and ends, all of it, if the thread that starts it does (its
/// init's parent-death signal): start it on the thread that waits for it, which ends as the
/// daemon executes its next build. (Every command of an agent's but its run is started
/// here, so that each is its agent's in the same way.)
pub(crate) fn job_command(command: &[String], cwd: &str, agents: Option<&AgentsJob>) -> Command {
    let init = agents.and_then(|a| a.init.as_ref());
    let mut cmd = match init {
        Some(init) => {
            let mut cmd = Command::new(init);
            cmd.arg("agent-init").arg("--").args(command);
            cmd
        }
        None => {
            let mut cmd = Command::new(&command[0]);
            cmd.args(&command[1..]);
            cmd
        }
    };
    cmd.current_dir(cwd);
    if let Some(agents) = agents {
        cmd.env_clear().envs(&agents.env);
    }
    cmd.stdin(Stdio::null());
    let under_init = init.is_some();
    // SAFETY: getpid has no preconditions.
    let parent = unsafe { libc::getpid() };
    // SAFETY: between fork and exec only async-signal-safe calls: closing descriptors by a
    // syscall, setpgid, prctl and getppid.
    unsafe {
        cmd.pre_exec(move || {
            olo_armada_proto::fds::cloexec_from(3)?;
            libc::setpgid(0, 0);
            if under_init {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM, 0, 0, 0);
                if libc::getppid() != parent {
                    return Err(std::io::Error::other("the daemon ended"));
                }
            }
            Ok(())
        });
    }
    cmd
}

/// Why a job's process couldn't be started, in words: its folder or its program not there,
/// or not to be run.
fn start_failed(job: &JobRecord, e: &std::io::Error) -> String {
    let program = job.command.first().map(String::as_str).unwrap_or_default();
    match e.kind() {
        std::io::ErrorKind::NotFound if !Path::new(&job.cwd).is_dir() => format!("its folder `{}` isn't there", job.cwd),
        std::io::ErrorKind::NotFound => format!("its program `{program}` isn't there (not found on its PATH)"),
        std::io::ErrorKind::PermissionDenied => format!("its program `{program}`, or its folder `{}`, may not be run or entered", job.cwd),
        _ => format!("`{program}` couldn't be started: {e}"),
    }
}

/// How a job that has ended ended, in words: "succeeded", "failed (exit 3)", "was
/// cancelled by builder-1", "couldn't start: …".
pub fn how_it_ended(job: &JobRecord) -> String {
    if let Some(why) = &job.start_error {
        return format!("couldn't start: {why}");
    }
    if let Some(why) = &job.end_unknown {
        return format!("ended {why}");
    }
    let code = job.exit_code.map_or_else(|| "-".to_owned(), |c| c.to_string());
    match job.status {
        JobStatus::Succeeded => "succeeded (exit 0)".into(),
        JobStatus::Cancelled => match &job.cancelled_by {
            Some(by) => format!("was cancelled by {by}"),
            None => "was cancelled".into(),
        },
        _ => match job.signal {
            Some(sig) => format!("failed: ended by signal {sig} ({}, exit {code})", signal_name(sig)),
            None => format!("failed (exit {code})"),
        },
    }
}

fn signal_name(sig: i32) -> &'static str {
    match sig {
        libc::SIGHUP => "SIGHUP",
        libc::SIGINT => "SIGINT",
        libc::SIGQUIT => "SIGQUIT",
        libc::SIGABRT => "SIGABRT",
        libc::SIGKILL => "SIGKILL",
        libc::SIGSEGV => "SIGSEGV",
        libc::SIGPIPE => "SIGPIPE",
        libc::SIGTERM => "SIGTERM",
        _ => "a signal",
    }
}

/// A job's log, opened to write as the daemon may: a regular file, never one a link names
/// nor a pipe. (An agent's logs are in a folder it may write: a link there named
/// as its log had the daemon truncate and write any file of the account's, and a pipe kept
/// the job's thread waiting for a reader.) `fresh`: emptied, for a job's first attempt.
fn open_log(path: &Path, fresh: bool) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let f = OpenOptions::new().create(true).append(true).mode(0o600).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC).open(path)?;
    if !f.metadata()?.is_file() {
        return Err(std::io::Error::other("the job's log isn't a file"));
    }
    if fresh {
        f.set_len(0)?;
    }
    Ok(f)
}

/// What went wrong, as a job's log says it (where it may: [`open_log`]).
fn write_log(path: &Path, text: &str) {
    if let Ok(mut f) = open_log(path, true) {
        let _ = std::io::Write::write_all(&mut f, text.as_bytes());
    }
}

fn read_file_tail(path: &Path, max_bytes: u64) -> String {
    use std::io::{Read, Seek, SeekFrom};
    use std::os::unix::fs::OpenOptionsExt as _;
    // (A regular file, not one a link names: what is read is told in the job's events.)
    let Ok(mut f) = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC).open(path) else {
        return String::new();
    };
    if !f.metadata().is_ok_and(|m| m.is_file()) {
        return String::new();
    }
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    if len > max_bytes {
        let _ = f.seek(SeekFrom::Start(len - max_bytes));
    }
    let mut buf = Vec::new();
    let _ = f.read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

/// A job's lock, taken once it is its turn: false where it was cancelled first.
fn acquire_lock(coord: &(StdMutex<CoordState>, Condvar), db: &Db, lock_name: &str, job_id: &str) -> bool {
    matches!(take_lock(coord, db, lock_name, job_id, None, &|st| st.cancelled.contains(job_id)), Waited::Taken)
}

/// Lock `lock_name` given back by `holder`, where it holds it.
fn release_lock(coord: &(StdMutex<CoordState>, Condvar), db: &Db, lock_name: &str, holder: &str) {
    let (mu, cv) = coord;
    let mut st = mu.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((held, _)) = st.locks.get_mut(lock_name)
        && held.as_deref() == Some(holder)
    {
        *held = None;
        save_locks(db, &st);
        slots_changed(&st);
    }
    cv.notify_all();
}

/// A job's place in slot `slot_name`, its tree's own first where it has one: taken once it is
/// its turn, false where it was cancelled first (nothing then held).
fn acquire_slot(coord: &(StdMutex<CoordState>, Condvar), db: &Db, tree: &str, slot_name: &str, job_id: &str) -> bool {
    let names = levels(&coord.0.lock().unwrap_or_else(|e| e.into_inner()), Some(tree), slot_name);
    let mut taken: Vec<&String> = Vec::new();
    for name in &names {
        // (A job asks one place, and a slot has at least one: never too many.)
        if !matches!(take_slot(coord, db, name, job_id, 1, None, &|st| st.cancelled.contains(job_id)), Waited::Taken) {
            for name in taken {
                release_slot(coord, db, name, job_id);
            }
            return false;
        }
        taken.push(name);
    }
    true
}

/// Slot `slot_name`'s places `holder` holds given back, saved under the runner's lock (as
/// every change to the slots is: [`JobRunner`]).
fn release_slot(coord: &(StdMutex<CoordState>, Condvar), db: &Db, slot_name: &str, holder: &str) {
    let (mu, cv) = coord;
    let mut st = mu.lock().unwrap_or_else(|e| e.into_inner());
    st.askers.remove(&(slot_name.to_owned(), holder.to_owned()));
    let changed = match st.slots.get_mut(slot_name) {
        Some(entry) if entry.1.iter().any(|h| h == holder) => {
            entry.1.retain(|h| h != holder);
            let _ = db.save_slot(&slot_info(slot_name, entry));
            true
        }
        _ => false,
    };
    if changed {
        slots_changed(&st);
    }
    cv.notify_all();
}

/// The slots or the locks changed (a place taken or given back, a queue's, a size): said to
/// who shows them ([`ServerPush::SlotsChanged`]), under the runner's lock.
fn slots_changed(st: &CoordState) {
    if let Some(push) = &st.push
        && let Ok(mut subs) = push.lock()
    {
        subs.retain(|(_, tx)| tx.try_send(ServerPush::SlotsChanged).is_ok());
    }
}

/// Each slot's askers whose process has ended taken off its queue, and what they held given
/// back (saved): whether any was. (A pidfd reads as ready once its process has ended.)
fn free_askers_gone(st: &mut CoordState, db: &Db) -> bool {
    let gone: Vec<(String, String)> = st
        .askers
        .iter()
        .filter(|(_, fd)| {
            let mut ready = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            // SAFETY: one pollfd of ours, not waited on.
            let ended = unsafe { libc::poll(&mut ready, 1, 0) };
            ended > 0
        })
        .map(|(key, _)| key.clone())
        .collect();
    for (slot_name, holder) in &gone {
        st.askers.remove(&(slot_name.clone(), holder.clone()));
        if let Some((cap, held, q)) = st.slots.get_mut(slot_name) {
            held.retain(|h| h != holder);
            q.retain(|h| h != holder);
            let _ = db.save_slot(&SlotInfo { name: slot_name.clone(), capacity: *cap, held_by: held.clone(), queued: q.iter().cloned().collect() });
        }
        tracing::info!("slot `{slot_name}`: {holder}'s process has ended; its place given back");
    }
    if !gone.is_empty() {
        slots_changed(st);
    }
    !gone.is_empty()
}

fn mark_cancelled(coord: &(StdMutex<CoordState>, Condvar), db: &Db, push_tx: &olo_sync::Mutex<Vec<(u64, SyncSender<ServerPush>)>>, job: &mut JobRecord) {
    job.cancelled_by = coord.0.lock().unwrap_or_else(|e| e.into_inner()).cancelled_by.remove(&job.job_id);
    job.status = JobStatus::Cancelled;
    job.finished_at = Some(now_ms());
    let _ = db.save_job(job);
    emit_event(db, push_tx, &job.tree_id, job.requested_by.as_deref(), EventKind::JobFinished, format!("job `{}` {}", job.name, how_it_ended(job)), serde_json::to_value(&*job).unwrap_or_default());
    ended(coord, job);
}

fn emit_event(db: &Db, push_tx: &olo_sync::Mutex<Vec<(u64, SyncSender<ServerPush>)>>, tree_id: &str, handle: Option<&str>, kind: EventKind, summary: String, payload: serde_json::Value) {
    if let Ok(ev) = db.append_event(tree_id, None, handle, kind, summary, payload, None)
        && let Ok(mut subs) = push_tx.lock()
    {
        subs.retain(|(_, tx)| tx.try_send(ServerPush::Event(ev.clone())).is_ok());
    }
}

/// A job's process group asked to end, and killed if it hasn't two seconds on.
fn end_group(coord: &Arc<(StdMutex<CoordState>, Condvar)>, job_id: &str, pgid: libc::pid_t) {
    unsafe {
        if libc::kill(-pgid, libc::SIGTERM) != 0 {
            let _ = libc::kill(pgid, libc::SIGTERM);
        }
    }
    let coord = coord.clone();
    let jid = job_id.to_owned();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(2));
        let still_running = coord.0.lock().unwrap_or_else(|e| e.into_inner()).running_pgids.get(&jid).copied() == Some(pgid);
        if still_running {
            // (Everything below it first, an agent's job's init last: while that lives, what
            // is orphaned as the rest are killed comes back to it, and is found.)
            olo_armada_pty::tree::kill_descendants(pgid);
            unsafe {
                if libc::kill(-pgid, libc::SIGKILL) != 0 {
                    let _ = libc::kill(pgid, libc::SIGKILL);
                }
            }
        }
    });
}

/// The places `build` starts with on a computer of `processors` and `memory` bytes: one
/// for two processors, but no more than one for 4 GiB, and one at least (a slot of none
/// lets nobody in: every build on a small host would wait for ever).
pub(crate) fn first_build_places(processors: usize, memory: u64) -> u32 {
    let by_processors = (processors / 2) as u64;
    let by_memory = memory / (4 << 30);
    by_processors.min(by_memory).clamp(1, olo_armada_proto::MOST_SLOT_PLACES.into()) as u32
}

/// [`first_build_places`] of this computer, as its processors are this process's to use.
fn build_places_here() -> u32 {
    let processors = std::thread::available_parallelism().map_or(1, usize::from);
    // SAFETY: sysconf reads two of the system's numbers; nothing is passed to it.
    let (pages, page) = unsafe { (libc::sysconf(libc::_SC_PHYS_PAGES), libc::sysconf(libc::_SC_PAGESIZE)) };
    first_build_places(processors, (pages.max(0) as u64).saturating_mul(page.max(0) as u64))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A job cancelled the moment it is started is cancelled, however the cancel falls
    /// against its process starting: before it (never started), after it (ended), or
    /// in between (it was left to run to its own end, 30 s here, and a wait for it gave
    /// up with it still "Running").
    #[test]
    fn a_job_cancelled_as_it_starts_is_cancelled() {
        let dir = crate::engine::tests::short_test_dir("jobs-test");
        let db = Arc::new(Db::open(dir.join("armada.db")).unwrap());
        let runner = JobRunner::new(db, dir.clone(), Arc::new(olo_sync::Mutex::new(Vec::new())));
        for round in 0..16u64 {
            let job = runner
                .submit(
                    "t1".into(),
                    Some("lead".into()),
                    format!("sleep-{round}"),
                    vec!["/bin/sh".into(), "-c".into(), "sleep 30".into()],
                    "/var/tmp".into(),
                    None,
                    None,
                    None,
                    false,
                    None,
                    None,
                    false,
                )
                .unwrap();
            // (A little later each round: the cancel lands on every side of the start.)
            std::thread::sleep(Duration::from_micros(round * 400));
            runner.cancel(&job.job_id);
            let ended = runner.wait_job(&job.job_id, 8).unwrap();
            assert_eq!(ended.status, JobStatus::Cancelled, "round {round}");
        }
    }

    /// A job takes none of the daemon's descriptors: while the daemon hands itself to its
    /// next build, every terminal's and socket's is open across exec, and a job started then
    /// took them all.
    #[test]
    fn a_job_takes_none_of_the_daemons_descriptors() {
        use std::os::fd::AsRawFd as _;
        let dir = crate::engine::tests::short_test_dir("jobs-test");
        let db = Arc::new(Db::open(dir.join("armada.db")).unwrap());
        let runner = JobRunner::new(db, dir.clone(), Arc::new(olo_sync::Mutex::new(Vec::new())));
        // (One of the daemon's, open across exec, at a number nothing else of the tests' has.)
        let held = std::fs::File::open("/dev/null").unwrap();
        // SAFETY: a copy of a descriptor of ours at the first free number from 300.
        let fd = unsafe { libc::fcntl(held.as_raw_fd(), libc::F_DUPFD, 300) };
        assert!(fd >= 300);
        let listed = dir.join("fds");
        let script = format!("for f in /proc/self/fd/*; do echo ${{f##*/}}; done > {}", listed.display());
        let job = runner.submit("t1".into(), Some("lead".into()), "fds".into(), vec!["/bin/sh".into(), "-c".into(), script], "/var/tmp".into(), None, None, None, false, None, None, false).unwrap();
        let ended = runner.wait_job(&job.job_id, 10).unwrap();
        // SAFETY: the copy made above, ours to close.
        unsafe { libc::close(fd) };
        assert_eq!(ended.status, JobStatus::Succeeded);
        let fds = std::fs::read_to_string(&listed).unwrap();
        assert!(!fds.lines().any(|l| l.trim() == fd.to_string()), "the job had the daemon's descriptor {fd}: {fds}");
    }

    /// A job's record as the daemon keeps it: `id`, asked for by `by`, as `status` says.
    fn a_job(id: &str, by: &str, status: JobStatus) -> JobRecord {
        JobRecord {
            job_id: id.into(),
            tree_id: "t1".into(),
            requested_by: Some(by.into()),
            name: id.into(),
            command: vec!["true".into()],
            cwd: "/var/tmp".into(),
            lock_name: None,
            slot_name: None,
            status,
            exit_code: None,
            output_path: None,
            summary: None,
            retry_on_capacity: false,
            retries: 0,
            created_at: now_ms(),
            started_at: None,
            finished_at: None,
            signal: None,
            start_error: None,
            cancelled_by: None,
            quiet: false,
            pid: None,
            pid_started: None,
            end_unknown: None, rerun_by: None, rerun_of: None,
        }
    }

    /// A tree keeps its ended jobs, and their logs, for its retention and no longer, and
    /// never purges one still running however old; what it took is said in one event. (Before:
    /// nothing ended them, and logs gathered in agents' folders for good.)
    #[test]
    fn a_tree_keeps_its_jobs_for_its_retention_alone() {
        let dir = PathBuf::from("/var/tmp").join(format!("olo-jobs-test-{}", new_id()));
        let db = Arc::new(Db::open(dir.join("armada.db")).unwrap());
        let runner = JobRunner::new(db.clone(), dir.clone(), Arc::new(olo_sync::Mutex::new(Vec::new())));
        db.upsert_tree(&olo_armada_proto::TreeManifest { tree_id: "t1".into(), name: "T".into(), root_cwd: "/var/tmp".into(), retention_days: 1, ..Default::default() }).unwrap();
        let (now, day) = (now_ms(), 86_400_000);
        for (id, status, ended) in [("old", JobStatus::Succeeded, Some(now - 2 * day)), ("recent", JobStatus::Failed, Some(now - day / 24)), ("running", JobStatus::Running, None)] {
            let log = dir.join(format!("{id}.log"));
            std::fs::write(&log, "output\n").unwrap();
            let record = JobRecord { created_at: now - 3 * day, finished_at: ended, output_path: Some(log.display().to_string()), ..a_job(id, "lead", status) };
            db.save_job(&record).unwrap();
        }
        runner.purge_past_retention();
        assert!(db.get_job("old").unwrap().is_none(), "an ended job past its tree's retention was kept");
        assert!(!dir.join("old.log").exists(), "its log was kept");
        for kept in ["recent", "running"] {
            assert!(db.get_job(kept).unwrap().is_some(), "{kept} was purged");
            assert!(dir.join(format!("{kept}.log")).exists(), "{kept}'s log was removed");
        }
        let said = db.list_events_since("t1", 0, &[EventKind::DaemonNotice], 10).unwrap();
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].summary.contains("removed 1 job (1 log)"), "{}", said[0].summary);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A daemon started in place of one that went (an update: the same process) waits again
    /// for a person's job still running, and gives its own end; an agent's, which can't
    /// outlive the update yet, is ended, nothing of it left running, and said to have ended
    /// as the daemon was updated; one still waiting its turn is said not to have started.
    /// (Before: each forgotten, `Running` for good, and its places with it.)
    #[test]
    fn jobs_running_as_the_daemon_went_are_taken_up_or_said_to_have_ended() {
        let dir = PathBuf::from("/var/tmp").join(format!("olo-jobs-test-{}", new_id()));
        let db = Arc::new(Db::open(dir.join("armada.db")).unwrap());
        let saved = |id: &str, by: &str, pid: i32| {
            let record = JobRecord { pid: Some(pid), pid_started: proc_start(pid).map(|(at, _)| at), started_at: Some(now_ms()), ..a_job(id, by, JobStatus::Running) };
            db.save_job(&record).unwrap();
        };
        let running = |id: &str, by: &str, script: &str| {
            // (Its `Child` dropped unwaited: the runner waits for it, as a daemon's next image
            // does. In a group of its own, as a job is.)
            let pid = Command::new("sh").args(["-c", script]).process_group(0).spawn().unwrap().id() as i32;
            saved(id, by, pid);
            pid
        };
        running("persons", "@olo-test", "sleep 0.5; exit 7");
        let agents = running("agents", "builder-1", "sleep 60");
        db.save_job(&a_job("waiting", "builder-1", JobStatus::Queued)).unwrap();
        // (A person's job a daemon stopped left running: no child of this process, its
        // shell gone and it handed on; holding a place of the build slot.)
        let out = Command::new("sh").args(["-c", "sleep 1.5 </dev/null >/dev/null 2>&1 & echo $!"]).output().unwrap();
        let outlived: i32 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
        db.save_job(&JobRecord { pid: Some(outlived), pid_started: proc_start(outlived).map(|(at, _)| at), started_at: Some(now_ms()), slot_name: Some("build".into()), ..a_job("outlived", "@olo-test", JobStatus::Running) }).unwrap();
        db.save_slot(&SlotInfo { name: "build".into(), capacity: 4, held_by: vec!["outlived".into()], queued: Vec::new() }).unwrap();
        // (One that had ended as the daemon went, its place not given back yet: saved ended,
        // then given back, and the exec came between.)
        db.save_job(&JobRecord { slot_name: Some("done".into()), ..a_job("ended", "@olo-test", JobStatus::Succeeded) }).unwrap();
        db.save_slot(&SlotInfo { name: "done".into(), capacity: 1, held_by: vec!["ended".into()], queued: Vec::new() }).unwrap();
        // (And one whose process ended while no daemon was there to see it.)
        let gone = Command::new("true").spawn().unwrap();
        let gone_pid = gone.id() as i32;
        let _ = gone.wait_with_output();
        db.save_job(&JobRecord { pid: Some(gone_pid), pid_started: Some(1), started_at: Some(now_ms()), ..a_job("gone", "@olo-test", JobStatus::Running) }).unwrap();

        let runner = JobRunner::new(db.clone(), dir.clone(), Arc::new(olo_sync::Mutex::new(Vec::new())));
        runner.take_up();
        // (Its place given back at once, not kept 30 s for a job that won't take it back.)
        assert_eq!(runner.list_slots().iter().find(|s| s.name == "done").map(|s| s.held_by.clone()), Some(Vec::new()), "a place kept for a job that had ended");
        // (Still running: nothing says it ended, its place is its own, and it isn't this
        // daemon's to end.)
        assert_eq!(db.get_job("outlived").unwrap().unwrap().status, JobStatus::Running);
        assert_eq!(runner.list_slots().iter().find(|s| s.name == "build").map(|s| s.held_by.clone()), Some(vec!["outlived".to_owned()]));
        assert!(runner.cancel_by("outlived", Some("@olo-test")).is_err());
        let after = runner.wait_job("outlived", 10).unwrap();
        assert!(how_it_ended(&after).starts_with("ended after the daemon that started it was stopped or started again"), "{}", how_it_ended(&after));
        assert!(runner.list_slots().iter().find(|s| s.name == "build").is_some_and(|s| s.held_by.is_empty()));
        assert!(how_it_ended(&db.get_job("gone").unwrap().unwrap()).starts_with("ended while the daemon was away"));
        let persons = runner.wait_job("persons", 10).unwrap();
        assert_eq!((persons.status, persons.exit_code), (JobStatus::Failed, Some(7)), "{persons:?}");
        let ended = db.get_job("agents").unwrap().unwrap();
        assert_eq!(ended.status, JobStatus::Failed);
        assert!(how_it_ended(&ended).starts_with("ended as the daemon was updated"), "{}", how_it_ended(&ended));
        assert!(!std::path::Path::new(&format!("/proc/{agents}")).exists(), "the agent's job was left running");
        let waiting = db.get_job("waiting").unwrap().unwrap();
        assert!(how_it_ended(&waiting).starts_with("couldn't start: the daemon went while it waited its turn"), "{}", how_it_ended(&waiting));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn named_lock_serializes_concurrent_jobs_and_emits_events() {
        let dir = crate::engine::tests::short_test_dir("jobs-test");
        let db = Arc::new(Db::open(dir.join("armada.db")).unwrap());
        let pushes = Arc::new(olo_sync::Mutex::new(Vec::new()));
        let runner = JobRunner::new(db.clone(), dir.clone(), pushes);
        runner.configure_slot("build", 1);

        let log_file = dir.join("order.log");
        let cmd1 = vec!["/bin/sh".into(), "-c".into(), format!("echo A-start >> {}; sleep 0.12; echo A-end >> {}", log_file.display(), log_file.display())];
        let cmd2 = vec!["/bin/sh".into(), "-c".into(), format!("echo B-start >> {}; echo B-end >> {}", log_file.display(), log_file.display())];

        let j1 = runner.submit("t1".into(), Some("lead".into()), "j1".into(), cmd1, "/var/tmp".into(), Some("merge-gate".into()), Some("build".into()), None, false, None, None, false).unwrap();
        // (The second asked for once the first holds the lock: its first line is written
        // holding it. A 20 ms sleep in its place was not always long enough for the first's
        // thread to take it, and the second ran first, 1 run of the core's suite in 64.)
        let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !std::fs::read_to_string(&log_file).is_ok_and(|log| log.starts_with("A-start")) {
            assert!(std::time::Instant::now() < end, "the first job never started");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let j2 = runner.submit("t1".into(), Some("lead".into()), "j2".into(), cmd2, "/var/tmp".into(), Some("merge-gate".into()), Some("build".into()), None, false, None, None, false).unwrap();

        let done1 = runner.wait_job(&j1.job_id, 5).unwrap();
        let done2 = runner.wait_job(&j2.job_id, 5).unwrap();
        assert_eq!(done1.status, JobStatus::Succeeded);
        assert_eq!(done2.status, JobStatus::Succeeded);

        let lines: Vec<String> = std::fs::read_to_string(&log_file).unwrap().lines().map(str::to_owned).collect();
        assert_eq!(lines, vec!["A-start", "A-end", "B-start", "B-end"]);

        // Verify cancel actually terminates a long-running job process.
        let sleeper = runner
            .submit("t1".into(), Some("lead".into()), "sleep".into(), vec!["/bin/sh".into(), "-c".into(), "sleep 30".into()], "/var/tmp".into(), None, None, None, false, None, None, false)
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        runner.cancel(&sleeper.job_id);
        let cancelled = runner.wait_job(&sleeper.job_id, 5).unwrap();
        assert_eq!(cancelled.status, JobStatus::Cancelled);

        let events = db.list_events_since("t1", 0, &[EventKind::JobFinished], 10).unwrap();
        assert_eq!(events.len(), 3);

    }
}
