//! What's shown on its way to a Cast receiver: two streams (the picture,
//! the sound) over one UDP port, sent by a thread of their own. Each
//! frame is kept until the receiver says it has it, and the packets it
//! says it misses are sent again; packets go out a few at a time, so a
//! large picture doesn't overrun the network's queues.
//!
//! The rules are Google's own sender's (Open Screen's `sender_impl.cc`
//! and `sender_packet_router.cc`), which receivers are made to work
//! with.

use std::{
    collections::{BTreeSet, VecDeque},
    net::{SocketAddr, UdpSocket},
    os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd},
    sync::{Arc, Mutex},
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use super::{
    rtcp::{self, Said, WHOLE},
    rtp::{Frame, HEADER, Keys},
};
use crate::mirror::clock::{EPOCH, compact};

/// Packets sent at a time, and how long till the next ones: 24 Mbit/s.
const BURST: usize = 20;
const EVERY: Duration = Duration::from_millis(10);
/// How often each stream's clock is told.
const REPORTS: Duration = Duration::from_millis(500);
/// Nothing from the receiver for this long: it's gone.
const GONE: Duration = Duration::from_secs(15);
/// Frames kept at most (their numbers go in eight bits: more could be
/// taken for one another).
const MOST: usize = 120;
/// What a frame is counted as lasting, at most, where waiting ones are
/// added up (a still screen's last picture may be a second old).
const STEP: Duration = Duration::from_millis(50);
/// Pictures may always wait to be acknowledged for this long: two at 30
/// a second, and some.
const FLOOR: Duration = Duration::from_millis(82);

/// Which stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Which {
    Sound,
    Picture,
}

/// A stream as it was offered.
#[derive(Clone)]
pub(crate) struct Offered {
    pub source: u32,
    pub kind: u8,
    /// Its clock's ticks a second.
    pub rate: u32,
    pub keys: Keys,
}

/// A frame on its way: when each of its packets was last sent.
struct Out {
    frame: Frame,
    at: Instant,
    sent: Vec<Option<Instant>>,
}

struct Lane {
    offered: Offered,
    /// The next frame's number, and the next packet's.
    next: u32,
    number: u16,
    /// Frames the receiver hasn't said it has everything up to, oldest
    /// first.
    out: VecDeque<Out>,
    /// Packets to send, oldest first.
    due: BTreeSet<(u32, u16)>,
    /// The receiver has everything up to this one.
    through: i64,
    /// It has shown that it knows of the newest frame.
    known: bool,
    packets: u32,
    bytes: u32,
    /// A moment, and what it is on the stream's clock.
    clock: Option<(Instant, u32)>,
    reported: Option<Instant>,
    /// When anything of it was last sent.
    last: Instant,
    /// The next frame must need none before it: the receiver lost its
    /// picture, or one here was never sent. (Those that need one aren't
    /// sent meanwhile, where that was here.)
    lost: bool,
    skipped: bool,
}

impl Lane {
    fn new(offered: Offered) -> Lane {
        let number = {
            let mut n = [0u8; 2];
            let _ = getrandom::fill(&mut n);
            u16::from_be_bytes(n)
        };
        Lane {
            offered,
            next: 0,
            number,
            out: VecDeque::new(),
            due: BTreeSet::new(),
            through: -1,
            known: true,
            packets: 0,
            bytes: 0,
            clock: None,
            reported: None,
            last: Instant::now(),
            lost: false,
            skipped: false,
        }
    }

    /// How much of the stream waits for the receiver to have it, if one
    /// of `at` is added.
    fn waiting(&self, at: Instant) -> Duration {
        let next = self.out.iter().skip(1).map(|o| o.at).chain([at]);
        self.out.iter().zip(next).map(|(o, next)| next.saturating_duration_since(o.at).min(STEP)).sum()
    }

    /// What a receiver said of this stream, as of `now`. True if it's
    /// news to whoever makes the frames (room again, a key frame wanted).
    fn heard(&mut self, said: Said, rtt: Duration, now: Instant) -> bool {
        match said {
            Said::Heard { .. } => false,
            // (Said again and again until it has one, which may be on its
            // way.)
            Said::LostPicture => !self.out.iter().any(|o| o.frame.key) && !std::mem::replace(&mut self.lost, true),
            Said::Has { through, missing, has } => {
                // Its number whole: the newest one sent that ends so, or
                // one before it.
                let newest = i64::from(self.next) - 1;
                let through = newest - ((newest - i64::from(through)) & 0xff);
                // (An older one, come late; before the first of all.)
                if through < self.through {
                    return false;
                }
                let more = through > self.through;
                self.through = through;
                while self.out.front().is_some_and(|o| i64::from(o.frame.id) <= through) {
                    self.out.pop_front();
                }
                self.due.retain(|(id, _)| i64::from(*id) > through);
                self.known |= newest <= through;
                for id in has.iter().map(|n| through + i64::from(*n)) {
                    self.due.retain(|(i, _)| i64::from(*i) != id);
                    self.known |= id == newest;
                }
                for (id, n) in missing {
                    let id = through + 1 + ((i64::from(id) - through - 1) & 0xff);
                    self.known |= id == newest;
                    let Some(o) = self.out.iter().find(|o| i64::from(o.frame.id) == id) else { continue };
                    let packets = if n == WHOLE { 0..o.frame.packets() } else { n..n.saturating_add(1).min(o.frame.packets()) };
                    // (One sent within a round trip is on its way: it said
                    // so before it could have it.)
                    self.due.extend(packets.filter(|n| o.sent[usize::from(*n)].is_none_or(|t| now.saturating_duration_since(t) >= rtt)).map(|n| (o.frame.id, n)));
                }
                more
            }
        }
    }

    /// When the newest frame's last packet is sent again, for a receiver
    /// that may not know of it (all of it lost, it can't say so).
    fn nudge(&self, delay: Duration, rtt: Duration) -> Option<Instant> {
        (!self.known && self.due.is_empty() && !self.out.is_empty()).then(|| self.last + (delay / 20).max(rtt * 2))
    }

    /// The next packet due, written into `out`; false if there is none.
    fn packet(&mut self, now: Instant, out: &mut Vec<u8>) -> bool {
        while let Some((id, n)) = self.due.pop_first() {
            let Some(o) = self.out.iter_mut().find(|o| o.frame.id == id) else { continue };
            o.frame.packet(n, self.number, self.offered.source, self.offered.kind, out);
            o.sent[usize::from(n)] = Some(now);
            self.number = self.number.wrapping_add(1);
            self.packets = self.packets.wrapping_add(1);
            self.bytes = self.bytes.wrapping_add((out.len() - HEADER) as u32);
            self.last = now;
            return true;
        }
        false
    }
}

struct State {
    sound: Option<Lane>,
    picture: Lane,
    delay: Duration,
    /// How long a packet takes there and back.
    rtt: Duration,
    /// When the receiver was last heard.
    heard: Instant,
    stop: bool,
}

impl State {
    fn lane(&mut self, which: Which) -> Option<&mut Lane> {
        match which {
            Which::Sound => self.sound.as_mut(),
            Which::Picture => Some(&mut self.picture),
        }
    }

    /// Sound first: it's small, and its gaps are heard.
    fn lanes(&mut self) -> impl Iterator<Item = &mut Lane> {
        self.sound.iter_mut().chain([&mut self.picture])
    }

    fn room(&self, which: Which, at: Instant) -> bool {
        let (lane, most) = match (which, &self.sound) {
            (Which::Sound, Some(sound)) => (sound, self.delay.max(FLOOR)),
            (Which::Sound, None) => return false,
            // (Two round trips: a packet lost, asked for and sent again;
            // never so many that they'd come too late to be shown.)
            (Which::Picture, _) => (&self.picture, (self.rtt * 2).clamp(FLOOR, (self.delay * 2 / 3).max(FLOOR))),
        };
        lane.out.len() < MOST && lane.waiting(at) <= most
    }
}

struct Shared {
    state: Mutex<State>,
    wake: OwnedFd,
    /// This computer's clock at a moment: where the reports' time (the
    /// day's) is counted from.
    began: (Instant, Duration),
    /// Told when there's room again or a key frame is wanted, and, with
    /// why, when it's over (never with the state held).
    news: News,
}

pub(crate) type News = Box<dyn Fn(Option<&str>) + Send + Sync>;

pub(crate) struct Stream {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Stream {
    /// To the receiver's port `to`: a picture, and sound if there is
    /// any, each shown `delay` after it was captured.
    pub fn open(to: SocketAddr, picture: Offered, sound: Option<Offered>, delay: Duration, news: News) -> std::io::Result<Stream> {
        let any: SocketAddr = if to.is_ipv4() { ([0, 0, 0, 0], 0).into() } else { ([0u16; 8], 0).into() };
        let socket = UdpSocket::bind(any)?;
        // (Only its packets come in then.)
        socket.connect(to)?;
        socket.set_nonblocking(true)?;
        // SAFETY: a new eventfd, ours from here on.
        let wake = unsafe {
            match libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) {
                -1 => return Err(std::io::Error::last_os_error()),
                fd => OwnedFd::from_raw_fd(fd),
            }
        };
        let state = State { sound: sound.map(Lane::new), picture: Lane::new(picture), delay, rtt: Duration::ZERO, heard: Instant::now(), stop: false };
        let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let shared = Arc::new(Shared { state: Mutex::new(state), wake, began: (Instant::now(), since), news });
        let thread = {
            let shared = shared.clone();
            std::thread::Builder::new().name("cast-send".into()).spawn(move || run(&shared, &socket))?
        };
        Ok(Stream { shared, thread: Some(thread) })
    }

    /// Whether another frame, captured at `at`, would be there in time:
    /// false while the receiver is behind with those before it.
    pub fn room(&self, which: Which, at: Instant) -> bool {
        self.shared.state.lock().unwrap().room(which, at)
    }

    /// Whether the next picture has to be one that needs none before it.
    pub fn wants_key(&self) -> bool {
        let state = self.shared.state.lock().unwrap();
        state.picture.lost || state.picture.skipped
    }

    /// The next frame of a stream, of the moment `at`, `time` on its
    /// clock. False: it isn't sent, being too large, or one too many
    /// waiting, or decoded from one that wasn't sent for that.
    pub fn send(&self, which: Which, key: bool, at: Instant, time: u32, data: Vec<u8>) -> bool {
        {
            let mut state = self.shared.state.lock().unwrap();
            let Some(lane) = state.lane(which) else { return false };
            lane.skipped &= !key;
            if lane.skipped {
                return false;
            }
            let frame = if lane.out.len() < MOST { Frame::new(lane.next, key, time, data, &lane.offered.keys) } else { None };
            let Some(frame) = frame else {
                // (Sound's frames need none before them.)
                lane.skipped = which == Which::Picture;
                return false;
            };
            lane.due.extend((0..frame.packets()).map(|n| (frame.id, n)));
            lane.out.push_back(Out { at, sent: vec![None; usize::from(frame.packets())], frame });
            lane.next += 1;
            lane.clock = Some((at, time));
            (lane.known, lane.lost) = (false, lane.lost && !key);
        }
        self.shared.poke();
        true
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.shared.state.lock().unwrap().stop = true;
        self.shared.poke();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Shared {
    fn poke(&self) {
        // SAFETY: eight bytes to our own eventfd (full: it's awake anyway).
        unsafe { libc::write(self.wake.as_raw_fd(), 1u64.to_ne_bytes().as_ptr().cast(), 8) };
    }

    /// The day's time at `t`, as NTP writes it.
    fn ntp(&self, t: Instant) -> u64 {
        compact(self.began.1 + t.saturating_duration_since(self.began.0)) + (EPOCH << 32)
    }
}

/// The sending thread's work, until stopped or the receiver is gone.
fn run(shared: &Shared, socket: &UdpSocket) {
    let mut burst = Instant::now();
    let mut packet = Vec::new();
    let mut buf = [0u8; 2048];
    loop {
        // What came, all of it.
        let mut news = false;
        loop {
            match socket.recv(&mut buf) {
                Ok(n) if rtcp::is(&buf[..n]) => {
                    let now = Instant::now();
                    let mut state = shared.state.lock().unwrap();
                    state.heard = now;
                    for (about, said) in rtcp::read(&buf[..n]) {
                        if let Said::Heard { report, ago } = said {
                            // (In 65 536ths of a second, all three.)
                            let there_and_back = ((shared.ntp(now) >> 16) as u32).wrapping_sub(ago).wrapping_sub(report);
                            let rtt = Duration::from_secs_f64(f64::from(there_and_back) / 65_536.0);
                            // (Its clocks off by a tick: no time at all.)
                            if rtt < Duration::from_secs(5) {
                                state.rtt = if state.rtt.is_zero() { rtt } else { (state.rtt * 7 + rtt) / 8 };
                            }
                            continue;
                        }
                        let rtt = state.rtt;
                        if let Some(lane) = state.lanes().find(|l| l.offered.source == about) {
                            news |= lane.heard(said, rtt, now);
                        }
                    }
                }
                Ok(_) => {}
                // (Refused: no one at that port, for now. Its silence is
                // what says it's gone.)
                Err(e) if matches!(e.kind(), std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::Interrupted) => {}
                Err(_) => break,
            }
        }
        let now = Instant::now();
        let next = {
            let mut state = shared.state.lock().unwrap();
            if state.stop {
                return;
            }
            if now.duration_since(state.heard) > GONE {
                drop(state);
                return (shared.news)(Some("the receiver stopped answering"));
            }
            let mut next = state.heard + GONE + Duration::from_millis(1);
            let (delay, rtt) = (state.delay, state.rtt);
            for lane in state.lanes() {
                // Its clock, before its first packet and then now and again.
                if let Some((at, time)) = lane.clock {
                    if lane.reported.is_none_or(|r| now.duration_since(r) >= REPORTS) {
                        let ticks = |d: Duration| (d.as_nanos() * u128::from(lane.offered.rate) / 1_000_000_000) as u32;
                        let time = if now >= at { time.wrapping_add(ticks(now - at)) } else { time.wrapping_sub(ticks(at - now)) };
                        let _ = socket.send(&rtcp::report(lane.offered.source, shared.ntp(now), time, lane.packets, lane.bytes));
                        lane.reported = Some(now);
                    }
                    next = next.min(lane.reported.unwrap_or(now) + REPORTS);
                }
                if let Some(when) = lane.nudge(delay, rtt) {
                    if when <= now {
                        lane.due.extend(lane.out.back().map(|o| (o.frame.id, o.frame.packets() - 1)));
                    } else {
                        next = next.min(when);
                    }
                }
            }
            if now >= burst {
                let mut left = BURST;
                'sending: for lane in state.lanes() {
                    while left > 0 && lane.packet(now, &mut packet) {
                        left -= 1;
                        // (The network's queue full: what's lost is asked
                        // for again.)
                        if socket.send(&packet).is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock) {
                            left = 0;
                            break 'sending;
                        }
                    }
                }
                if left < BURST {
                    burst = now + EVERY;
                }
            }
            if state.lanes().any(|l| !l.due.is_empty()) {
                next = next.min(burst);
            }
            next
        };
        if news {
            (shared.news)(None);
        }
        let mut fds = [libc::pollfd { fd: socket.as_raw_fd(), events: libc::POLLIN, revents: 0 }, libc::pollfd { fd: shared.wake.as_raw_fd(), events: libc::POLLIN, revents: 0 }];
        // (Rounded up: woken early, it would go round for nothing.)
        let ms = next.saturating_duration_since(Instant::now()).as_micros().div_ceil(1000) as i32;
        // SAFETY: poll on two pollfds of ours, then our own eventfd read.
        unsafe {
            libc::poll(fds.as_mut_ptr(), 2, ms);
            let mut n = 0u64;
            libc::read(shared.wake.as_raw_fd(), std::ptr::from_mut(&mut n).cast(), 8);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lane() -> Lane {
        Lane::new(Offered { source: 1, kind: 101, rate: 90_000, keys: Keys { key: [1; 16], mask: [2; 16] } })
    }

    fn add(l: &mut Lane, at: Instant, len: usize) {
        let f = Frame::new(l.next, l.next == 0, 0, vec![0; len], &l.offered.keys).unwrap();
        l.due.extend((0..f.packets()).map(|n| (f.id, n)));
        l.out.push_back(Out { at, sent: vec![None; usize::from(f.packets())], frame: f });
        (l.next, l.known) = (l.next + 1, false);
    }

    fn sent(l: &mut Lane, now: Instant) -> usize {
        let mut p = Vec::new();
        std::iter::from_fn(|| l.packet(now, &mut p).then_some(())).count()
    }

    /// Frames kept till the receiver has them, by numbers whose top bits
    /// it doesn't say, before the first and past 256; what it misses sent
    /// again, once a round trip.
    #[test]
    fn kept_and_sent_again() {
        let (mut l, now, rtt) = (lane(), Instant::now(), Duration::from_millis(20));
        let has = |through: u8, missing: &[(u8, u16)]| Said::Has { through, missing: missing.to_vec(), has: vec![] };
        for _ in 0..3 {
            add(&mut l, now, 3000);
        }
        assert_eq!(sent(&mut l, now), 9);
        // Nothing yet (0xff: the one before the first), and two missing:
        // on their way still, then not.
        assert!(!l.heard(has(0xff, &[(0, 1), (2, WHOLE)]), rtt, now));
        assert_eq!((l.out.len(), l.through, l.due.len()), (3, -1, 0));
        l.heard(has(0xff, &[(0, 1), (2, WHOLE), (7, 3)]), rtt, now + rtt);
        assert_eq!(l.due.iter().copied().collect::<Vec<_>>(), [(0, 1), (2, 0), (2, 1), (2, 2)]);
        // It has the first two after all, and the third by itself.
        assert!(l.heard(has(1, &[]), rtt, now + rtt));
        assert_eq!((l.out.len(), l.due.len()), (1, 3));
        l.heard(Said::Has { through: 1, missing: vec![], has: vec![1] }, rtt, now + rtt);
        assert!(l.due.is_empty() && l.known);
        // Older news, come late, takes nothing back.
        assert!(!l.heard(has(0, &[(1, 0)]), rtt, now + rtt * 5));
        assert_eq!((l.through, l.due.len()), (1, 0));
        for _ in 3..300 {
            add(&mut l, now, 10);
            sent(&mut l, now);
            let id = l.next - 1;
            l.heard(has(id as u8, &[]), rtt, now);
            assert_eq!((l.through, l.out.len()), (i64::from(id), 0));
        }
    }

    /// A receiver that hasn't said it knows of the newest frame is sent
    /// its end again; one that has isn't.
    #[test]
    fn a_nudge() {
        let (mut l, now) = (lane(), Instant::now());
        let (delay, rtt) = (Duration::from_millis(400), Duration::from_millis(3));
        assert_eq!(l.nudge(delay, rtt), None);
        add(&mut l, now, 10);
        assert_eq!(l.nudge(delay, rtt), None);
        sent(&mut l, now);
        assert_eq!(l.nudge(delay, rtt), Some(now + delay / 20));
        assert_eq!(l.nudge(delay, delay), Some(now + delay * 2));
        l.heard(Said::Has { through: 0xff, missing: vec![(0, WHOLE)], has: vec![] }, rtt, now);
        assert_eq!(l.nudge(delay, rtt), None);
    }

    /// Room for a picture by how long those before it wait, a still
    /// screen's long gaps not counted.
    #[test]
    fn room() {
        let now = Instant::now();
        let ms = Duration::from_millis;
        let mut s = State { sound: None, picture: lane(), delay: ms(400), rtt: ms(2), heard: now, stop: false };
        assert!(s.room(Which::Picture, now) && !s.room(Which::Sound, now));
        add(&mut s.picture, now, 10);
        assert!(s.room(Which::Picture, now + ms(1000)));
        add(&mut s.picture, now + ms(33), 10);
        assert!(s.room(Which::Picture, now + ms(66)));
        add(&mut s.picture, now + ms(66), 10);
        assert!(!s.room(Which::Picture, now + ms(100)));
        // A longer way there: more may be on it, up to two thirds of the
        // delay.
        s.rtt = ms(80);
        assert!(s.room(Which::Picture, now + ms(100)));
        for n in 3..9 {
            add(&mut s.picture, now + ms(33 * n), 10);
        }
        s.rtt = ms(900);
        assert!(!s.room(Which::Picture, now + ms(300)));
    }
}
