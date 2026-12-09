//! Managed PTY sessions combining Linux PTYs, in-process `GhosttyTerminal`
//! (`olo-rex-vt`), strictly ordered input writing, live output subscribers,
//! `/proc` resource telemetry, and hot-upgrade handoff.

use std::collections::HashMap;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak, mpsc};
use std::time::{Duration, Instant};

use olo_armada_proto::{PTY_COPY_KEPT, PTY_COPY_MOST, PtyKey, ResourceStats, new_id};
use olo_rex_vt::{Copied, FormatKind, GhosttyTerminal, KeyEncoder, KeyMods, KeyPress};
use olo_sync::{Condvar, Mutex};

use crate::proc_stats::{ProcSnapshot, collect_tree_stats};
use crate::pty::{HandoffEntry, PtyError, PtySpawnConfig, SpawnedPty};

/// Output/lifecycle events pushed by a [`PtySession`] to subscribed listeners.
#[derive(Clone, Debug)]
pub enum PtyEvent {
    Output { pty_id: String, tree_id: String, handle: String, bytes: Vec<u8> },
    Exited { pty_id: String, tree_id: String, handle: String, code: i32 },
    /// Its program copied something (OSC 52): kept in the terminal's one slot, the newest
    /// only, for a person's app to take by `id` ([`PtySession::copied`]); its size; whether
    /// it was too long to keep ([`PTY_COPY_MOST`]: the slot as it was); who last typed here
    /// (the writer id of a person's app run). Never its text: that is the slot's alone.
    /// `slot`, for whoever passes it on to let it go after [`PTY_COPY_KEPT`].
    Copied { pty_id: String, tree_id: String, handle: String, id: u64, bytes: u64, too_long: bool, typist: Option<String>, slot: CopySlot },
}

/// `key` by `encoder`, as it was set: none where it makes nothing of it.
fn encode(encoder: &mut KeyEncoder, key: &PtyKey) -> Option<Vec<u8>> {
    let mods = KeyMods(if key.shift { KeyMods::SHIFT } else { 0 } | if key.ctrl { KeyMods::CTRL } else { 0 } | if key.alt { KeyMods::ALT } else { 0 });
    encoder.encode(KeyPress { name: &key.key, mods, text: &key.text, repeat: key.repeat }).ok().flatten().filter(|said| !said.is_empty())
}

/// What Enter, Tab, Backspace and Escape with modifiers send in Olo's terminals where the
/// program pushed no kitty flags (the kit's `term_keys`, xterm's defaults): as without
/// Ctrl or Shift (Shift+Tab xterm's back-tab), Alt an Escape before. libghostty's encoder
/// puts these as xterm's modifyOtherKeys sequences (`CSI 27;5;13~`), which a program that
/// asked for nothing may not read (a shell prints them): `oa key ctrl-enter` sends what a
/// person's Ctrl+Enter does. None for any other key.
fn xterm_key(key: &PtyKey) -> Option<Vec<u8>> {
    let byte = match key.key.as_str() {
        "enter" => b'\r',
        "tab" if key.shift => return Some(b"\x1b[Z".to_vec()),
        "tab" => b'\t',
        "backspace" if key.ctrl => 0x08,
        "backspace" => 0x7f,
        "escape" => 0x1b,
        _ => return None,
    };
    Some(if key.alt { vec![0x1b, byte] } else { vec![byte] })
}

/// What a program copied in a terminal, kept for a person's app to take.
struct Kept {
    id: u64,
    text: Vec<u8>,
    at: Instant,
}

/// A terminal's slot for what its program last copied, as its [`PtyEvent::Copied`] holds
/// it: gone with the terminal.
#[derive(Clone)]
pub struct CopySlot(Weak<Mutex<Option<Kept>>>);

impl CopySlot {
    /// Copy `id` let go, where it is still the one kept (it was kept [`PTY_COPY_KEPT`]).
    pub fn expire(&self, id: u64) {
        if let Some(slot) = self.0.upgrade() {
            let mut kept = slot.lock().unwrap_or_else(|e| e.into_inner());
            if kept.as_ref().is_some_and(|c| c.id == id) {
                *kept = None;
            }
        }
    }
}

impl std::fmt::Debug for CopySlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CopySlot")
    }
}

/// A look at a session's screen just before the Return of what the daemon typed
/// ([`PtySession::write_message_and_submit_looking`]): its text and its text without what is
/// drawn faint, as [`PtySession::screen_since_typed`] reads them, and whether it was drawn
/// since the words were written.
pub type ScreenLook<'a> = &'a dyn Fn(&str, &str, bool);

/// What the thread that writes a terminal's input is sent.
enum Input {
    Bytes(Vec<u8>),
    /// Told once everything sent before it has been written.
    Written(mpsc::Sender<()>),
    /// What the daemon typed ([`PtySession::write_message_and_submit`]) so far has all
    /// been written: the screen's count now is its mark ([`PtySession::screen_since_typed`]).
    /// Sent once its words are queued, and again just before its Return.
    TypedWritten,
}

/// One live PTY session with its own `GhosttyTerminal` and strictly ordered writer.
pub struct PtySession {
    pub pty_id: String,
    /// The run of its agent's sockets it was started with (`PtySpawnConfig::run`).
    pub run: u64,
    /// A person's terminal, as it was started (`PtySpawnConfig::personal`).
    pub personal: bool,
    pub tree_id: String,
    pub handle: String,
    pub pid: u32,
    pty: Arc<SpawnedPty>,
    term: Arc<Mutex<GhosttyTerminal>>,
    /// Dedicated channel guaranteeing strictly in-order writes into the PTY master.
    input_tx: mpsc::Sender<Input>,
    alive: Arc<AtomicBool>,
    exit_code: Arc<Mutex<Option<i32>>>,
    last_proc: Mutex<Option<(u64, Instant)>>,
    subscribers: Arc<Mutex<Vec<mpsc::Sender<PtyEvent>>>>,
    /// True while the daemon hands its terminals to the build that takes over: the reader
    /// reads nothing then, and what the program writes waits in the kernel for that build.
    handing_over: Arc<(Mutex<bool>, Condvar)>,
    /// Held while one message is typed and entered, so two sent at once aren't mixed
    /// (one's text, the other's, then two Enters).
    typing: Mutex<()>,
    /// The last numbered write taken from each client that numbers them, the latest last.
    input_seen: Mutex<Vec<(String, u64)>>,
    /// Who last typed here (the writer id of a person's app run), whose desktop this
    /// terminal's SSH keys are asked of; none since anything else wrote here (an agent, the
    /// daemon), or since the terminal was handed to another build of the daemon. With it, its
    /// turn: counted up at each change of who it is, so what one asked in an earlier turn
    /// (theirs, someone else's between, theirs again) is never taken for this one's.
    typist: Arc<Mutex<(Option<String>, u64)>>,
    /// What its program last copied (OSC 52), for a person's app to take: the newest only,
    /// for [`PTY_COPY_KEPT`], none once the program has ended.
    copy: Arc<Mutex<Option<Kept>>>,
    /// The size last set: columns, rows, and a cell's width and height in pixels.
    size: Mutex<(u16, u16, u16, u16)>,
    /// How long its program ran, from its start to its end, once it has ended: none for one
    /// adopted from the build before (whose start this one didn't see), or still running.
    /// (Measured where it ends, not where it is looked at: a busy look 6 s on took a shell
    /// that failed in 1 for one that had run.)
    lived: Arc<Mutex<Option<Duration>>>,
    /// How many of its program's writes are on its screen: counted as each is put there,
    /// under the screen's lock.
    drawn: Arc<AtomicU64>,
    /// [`Self::drawn`] when what the daemon last typed had been written to its program: its
    /// words, then its Return ([`Self::write_message_and_submit_looking`]); `u64::MAX` till
    /// its words have been.
    typed_drawn: Arc<AtomicU64>,
}

impl PtySession {
    /// Spawn a new PTY session and start its reader + ordered writer threads.
    pub fn spawn(tree_id: String, handle: String, cfg: &PtySpawnConfig, on_event: Option<mpsc::Sender<PtyEvent>>) -> Result<Arc<Self>, PtyError> {
        let pty = Arc::new(SpawnedPty::spawn(cfg)?);
        Self::from_spawned(new_id(), cfg.run, cfg.personal, tree_id, handle, pty, cfg.cols, cfg.rows, None, on_event)
    }

    /// Adopt an inherited PTY across a `SIGURG` hot-upgrade.
    ///
    /// # Safety
    /// `entry.master_fd` must be a valid inherited PTY master descriptor.
    pub unsafe fn adopt(entry: &HandoffEntry, on_event: Option<mpsc::Sender<PtyEvent>>) -> Result<Arc<Self>, PtyError> {
        let pty = Arc::new(unsafe { SpawnedPty::adopt(entry.master_fd, entry.pid as libc::pid_t, (entry.started_ns > 0).then_some(entry.started_ns)) });
        // (Its screen as the build before left it; a blank one where that can't be read.)
        let screen = entry.screen.as_ref().and_then(|file| {
            let bytes = std::fs::read(file).ok();
            let _ = std::fs::remove_file(file);
            olo_rex_vt::snapshot::SnapshotDecoder::decode_all(bytes?, false, None).ok().map(|(term, _)| term)
        });
        let sess = Self::from_spawned(entry.pty_id.clone(), entry.run, entry.personal, entry.tree_id.clone(), entry.handle.clone(), pty, entry.cols, entry.rows, screen, on_event)?;
        *sess.input_seen.lock().unwrap_or_else(|e| e.into_inner()) = entry.input_seen.clone();
        Ok(sess)
    }

    #[allow(clippy::too_many_arguments)]
    fn from_spawned(
        pty_id: String,
        run: u64,
        personal: bool,
        tree_id: String,
        handle: String,
        pty: Arc<SpawnedPty>,
        cols: u16,
        rows: u16,
        screen: Option<GhosttyTerminal>,
        on_event: Option<mpsc::Sender<PtyEvent>>,
    ) -> Result<Arc<Self>, PtyError> {
        // (From its fork, on the forking thread, or its start as the build before said it:
        // taken before a start waited its turn there, a shell that failed at once after a
        // busy wait had run long enough to be no failure, and one adopted had no start.)
        let started_ns = pty.started_ns;
        let mut term = match screen {
            Some(term) => term,
            None => GhosttyTerminal::new(cols.max(20), rows.max(5)).map_err(|e| PtyError::Io(io::Error::other(e.to_string())))?,
        };
        // (A copy by kitty's protocol no larger than one kept: the terminal holds it as it
        // comes, 64 MiB by its own default.)
        term.limit_copies(PTY_COPY_MOST);
        let term = Arc::new(Mutex::new(term));
        let typist = Arc::new(Mutex::new((None, 0)));
        let copy: Arc<Mutex<Option<Kept>>> = Arc::new(Mutex::new(None));
        let handing_over = Arc::new((Mutex::new(false), Condvar::new()));
        let drawn = Arc::new(AtomicU64::new(0));
        let typed_drawn = Arc::new(AtomicU64::new(0));
        let alive = Arc::new(AtomicBool::new(true));
        let exit_code = Arc::new(Mutex::new(None));
        let lived = Arc::new(Mutex::new(None));
        let subscribers: Arc<Mutex<Vec<mpsc::Sender<PtyEvent>>>> = Arc::new(Mutex::new(on_event.into_iter().collect()));
        let (input_tx, input_rx) = mpsc::channel::<Input>();

        // Strictly ordered PTY input writer thread (guarantees keys never shuffle!).
        let write_fd = pty.master.as_raw_fd();
        let writer_alive = alive.clone();
        let writer_pty = pty.clone();
        let (writer_drawn, writer_typed) = (drawn.clone(), typed_drawn.clone());
        std::thread::Builder::new()
            .name(format!("pty-wr-{}", &pty_id[..8.min(pty_id.len())]))
            .spawn(move || {
                while let Ok(input) = input_rx.recv() {
                    let bytes = match input {
                        Input::Bytes(bytes) => bytes,
                        // (Everything asked before this has been written.)
                        Input::Written(told) => {
                            let _ = told.send(());
                            continue;
                        }
                        Input::TypedWritten => {
                            writer_typed.store(writer_drawn.load(Ordering::Acquire), Ordering::Release);
                            continue;
                        }
                    };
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
        let reader_lived = lived.clone();
        let reader_subs = subscribers.clone();
        // (What the terminal answers to the program's own questions goes to the program
        // as what is typed does, by the one writer.)
        let reader_answers = input_tx.clone();
        let reader_handing_over = handing_over.clone();
        let (reader_typist, reader_copy) = (typist.clone(), copy.clone());
        let reader_drawn = drawn.clone();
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
                // (A copy's number: from the time, so one of a terminal taken up by the next
                // build of the daemon is never the number of one made before it.)
                let mut copies = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_micros() as u64);
                loop {
                    // Asleep until the program writes or ends. Each read is made, put on the
                    // screen and passed on with the hand-over's lock held, and none is made
                    // while a hand-over is under way: the screen saved for the next build has
                    // everything read, and what comes after it stays in the kernel for that
                    // build to read.
                    let mut waits = libc::pollfd { fd: dup_fd, events: libc::POLLIN, revents: 0 };
                    // SAFETY: one valid pollfd, for the descriptor `reader` owns.
                    if unsafe { libc::poll(&mut waits, 1, -1) } < 0 {
                        if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                            continue;
                        }
                        break;
                    }
                    let (held, let_go) = &*reader_handing_over;
                    let mut handing = held.lock().unwrap_or_else(|e| e.into_inner());
                    while *handing {
                        handing = let_go.wait(handing).unwrap_or_else(|e| e.into_inner());
                    }
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            let chunk = buf[..n].to_vec();
                            // This terminal is the program's: what the program asks of it
                            // (where the cursor is, what it is, a mode, a colour) is
                            // answered here and nowhere else. An app's picture of it is a
                            // mirror, and answers nothing.
                            // What it copies is kept here, for a person's app to take: never
                            // sent to the clients as it is (every client that listens would
                            // have it, whatever terminal it shows), and nothing of a
                            // person's clipboard is ever told the program. (Counted as
                            // drawn under the screen's lock: `screen_since_typed`.)
                            let answered = match reader_term.lock() {
                                Ok(mut t) => {
                                    let answered = t.vt_write_answering(&chunk, PTY_COPY_MOST);
                                    reader_drawn.fetch_add(1, Ordering::AcqRel);
                                    answered
                                }
                                Err(_) => Default::default(),
                            };
                            if !answered.answers.is_empty() {
                                let _ = reader_answers.send(Input::Bytes(answered.answers));
                            }
                            broadcast(&reader_subs, PtyEvent::Output { pty_id: r_id.clone(), tree_id: r_tree.clone(), handle: r_handle.clone(), bytes: chunk });
                            if let Some(copied) = answered.copied {
                                copies += 1;
                                let (id, bytes, too_long) = match copied {
                                    Copied::Text(text) => {
                                        let bytes = text.len() as u64;
                                        *reader_copy.lock().unwrap_or_else(|e| e.into_inner()) = Some(Kept { id: copies, text, at: Instant::now() });
                                        (copies, bytes, false)
                                    }
                                    Copied::TooLong(n) => (copies, n as u64, true),
                                };
                                let typist = reader_typist.lock().unwrap_or_else(|e| e.into_inner()).0.clone();
                                let slot = CopySlot(Arc::downgrade(&reader_copy));
                                broadcast(&reader_subs, PtyEvent::Copied { pty_id: r_id.clone(), tree_id: r_tree.clone(), handle: r_handle.clone(), id, bytes, too_long, typist, slot });
                            }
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
                // (Before its code: whoever sees the code sees how long it ran.)
                if let (Some(started), Ok(mut l)) = (started_ns, reader_lived.lock()) {
                    *l = Some(Duration::from_nanos(crate::pty::monotonic_ns().saturating_sub(started)));
                }
                if let Ok(mut ec) = reader_exit.lock() {
                    *ec = Some(final_code);
                }
                reader_alive.store(false, Ordering::Relaxed);
                // (What it copied goes with it.)
                *reader_copy.lock().unwrap_or_else(|e| e.into_inner()) = None;
                broadcast(&reader_subs, PtyEvent::Exited { pty_id: r_id, tree_id: r_tree, handle: r_handle, code: final_code });
            })
            .map_err(PtyError::Io)?;

        Ok(Arc::new(Self {
            pty_id,
            run,
            personal,
            tree_id,
            handle,
            pid: pty.pid as u32,
            pty,
            term,
            input_tx,
            alive,
            exit_code,
            last_proc: Mutex::new(None),
            subscribers,
            handing_over,
            typing: Mutex::new(()),
            input_seen: Mutex::new(Vec::new()),
            typist,
            copy,
            size: Mutex::new((cols, rows, 0, 0)),
            lived,
            drawn,
            typed_drawn,
        }))
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    pub fn exit_code(&self) -> Option<i32> {
        self.exit_code.lock().ok().and_then(|g| *g)
    }

    /// How long its program ran, start to end, once ended (see `lived`).
    pub fn lived(&self) -> Option<Duration> {
        self.lived.lock().ok().and_then(|g| *g)
    }

    /// Enqueue bytes in strict FIFO order into the PTY. Refused (`WouldBlock`) while the
    /// terminal is handed to the daemon's next build: taken then, they would be written by
    /// nobody, or written and never answered for, so whoever asks is to ask again.
    /// Written by anything but a person typing (an agent's message, the daemon answering a
    /// question for its program): from now on nobody's desktop is asked for this
    /// terminal's SSH keys, till a person types here again.
    pub fn write_input(&self, bytes: Vec<u8>) -> io::Result<()> {
        self.enqueue(bytes, Some(None))
    }

    /// `bytes` queued for the program, in order; `typist`, when given, becomes who last
    /// typed here in the same step, before the program can read them (so what they start
    /// asks the right desktop). Refused (`WouldBlock`) while the terminal is handed to the
    /// daemon's next build: taken then, they would be written by nobody, or written and
    /// never answered for, so whoever asks is to ask again.
    fn enqueue(&self, bytes: Vec<u8>, typist: Option<Option<&str>>) -> io::Result<()> {
        let handing = self.handing_over.0.lock().unwrap_or_else(|e| e.into_inner());
        if *handing {
            return Err(io::Error::new(io::ErrorKind::WouldBlock, "the terminal is being handed to the daemon's next build"));
        }
        if let Some(typist) = typist
            && !bytes.is_empty()
        {
            let mut now = self.typist.lock().unwrap_or_else(|e| e.into_inner());
            if now.0.as_deref() != typist {
                *now = (typist.map(ToOwned::to_owned), now.1 + 1);
            }
        }
        self.input_tx.send(Input::Bytes(bytes)).map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "pty writer closed"))
    }

    /// Bytes a client numbers (`writer`'s write `seq`, counted from 1) are written once:
    /// the same write come again, or an earlier one, is taken as written. A client sends
    /// a write again when its answer never came, and can't know whether it was written.
    /// `typed`: a person typed them (keys, a paste), so the terminal's keys are theirs from
    /// now on; false for what the client's terminal answers of itself, which changes
    /// nothing. A write sent again changes nothing either. `keys`: the keys pressed among
    /// them, put as the program asked to be told them ([`PtySession::keyed`]). The kitty
    /// keyboard flags they were put by (0: as they came).
    pub fn write_input_once(&self, writer: &str, seq: u64, bytes: Vec<u8>, typed: bool, keys: &[PtyKey]) -> io::Result<u8> {
        let (bytes, flags) = self.keyed(bytes, keys);
        let mut seen = self.input_seen.lock().unwrap_or_else(|e| e.into_inner());
        let at = seen.iter().position(|(who, _)| who == writer);
        if at.is_some_and(|at| seq <= seen[at].1) {
            return Ok(flags);
        }
        self.enqueue(bytes, typed.then_some(Some(writer)))?;
        if let Some(at) = at {
            seen.remove(at);
        }
        seen.push((writer.to_owned(), seq));
        // (One a client that ever typed here; the oldest go.)
        if seen.len() > 64 {
            seen.remove(0);
        }
        Ok(flags)
    }

    /// `bytes` with the keys among them (`keys`) put as the program asked to be told them,
    /// by libghostty's encoder set from this terminal as it stands now (the kitty keyboard
    /// flags the program pushed, its cursor and keypad modes), and the flags. Where the
    /// program asked for nothing (flags 0) they are xterm's legacy bytes, as the client
    /// made them. A client's spans are its word, checked: where they don't fit the bytes
    /// ([`PtyKey::fits`]) or name a key the encoder doesn't know, every byte is written as
    /// it came; a key the encoder makes nothing of keeps the client's bytes. Never a byte
    /// that is neither the client's nor the encoder's for that key.
    pub fn keyed(&self, bytes: Vec<u8>, keys: &[PtyKey]) -> (Vec<u8>, u8) {
        if keys.is_empty() || !PtyKey::fits(keys, &bytes) || !keys.iter().all(|k| KeyEncoder::knows(&k.key)) {
            return (bytes, 0);
        }
        let Some((mut encoder, flags)) = self.encoder() else { return (bytes, 0) };
        if flags == 0 {
            return (bytes, 0);
        }
        let mut out = Vec::with_capacity(bytes.len() + 8 * keys.len());
        let mut from = 0;
        for k in keys {
            let (at, end) = (k.at as usize, k.at as usize + k.len as usize);
            out.extend_from_slice(&bytes[from..at]);
            match encode(&mut encoder, k) {
                Some(said) => out.extend_from_slice(&said),
                None => out.extend_from_slice(&bytes[at..end]),
            }
            from = end;
        }
        out.extend_from_slice(&bytes[from..]);
        (out, flags)
    }

    /// The bytes for `key` alone, as the program asked to be told it: the kitty keyboard
    /// protocol's where it pushed the protocol's flags, else what the key sends in Olo's
    /// terminals ([`xterm_key`], and xterm's encoding as the terminal's modes are). None
    /// for a key the encoder makes nothing of. (`oa key`'s keys with modifiers its table
    /// hasn't: `ctrl-enter`.)
    pub fn pressed(&self, key: &PtyKey) -> Option<Vec<u8>> {
        let (mut encoder, flags) = self.encoder()?;
        if key.text.len() > olo_armada_proto::PTY_KEY_TEXT_MOST {
            return None;
        }
        match flags {
            0 => xterm_key(key).or_else(|| encode(&mut encoder, key)),
            _ => encode(&mut encoder, key),
        }
    }

    /// A key encoder set from this terminal as it stands, and its kitty keyboard flags.
    fn encoder(&self) -> Option<(KeyEncoder, u8)> {
        let mut encoder = KeyEncoder::new().ok()?;
        let term = self.term.lock().ok()?;
        let flags = encoder.set_from_terminal(&term).ok()?;
        Some((encoder, flags))
    }

    /// What its program copied as copy `id` ([`PtyEvent::Copied`]), where that is still
    /// the one kept and no more than [`PTY_COPY_KEPT`] old: kept for another person's app
    /// that shows the terminal, till then.
    pub fn copied(&self, id: u64) -> Option<Vec<u8>> {
        let mut kept = self.copy.lock().unwrap_or_else(|e| e.into_inner());
        if kept.as_ref().is_some_and(|c| c.at.elapsed() >= PTY_COPY_KEPT) {
            *kept = None;
        }
        kept.as_ref().filter(|c| c.id == id).map(|c| c.text.clone())
    }

    /// Who last typed here, if a person did and nothing else has written since, and the
    /// turn they have typed in since (see `typist`).
    pub fn typist(&self) -> Option<(String, u64)> {
        let now = self.typist.lock().unwrap_or_else(|e| e.into_inner());
        now.0.clone().map(|who| (who, now.1))
    }

    /// Resize both the kernel PTY and the in-process `GhosttyTerminal`. A cell size of 0
    /// is "as it was". Nothing is done where nothing changes: the program is told of a new
    /// size (SIGWINCH) only when there is one. (Every attach set the size again with no
    /// cell size, after a resize that had one: the program was told its window changed
    /// each time its agent was selected or the app connected again, and a shell drawing
    /// its line again under the person's typing left stray letters.)
    pub fn resize(&self, cols: u16, rows: u16, cell_w: u16, cell_h: u16) -> io::Result<()> {
        let mut size = self.size.lock().unwrap_or_else(|e| e.into_inner());
        let (cell_w, cell_h) = if cell_w == 0 || cell_h == 0 { (size.2, size.3) } else { (cell_w, cell_h) };
        if *size == (cols, rows, cell_w, cell_h) {
            return Ok(());
        }
        self.pty.resize(cols, rows, cell_w, cell_h)?;
        if let Ok(mut t) = self.term.lock() {
            let _ = t.resize(cols.max(20), rows.max(5), cell_w as u32, cell_h as u32);
        }
        *size = (cols, rows, cell_w, cell_h);
        Ok(())
    }

    /// The colours the person sees this terminal in (their app's theme), for a program
    /// that asks what they are: one that picks its own colours by the ground's (light or
    /// dark) is told the ground it is really drawn on.
    /// (Each colour `[r, g, b]`; `palette` the sixteen ANSI ones, fewer leaving the rest
    /// as they are.)
    pub fn set_colors(&self, foreground: [u8; 3], background: [u8; 3], cursor: Option<[u8; 3]>, palette: &[[u8; 3]]) -> io::Result<()> {
        let rgb = |[r, g, b]: [u8; 3]| olo_rex_vt::Rgb::new(r, g, b);
        let mut theme = olo_rex_vt::TerminalTheme { foreground: rgb(foreground), background: rgb(background), cursor: cursor.map(rgb), ..Default::default() };
        for (slot, color) in theme.palette.iter_mut().zip(palette.iter().take(16)) {
            *slot = rgb(*color);
        }
        let mut term = self.term.lock().map_err(|_| io::Error::other("the terminal's lock is poisoned"))?;
        term.apply_theme(&theme).map_err(|e| io::Error::other(e.to_string()))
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

    /// The whole active screen, for the state and approval-box readers, whatever `rows`
    /// asks: the terminal reads at least `rows` from the foot and then on up until its
    /// `enough` says yes, and this one never does (since 48528d393). Nothing leans on
    /// `rows` today: each reader finds its harness's lines in the whole screen (a
    /// compaction's among its last lines with words, `harness.rs`), 40 rows by default and
    /// cheap to read whole. Reading only the foot is on the TODO.
    pub fn active_bottom_text(&self, rows: u16) -> String {
        let Ok(t) = self.term.lock() else { return String::new() };
        t.active_bottom_text(rows, |_| false)
    }

    /// The active screen's last `rows` rows, `(plain, unfaint)`: as read, and with what is
    /// drawn faint left out as blanks, of one screen (`olo_rex_vt`'s
    /// `active_bottom_text_unfaint`). For whether an input field holds a person's words or
    /// only its program's own hint, told by how it is drawn
    /// (`olo_agent_screen::field_empty_drawn`).
    pub fn active_bottom_text_unfaint(&self, rows: u16) -> (String, String) {
        let Ok(t) = self.term.lock() else { return (String::new(), String::new()) };
        t.active_bottom_text_unfaint(rows)
    }

    /// [`Self::active_bottom_text_unfaint`], and whether that screen was drawn after what
    /// the daemon last typed (`write_message_and_submit`) had reached its program (its words,
    /// for a look before its Return; its Return, for one after): some write of the program's
    /// put on it since. A screen from before can't say what was done with what was typed:
    /// its field drawn empty there is the field as it was.
    pub fn screen_since_typed(&self, rows: u16) -> (String, String, bool) {
        let Ok(t) = self.term.lock() else { return (String::new(), String::new(), false) };
        let (plain, unfaint) = t.active_bottom_text_unfaint(rows);
        // (Read under the screen's lock, which the count is made under: the screen read and
        // its count are one.)
        let mark = self.typed_drawn.load(Ordering::Acquire);
        (plain, unfaint, mark != u64::MAX && self.drawn.load(Ordering::Acquire) > mark)
    }

    /// Live terminal input mode flags (kitty keyboard, mouse tracking, bracketed paste).
    pub fn input_modes(&self) -> (u8, bool, bool) {
        let Ok(t) = self.term.lock() else { return (0, false, false) };
        (t.kitty_keyboard_flags(), t.mouse_tracking(), t.bracketed_paste_mode())
    }

    /// Write a prompt/message using bracketed paste when the terminal has mode 2004 on,
    /// followed by Enter (`\r`) as a separate write so TUIs never swallow Enter as a paste newline.
    pub fn write_message_and_submit(&self, text: &str) -> io::Result<()> {
        self.type_and_submit(text, None)
    }

    /// [`Self::write_message_and_submit`], its screen looked at once just before its Return
    /// is queued: `look` is given it as [`Self::screen_since_typed`] reads it, drawn since its
    /// words were written or not, to judge before anything its Return makes can be drawn.
    pub fn write_message_and_submit_looking(&self, text: &str, look: ScreenLook<'_>) -> io::Result<()> {
        self.type_and_submit(text, Some(look))
    }

    fn type_and_submit(&self, text: &str, look: Option<ScreenLook<'_>>) -> io::Result<()> {
        let _one_at_a_time = self.typing.lock().unwrap_or_else(|e| e.into_inner());
        let (_, _, bracketed_paste) = self.input_modes();
        let clean = text.trim_end_matches(['\r', '\n']);
        let body_bytes = if bracketed_paste { format!("\x1b[200~{clean}\x1b[201~").into_bytes() } else { clean.as_bytes().to_vec() };
        // (Its marks are taken by the one writer, in order, as it writes: once its words
        // are written, for the look just before its Return; and again just before its Return
        // is written, for every look after. A mark stored after the Return was written
        // missed what the reader drew between that write and the storing: a harness that
        // answers a Return with one draw and rests was never drawn since, and a line it took
        // was said left as typed (the lead's review, 2026-12-08). Drawn after the Return,
        // nothing is counted before its mark.)
        self.typed_drawn.store(u64::MAX, Ordering::Release);
        self.write_input(body_bytes)?;
        let _ = self.input_tx.send(Input::TypedWritten);
        std::thread::sleep(Duration::from_millis(80));
        if let Some(look) = look {
            let (plain, unfaint, since) = self.screen_since_typed(u16::MAX);
            look(&plain, &unfaint, since);
        }
        let _ = self.input_tx.send(Input::TypedWritten);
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

    /// Ends the run, all of it: `SIGTERM` to its init (which ends everything below it:
    /// [`crate::init`]) and its process group, and after `grace` `SIGKILL` to every process
    /// still below the init, then to the init itself, last (while it lives, what is orphaned
    /// as the others are killed comes back to it, and is found).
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
            crate::tree::kill_descendants(self.pid as i32);
            self.pty.signal(libc::SIGKILL);
        }
    }

    /// Prepare a `HandoffEntry` for `SIGURG` hot-upgrade `exec`: reading stops here (what
    /// the program writes from now on waits in the kernel for the build that takes over),
    /// and the screen as it stands is saved in `dir` for that build to start from.
    pub fn prepare_handoff(&self, dir: &std::path::Path) -> HandoffEntry {
        // (A message being typed is typed to its Enter first; then nothing more is taken,
        // and what was taken is written before the terminal goes: a write the next build
        // doesn't know of would be asked again and written twice, one never written lost.)
        let typing = self.typing.lock().unwrap_or_else(|e| e.into_inner());
        *self.handing_over.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
        drop(typing);
        let (told, written) = mpsc::channel();
        if self.input_tx.send(Input::Written(told)).is_ok() {
            // (A program that reads nothing leaves the terminal's input full: not waited on.)
            let _ = written.recv_timeout(Duration::from_millis(500));
        }
        let (cols, rows) = self.term.lock().map(|t| t.size()).unwrap_or((120, 40));
        let screen = self.encode_snapshot().ok().and_then(|(snapshot, ..)| {
            use std::io::Write as _;
            use std::os::unix::fs::OpenOptionsExt as _;
            let file = dir.join(format!("handoff-{}.screen", self.pty_id));
            // (What an agent's terminal showed is the account's alone.)
            let mut out = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&file).ok()?;
            out.write_all(&snapshot).ok()?;
            Some(file)
        });
        let input_seen = self.input_seen.lock().unwrap_or_else(|e| e.into_inner()).clone();
        HandoffEntry {
            pty_id: self.pty_id.clone(),
            tree_id: self.tree_id.clone(),
            handle: self.handle.clone(),
            master_fd: self.pty.prepare_for_exec(),
            pid: self.pid,
            cols,
            rows,
            screen,
            input_seen,
            run: self.run,
            personal: self.personal,
            started_ns: self.pty.started_ns.unwrap_or(0),
        }
    }

    /// The hand-over didn't happen (the next build couldn't be run): reading goes on here,
    /// and the terminal is this daemon's alone again (not passed to what it starts next).
    pub fn resume_after_handoff(&self) {
        crate::pty::set_cloexec(self.pty.master.as_raw_fd(), true);
        *self.handing_over.0.lock().unwrap_or_else(|e| e.into_inner()) = false;
        self.handing_over.1.notify_all();
    }
}

fn broadcast(subs: &Mutex<Vec<mpsc::Sender<PtyEvent>>>, ev: PtyEvent) {
    if let Ok(mut list) = subs.lock() {
        list.retain(|tx| tx.send(ev.clone()).is_ok());
    }
}

/// A process another thread asks the forking thread to start, and where its answer goes;
/// none only wakes that thread.
type SpawnAsk = Option<(PtySpawnConfig, mpsc::Sender<Result<SpawnedPty, PtyError>>)>;

/// Registry of all live PTY sessions owned by `olo-armadad`, keyed by `(tree_id, handle)`.
pub struct PtyManager {
    sessions: Mutex<HashMap<(String, String), Arc<PtySession>>>,
    /// The one thread that forks, once a thread has said it is
    /// ([`PtyManager::fork_on_this_thread`]); until then each thread forks what it starts.
    forker: std::sync::OnceLock<std::thread::ThreadId>,
    /// What the other threads ask the forking thread to start.
    asks: mpsc::Sender<SpawnAsk>,
    asked: Mutex<mpsc::Receiver<SpawnAsk>>,
    /// How many terminals have joined (started here or adopted), and what wakes whoever
    /// sleeps until one does ([`PtyManager::wait_for_another`]): what watches the
    /// terminals has nothing to wake for while none lives.
    joined: (Mutex<u64>, Condvar),
}

impl Default for PtyManager {
    fn default() -> Self {
        let (asks, asked) = mpsc::channel();
        Self { sessions: Mutex::new(HashMap::new()), forker: std::sync::OnceLock::new(), asks, asked: Mutex::new(asked), joined: (Mutex::new(0), Condvar::new()) }
    }
}

impl PtyManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// From now on every process this manager starts is forked by the calling thread, which
    /// serves the other threads' asks in [`PtyManager::serve_spawns`]. For the daemon's main
    /// thread. A run's init ends it as its parent ends (`PR_SET_PDEATHSIG`), which goes by
    /// the *thread* that forked, not by its process: an agent forked by the thread serving
    /// one client was killed as that client went away (six of eight shells started with `oa
    /// start`, 2026-12-04, when bwrap's `--die-with-parent` did it), and one that outlived it
    /// only by luck. The main thread lasts as
    /// long as the daemon and is the one that re-executes for an update, so what it forked
    /// is still its own afterwards.
    pub fn fork_on_this_thread(&self) {
        let _ = self.forker.set(std::thread::current().id());
    }

    /// Forks what other threads ask to be started, on the calling thread, until it is woken
    /// ([`PtyManager::wake_forker`]); asleep in between.
    pub fn serve_spawns(&self) {
        let asked = self.asked.lock().unwrap_or_else(|e| e.into_inner());
        while let Ok(Some((cfg, answer))) = asked.recv() {
            let _ = answer.send(SpawnedPty::spawn(&cfg));
        }
    }

    /// [`PtyManager::serve_spawns`] for `within` at most: while the daemon waits to hand
    /// itself over, what it has in service may start an agent.
    pub fn serve_spawns_within(&self, within: std::time::Duration) {
        let by = std::time::Instant::now() + within;
        let asked = self.asked.lock().unwrap_or_else(|e| e.into_inner());
        while let Ok(Some((cfg, answer))) = asked.recv_timeout(by.saturating_duration_since(std::time::Instant::now())) {
            let _ = answer.send(SpawnedPty::spawn(&cfg));
        }
    }

    /// Has [`PtyManager::serve_spawns`] return, once it has forked what was asked before.
    pub fn wake_forker(&self) {
        let _ = self.asks.send(None);
    }

    /// Starts a run of `tree_id`/`handle`. Refused where one of it is running: the
    /// registry holds one run of each, and one put in over another left that one going,
    /// unknown to the daemon (2026-12-08).
    pub fn spawn(&self, tree_id: String, handle: String, cfg: &PtySpawnConfig, on_event: Option<mpsc::Sender<PtyEvent>>) -> Result<Arc<PtySession>, PtyError> {
        if let Some(running) = self.get(&tree_id, &handle).filter(|s| s.is_alive()) {
            return Err(PtyError::Running(running.pid));
        }
        let pty = match self.forker.get() {
            Some(forker) if *forker != std::thread::current().id() => {
                let gone = || PtyError::Io(io::Error::other("the daemon isn't starting processes now"));
                let (answer, answered) = mpsc::channel();
                self.asks.send(Some((cfg.clone(), answer))).map_err(|_| gone())?;
                answered.recv().map_err(|_| gone())??
            }
            _ => SpawnedPty::spawn(cfg)?,
        };
        let sess = PtySession::from_spawned(new_id(), cfg.run, cfg.personal, tree_id.clone(), handle.clone(), Arc::new(pty), cfg.cols, cfg.rows, None, on_event)?;
        let mut sessions = self.sessions.lock().unwrap();
        // (One started meanwhile: this one ended whole, its group with it, not kept.)
        if let Some(running) = sessions.get(&(tree_id.clone(), handle.clone())).filter(|s| s.is_alive()) {
            let pid = running.pid;
            drop(sessions);
            sess.pty.signal(libc::SIGKILL);
            return Err(PtyError::Running(pid));
        }
        sessions.insert((tree_id, handle), sess.clone());
        drop(sessions);
        self.wake_watchers();
        Ok(sess)
    }

    pub fn get(&self, tree_id: &str, handle: &str) -> Option<Arc<PtySession>> {
        self.sessions.lock().unwrap().get(&(tree_id.to_owned(), handle.to_owned())).cloned()
    }

    pub fn remove(&self, tree_id: &str, handle: &str) -> Option<Arc<PtySession>> {
        self.sessions.lock().unwrap().remove(&(tree_id.to_owned(), handle.to_owned()))
    }

    /// [`Self::remove`] of the terminal `pty_id` only: not one started since in its place.
    pub fn remove_this(&self, tree_id: &str, handle: &str, pty_id: &str) -> Option<Arc<PtySession>> {
        let mut sessions = self.sessions.lock().unwrap();
        let key = (tree_id.to_owned(), handle.to_owned());
        if sessions.get(&key).is_some_and(|s| s.pty_id == pty_id) { sessions.remove(&key) } else { None }
    }

    /// How many terminals have joined so far: read before looking at them, and given to
    /// [`PtyManager::wait_for_another`], so that one that joins meanwhile isn't slept through.
    pub fn joined(&self) -> u64 {
        *self.joined.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Sleeps until a terminal has joined that hadn't when `seen` was read
    /// ([`PtyManager::joined`]), or [`PtyManager::wake_watchers`] is called.
    pub fn wait_for_another(&self, seen: u64) {
        let mut joined = self.joined.0.lock().unwrap_or_else(|e| e.into_inner());
        while *joined == seen {
            joined = self.joined.1.wait(joined).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Wakes whoever sleeps in [`PtyManager::wait_for_another`]: a terminal joined, or
    /// they are to look again for a reason of the caller's (it is going away).
    pub fn wake_watchers(&self) {
        *self.joined.0.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        self.joined.1.notify_all();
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

    pub fn prepare_all_handoffs(&self, dir: &std::path::Path) -> Vec<HandoffEntry> {
        self.sessions.lock().unwrap().values().filter(|s| s.is_alive()).map(|s| s.prepare_handoff(dir)).collect()
    }

    /// The hand-over prepared didn't happen: every terminal reads on here, and the screens
    /// saved for the next build are removed.
    pub fn resume_after_handoff(&self, entries: &[HandoffEntry]) {
        for entry in entries {
            if let Some(file) = &entry.screen {
                let _ = std::fs::remove_file(file);
            }
            if let Some(sess) = self.get(&entry.tree_id, &entry.handle) {
                sess.resume_after_handoff();
            }
        }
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
        if count > 0 {
            self.wake_watchers();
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
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    #[test]
    fn pty_preserves_ordered_input_may_gain_privileges_and_encodes_snapshot() {
        let mgr = PtyManager::new();
        let cfg = PtySpawnConfig {
            argv: vec!["/bin/sh".into(), "-c".into(), "grep NoNewPrivs /proc/self/status; cat".into()],
            cwd: PathBuf::from("/var/tmp"),
            cols: 100,
            rows: 30,
            env: BTreeMap::new(),
            env_strip: Vec::new(),
            allow_token_pool: false,
            init: None,
            supervise: None,
            run: 0,
            personal: false,
        };
        let sess = mgr.spawn("t1".into(), "w1".into(), &cfg, None).expect("spawn pty");
        // Send 20 sequential chunks back-to-back to verify strict ordering.
        for i in 0..20 {
            sess.write_input(format!("L{i:02}\n").into_bytes()).unwrap();
        }
        std::thread::sleep(Duration::from_millis(250));
        let text = sess.plain_text(100);
        // (A run may gain privileges as the daemon may: no `PR_SET_NO_NEW_PRIVS` of its own,
        // which kept `sudo` from an agent the host's account lets have it.)
        let ours = std::fs::read_to_string("/proc/self/status").unwrap().lines().find(|l| l.starts_with("NoNewPrivs:")).map(|l| l.split_whitespace().last().unwrap_or_default().to_owned()).unwrap();
        assert!(text.lines().any(|l| l.trim_start().starts_with("NoNewPrivs:") && l.trim_end().ends_with(&ours)), "expected NoNewPrivs {ours}, as the daemon's, in the run, got:\n{text}");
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

    /// A terminal handed to the daemon's next build (an update in place) is there as it was:
    /// what was on its screen, what the program wrote while it was being handed over, and
    /// what it writes after, which reaches whoever listens. (Taken up with a blank screen and
    /// nobody listening, an agent's terminal in the app was empty and silent after an update,
    /// and the daemon read an agent waiting for an answer as doing nothing.)
    /// A program that asks its terminal where the cursor is, is told (it reads the answer
    /// as what is typed): what a shell does before it draws its prompt, and what a
    /// program does to learn what the terminal is. Nobody answered: brush drew its first
    /// prompt at the foot of the screen, having waited for an answer that never came.
    #[test]
    fn a_program_that_asks_its_terminal_where_the_cursor_is_is_told() {
        let mgr = PtyManager::new();
        let cfg = PtySpawnConfig {
            // (Two lines down and four along, then the question; the answer is read up to
            // its `R`, with the terminal's own echo of it off.)
            argv: vec!["/bin/sh".into(), "-c".into(), "stty -echo; printf 'a\\nb\\ncdef\\033[6n'; IFS= read -r -d R at; echo; echo \"told ${at#*[}\"; sleep 30".into()],
            cwd: PathBuf::from("/var/tmp"),
            cols: 100,
            rows: 30,
            env: BTreeMap::new(),
            env_strip: Vec::new(),
            allow_token_pool: false,
            init: None,
            supervise: None,
            run: 0,
            personal: false,
        };
        let sess = mgr.spawn("t1".into(), "asks".into(), &cfg, None).expect("spawn pty");
        let deadline = Instant::now() + Duration::from_secs(5);
        while !sess.plain_text(100).contains("told ") && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let text = sess.plain_text(100);
        assert!(text.contains("told 3;5"), "the program wasn't told where its cursor is (row 3, column 5):\n{text}");
        sess.terminate(Duration::from_millis(300));
    }

    #[test]
    fn a_terminal_handed_over_keeps_its_screen_and_what_was_written_meanwhile() {
        // (A name of its own: another agent's run of this test, in a PID namespace of its
        // own, can have the same pid.)
        let id = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64 ^ (u64::from(std::process::id()) << 32);
        let dir = PathBuf::from(format!("/var/tmp/olo-armada-pty-handoff-{:012x}", id & 0xffff_ffff_ffff));
        std::fs::create_dir_all(&dir).unwrap();
        // (Removed as the test ends, a failing one's too, but where OLO_KEEP_TEST_DIRS=1
        // keeps a failed one's.)
        struct Gone(PathBuf);
        impl Drop for Gone {
            fn drop(&mut self) {
                if std::thread::panicking() && std::env::var_os("OLO_KEEP_TEST_DIRS").is_some_and(|v| v == "1") {
                    eprintln!("kept {} (OLO_KEEP_TEST_DIRS=1)", self.0.display());
                    return;
                }
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _gone = Gone(dir.clone());
        let mgr = PtyManager::new();
        let cfg = PtySpawnConfig {
            argv: vec!["/bin/sh".into(), "-c".into(), "echo shown-before; read a; echo meanwhile-$a; read b; echo after-$b; sleep 30".into()],
            cwd: PathBuf::from("/var/tmp"),
            cols: 100,
            rows: 30,
            env: BTreeMap::new(),
            env_strip: Vec::new(),
            allow_token_pool: false,
            init: None,
            supervise: None,
            run: 0,
            personal: false,
        };
        let old = mgr.spawn("t1".into(), "w1".into(), &cfg, None).expect("spawn pty");
        let shows = |sess: &PtySession, text: &str| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !sess.plain_text(100).contains(text) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            sess.plain_text(100).contains(text)
        };
        assert!(shows(&old, "shown-before"));
        old.write_input_once("client", 7, Vec::new(), true, &[]).unwrap();

        let mut entries = mgr.prepare_all_handoffs(&dir);
        assert_eq!(entries.len(), 1);
        // (Asked of the build handing over, a write is refused: asked again of the next.)
        assert_eq!(old.write_input(b"x".to_vec()).map_err(|e| e.kind()), Err(io::ErrorKind::WouldBlock));
        // (Written by the program's own doing while it is handed over: nobody reads it yet.)
        unsafe { libc::write(entries[0].master_fd, b"1\n".as_ptr().cast(), 2) };
        std::thread::sleep(Duration::from_millis(300));
        assert!(!old.plain_text(100).contains("meanwhile-1"), "the build handing over went on reading");

        // The next build's side, in this process: the descriptor as it would be inherited.
        entries[0].master_fd = unsafe { libc::dup(entries[0].master_fd) };
        let (heard, hears) = mpsc::channel();
        let new = unsafe { PtySession::adopt(&entries[0], Some(heard)) }.expect("adopt");
        assert!(new.plain_text(100).contains("shown-before"), "its screen was not kept:\n{}", new.plain_text(100));
        assert!(shows(&new, "meanwhile-1"), "what was written during the hand-over was lost:\n{}", new.plain_text(100));
        // (A client's numbered write, taken before the hand-over and sent again after it
        // because its answer was lost, is not written a second time; its next one is.)
        new.write_input_once("client", 7, b"again\n".to_vec(), true, &[]).unwrap();
        new.write_input_once("client", 8, b"2\n".to_vec(), true, &[]).unwrap();
        assert!(shows(&new, "after-2"), "a write sent again was written twice:\n{}", new.plain_text(100));
        let mut told = Vec::new();
        while let Ok(PtyEvent::Output { bytes, .. }) = hears.try_recv() {
            told.extend(bytes);
        }
        assert!(String::from_utf8_lossy(&told).contains("after-2"), "nobody was told what it wrote after");

        new.terminate(Duration::from_millis(300));
    }

    /// A terminal takes none of the daemon's descriptors but its own: with no supervisor,
    /// whatever the daemon had at the supervisor's number, and everything after it, went in
    /// (while the daemon hands itself over, every terminal's and socket's is open across exec).
    #[test]
    fn a_terminal_takes_none_of_the_daemons_descriptors() {
        use std::os::fd::AsRawFd as _;
        let held = std::fs::File::open("/dev/null").unwrap();
        // SAFETY: a copy of a descriptor of ours at the first free number from 300, open
        // across exec as F_DUPFD makes it.
        let fd = unsafe { libc::fcntl(held.as_raw_fd(), libc::F_DUPFD, 300) };
        assert!(fd >= 300);
        let cfg = PtySpawnConfig {
            argv: vec!["/bin/sh".into(), "-c".into(), "for f in /proc/self/fd/*; do echo \"fd:${f##*/}\"; done; echo listed; sleep 30".into()],
            cwd: PathBuf::from("/var/tmp"),
            cols: 120,
            rows: 40,
            env: BTreeMap::new(),
            env_strip: Vec::new(),
            allow_token_pool: false,
            init: None,
            supervise: None,
            run: 0,
            personal: false,
        };
        let sess = PtyManager::new().spawn("t1".into(), "fds".into(), &cfg, None).expect("spawn pty");
        // SAFETY: the copy made above, ours to close (the terminal has started).
        unsafe { libc::close(fd) };
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut text = String::new();
        while Instant::now() < deadline && !text.contains("listed") {
            std::thread::sleep(Duration::from_millis(50));
            text = sess.plain_text(40);
        }
        sess.terminate(Duration::from_millis(300));
        assert!(text.contains("listed"), "the terminal didn't start:\n{text}");
        assert!(!text.lines().any(|l| l.trim() == format!("fd:{fd}")), "the terminal had the daemon's descriptor {fd}:\n{text}");
    }
}
