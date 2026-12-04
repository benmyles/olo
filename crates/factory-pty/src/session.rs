//! Managed PTY sessions combining Linux PTYs, in-process `GhosttyTerminal`
//! (`olo-rex-vt`), strictly ordered input writing, live output subscribers,
//! `/proc` resource telemetry, and hot-upgrade handoff.

use std::collections::HashMap;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use olo_factory_proto::{ResourceStats, new_id};
use olo_rex_vt::{FormatKind, GhosttyTerminal};
use olo_sync::Mutex;

use crate::proc_stats::{ProcSnapshot, collect_tree_stats};
use crate::pty::{HandoffEntry, PtyError, PtySpawnConfig, SpawnedPty};

/// Output/lifecycle events pushed by a [`PtySession`] to subscribed listeners.
#[derive(Clone, Debug)]
pub enum PtyEvent {
    Output { pty_id: String, tree_id: String, handle: String, bytes: Vec<u8> },
    Exited { pty_id: String, tree_id: String, handle: String, code: i32 },
}

/// One live PTY session with its own `GhosttyTerminal` and strictly ordered writer.
pub struct PtySession {
    pub pty_id: String,
    pub tree_id: String,
    pub handle: String,
    pub pid: u32,
    pty: Arc<SpawnedPty>,
    term: Arc<Mutex<GhosttyTerminal>>,
    /// Dedicated channel guaranteeing strictly in-order writes into the PTY master.
    input_tx: mpsc::Sender<Vec<u8>>,
    alive: Arc<AtomicBool>,
    exit_code: Arc<Mutex<Option<i32>>>,
    last_proc: Mutex<Option<(u64, Instant)>>,
    subscribers: Arc<Mutex<Vec<mpsc::Sender<PtyEvent>>>>,
}

impl PtySession {
    /// Spawn a new PTY session and start its reader + ordered writer threads.
    pub fn spawn(tree_id: String, handle: String, cfg: &PtySpawnConfig, on_event: Option<mpsc::Sender<PtyEvent>>) -> Result<Arc<Self>, PtyError> {
        let pty = Arc::new(SpawnedPty::spawn(cfg)?);
        Self::from_spawned(new_id(), tree_id, handle, pty, cfg.cols, cfg.rows, on_event)
    }

    /// Adopt an inherited PTY across a `SIGURG` hot-upgrade.
    ///
    /// # Safety
    /// `entry.master_fd` must be a valid inherited PTY master descriptor.
    pub unsafe fn adopt(entry: &HandoffEntry, on_event: Option<mpsc::Sender<PtyEvent>>) -> Result<Arc<Self>, PtyError> {
        let pty = Arc::new(unsafe { SpawnedPty::adopt(entry.master_fd, entry.pid as libc::pid_t) });
        Self::from_spawned(entry.pty_id.clone(), entry.tree_id.clone(), entry.handle.clone(), pty, entry.cols, entry.rows, on_event)
    }

    fn from_spawned(pty_id: String, tree_id: String, handle: String, pty: Arc<SpawnedPty>, cols: u16, rows: u16, on_event: Option<mpsc::Sender<PtyEvent>>) -> Result<Arc<Self>, PtyError> {
        let term = GhosttyTerminal::new(cols.max(20), rows.max(5)).map_err(|e| PtyError::Io(io::Error::other(e.to_string())))?;
        let term = Arc::new(Mutex::new(term));
        let alive = Arc::new(AtomicBool::new(true));
        let exit_code = Arc::new(Mutex::new(None));
        let subscribers: Arc<Mutex<Vec<mpsc::Sender<PtyEvent>>>> = Arc::new(Mutex::new(on_event.into_iter().collect()));
        let (input_tx, input_rx) = mpsc::channel::<Vec<u8>>();

        // Strictly ordered PTY input writer thread (guarantees keys never shuffle!).
        let write_fd = pty.master.as_raw_fd();
        let writer_alive = alive.clone();
        let writer_pty = pty.clone();
        std::thread::Builder::new()
            .name(format!("pty-wr-{}", &pty_id[..8.min(pty_id.len())]))
            .spawn(move || {
                while let Ok(bytes) = input_rx.recv() {
                    if !writer_alive.load(Ordering::Relaxed) {
                        break;
                    }
                    let mut written = 0;
                    while written < bytes.len() {
                        // SAFETY: write to valid master fd held alive by writer_pty.
                        let n = unsafe { libc::write(write_fd, bytes[written..].as_ptr() as *const libc::c_void, bytes.len() - written) };
                        if n > 0 {
                            written += n as usize;
                        } else if n < 0 {
                            let err = io::Error::last_os_error();
                            if err.kind() == io::ErrorKind::Interrupted {
                                continue;
                            }
                            break;
                        } else {
                            break;
                        }
                    }
                }
                drop(writer_pty);
            })
            .map_err(PtyError::Io)?;

        // PTY master reader thread -> updates GhosttyTerminal + broadcasts live chunks.
        let read_fd = pty.master.as_raw_fd();
        let reader_pty = pty.clone();
        let reader_term = term.clone();
        let reader_alive = alive.clone();
        let reader_exit = exit_code.clone();
        let reader_subs = subscribers.clone();
        let (r_id, r_tree, r_handle) = (pty_id.clone(), tree_id.clone(), handle.clone());
        std::thread::Builder::new()
            .name(format!("pty-rd-{}", &pty_id[..8.min(pty_id.len())]))
            .spawn(move || {
                // SAFETY: dup fd so File owns a distinct handle while SpawnedPty retains master.
                let dup_fd = unsafe { libc::fcntl(read_fd, libc::F_DUPFD_CLOEXEC, 0) };
                if dup_fd < 0 {
                    reader_alive.store(false, Ordering::Relaxed);
                    return;
                }
                let mut reader = unsafe {
                    use std::os::fd::FromRawFd;
                    std::fs::File::from_raw_fd(dup_fd)
                };
                let mut buf = [0u8; 16 * 1024];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            let chunk = buf[..n].to_vec();
                            if let Ok(mut t) = reader_term.lock() {
                                t.vt_write(&chunk);
                            }
                            broadcast(&reader_subs, PtyEvent::Output { pty_id: r_id.clone(), tree_id: r_tree.clone(), handle: r_handle.clone(), bytes: chunk });
                        }
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
                // Reap child exit code cleanly.
                let mut code = reader_pty.try_wait();
                if code.is_none() {
                    for _ in 0..20 {
                        std::thread::sleep(Duration::from_millis(25));
                        code = reader_pty.try_wait();
                        if code.is_some() {
                            break;
                        }
                    }
                }
                let final_code = code.unwrap_or(-1);
                if let Ok(mut ec) = reader_exit.lock() {
                    *ec = Some(final_code);
                }
                reader_alive.store(false, Ordering::Relaxed);
                broadcast(&reader_subs, PtyEvent::Exited { pty_id: r_id, tree_id: r_tree, handle: r_handle, code: final_code });
            })
            .map_err(PtyError::Io)?;

        Ok(Arc::new(Self { pty_id, tree_id, handle, pid: pty.pid as u32, pty, term, input_tx, alive, exit_code, last_proc: Mutex::new(None), subscribers }))
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    pub fn exit_code(&self) -> Option<i32> {
        self.exit_code.lock().ok().and_then(|g| *g)
    }

    /// Enqueue bytes in strict FIFO order into the PTY.
    pub fn write_input(&self, bytes: Vec<u8>) -> io::Result<()> {
        self.input_tx.send(bytes).map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "pty writer closed"))
    }

    /// Resize both the kernel PTY and the in-process `GhosttyTerminal`.
    pub fn resize(&self, cols: u16, rows: u16, cell_w: u16, cell_h: u16) -> io::Result<()> {
        self.pty.resize(cols, rows, cell_w, cell_h)?;
        if let Ok(mut t) = self.term.lock() {
            let _ = t.resize(cols.max(20), rows.max(5), cell_w as u32, cell_h as u32);
        }
        Ok(())
    }

    /// Encode a lossless `GHOSTSNP` binary snapshot of the terminal state.
    pub fn encode_snapshot(&self) -> io::Result<(Vec<u8>, u16, u16)> {
        let t = self.term.lock().map_err(|_| io::Error::other("terminal mutex poisoned"))?;
        let (cols, rows) = t.size();
        let snap = t.encode_snapshot().map_err(|e| io::Error::other(e.to_string()))?;
        Ok((snap, cols, rows))
    }

    /// Plain text of the terminal screen + scrollback tail (zero external polling!).
    pub fn plain_text(&self, max_lines: usize) -> String {
        let Ok(t) = self.term.lock() else { return String::new() };
        let full = t.format(FormatKind::Plain, false, true).unwrap_or_default();
        if max_lines == 0 {
            return full;
        }
        let lines: Vec<&str> = full.lines().collect();
        if lines.len() <= max_lines { full } else { lines[lines.len() - max_lines..].join("\n") }
    }

    /// Bottom rows of the active screen for fast state/approval box classification.
    pub fn active_bottom_text(&self, rows: u16) -> String {
        let Ok(t) = self.term.lock() else { return String::new() };
        t.active_bottom_text(rows, |_| false)
    }

    /// Live terminal input mode flags (kitty keyboard, mouse tracking, bracketed paste).
    pub fn input_modes(&self) -> (u8, bool, bool) {
        let Ok(t) = self.term.lock() else { return (0, false, false) };
        (t.kitty_keyboard_flags(), t.mouse_tracking(), t.bracketed_paste_mode())
    }

    /// Write a prompt/message using bracketed paste when the terminal has mode 2004 on,
    /// followed by Enter (`\r`) as a separate write so TUIs never swallow Enter as a paste newline.
    pub fn write_message_and_submit(&self, text: &str) -> io::Result<()> {
        let (_, _, bracketed_paste) = self.input_modes();
        let clean = text.trim_end_matches(['\r', '\n']);
        let body_bytes = if bracketed_paste { format!("\x1b[200~{clean}\x1b[201~").into_bytes() } else { clean.as_bytes().to_vec() };
        self.write_input(body_bytes)?;
        std::thread::sleep(Duration::from_millis(80));
        self.write_input(b"\r".to_vec())
    }

    /// Subscribe to live `PtyEvent`s from this PTY.
    pub fn subscribe(&self, tx: mpsc::Sender<PtyEvent>) {
        if let Ok(mut subs) = self.subscribers.lock() {
            subs.push(tx);
        }
    }

    /// Sample live `/proc` resource telemetry (CPU%, RSS, child count, cwd, foreground proc).
    pub fn sample_resources(&self) -> (ProcSnapshot, ResourceStats) {
        let now = Instant::now();
        let prev = self.last_proc.lock().ok().and_then(|g| *g).map(|(ticks, at)| (ticks, now.duration_since(at).as_secs_f64()));
        let (snap, stats) = collect_tree_stats(self.pid, prev);
        if snap.alive
            && let Ok(mut g) = self.last_proc.lock()
        {
            *g = Some((snap.total_ticks, now));
        }
        (snap, stats)
    }

    /// Gracefully terminate (SIGTERM, escalating to SIGKILL after `grace`).
    pub fn terminate(&self, grace: Duration) {
        if !self.is_alive() {
            return;
        }
        self.pty.signal(libc::SIGTERM);
        let deadline = Instant::now() + grace;
        while self.is_alive() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        if self.is_alive() {
            self.pty.signal(libc::SIGKILL);
        }
    }

    /// Prepare a `HandoffEntry` for `SIGURG` hot-upgrade `exec`.
    pub fn prepare_handoff(&self) -> HandoffEntry {
        let (cols, rows) = self.term.lock().map(|t| t.size()).unwrap_or((120, 40));
        HandoffEntry { pty_id: self.pty_id.clone(), tree_id: self.tree_id.clone(), handle: self.handle.clone(), master_fd: self.pty.prepare_for_exec(), pid: self.pid, cols, rows }
    }
}

fn broadcast(subs: &Mutex<Vec<mpsc::Sender<PtyEvent>>>, ev: PtyEvent) {
    if let Ok(mut list) = subs.lock() {
        list.retain(|tx| tx.send(ev.clone()).is_ok());
    }
}

/// Registry of all live PTY sessions owned by `olo-factoryd`, keyed by `(tree_id, handle)`.
#[derive(Default)]
pub struct PtyManager {
    sessions: Mutex<HashMap<(String, String), Arc<PtySession>>>,
}

impl PtyManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn spawn(&self, tree_id: String, handle: String, cfg: &PtySpawnConfig, on_event: Option<mpsc::Sender<PtyEvent>>) -> Result<Arc<PtySession>, PtyError> {
        let sess = PtySession::spawn(tree_id.clone(), handle.clone(), cfg, on_event)?;
        self.sessions.lock().unwrap().insert((tree_id, handle), sess.clone());
        Ok(sess)
    }

    pub fn get(&self, tree_id: &str, handle: &str) -> Option<Arc<PtySession>> {
        self.sessions.lock().unwrap().get(&(tree_id.to_owned(), handle.to_owned())).cloned()
    }

    pub fn remove(&self, tree_id: &str, handle: &str) -> Option<Arc<PtySession>> {
        self.sessions.lock().unwrap().remove(&(tree_id.to_owned(), handle.to_owned()))
    }

    pub fn all(&self) -> Vec<Arc<PtySession>> {
        self.sessions.lock().unwrap_or_else(|e| e.into_inner()).values().cloned().collect()
    }

    /// Identify which live managed agent owns `peer_pid` by walking Linux `/proc/<pid>/stat`
    /// ancestor PIDs, process groups, and session IDs (kernel-backed, immune to env-var spoofing).
    pub fn find_owner_for_pid(&self, peer_pid: u32) -> Option<(String, String)> {
        if peer_pid == 0 {
            return None;
        }
        let sessions = self.all();
        if sessions.is_empty() {
            return None;
        }
        let mut by_pid: HashMap<u32, (String, String)> = HashMap::with_capacity(sessions.len());
        for s in &sessions {
            if s.is_alive() {
                by_pid.insert(s.pid, (s.tree_id.clone(), s.handle.clone()));
            }
        }
        if by_pid.is_empty() {
            return None;
        }
        let mut cur = peer_pid;
        for _ in 0..48 {
            if let Some(owner) = by_pid.get(&cur) {
                return Some(owner.clone());
            }
            let Some((ppid, pgrp, sid)) = read_proc_lineage(cur) else { break };
            if let Some(owner) = by_pid.get(&pgrp).or_else(|| by_pid.get(&sid)) {
                return Some(owner.clone());
            }
            if ppid <= 1 || ppid == cur {
                break;
            }
            cur = ppid;
        }
        None
    }

    pub fn prepare_all_handoffs(&self) -> Vec<HandoffEntry> {
        self.sessions.lock().unwrap().values().filter(|s| s.is_alive()).map(|s| s.prepare_handoff()).collect()
    }

    /// Adopt inherited PTYs after a `SIGURG` hot-upgrade.
    ///
    /// # Safety
    /// Each `HandoffEntry::master_fd` must be a valid inherited PTY master descriptor.
    pub unsafe fn adopt_all(&self, entries: &[HandoffEntry], on_event: Option<mpsc::Sender<PtyEvent>>) -> usize {
        let mut count = 0;
        for e in entries {
            if let Ok(sess) = unsafe { PtySession::adopt(e, on_event.clone()) } {
                self.sessions.lock().unwrap_or_else(|p| p.into_inner()).insert((e.tree_id.clone(), e.handle.clone()), sess);
                count += 1;
            }
        }
        count
    }
}

/// Read `(ppid, pgrp, session_id)` from `/proc/<pid>/stat` on Linux.
fn read_proc_lineage(pid: u32) -> Option<(u32, u32, u32)> {
    let raw = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rparen = raw.rfind(')')?;
    let fields: Vec<&str> = raw[rparen + 2..].split_whitespace().collect();
    // fields[0] = state, fields[1] = ppid, fields[2] = pgrp, fields[3] = session
    if fields.len() < 4 {
        return None;
    }
    let ppid = fields[1].parse::<u32>().ok()?;
    let pgrp = fields[2].parse::<u32>().ok()?;
    let sid = fields[3].parse::<u32>().ok()?;
    Some((ppid, pgrp, sid))
}

#[cfg(test)]
mod tests {
    use super::*;
    use olo_factory_proto::PathAcl;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    #[test]
    fn pty_preserves_ordered_input_enforces_no_new_privs_and_encodes_snapshot() {
        let mgr = PtyManager::new();
        let cfg = PtySpawnConfig {
            argv: vec!["/bin/sh".into(), "-c".into(), "grep NoNewPrivs /proc/self/status; cat".into()],
            cwd: PathBuf::from("/var/tmp"),
            cols: 100,
            rows: 30,
            env: BTreeMap::new(),
            env_strip: Vec::new(),
            allow_sudo: false,
            allow_token_pool: false,
            path_acl: PathAcl::default(),
        };
        let sess = mgr.spawn("t1".into(), "w1".into(), &cfg, None).expect("spawn pty");
        // Send 20 sequential chunks back-to-back to verify strict ordering.
        for i in 0..20 {
            sess.write_input(format!("L{i:02}\n").into_bytes()).unwrap();
        }
        std::thread::sleep(Duration::from_millis(250));
        let text = sess.plain_text(100);
        assert!(text.lines().any(|l| l.trim_start().starts_with("NoNewPrivs:") && l.trim_end().ends_with('1')), "expected PR_SET_NO_NEW_PRIVS=1 in child, got:\n{text}");
        let idx0 = text.find("L00").expect("L00 missing");
        let idx19 = text.find("L19").expect("L19 missing");
        assert!(idx0 < idx19, "expected ordered output, got:\n{text}");

        let (snap, cols, rows) = sess.encode_snapshot().expect("encode_snapshot");
        assert!(!snap.is_empty());
        assert_eq!((cols, rows), (100, 30));

        let (proc_snap, stats) = sess.sample_resources();
        assert!(proc_snap.alive);
        assert!(stats.proc_count >= 1);

        sess.terminate(Duration::from_millis(300));
        assert!(!sess.is_alive());
    }
}
