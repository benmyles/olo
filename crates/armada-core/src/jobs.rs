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

use olo_armada_proto::{EventKind, JobRecord, JobStatus, ServerPush, SlotInfo, new_id, now_ms};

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
}

/// How an agent's job is run: under the daemon's own program as its init (None: tests', run
/// as it is), with its agent's environment ([`crate::engine::ArmadaEngine::job_env`]).
pub struct AgentsJob {
    pub init: Option<PathBuf>,
    pub env: std::collections::BTreeMap<String, String>,
}

/// Daemon-owned job coordinator + executor.
pub struct JobRunner {
    db: Arc<Db>,
    state_dir: PathBuf,
    coord: Arc<(StdMutex<CoordState>, Condvar)>,
    push_tx: Arc<olo_sync::Mutex<Vec<SyncSender<ServerPush>>>>,
}

impl JobRunner {
    pub fn new(db: Arc<Db>, state_dir: PathBuf, push_tx: Arc<olo_sync::Mutex<Vec<SyncSender<ServerPush>>>>) -> Self {
        let mut state = CoordState::default();
        // (`build`, sized by the computer till anyone sets it: `oa slot set build N`.)
        state.slots.insert("build".into(), (build_places_here(), Vec::new(), VecDeque::new()));
        if let Ok(saved) = db.list_slots() {
            for s in saved {
                state.slots.insert(s.name, (s.capacity.max(1), Vec::new(), VecDeque::new()));
            }
        }
        Self { db, state_dir, coord: Arc::new((StdMutex::new(state), Condvar::new())), push_tx }
    }

    /// Slot `name` given `capacity` places, made where there was none, and saved; its holders
    /// keep theirs, and nobody new enters while as many hold as it has. What it had before
    /// (none, where it was made), read under the same lock, and what it is now.
    pub fn configure_slot(&self, name: &str, capacity: u32) -> (Option<u32>, SlotInfo) {
        let cap = capacity.max(1);
        let (lock, cv) = &*self.coord;
        let (from, info) = {
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            let from = st.slots.get(name).map(|(cap, _, _)| *cap);
            let entry = st.slots.entry(name.to_owned()).or_insert_with(|| (cap, Vec::new(), VecDeque::new()));
            entry.0 = cap;
            (from, SlotInfo { name: name.to_owned(), capacity: entry.0, held_by: entry.1.clone(), queued: entry.2.iter().cloned().collect() })
        };
        // (Saved even where it is what it was: `build`'s first size is the computer's, kept
        // in memory alone till someone sets it, and set, it stays.)
        let _ = self.db.save_slot(&info);
        if from != Some(cap) {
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
                let info = SlotInfo { name: slot_name.to_owned(), capacity: entry.0, held_by: entry.1.clone(), queued: entry.2.iter().cloned().collect() };
                drop(st);
                let _ = self.db.save_slot(&info);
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

    /// Cancel a queued OR actively running job, terminating its process group.
    pub fn cancel(&self, job_id: &str) {
        let (lock, cv) = &*self.coord;
        let pgid = {
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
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
        };
        let _ = self.db.save_job(&rec);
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
                    && !acquire_lock(&coord, lk, &job.job_id)
                {
                    mark_cancelled(&coord, &db, &push_tx, &mut job);
                    return;
                }
                if let Some(ref sl) = job.slot_name {
                    if !acquire_slot(&coord, &db, sl, &job.job_id) {
                        if let Some(ref lk) = job.lock_name {
                            release_lock(&coord, lk, &job.job_id);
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
                    let init = agents.as_ref().and_then(|a| a.init.as_ref());
                    let mut cmd = match init {
                        Some(init) => {
                            let mut cmd = Command::new(init);
                            cmd.arg("agent-init").arg("--").args(&job.command);
                            cmd
                        }
                        None => {
                            let mut cmd = Command::new(&job.command[0]);
                            cmd.args(&job.command[1..]);
                            cmd
                        }
                    };
                    cmd.current_dir(&job.cwd);
                    if let Some(agents) = &agents {
                        cmd.env_clear().envs(&agents.env);
                    }
                    cmd.stdin(Stdio::null()).stdout(Stdio::from(log_file)).stderr(Stdio::from(err_file));
                    // Isolate job in its own process group.
                    // (And nothing of the daemon's but its output: a job started while it handed
                    // itself over took every terminal and socket it had.) An agent's ends, all of
                    // it, if the daemon does (its init's parent-death signal: the job's thread,
                    // which waits for it, and ends as the daemon executes its next build).
                    let under_init = init.is_some();
                    // SAFETY: getpid has no preconditions.
                    let parent = unsafe { libc::getpid() };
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
                    match cmd.spawn() {
                        Ok(mut child) => {
                            let pid = child.id() as libc::pid_t;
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
                                Ok(st) => st.code().unwrap_or(-1),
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
                            break (-1, false);
                        }
                    }
                };

                job.exit_code = Some(code);
                job.status = if cancelled_flag {
                    JobStatus::Cancelled
                } else if code == 0 {
                    JobStatus::Succeeded
                } else {
                    JobStatus::Failed
                };
                job.finished_at = Some(now_ms());
                let tail_raw = read_file_tail(&log_path, 2048);
                let tail: Vec<&str> = tail_raw.lines().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
                job.summary = Some(tail.join(" | "));
                let _ = db.save_job(&job);

                if let Some(ref sl) = job.slot_name {
                    release_slot(&coord, &db, sl, &job.job_id);
                    emit_event(
                        &db,
                        &push_tx,
                        &job.tree_id,
                        job.requested_by.as_deref(),
                        EventKind::SlotReleased,
                        format!("slot `{sl}` released by job `{}`", job.name),
                        serde_json::json!({"slot": sl, "job_id": job.job_id}),
                    );
                }
                if let Some(ref lk) = job.lock_name {
                    release_lock(&coord, lk, &job.job_id);
                }

                let label = match job.status {
                    JobStatus::Succeeded => "succeeded",
                    JobStatus::Cancelled => "cancelled",
                    _ => "failed",
                };
                emit_event(
                    &db,
                    &push_tx,
                    &job.tree_id,
                    job.requested_by.as_deref(),
                    EventKind::JobFinished,
                    format!("job `{}` {label} (exit {code})", job.name),
                    serde_json::to_value(&job).unwrap_or_default(),
                );

                coord.0.lock().unwrap_or_else(|e| e.into_inner()).active.remove(&job.job_id);
                coord.1.notify_all();
            })
            .map_err(|e| {
                self.coord.0.lock().unwrap_or_else(|e| e.into_inner()).active.remove(&job_id);
                self.coord.1.notify_all();
                e.to_string()
            })?;

        Ok(rec)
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

fn acquire_lock(coord: &(StdMutex<CoordState>, Condvar), lock_name: &str, job_id: &str) -> bool {
    let (mu, cv) = coord;
    let mut st = mu.lock().unwrap_or_else(|e| e.into_inner());
    st.locks.entry(lock_name.to_owned()).or_default().1.push_back(job_id.to_owned());
    loop {
        if st.cancelled.contains(job_id) {
            if let Some((_, q)) = st.locks.get_mut(lock_name) {
                q.retain(|id| id != job_id);
            }
            return false;
        }
        let can_take = st.locks.get(lock_name).is_some_and(|(holder, q)| holder.is_none() && q.front().map(String::as_str) == Some(job_id));
        if can_take {
            let entry = st.locks.get_mut(lock_name).unwrap();
            entry.1.pop_front();
            entry.0 = Some(job_id.to_owned());
            return true;
        }
        st = cv.wait(st).unwrap_or_else(|e| e.into_inner());
    }
}

fn release_lock(coord: &(StdMutex<CoordState>, Condvar), lock_name: &str, job_id: &str) {
    let (mu, cv) = coord;
    let mut st = mu.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((holder, _)) = st.locks.get_mut(lock_name)
        && holder.as_deref() == Some(job_id)
    {
        *holder = None;
    }
    cv.notify_all();
}

fn acquire_slot(coord: &(StdMutex<CoordState>, Condvar), db: &Db, slot_name: &str, job_id: &str) -> bool {
    let (mu, cv) = coord;
    let mut st = mu.lock().unwrap_or_else(|e| e.into_inner());
    st.slots.entry(slot_name.to_owned()).or_insert_with(|| (4, Vec::new(), VecDeque::new())).2.push_back(job_id.to_owned());
    loop {
        if st.cancelled.contains(job_id) {
            if let Some((_, _, q)) = st.slots.get_mut(slot_name) {
                q.retain(|id| id != job_id);
            }
            return false;
        }
        let can_take = st.slots.get(slot_name).is_some_and(|(cap, held, q)| (held.len() as u32) < *cap && q.front().map(String::as_str) == Some(job_id));
        if can_take {
            let entry = st.slots.get_mut(slot_name).unwrap();
            entry.2.pop_front();
            entry.1.push(job_id.to_owned());
            let info = SlotInfo { name: slot_name.to_owned(), capacity: entry.0, held_by: entry.1.clone(), queued: entry.2.iter().cloned().collect() };
            drop(st);
            let _ = db.save_slot(&info);
            return true;
        }
        st = cv.wait(st).unwrap_or_else(|e| e.into_inner());
    }
}

fn release_slot(coord: &(StdMutex<CoordState>, Condvar), db: &Db, slot_name: &str, job_id: &str) {
    let (mu, cv) = coord;
    let info = {
        let mut st = mu.lock().unwrap_or_else(|e| e.into_inner());
        st.askers.remove(&(slot_name.to_owned(), job_id.to_owned()));
        if let Some((cap, held, q)) = st.slots.get_mut(slot_name) {
            held.retain(|id| id != job_id);
            Some(SlotInfo { name: slot_name.to_owned(), capacity: *cap, held_by: held.clone(), queued: q.iter().cloned().collect() })
        } else {
            None
        }
    };
    if let Some(info) = info {
        let _ = db.save_slot(&info);
    }
    cv.notify_all();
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
    !gone.is_empty()
}

fn mark_cancelled(coord: &(StdMutex<CoordState>, Condvar), db: &Db, push_tx: &olo_sync::Mutex<Vec<SyncSender<ServerPush>>>, job: &mut JobRecord) {
    job.status = JobStatus::Cancelled;
    job.finished_at = Some(now_ms());
    let _ = db.save_job(job);
    emit_event(db, push_tx, &job.tree_id, job.requested_by.as_deref(), EventKind::JobFinished, format!("job `{}` cancelled", job.name), serde_json::to_value(&*job).unwrap_or_default());
    coord.0.lock().unwrap_or_else(|e| e.into_inner()).active.remove(&job.job_id);
    coord.1.notify_all();
}

fn emit_event(db: &Db, push_tx: &olo_sync::Mutex<Vec<SyncSender<ServerPush>>>, tree_id: &str, handle: Option<&str>, kind: EventKind, summary: String, payload: serde_json::Value) {
    if let Ok(ev) = db.append_event(tree_id, None, handle, kind, summary, payload, None)
        && let Ok(mut subs) = push_tx.lock()
    {
        subs.retain(|tx| tx.try_send(ServerPush::Event(ev.clone())).is_ok());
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
    use std::path::PathBuf;

    /// A job cancelled the moment it is started is cancelled, however the cancel falls
    /// against its process starting: before it (never started), after it (ended), or
    /// in between (it was left to run to its own end, 30 s here, and a wait for it gave
    /// up with it still "Running").
    #[test]
    fn a_job_cancelled_as_it_starts_is_cancelled() {
        let dir = PathBuf::from("/var/tmp").join(format!("olo-jobs-test-{}", new_id()));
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
                )
                .unwrap();
            // (A little later each round: the cancel lands on every side of the start.)
            std::thread::sleep(Duration::from_micros(round * 400));
            runner.cancel(&job.job_id);
            let ended = runner.wait_job(&job.job_id, 8).unwrap();
            assert_eq!(ended.status, JobStatus::Cancelled, "round {round}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A job takes none of the daemon's descriptors: while the daemon hands itself to its
    /// next build, every terminal's and socket's is open across exec, and a job started then
    /// took them all.
    #[test]
    fn a_job_takes_none_of_the_daemons_descriptors() {
        use std::os::fd::AsRawFd as _;
        let dir = PathBuf::from("/var/tmp").join(format!("olo-jobs-test-{}", new_id()));
        let db = Arc::new(Db::open(dir.join("armada.db")).unwrap());
        let runner = JobRunner::new(db, dir.clone(), Arc::new(olo_sync::Mutex::new(Vec::new())));
        // (One of the daemon's, open across exec, at a number nothing else of the tests' has.)
        let held = std::fs::File::open("/dev/null").unwrap();
        // SAFETY: a copy of a descriptor of ours at the first free number from 300.
        let fd = unsafe { libc::fcntl(held.as_raw_fd(), libc::F_DUPFD, 300) };
        assert!(fd >= 300);
        let listed = dir.join("fds");
        let script = format!("for f in /proc/self/fd/*; do echo ${{f##*/}}; done > {}", listed.display());
        let job = runner.submit("t1".into(), Some("lead".into()), "fds".into(), vec!["/bin/sh".into(), "-c".into(), script], "/var/tmp".into(), None, None, None, false, None, None).unwrap();
        let ended = runner.wait_job(&job.job_id, 10).unwrap();
        // SAFETY: the copy made above, ours to close.
        unsafe { libc::close(fd) };
        assert_eq!(ended.status, JobStatus::Succeeded);
        let fds = std::fs::read_to_string(&listed).unwrap();
        assert!(!fds.lines().any(|l| l.trim() == fd.to_string()), "the job had the daemon's descriptor {fd}: {fds}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn named_lock_serializes_concurrent_jobs_and_emits_events() {
        let dir = PathBuf::from("/var/tmp").join(format!("olo-jobs-test-{}", new_id()));
        let db = Arc::new(Db::open(dir.join("armada.db")).unwrap());
        let pushes = Arc::new(olo_sync::Mutex::new(Vec::new()));
        let runner = JobRunner::new(db.clone(), dir.clone(), pushes);
        runner.configure_slot("build", 1);

        let log_file = dir.join("order.log");
        let cmd1 = vec!["/bin/sh".into(), "-c".into(), format!("echo A-start >> {}; sleep 0.12; echo A-end >> {}", log_file.display(), log_file.display())];
        let cmd2 = vec!["/bin/sh".into(), "-c".into(), format!("echo B-start >> {}; echo B-end >> {}", log_file.display(), log_file.display())];

        let j1 = runner.submit("t1".into(), Some("lead".into()), "j1".into(), cmd1, "/var/tmp".into(), Some("merge-gate".into()), Some("build".into()), None, false, None, None).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let j2 = runner.submit("t1".into(), Some("lead".into()), "j2".into(), cmd2, "/var/tmp".into(), Some("merge-gate".into()), Some("build".into()), None, false, None, None).unwrap();

        let done1 = runner.wait_job(&j1.job_id, 5).unwrap();
        let done2 = runner.wait_job(&j2.job_id, 5).unwrap();
        assert_eq!(done1.status, JobStatus::Succeeded);
        assert_eq!(done2.status, JobStatus::Succeeded);

        let lines: Vec<String> = std::fs::read_to_string(&log_file).unwrap().lines().map(str::to_owned).collect();
        assert_eq!(lines, vec!["A-start", "A-end", "B-start", "B-end"]);

        // Verify cancel actually terminates a long-running job process.
        let sleeper = runner
            .submit("t1".into(), Some("lead".into()), "sleep".into(), vec!["/bin/sh".into(), "-c".into(), "sleep 30".into()], "/var/tmp".into(), None, None, None, false, None, None)
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        runner.cancel(&sleeper.job_id);
        let cancelled = runner.wait_job(&sleeper.job_id, 5).unwrap();
        assert_eq!(cancelled.status, JobStatus::Cancelled);

        let events = db.list_events_since("t1", 0, &[EventKind::JobFinished], 10).unwrap();
        assert_eq!(events.len(), 3);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
