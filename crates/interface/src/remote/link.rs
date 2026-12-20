//! The viewer's end of the connection: made again when it's lost, or
//! carries nothing, and gone on with where it was.

use std::{
    io::{BufReader, Write as _},
    process::{Child, ChildStdin, ChildStdout},
    sync::atomic::{AtomicBool, Ordering},
};

use super::*;

/// How long after something is said the other end is asked whether it came;
/// how late the answer may be before another connection is made beside this
/// one; and how long until the next.
const ASK: Duration = Duration::from_secs(1);
const STUCK: Duration = Duration::from_secs(4);
const APART: Duration = Duration::from_secs(20);

/// A program that carries what's said to the other computer and back.
pub struct Connection {
    pub child: Child,
    pub to: ChildStdin,
    pub from: ChildStdout,
}

/// Connects to a session, by its name, or for the program if there's none
/// yet. It may take as long as it does, until nobody wants it any more.
pub type Connect = dyn Fn(Option<&str>, &AtomicBool) -> anyhow::Result<Connection> + Send + Sync;

pub(super) enum Came {
    /// To be said there.
    Say(Vec<u8>),
    /// By a connection's number: it's there, with what writes to it; what
    /// came by it; and its end, and whether that was the other computer's
    /// word.
    Made(u32, mpsc::Sender<Message>),
    Got(u32, u8, Vec<u8>),
    Lost(u32, Option<String>, bool),
}

pub(super) struct Link {
    connect: Arc<Connect>,
    tell: mpsc::Sender<Came>,
    place: String,
    displays: Vec<(Option<String>, Bounds<Pixels>)>,
    /// Who this is, to the session.
    viewer: u64,
    session: Option<String>,
    sending: Sending,
    got: u64,
    made: u32,
    now: Option<Line>,
    /// Another, to take its place.
    next: Option<Line>,
    /// When to connect again, and how often that came to nothing.
    back: Option<Instant>,
    tries: u32,
    /// When the other end was last asked what it has, and whether it's to
    /// answer still.
    asked: Instant,
    unanswered: bool,
    raced: Option<Instant>,
}

/// One connection, or one being made.
struct Line {
    number: u32,
    to: Option<mpsc::Sender<Message>>,
    held: Arc<Held>,
}

#[derive(Default)]
struct Held {
    gone: AtomicBool,
    child: Mutex<Option<Child>>,
}

impl Held {
    fn stop(&self) {
        self.gone.store(true, Ordering::SeqCst);
        if let Some(mut child) = self.child.lock().unwrap_or_else(PoisonError::into_inner).take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for Line {
    fn drop(&mut self) {
        self.held.stop();
    }
}

impl Link {
    pub(super) fn new(connect: Arc<Connect>, tell: mpsc::Sender<Came>, place: String, displays: Vec<(Option<String>, Bounds<Pixels>)>) -> Link {
        let viewer = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64) ^ u64::from(std::process::id()) << 48;
        Link {
            connect,
            tell,
            place,
            displays,
            viewer,
            session: None,
            sending: Sending::default(),
            got: 0,
            made: 0,
            now: None,
            next: None,
            back: None,
            tries: 0,
            asked: Instant::now(),
            unanswered: false,
            raced: None,
        }
    }

    /// Goes on until the program there has ended, or can't be shown: why
    /// not. `shown` is given what it says.
    pub(super) fn run(mut self, came: &mpsc::Receiver<Came>, mut shown: impl FnMut(u8, Vec<u8>)) -> Option<String> {
        self.now = Some(self.line());
        loop {
            let next = match self.due() {
                Some(due) => came.recv_timeout(due.saturating_duration_since(Instant::now())),
                None => came.recv().map_err(Into::into),
            };
            match next {
                Ok(Came::Say(bytes)) => self.sending.send(bytes),
                Ok(Came::Made(n, to)) => {
                    let hello = Hello { version: VERSION, viewer: self.viewer, got: self.session.as_ref().map(|_| self.got), displays: self.displays.clone() };
                    if let Some(line) = [&mut self.now, &mut self.next].into_iter().flatten().find(|l| l.number == n) {
                        let _ = to.send(Arc::new(message(HELLO, &serde_json::to_vec(&hello).expect("a message is plain data"))));
                        line.to = Some(to);
                    }
                }
                Ok(Came::Got(n, HELLO, bytes)) => {
                    if self.next.as_ref().is_some_and(|l| l.number == n) {
                        self.now = self.next.take();
                    }
                    let Some(to) = self.now.as_mut().filter(|l| l.number == n).and_then(|l| l.to.take()) else { continue };
                    let Ok(welcome) = serde_json::from_slice::<Welcome>(&bytes) else { return Some("the program there didn't say hello".into()) };
                    if let Some(why) = welcome.refused {
                        return Some(why);
                    }
                    if !self.sending.resume(welcome.got, to) {
                        return Some("the program there has lost count of what was said".into());
                    }
                    *super::SHOWN.lock().unwrap_or_else(PoisonError::into_inner) = Some(welcome.session.clone());
                    if self.session.replace(welcome.session).is_some() {
                        eprintln!("Connected to {} again.", self.place);
                    }
                    (self.back, self.tries, self.unanswered) = (None, 0, false);
                    cut(false);
                }
                Ok(Came::Got(n, kind, bytes)) if self.now.as_ref().is_some_and(|l| l.number == n) => match kind {
                    _ if self.session.is_none() => return Some("the program there didn't say hello".into()),
                    PING => self.say_got(),
                    GOT => match count(&bytes) {
                        Ok(has) => {
                            self.sending.has(has);
                            self.unanswered = false;
                        }
                        Err(e) => return Some(e.to_string()),
                    },
                    BYE => return None,
                    _ => {
                        self.got += 1;
                        if self.got.is_multiple_of(resume::EVERY) {
                            self.say_got();
                        }
                        shown(kind, bytes);
                    }
                },
                Ok(Came::Lost(n, _, _)) if self.next.as_ref().is_some_and(|l| l.number == n) => {
                    self.next = None;
                    if self.now.is_none() {
                        self.later();
                    }
                }
                Ok(Came::Lost(n, why, ended)) if self.now.as_ref().is_some_and(|l| l.number == n) => {
                    self.now = None;
                    self.sending.cut();
                    // (The session may have gone to the other connection,
                    // whose hello is on its way.)
                    if self.next.is_some() {
                        cut(true);
                        continue;
                    }
                    match &self.session {
                        None => return Some(why.unwrap_or_else(|| "the connection closed before anything was said".into())),
                        Some(session) if ended => return Some(format!("the program there has ended (what it said is there in ~/.cache/olo-outside/{session}.log)")),
                        Some(_) => self.later(),
                    }
                }
                Ok(_) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => self.on_time(),
                Err(mpsc::RecvTimeoutError::Disconnected) => return None,
            }
        }
    }

    /// Back to it, sooner at first.
    fn later(&mut self) {
        let wait = [1, 2, 4, 8, 15][self.tries.min(4) as usize];
        eprintln!("The connection to {} was lost. Trying again in {wait} s.", self.place);
        self.tries += 1;
        self.back = Some(Instant::now() + Duration::from_secs(wait));
        cut(true);
    }

    /// When something is to be done if nothing comes: nothing is, with
    /// nothing said that may not have come.
    fn due(&self) -> Option<Instant> {
        if self.back.is_some() {
            return self.back;
        }
        if !self.sending.has_line() || !self.sending.waits() && !self.unanswered {
            return None;
        }
        if !self.unanswered {
            return Some(self.asked + ASK);
        }
        let stuck = self.asked + STUCK;
        Some(self.raced.map_or(stuck, |r| stuck.max(r + APART)))
    }

    fn on_time(&mut self) {
        let now = Instant::now();
        if self.due().is_none_or(|due| due > now) {
            return;
        }
        if self.back.take().is_some() {
            self.now = Some(self.line());
        } else if !self.unanswered {
            (self.asked, self.unanswered) = (now, true);
            self.sending.aside(&Arc::new(message(PING, &[])));
        } else {
            eprintln!("The connection to {} carries too little. Trying for a better one.", self.place);
            self.raced = Some(now);
            self.next = Some(self.line());
        }
    }

    fn say_got(&self) {
        self.sending.aside(&Arc::new(message(GOT, &self.got.to_le_bytes())));
    }

    fn line(&mut self) -> Line {
        self.made += 1;
        let number = self.made;
        let held = Arc::<Held>::default();
        let (connect, session, tell, its) = (self.connect.clone(), self.session.clone(), self.tell.clone(), held.clone());
        let carry = move || {
            let (why, ended) = match carry(&*connect, session.as_deref(), number, &tell, &its) {
                Ok(ended) => (None, ended),
                Err(e) => (Some(format!("{e:#}")), false),
            };
            let _ = tell.send(Came::Lost(number, why, ended));
        };
        std::thread::Builder::new().name("remote-read".into()).spawn(carry).expect("no thread to read with");
        Line { number, to: None, held }
    }
}

/// Connects, and says what comes until it ends: whether the other computer
/// ended it.
fn carry(connect: &Connect, session: Option<&str>, number: u32, tell: &mpsc::Sender<Came>, held: &Held) -> anyhow::Result<bool> {
    let Connection { child, mut to, from } = connect(session, &held.gone)?;
    *held.child.lock().unwrap_or_else(PoisonError::into_inner) = Some(child);
    if held.gone.load(Ordering::SeqCst) {
        held.stop();
        return Ok(false);
    }
    let (says, messages) = mpsc::channel::<Message>();
    let _ = tell.send(Came::Made(number, says));
    std::thread::Builder::new().name("remote-write".into()).spawn(move || {
        while let Ok(m) = messages.recv() {
            if to.write_all(&m).and_then(|()| to.flush()).is_err() {
                return;
            }
        }
    })?;
    let mut from = BufReader::new(from);
    loop {
        match next_message(&mut from) {
            Ok(Some((kind, bytes))) => {
                if tell.send(Came::Got(number, kind, bytes)).is_err() {
                    return Ok(false);
                }
            }
            Ok(None) => break,
            // (Cut in the middle of a message.)
            Err(e) if e.downcast_ref::<io::Error>().is_some() => break,
            Err(e) => return Err(e),
        }
    }
    let child = held.child.lock().unwrap_or_else(PoisonError::into_inner).take();
    let Some(mut child) = child else { return Ok(false) };
    // (255 is ssh's own: its connection failed. Any other is what it ran.)
    Ok(child.wait()?.code().is_some_and(|c| c != 255))
}

/// Whether the windows here have nobody to answer them.
fn cut(is: bool) {
    display().post(move |on| on.stages.values().for_each(|stage| stage.cut_off(is)));
}
