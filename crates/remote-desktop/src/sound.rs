//! This computer's sound, on the device (design 4.12). While a device is
//! in the person's session and “Play sound on the other device” is
//! ticked, the computer's speakers are silent: every program's sound goes
//! to an output of Remote Desktop's own that plays nowhere here, made the
//! default. Once the device's sound channel has started, what reaches
//! that output is recorded and sent on as PCM. A device that asked for
//! sound to stay at the computer leaves it there; one that asked for
//! none, or opened no sound channel, still silences the room. Unticking
//! the box puts sound back at once, the connection going on. The
//! speakers' volume and mute are never touched. The login screen sends
//! no sound: none of this starts until the device is in the session.
//!
//! Each connection has one thread that does all of this, woken when what
//! it follows changes: the box, where the device is, the sound channel,
//! the sound server's streams. RDP's handlers only tell it, and never
//! wait. Sound comes back on every way out: the connection's end, the
//! service's ([`settle`]), and a crash: `olo-remote-desktop
//! --restore-sound` ([`restore`]), which the session runs as it starts,
//! the unit after it stops, and the service as it starts. Whoever has
//! the sound holds a lock beside its marker until it is back, so a
//! restore anywhere else leaves a live connection's sound alone.

use std::{
    fs::{File, OpenOptions},
    io::Write as _,
    os::{
        fd::{AsFd as _, AsRawFd as _, FromRawFd as _, OwnedFd},
        unix::fs::OpenOptionsExt as _,
    },
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex, Weak,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use ironrdp_rdpsnd::{
    pdu::{AudioFormat, WaveFormat},
    server::{NegotiatedFormat, RdpsndError, RdpsndServerHandler, RdpsndServerMessage, RdpsndTransport},
};
use ironrdp_server::{ServerEvent, ServerEventSender, SoundServerFactory};
use olo_system::{
    audio,
    recording::{Capture, CaptureStart},
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Semaphore, mpsc};

use crate::session::{Session, SoundAt};

/// Remote Desktop's own output.
pub const OUTPUT: &str = "olo.remote-desktop";
/// Blocks of sound on their way to the device and not yet confirmed by
/// it, at most: those queued for the connection and those it has sent.
/// Past that, new sound is dropped rather than heard late.
const UNCONFIRMED: usize = 10;
/// Each block's length.
const BLOCK_MS: u32 = 20;

/// Where sound went before Remote Desktop took it, kept on disk until it
/// is put back (`~/.local/state/olo/remote-desktop/sound.json`).
#[derive(Serialize, Deserialize, Default, Clone)]
struct Marker {
    /// The default output it replaced ("": not known).
    default: String,
    /// Streams that played on another output than the default when they
    /// were moved, each to go back there.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    elsewhere: Vec<Elsewhere>,
}

/// A stream and the output it played on.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
struct Elsewhere {
    /// The sound server's number for the stream, and what the stream
    /// said it is: a number given to another stream since isn't taken
    /// for this one.
    stream: u32,
    app: String,
    pid: Option<u32>,
    /// The output's name.
    output: String,
}

fn marker() -> PathBuf {
    olo_protocol::remote_desktop::kept_dir().join("sound.json")
}

impl Marker {
    /// The marker on disk; None when there is none. One that can't be
    /// read still says sound was taken.
    fn load() -> Option<Marker> {
        let text = std::fs::read(marker()).ok()?;
        Some(serde_json::from_slice(&text).unwrap_or_default())
    }

    /// Written whole: a crash in the middle leaves the one before.
    fn save(&self) -> Result<(), String> {
        let path = marker();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let text = serde_json::to_vec(self).map_err(|e| e.to_string())?;
        let new = path.with_extension("json.new");
        let mut f = File::create(&new).map_err(|e| format!("{}: {e}", new.display()))?;
        f.write_all(&text).and_then(|()| f.sync_all()).map_err(|e| format!("{}: {e}", new.display()))?;
        std::fs::rename(&new, &path).map_err(|e| format!("{}: {e}", path.display()))
    }
}

/// Remote Desktop's hold on the computer's sound: an exclusive lock on
/// `sound.lock`, beside the marker, from before the marker is written
/// until the sound is back and the marker gone. A restore (as a service
/// starts, or `--restore-sound`) finds it taken while another process
/// has the sound, and leaves that alone. A connection waits a moment for
/// the one before it in the same process to give the sound back.
struct Owner {
    file: File,
    /// Taken by a connection: [`CONNECTION`] is set while it's held.
    connection: bool,
}

/// A connection of this process holds the sound, and what tells the next
/// one when it has given it back.
static CONNECTION: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

/// How long a connection waits for the one before it to give the sound
/// back.
const HAND_OVER: Duration = Duration::from_secs(15);

impl Owner {
    /// The hold, without waiting; None while another process has it.
    fn take() -> Result<Option<Owner>, String> {
        let path = olo_protocol::remote_desktop::kept_dir().join("sound.lock");
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).mode(0o600).open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        loop {
            // SAFETY: flock on a file of our own, open until the Owner goes.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                return Ok(Some(Owner { file, connection: false }));
            }
            let e = std::io::Error::last_os_error();
            match e.raw_os_error() {
                Some(libc::EINTR) => {}
                Some(libc::EWOULDBLOCK) => return Ok(None),
                _ => return Err(format!("{}: {e}", path.display())),
            }
        }
    }

    /// The hold, for a connection: once the connection before it in this
    /// process has let it go ([`HAND_OVER`] at most).
    fn for_connection() -> Result<Owner, String> {
        let (held, given_back) = &CONNECTION;
        let mut held = given_back.wait_timeout_while(held.lock().unwrap(), HAND_OVER, |h| *h).unwrap().0;
        if *held {
            return Err("the connection before still has the sound".into());
        }
        let mut owner = Owner::take()?.ok_or("another Remote Desktop has the sound")?;
        owner.connection = true;
        *held = true;
        Ok(owner)
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        // (Let go before the next connection hears it can take it.)
        // SAFETY: our own descriptor, still open.
        unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
        if self.connection {
            *CONNECTION.0.lock().unwrap() = false;
            CONNECTION.1.notify_all();
        }
    }
}

fn sound_server(e: impl std::fmt::Display) -> String {
    format!("the sound server: {e}")
}

/// Put sound back where the marker says, if Remote Desktop still has it
/// after a crash. Nothing to do when there's no marker, or while another
/// process (the unit, or the session's copy, with a device) has the sound
/// and will put it back itself.
pub fn restore() -> Result<(), String> {
    // (The usual case, at every start: nothing was left.)
    if !marker().exists() {
        return Ok(());
    }
    let Some(_owner) = Owner::take()? else { return Ok(()) };
    // (Read under the hold: the one who had it may have put it back.)
    let Some(was) = Marker::load() else { return Ok(()) };
    audio::Streams::open().and_then(|mut s| put_back(&mut s, &was, false)).map_err(sound_server)?;
    let path = marker();
    std::fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Sound put back as `was` says: the output it replaced made the default
/// again if Remote Desktop's still is (a choice the person made since
/// stays), each stream on Remote Desktop's output moved back to the
/// output it was on if that is still there, else to the default (which
/// it then follows), and Remote Desktop's output taken away. `live`: a
/// connection's own, whose output may have been taken away under it, so
/// that the default now is one the sound server fell back to (after a
/// crash, the person may have chosen it since).
fn put_back(streams: &mut audio::Streams, was: &Marker, live: bool) -> audio::Result<()> {
    let outputs = streams.outputs()?;
    let there = |name: &str| outputs.iter().any(|(_, n)| n == name);
    let mut default = default_of(streams)?;
    let fell_back = default == OUTPUT || default.is_empty() || (live && !there(OUTPUT));
    if fell_back && !was.default.is_empty() && was.default != OUTPUT && was.default != default && there(&was.default) {
        // (The streams go back all the same.)
        if let Err(e) = audio::make_default_output_for_now(&was.default) {
            eprintln!("olo-remote-desktop: {} isn't the default again: {}", was.default, sound_server(e));
        }
        default.clone_from(&was.default);
    }
    if let Some(ours) = outputs.iter().find(|(_, n)| n == OUTPUT).map(|(i, _)| *i) {
        let mut moved = Vec::new();
        for s in streams.list()?.iter().filter(|s| s.output == ours) {
            let back = was.elsewhere.iter().find(|e| e.stream == s.index && e.app == s.app && e.pid == s.pid).map(|e| e.output.as_str()).filter(|o| there(o));
            let to = back.unwrap_or(&default);
            // (No default to follow: the output's removal sends it where
            // the sound server sends it.)
            if !to.is_empty() && to != OUTPUT && streams.move_if_there(s.index, to)? {
                moved.push(s.index);
            }
        }
        // WirePlumber links a moved stream to its new output a moment
        // later. Remote Desktop's output taken away before then can leave
        // the stream linked to nothing, heard nowhere.
        let settled = streams.until(SETTLE_WITHIN, |s| Ok(s.list()?.iter().filter(|s| moved.contains(&s.index)).all(|s| s.output != ours && s.output != NOWHERE)));
        if let Err(e) = settled {
            eprintln!("olo-remote-desktop: the streams put back haven't all arrived: {}", sound_server(e));
        }
    }
    audio::remove_output(OUTPUT)
}

/// The output of a stream that's between two (the sound server's
/// invalid index).
const NOWHERE: u32 = u32::MAX;
/// How long the streams put back have to reach their outputs.
const SETTLE_WITHIN: Duration = Duration::from_secs(5);

/// The default output's name ("" while there is none: as the default
/// changes, PipeWire names it "@DEFAULT_SINK@" for a moment).
fn default_of(streams: &mut audio::Streams) -> audio::Result<String> {
    let name = streams.default_output()?;
    Ok(if name == "@DEFAULT_SINK@" { String::new() } else { name })
}

/// Sound threads still running, each putting sound back before it ends,
/// and what tells [`settle`] one has.
static RUNNING: (Mutex<usize>, Condvar) = (Mutex::new(0), Condvar::new());

/// One of [`RUNNING`], counted from before its thread starts.
struct Running;

impl Running {
    fn new() -> Running {
        *RUNNING.0.lock().unwrap() += 1;
        Running
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        *RUNNING.0.lock().unwrap() -= 1;
        RUNNING.1.notify_all();
    }
}

/// Wait, at most `within`, until every connection's sound thread has put
/// the sound back: for the service as it exits, once its connections'
/// handlers have gone (which tells their threads), so the process
/// doesn't end with the room still silent.
pub fn settle(within: Duration) {
    let deadline = Instant::now() + within;
    let mut running = RUNNING.0.lock().unwrap();
    while *running > 0 {
        let Some(left) = deadline.checked_duration_since(Instant::now()) else { return };
        running = RUNNING.1.wait_timeout(running, left).unwrap().0;
    }
}

pub struct Sound {
    pub session: Arc<Session>,
}

impl ServerEventSender for Sound {
    fn set_sender(&mut self, sender: mpsc::UnboundedSender<ServerEvent>) {
        *self.session.events.lock().unwrap() = Some(sender);
    }
}

impl SoundServerFactory for Sound {
    fn build_backend(&self) -> Box<dyn RdpsndServerHandler> {
        Box::new(Handler::new(&self.session))
    }

    fn transport(&self) -> RdpsndTransport {
        RdpsndTransport::Dynamic
    }
}

/// 16-bit stereo PCM at 48 and 44.1 kHz: what every client plays.
fn formats() -> Vec<AudioFormat> {
    [48000u32, 44100]
        .into_iter()
        .map(|rate| AudioFormat { format: WaveFormat::PCM, n_channels: 2, n_samples_per_sec: rate, n_avg_bytes_per_sec: rate * 4, n_block_align: 4, bits_per_sample: 16, data: None })
        .collect()
}

/// An eventfd: written to wake the sound thread, which waits on it
/// beside the sound server's events.
struct Poke(OwnedFd);

impl Poke {
    fn new() -> std::io::Result<Poke> {
        // SAFETY: eventfd makes a descriptor, owned from here on.
        let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: the descriptor eventfd has made, owned by nothing else.
        Ok(Poke(unsafe { OwnedFd::from_raw_fd(fd) }))
    }

    fn poke(&self) {
        let one = 1u64;
        // SAFETY: eight bytes to our own eventfd.
        unsafe { libc::write(self.0.as_raw_fd(), std::ptr::from_ref(&one).cast(), 8) };
    }

    /// Empty it, before looking at what changed.
    fn take(&self) {
        let mut n = 0u64;
        // SAFETY: eight bytes from our own non-blocking eventfd.
        unsafe { libc::read(self.0.as_raw_fd(), std::ptr::from_mut(&mut n).cast(), 8) };
    }

    /// Wait until it's written to.
    fn wait(&self) {
        let mut fd = libc::pollfd { fd: self.0.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd. (Interrupted: the caller looks again.)
        unsafe { libc::poll(&raw mut fd, 1, -1) };
    }
}

/// What a connection's handlers tell its sound thread, and what wakes it.
struct Control {
    told: Mutex<Told>,
    poke: Poke,
    /// Waves the device hasn't confirmed, as IronRDP counts them: those
    /// it has sent.
    unconfirmed: AtomicUsize,
}

#[derive(Default)]
struct Told {
    /// The device's sound channel started, at this rate; None before
    /// that and once it has stopped.
    rate: Option<u32>,
    /// The recording ended by itself, and why: the sound comes back.
    lost: Option<String>,
    /// The connection is over: the sound comes back and the thread ends.
    ended: bool,
}

impl Control {
    fn tell(&self, change: impl FnOnce(&mut Told)) {
        change(&mut self.told.lock().unwrap());
        self.poke.poke();
    }
}

/// The connection's handler: it tells the sound thread what the sound
/// channel does, and nothing more.
struct Handler {
    formats: Vec<AudioFormat>,
    /// The sound thread's (None: it couldn't start, and sound stays at the
    /// computer).
    control: Option<Arc<Control>>,
    /// What wakes the thread when the box or where the device is changes.
    follower: Option<tokio::task::JoinHandle<()>>,
}

impl Handler {
    fn new(session: &Arc<Session>) -> Handler {
        let mut handler = Handler { formats: formats(), control: None, follower: None };
        let control = match Poke::new() {
            Ok(poke) => Arc::new(Control { told: Mutex::default(), poke, unconfirmed: AtomicUsize::new(0) }),
            Err(e) => {
                eprintln!("olo-remote-desktop: sound stays here: {e}");
                return handler;
            }
        };
        let running = Running::new();
        let (for_thread, weak) = (Arc::clone(&control), Arc::downgrade(session));
        let started = std::thread::Builder::new().name("rd-sound".into()).spawn(move || {
            let _running = running;
            run(&for_thread, &weak);
        });
        if let Err(e) = started {
            eprintln!("olo-remote-desktop: sound stays here: {e}");
            return handler;
        }
        handler.follower = wake_on_changes(session, &control);
        handler.control = Some(control);
        handler
    }

    fn tell(&self, change: impl FnOnce(&mut Told)) {
        if let Some(c) = &self.control {
            c.tell(change);
        }
    }
}

/// What wakes the sound thread when the box is ticked or unticked, or
/// the device reaches the session. It holds no Session: it ends with it,
/// or with the handler.
fn wake_on_changes(session: &Session, control: &Arc<Control>) -> Option<tokio::task::JoinHandle<()>> {
    let runtime = tokio::runtime::Handle::try_current().ok()?;
    let (mut sound, mut place, mut at, control) = (session.sound.subscribe(), session.place.subscribe(), session.sound_at.subscribe(), Arc::clone(control));
    Some(runtime.spawn(async move {
        loop {
            tokio::select! {
                r = sound.changed() => if r.is_err() { return },
                r = place.changed() => if r.is_err() { return },
                r = at.changed() => if r.is_err() { return },
            }
            control.poke.poke();
        }
    }))
}

impl Drop for Handler {
    fn drop(&mut self) {
        if let Some(f) = self.follower.take() {
            f.abort();
        }
        self.tell(|t| t.ended = true);
    }
}

impl std::fmt::Debug for Handler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Remote Desktop's sound")
    }
}

impl RdpsndServerHandler for Handler {
    fn get_formats(&self) -> &[AudioFormat] {
        &self.formats
    }

    fn choose_format<'a>(&mut self, common: &'a [NegotiatedFormat]) -> Option<&'a NegotiatedFormat> {
        common.first()
    }

    fn start(&mut self, format: &NegotiatedFormat) -> Result<(), Box<dyn RdpsndError>> {
        let rate = format.format().n_samples_per_sec;
        self.tell(|t| t.rate = Some(rate));
        Ok(())
    }

    fn stop(&mut self) {
        self.tell(|t| t.rate = None);
    }

    fn unconfirmed_waves_changed(&mut self, unconfirmed: usize) {
        if let Some(c) = &self.control {
            c.unconfirmed.store(unconfirmed, SeqCst);
        }
    }
}

/// What a connection wants of the sound now.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Want {
    /// Left at the computer.
    Here,
    /// The speakers silent, and sent at this rate once the device's sound
    /// channel has started (None: sent nowhere).
    Silent(Option<u32>),
    /// The connection is over.
    Ended,
}

fn wanted(session: &Session, control: &Control) -> Want {
    let told = control.told.lock().unwrap();
    if told.ended || session.stopping() {
        return Want::Ended;
    }
    let at = *session.sound_at.borrow();
    if session.desktop().is_none() || !*session.sound.borrow() || at == SoundAt::Computer {
        return Want::Here;
    }
    Want::Silent(told.rate.filter(|_| at == SoundAt::Device))
}

/// Tell the service whether the speakers are silent now, for the panel.
fn publish(session: &Weak<Session>, silent: bool) {
    if let Some(s) = session.upgrade() {
        s.speakers_silent.send_if_modified(|now| std::mem::replace(now, silent) != silent);
    }
}

/// The connection's sound thread: the sound where the box and the device
/// want it, until the connection ends; then put back. It holds the
/// Session only while it looks at it.
fn run(control: &Arc<Control>, session: &Weak<Session>) {
    let mut held: Option<Held> = None;
    // Given up until it's no longer wanted: the sound server lost the
    // output or the recording, or couldn't make them.
    let mut failed = false;
    loop {
        control.poke.take();
        let lost = control.told.lock().unwrap().lost.take();
        let want = session.upgrade().map_or(Want::Ended, |s| wanted(&s, control));
        if want == Want::Ended {
            break;
        }
        if want == Want::Here {
            failed = false;
        }
        if let Some(why) = lost {
            eprintln!("olo-remote-desktop: sound comes back here: {why}");
            failed = true;
        }
        let silent = match want {
            Want::Silent(rate) if !failed => Some(rate),
            _ => None,
        };
        held = match (held, silent) {
            (Some(h), None) => {
                h.give_back();
                None
            }
            (None, Some(_)) => Held::take(control, session).unwrap_or_else(|e| {
                eprintln!("olo-remote-desktop: sound stays here: {e}");
                failed = true;
                None
            }),
            (h, _) => h,
        };
        if let (Some(h), Some(rate)) = (&mut held, silent)
            && let Err(e) = h.follow(rate, control, session)
        {
            eprintln!("olo-remote-desktop: sound comes back here: {e}");
            failed = true;
            if let Some(h) = held.take() {
                h.give_back();
            }
        }
        publish(session, held.is_some());
        // Until something changes.
        let changed = match &mut held {
            Some(h) => h.streams.wait_or(control.poke.0.as_fd()).map(|_| ()),
            None => {
                control.poke.wait();
                Ok(())
            }
        };
        if let Err(e) = changed {
            eprintln!("olo-remote-desktop: sound comes back here: {}", sound_server(e));
            failed = true;
            if let Some(h) = held.take() {
                h.give_back();
            }
        }
    }
    if let Some(h) = held {
        h.give_back();
    }
    publish(session, false);
}

/// The sound, taken: the speakers silent until it's given back.
struct Held {
    streams: audio::Streams,
    /// What's on disk.
    marker: Marker,
    /// Remote Desktop's output, by the sound server's number.
    ours: u32,
    sending: Option<Sending>,
    /// Kept last: the hold goes once the sound is back.
    _owner: Owner,
}

impl Held {
    /// Take the sound: the marker first (so a crash from here on still
    /// puts it back), then Remote Desktop's output made and made the
    /// default. None if it's no longer wanted once the connection before
    /// has given it back.
    fn take(control: &Control, session: &Weak<Session>) -> Result<Option<Held>, String> {
        let owner = Owner::for_connection()?;
        if !matches!(session.upgrade().map(|s| wanted(&s, control)), Some(Want::Silent(_))) {
            return Ok(None);
        }
        let mut streams = audio::Streams::open().map_err(sound_server)?;
        let now = default_of(&mut streams).map_err(sound_server)?;
        // (Remote Desktop's output already the default: a restore that
        // failed left it, and the marker it left knows where sound was.)
        let marker = match Marker::load() {
            Some(m) if now == OUTPUT => m,
            _ => Marker { default: if now == OUTPUT { String::new() } else { now }, elsewhere: Vec::new() },
        };
        marker.save()?;
        let made = (|| {
            audio::remove_output(OUTPUT).map_err(sound_server)?;
            audio::add_output(OUTPUT, olo_kit_base::words::tr("Remote Desktop")).map_err(sound_server)?;
            // (Silent either way: every stream is moved to it.)
            if let Err(e) = audio::make_default_output_for_now(OUTPUT) {
                eprintln!("olo-remote-desktop: Remote Desktop's output isn't the default: {}", sound_server(e));
            }
            streams.output(OUTPUT).map_err(sound_server)?.ok_or_else(|| "Remote Desktop's output didn't come".to_owned())
        })();
        match made {
            Ok(ours) => Ok(Some(Held { streams, marker, ours, sending: None, _owner: owner })),
            Err(e) => {
                if audio::Streams::open().and_then(|mut s| put_back(&mut s, &marker, true)).is_ok() {
                    let _ = std::fs::remove_file(self::marker());
                }
                Err(e)
            }
        }
    }

    /// Every stream on Remote Desktop's output, and sent at `rate` if the
    /// device takes sound: the recording started or stopped, and paused
    /// while nothing plays.
    fn follow(&mut self, rate: Option<u32>, control: &Arc<Control>, session: &Weak<Session>) -> Result<(), String> {
        let playing = self.take_all()?;
        if self.sending.as_ref().map(|s| s.rate) != rate {
            if let Some(s) = self.sending.take() {
                s.stop();
            }
            if let Some(rate) = rate {
                let events = session.upgrade().and_then(|s| s.events.lock().unwrap().clone()).ok_or("the connection has gone")?;
                self.sending = Some(Sending::start(rate, control, events)?);
            }
        }
        if let Some(s) = &mut self.sending
            && s.paused == playing
        {
            s.capture.pause(!playing)?;
            s.paused = !playing;
        }
        Ok(())
    }

    /// Every stream moved to Remote Desktop's output, and whether any
    /// plays. A stream on another output than the default is kept in the
    /// marker first, to go back there; one that ends before it's moved is
    /// passed over.
    fn take_all(&mut self) -> Result<bool, String> {
        let streams = self.streams.list().map_err(sound_server)?;
        let outputs = self.streams.outputs().map_err(sound_server)?;
        // (Taken away by someone else: the room would play again.)
        if !outputs.iter().any(|(i, n)| *i == self.ours && n == OUTPUT) {
            return Err("Remote Desktop's output went".into());
        }
        // (A stream between two outputs is left until it lands: where it
        // lands is where it played, to go back to.)
        let away: Vec<&audio::Stream> = streams.iter().filter(|s| s.output != self.ours && s.output != NOWHERE).collect();
        let mut elsewhere = self.marker.elsewhere.clone();
        elsewhere.retain(|e| streams.iter().any(|s| s.index == e.stream && s.app == e.app && s.pid == e.pid));
        // (Where it was first seen counts: the session manager may send a
        // stream somewhere else for a moment while it's moved.)
        for s in &away {
            let Some((_, output)) = outputs.iter().find(|(i, _)| *i == s.output) else { continue };
            if *output != self.marker.default && !elsewhere.iter().any(|e| e.stream == s.index) {
                elsewhere.push(Elsewhere { stream: s.index, app: s.app.clone(), pid: s.pid, output: output.clone() });
            }
        }
        if elsewhere != self.marker.elsewhere {
            self.marker.elsewhere = elsewhere;
            self.marker.save()?;
        }
        for s in &away {
            self.streams.move_if_there(s.index, OUTPUT).map_err(sound_server)?;
        }
        Ok(streams.iter().any(|s| s.playing))
    }

    /// The sound put back where it was, and the hold let go.
    fn give_back(mut self) {
        if let Some(s) = self.sending.take() {
            s.stop();
        }
        // (A connection of its own: this one's may be what failed.)
        match audio::Streams::open().and_then(|mut s| put_back(&mut s, &self.marker, true)) {
            Ok(()) => {
                if let Err(e) = std::fs::remove_file(marker())
                    && e.kind() != std::io::ErrorKind::NotFound
                {
                    eprintln!("olo-remote-desktop: {}: {e}", marker().display());
                }
            }
            // (The marker stays, for `--restore-sound`.)
            Err(e) => eprintln!("olo-remote-desktop: sound couldn't be put back: {}", sound_server(e)),
        }
    }
}

/// Remote Desktop's output recorded and sent to the device, until stopped.
struct Sending {
    rate: u32,
    capture: Capture,
    /// Its waves still wanted: false once it stops, so those the
    /// connection hasn't sent yet are dropped.
    on: Arc<AtomicBool>,
    paused: bool,
}

impl Sending {
    fn start(rate: u32, control: &Arc<Control>, events: mpsc::UnboundedSender<ServerEvent>) -> Result<Sending, String> {
        let on = Arc::new(AtomicBool::new(true));
        // A place for each wave queued for the connection and not yet
        // sent, given back as it's sent or dropped.
        let queue = Arc::new(Semaphore::new(UNCONFIRMED));
        let (waves_on, lost_on, counted, told) = (Arc::clone(&on), Arc::clone(&on), Arc::clone(control), Arc::clone(control));
        let mut frames: u64 = 0;
        let got = move |samples: &[f32]| {
            let ts = (frames * 1000 / u64::from(rate)) as u32;
            frames += samples.len() as u64 / 2;
            // (Those queued and those sent count alike, from the moment
            // they are queued.)
            let queued = UNCONFIRMED - queue.available_permits();
            if queued + counted.unconfirmed.load(SeqCst) >= UNCONFIRMED {
                return;
            }
            let Ok(permit) = Arc::clone(&queue).try_acquire_owned() else { return };
            let mut data = Vec::with_capacity(samples.len() * 2);
            for s in samples {
                data.extend_from_slice(&((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
            }
            let on = Arc::clone(&waves_on);
            let _ = events.send(ServerEvent::RdpsndWithValidity { message: RdpsndServerMessage::Wave(data, ts), permit: Some(permit), is_current: Box::new(move || on.load(SeqCst)) });
        };
        // (Its reason speaks of a microphone: not the one given here.)
        let lost = move |_why: String| {
            if lost_on.load(SeqCst) {
                told.tell(|t| {
                    t.lost.get_or_insert_with(|| "the recording of Remote Desktop's output ended".into());
                });
            }
        };
        let monitor = format!("{OUTPUT}.monitor");
        let capture = Capture::start_fixed_for("Olo Remote Desktop", &CaptureStart::default(), &monitor, 2, rate, BLOCK_MS, "Remote Desktop", got, lost)?;
        Ok(Sending { rate, capture, on, paused: false })
    }

    fn stop(self) {
        self.on.store(false, SeqCst);
        drop(self.capture);
    }
}

/// In a private sound server only (`tools/dev/pw-sandbox DIR start`, then
/// `eval "$(tools/dev/pw-sandbox DIR env)"; cargo test -p
/// olo-remote-desktop sound -- --ignored --test-threads=1`).
#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::Place;
    use olo_protocol::remote_desktop::Device;
    use olo_system::recording::Player;

    const HANG_GUARD: Duration = Duration::from_secs(75);

    /// One test at a time: they share the sound server.
    static ONE: Mutex<()> = Mutex::new(());

    /// Nothing here touches the person's own sound, or their state.
    fn sandboxed() {
        let private = |var: &str| std::env::var(var).is_ok_and(|s| s.starts_with("/var/tmp/"));
        assert!(private("PULSE_RUNTIME_PATH") && private("XDG_RUNTIME_DIR") && private("XDG_STATE_HOME") && std::env::var_os("PULSE_SERVER").is_none(), "only in a pw-sandbox");
    }

    /// Wait until the sound server shows `ok` (WirePlumber makes a new
    /// default the default a moment after it's asked).
    fn until(what: &str, ok: impl Fn(&mut audio::Streams) -> bool + Send + 'static) {
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut streams = audio::Streams::open().unwrap();
            while !ok(&mut streams) {
                streams.wait().unwrap();
            }
            let _ = done.send(());
        });
        finished.recv_timeout(HANG_GUARD).unwrap_or_else(|e| panic!("waiting for {what}: {e}"));
    }

    fn device() -> Device {
        Device { name: "test".into(), network: "Ethernet".into() }
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
    }

    /// The output `index` plays on, by name (None for a moment while
    /// it's moved, or its output taken away).
    fn on(streams: &mut audio::Streams, index: u32) -> Option<String> {
        let output = streams.list().unwrap().into_iter().find(|s| s.index == index)?.output;
        streams.outputs().unwrap().into_iter().find(|(i, _)| *i == output).map(|(_, name)| name)
    }

    /// Design 4.12 and invariant 16: with the box ticked, a device that
    /// asked for no sound still silences the room, a stream playing on
    /// Remote Desktop's output. A restore elsewhere meanwhile (another
    /// copy's start, `--restore-sound`) leaves it alone. Unticked during
    /// the connection, the sound comes back at once: the speakers the
    /// default again, Remote Desktop's output gone.
    #[test]
    #[ignore = "live: a private sound server (tools/dev/pw-sandbox)"]
    fn the_box_silences_the_room_until_it_is_unticked() {
        sandboxed();
        let _one = ONE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut streams = audio::Streams::open().unwrap();
        let speakers = streams.default_output().unwrap();
        let before: Vec<u32> = streams.list().unwrap().iter().map(|s| s.index).collect();
        // (Longer than the test: the stream stays.)
        let tone: Arc<[f32]> = vec![0.1; 48_000 * 60].into();
        let _playing = Player::start_to(None, vec![tone], 0, 0).unwrap();
        let playing = streams.list().unwrap().into_iter().find(|s| !before.contains(&s.index)).unwrap().index;

        runtime().block_on(async {
            let session = Session::new(device(), true, false).unwrap();
            session.sound_at.send_replace(SoundAt::Nowhere);
            let handler = Handler::new(&session);
            let mut silent = session.speakers_silent.subscribe();
            session.place.send_replace(Place::Desktop(None));
            tokio::time::timeout(HANG_GUARD, silent.wait_for(|s| *s)).await.expect("hit the hang guard waiting for the room to go silent").unwrap();
            until("the stream on Remote Desktop's output, the default", move |s| s.default_output().unwrap() == OUTPUT && on(s, playing).as_deref() == Some(OUTPUT));

            restore().unwrap();
            assert!(marker().exists(), "a restore took a live connection's sound");
            assert_eq!(audio::Streams::open().unwrap().default_output().unwrap(), OUTPUT);

            session.follow(false, false);
            tokio::time::timeout(HANG_GUARD, silent.wait_for(|s| !*s)).await.expect("hit the hang guard waiting for the sound to come back").unwrap();
            let back = speakers.clone();
            until("the speakers the default again", move |s| s.default_output().unwrap() == back && s.output(OUTPUT).unwrap().is_none());
            assert!(!marker().exists());
            drop(handler);
        });
    }

    /// A device whose sound channel has started gets what plays. If
    /// Remote Desktop's output is taken away under it, the sending ends
    /// and the sound comes back to the speakers.
    #[test]
    #[ignore = "live: a private sound server (tools/dev/pw-sandbox)"]
    fn the_device_hears_what_plays_until_the_output_goes() {
        sandboxed();
        let _one = ONE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let speakers = audio::Streams::open().unwrap().default_output().unwrap();
        runtime().block_on(async {
            let session = Session::new(device(), true, false).unwrap();
            let (tx, mut events) = mpsc::unbounded_channel();
            *session.events.lock().unwrap() = Some(tx);
            let handler = Handler::new(&session);
            let mut silent = session.speakers_silent.subscribe();
            session.place.send_replace(Place::Desktop(None));
            // (What the channel's start tells it.)
            handler.tell(|t| t.rate = Some(48000));
            tokio::time::timeout(HANG_GUARD, silent.wait_for(|s| *s)).await.expect("hit the hang guard waiting for the room to go silent").unwrap();
            until("Remote Desktop's output the default", |s| s.default_output().unwrap() == OUTPUT);
            let tone: Arc<[f32]> = (0..48_000 * 60).map(|i| 0.3 * (i as f32 / 20.0).sin()).collect();
            let music = Player::start_to(None, vec![tone], 0, 0).unwrap();
            let heard = tokio::time::timeout(HANG_GUARD, async {
                loop {
                    match events.recv().await {
                        Some(ServerEvent::RdpsndWithValidity { message: RdpsndServerMessage::Wave(data, _), is_current, .. }) if is_current() && data.iter().any(|b| *b != 0) => return,
                        Some(_) => {}
                        None => panic!("the events ended"),
                    }
                }
            });
            heard.await.expect("hit the hang guard waiting for sound to reach the device");
            // (Gone before its output: WirePlumber would send the next
            // stream of this program where it sent this one.)
            drop(music);

            audio::remove_output(OUTPUT).unwrap();
            tokio::time::timeout(HANG_GUARD, silent.wait_for(|s| !*s)).await.expect("hit the hang guard waiting for the sound to come back").unwrap();
            let back = speakers.clone();
            until("the speakers the default again", move |s| s.default_output().unwrap() == back);
            assert!(!marker().exists());
            drop(handler);
        });
    }
}
