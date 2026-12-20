//! Copy and paste between the person's desktop and a program that runs on
//! another computer (docs/designs/remote-windows.md). `olo-outside`, an Olo
//! app's remote end and both viewers use it.
//!
//! A copy sends the types of what was copied ([`Clip::Holds`]), and nothing
//! of it. What's copied goes over when something pastes it, as the type it
//! asks for ([`Clip::Wants`]), in pieces ([`Passing`]).
//!
//! The person's end guards their clipboard ([`Near`]): the other computer
//! may read it, or put something on it, only shortly after they pressed a
//! key or a button in one of its windows.

mod desktop;

use std::{
    collections::HashMap,
    io::{Read, Write},
    os::fd::{AsRawFd, OwnedFd},
    sync::{Arc, mpsc},
    time::{Duration, Instant, SystemTime},
};

use serde::{Deserialize, Serialize};

pub use desktop::Desktop;

/// What the two ends say to each other.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Clip {
    /// Something was copied, and can be pasted as these types. None: what
    /// was there is gone.
    Holds(Vec<String>),
    /// It's pasted as this type. The answer has this number.
    Wants(u64, String),
    /// Some of the answer, which follows. The last has nothing after it.
    Piece { number: u64, last: bool },
    /// A piece was taken; and whether more is wanted.
    Took { number: u64, more: bool },
}

/// How much goes in one piece, and how many pieces are on their way at once:
/// the windows' pictures and the person's typing share the line.
const PIECE: usize = 64 << 10;
const PIECES: usize = 8;

/// How long after a key or a button the other computer may still act for it.
/// (A line that was lost and made again takes some seconds.)
const LATELY: Duration = Duration::from_secs(10);

/// The most kept of what was pasted, for the next paste of it. Programs wait
/// only so long (Firefox about half a second), so a large picture may come
/// too late for the paste that asked for it.
const KEPT: usize = 64 << 20;

/// The most types kept of a copy, and the longest name of one.
const TYPES: usize = 64;
const NAME: usize = 256;

/// Those of `types` that mean something on another computer: not files,
/// which are named by where they are on this one, nor a kit program's mark
/// of its own copy.
pub fn crossing(types: &[String]) -> Vec<String> {
    let stays = |t: &str| t == "text/uri-list" || ["x-special/", "application/vnd.portal.", "application/x-kde-", "pid/"].iter().any(|p| t.starts_with(p));
    types.iter().filter(|t| t.len() <= NAME && !stays(t)).take(TYPES).cloned().collect()
}

type Say = Arc<dyn Fn(Clip, Vec<u8>) + Send + Sync>;

/// What the thread that takes one type of a copy is told.
enum Word {
    Piece(Vec<u8>),
    Last,
    /// Another paste of it.
    Paste(Box<dyn Write + Send>),
}

/// What is being pasted, either way. Nothing here waits: threads read and
/// write, each as fast as the other end takes it.
pub struct Passing {
    say: Say,
    asked: u64,
    /// What was asked for here, by number, while it comes.
    coming: HashMap<u64, mpsc::Sender<Word>>,
    /// The same by type, until something else is copied.
    kept: HashMap<String, mpsc::Sender<Word>>,
    /// What the other end asked for: a word for each piece it took.
    going: HashMap<u64, mpsc::Sender<()>>,
}

impl Passing {
    /// `say` is called from other threads too.
    pub fn new(say: impl Fn(Clip, Vec<u8>) + Send + Sync + 'static) -> Passing {
        // (Not the numbers of a program that was here before this one, whose
        // pieces may still be on their way.)
        let asked = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_micros() as u64);
        Passing { say: Arc::new(say), asked, coming: HashMap::new(), kept: HashMap::new(), going: HashMap::new() }
    }

    pub fn say(&self, clip: Clip) {
        (self.say)(clip, Vec::new());
    }

    /// Asks for what the other end holds as `mime`, written to `to`, which
    /// is closed after it.
    pub fn ask(&mut self, mime: String, to: impl Write + Send + 'static) {
        let mut paste = Word::Paste(Box::new(to));
        if let Some(there) = self.kept.get(&mime) {
            match there.send(paste) {
                Ok(()) => return,
                Err(mpsc::SendError(back)) => paste = back,
            }
        }
        self.asked += 1;
        let number = self.asked;
        let (tx, words) = mpsc::channel();
        let _ = tx.send(paste);
        self.coming.insert(number, tx.clone());
        self.kept.insert(mime.clone(), tx);
        self.say(Clip::Wants(number, mime));
        let say = self.say.clone();
        std::thread::spawn(move || {
            let mut pastes: Vec<Box<dyn Write + Send>> = Vec::new();
            let (mut all, mut last) = (Some(Vec::new()), false);
            for word in words {
                match word {
                    Word::Piece(piece) => {
                        pastes.retain_mut(|to| to.write_all(&piece).is_ok());
                        all = all.filter(|all| all.len() + piece.len() <= KEPT);
                        if let Some(all) = &mut all {
                            all.extend(piece);
                        }
                        let more = all.is_some() || !pastes.is_empty();
                        say(Clip::Took { number, more }, Vec::new());
                        if !more {
                            return;
                        }
                    }
                    Word::Last => {
                        pastes.clear();
                        last = true;
                        if all.as_ref().is_none_or(Vec::is_empty) {
                            return;
                        }
                    }
                    Word::Paste(mut to) => {
                        let Some(all) = &all else { continue };
                        if to.write_all(all).is_ok() && !last {
                            pastes.push(to);
                        }
                    }
                }
            }
        });
    }

    /// Something else was copied at the other end.
    pub fn changed(&mut self) {
        self.kept.clear();
    }

    /// Answers the other end's [`Clip::Wants`] with all that's in `from`.
    pub fn give(&mut self, number: u64, mut from: impl Read + Send + 'static) {
        let (tx, took) = mpsc::channel();
        for _ in 0..PIECES {
            let _ = tx.send(());
        }
        self.going.insert(number, tx);
        let say = self.say.clone();
        std::thread::spawn(move || {
            // (Ends without a word once nobody is there to take more.)
            while took.recv().is_ok() {
                let mut piece = Vec::new();
                let read = from.by_ref().take(PIECE as u64).read_to_end(&mut piece);
                if !piece.is_empty() {
                    say(Clip::Piece { number, last: false }, piece);
                }
                if read.is_err() || matches!(read, Ok(n) if n < PIECE) {
                    say(Clip::Piece { number, last: true }, Vec::new());
                    return;
                }
            }
        });
    }

    /// Answers it with nothing.
    pub fn refuse(&self, number: u64) {
        self.say(Clip::Piece { number, last: true });
    }

    pub fn piece(&mut self, number: u64, last: bool, piece: Vec<u8>) {
        if let Some(to) = self.coming.get(&number)
            && !piece.is_empty()
        {
            let _ = to.send(Word::Piece(piece));
        }
        if last && let Some(to) = self.coming.remove(&number) {
            let _ = to.send(Word::Last);
        }
    }

    pub fn took(&mut self, number: u64, more: bool) {
        // (A thread that is done takes no more words.)
        if self.going.get(&number).is_some_and(|g| !more || g.send(()).is_err()) {
            self.going.remove(&number);
        }
    }

    /// The other end is gone: what was on its way ends where it is.
    pub fn clear(&mut self) {
        self.coming.clear();
        self.kept.clear();
        self.going.clear();
    }
}

/// A pipe's two ends: to read, to write.
pub fn pipe() -> std::io::Result<(std::io::PipeReader, OwnedFd)> {
    let (read, write) = std::io::pipe()?;
    Ok((read, write.into()))
}

/// A program's end of a pipe, to write what it pastes to. It waits for that
/// program to read, however that one made the pipe.
pub fn to_paste(fd: OwnedFd) -> std::fs::File {
    // SAFETY: plain calls on a descriptor this owns.
    unsafe {
        let flags = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
        if flags >= 0 {
            libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags & !libc::O_NONBLOCK);
        }
    }
    fd.into()
}

/// The clipboard of the desktop the person is at.
pub trait Clipboard {
    /// Puts something on it that can be pasted as these types; with none,
    /// takes what this put there off it.
    fn offer(&mut self, types: &[String]);
    /// What's on it, as `mime`.
    fn read(&mut self, mime: &str) -> Option<Box<dyn Read + Send>>;
}

/// What the clipboard says of itself.
pub enum Event {
    /// Another program's copy is on it, or nothing is.
    Holds(Vec<String>),
    /// A program here pastes what [`Clipboard::offer`] put there.
    Wants(String, OwnedFd),
}

/// The person's end.
pub struct Near {
    /// (None: the desktop has no way to it.)
    clipboard: Option<Box<dyn Clipboard + Send>>,
    passing: Passing,
    holds: Vec<String>,
    /// The other end hasn't heard of it.
    news: bool,
    active: bool,
    touched: Option<Instant>,
}

impl Near {
    pub fn new(clipboard: Option<Box<dyn Clipboard + Send>>, say: impl Fn(Clip, Vec<u8>) + Send + Sync + 'static) -> Near {
        Near { clipboard, passing: Passing::new(say), holds: Vec::new(), news: false, active: false, touched: None }
    }

    /// The person pressed a key or a button in one of the program's windows.
    pub fn touched(&mut self) {
        self.touched = Some(Instant::now());
    }

    /// One of its windows has the keyboard, or none does. (It hears what's
    /// on the clipboard while one has, as programs here do.)
    pub fn active(&mut self, active: bool) {
        self.active = active;
        self.tell();
    }

    fn tell(&mut self) {
        // (That it was cleared, as a password is after a while, at once.)
        if (self.active || self.holds.is_empty()) && std::mem::take(&mut self.news) {
            self.passing.say(Clip::Holds(self.holds.clone()));
        }
    }

    pub fn event(&mut self, event: Event) {
        match event {
            Event::Holds(types) => {
                // (As good as none, if it was none.)
                let types = crossing(&types);
                self.news |= !(types.is_empty() && self.holds.is_empty());
                self.holds = types;
                self.tell();
            }
            Event::Wants(mime, to) => self.passing.ask(mime, to_paste(to)),
        }
    }

    pub fn heard(&mut self, clip: Clip, after: Vec<u8>) {
        let lately = self.touched.is_some_and(|t| t.elapsed() < LATELY);
        match clip {
            Clip::Holds(types) => {
                self.passing.changed();
                let types = crossing(&types);
                if let Some(clipboard) = self.clipboard.as_mut().filter(|_| lately || types.is_empty()) {
                    clipboard.offer(&types);
                    // (What was here is gone, there too.)
                    if !types.is_empty() {
                        (self.holds, self.news) = (Vec::new(), false);
                    }
                }
            }
            Clip::Wants(number, mime) => {
                let from = self.clipboard.as_mut().filter(|_| lately && self.holds.contains(&mime)).and_then(|c| c.read(&mime));
                match from {
                    Some(from) => self.passing.give(number, from),
                    None => self.passing.refuse(number),
                }
            }
            Clip::Piece { number, last } => self.passing.piece(number, last, after),
            Clip::Took { number, more } => self.passing.took(number, more),
        }
    }

    /// The program is there again, by another connection.
    pub fn again(&mut self) {
        self.passing.clear();
        self.news = !self.holds.is_empty();
        self.tell();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct There(Arc<Mutex<Vec<Vec<String>>>>);
    impl Clipboard for There {
        fn offer(&mut self, types: &[String]) {
            self.0.lock().unwrap().push(types.to_vec());
        }
        fn read(&mut self, _: &str) -> Option<Box<dyn Read + Send>> {
            Some(Box::new(&b"a secret"[..]))
        }
    }

    /// A picture that came too late for the paste that asked for it is there
    /// for the next one, and gone once something else is copied.
    #[test]
    fn a_paste_given_up_on_is_there_for_the_next() {
        let (tell, said) = mpsc::channel();
        let mut passing = Passing::new(move |clip, _| tell.send(clip).unwrap());
        let wanted = |said: &mpsc::Receiver<Clip>| match said.recv().unwrap() {
            Clip::Wants(number, _) => number,
            other => panic!("{other:?}"),
        };
        let (gave_up, to) = pipe().unwrap();
        drop(gave_up);
        passing.ask("image/png".into(), to_paste(to));
        let number = wanted(&said);
        passing.piece(number, false, b"a pic".to_vec());
        assert_eq!(said.recv().unwrap(), Clip::Took { number, more: true });

        let (mut again, to) = pipe().unwrap();
        passing.ask("image/png".into(), to_paste(to));
        passing.piece(number, false, b"ture".to_vec());
        passing.piece(number, true, Vec::new());
        let mut pasted = String::new();
        again.read_to_string(&mut pasted).unwrap();
        assert_eq!(pasted, "a picture");
        assert_eq!(said.recv().unwrap(), Clip::Took { number, more: true });

        passing.changed();
        passing.ask("image/png".into(), std::io::sink());
        assert_ne!(wanted(&said), number);
    }

    /// Another computer asks for the clipboard, and puts something on it,
    /// before the person did anything in its window and after.
    #[test]
    fn the_clipboard_is_only_theirs_once_the_person_acts() {
        let offered = Arc::<Mutex<Vec<Vec<String>>>>::default();
        let (tell, said) = mpsc::channel();
        let mut near = Near::new(Some(Box::new(There(offered.clone()))), move |clip, after| tell.send((clip, after)).unwrap());
        let text = || vec!["text/plain".to_owned()];
        near.event(Event::Holds(vec!["text/plain".into(), "text/uri-list".into()]));
        near.active(true);
        // (Files are this computer's.)
        assert_eq!(said.recv().unwrap().0, Clip::Holds(text()));

        near.heard(Clip::Wants(1, "text/plain".into()), Vec::new());
        assert_eq!(said.recv().unwrap(), (Clip::Piece { number: 1, last: true }, Vec::new()));
        near.heard(Clip::Holds(text()), Vec::new());
        assert!(offered.lock().unwrap().is_empty());

        near.touched();
        near.heard(Clip::Wants(2, "text/plain".into()), Vec::new());
        assert_eq!(said.recv().unwrap(), (Clip::Piece { number: 2, last: false }, b"a secret".to_vec()));
        near.heard(Clip::Holds(text()), Vec::new());
        assert_eq!(*offered.lock().unwrap(), [text()]);
    }
}
