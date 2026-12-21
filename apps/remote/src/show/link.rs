//! The connection to `olo-outside`, over the system's ssh; made again when
//! it's lost, or carries too little, to the same session.

use std::{
    io::{BufReader, Write as _},
    process::Child,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};

use anyhow::Context as _;
use calloop::channel::Sender;
use olo_interface::remote::Connection;
use olo_remote::wire::{self, Said, Told};
use olo_remote_clip::{Clip, Event};

pub enum Came {
    /// By which connection, what, and what followed it.
    Told(u32, Told, Vec<u8>),
    Lost(u32, Option<String>),
    /// Of the desktop's clipboard; and what there is to say of it there.
    Clipboard(Event),
    Pasting(Clip, Vec<u8>),
    /// An agent asks what the windows show, and waits for the answer here.
    Agent(olo_kit::commands::Ask, mpsc::Sender<String>),
}

pub struct Link {
    host: String,
    words: Vec<String>,
    tell: Sender<Came>,
    made: u32,
    now: Option<Line>,
    /// Another, to take its place.
    next: Option<Line>,
}

/// One connection, or one being made.
struct Line {
    number: u32,
    to: mpsc::Sender<Vec<u8>>,
    held: Arc<Held>,
}

#[derive(Default)]
struct Held {
    gone: AtomicBool,
    child: Mutex<Option<Child>>,
}

impl Link {
    pub fn new(host: String, words: Vec<String>, tell: Sender<Came>) -> Link {
        Link { host, words, tell, made: 0, now: None, next: None }
    }

    /// Connects: to a session there was, or for the program.
    pub fn start(&mut self, session: Option<&str>) {
        (self.now, self.next) = (None, None);
        self.now = Some(self.line(session));
    }

    /// Connects again beside the connection there is, which goes on until
    /// the other has the session.
    pub fn again(&mut self, session: &str) {
        self.next = Some(self.line(Some(session)));
    }

    pub fn is_now(&self, number: u32) -> bool {
        self.now.as_ref().is_some_and(|l| l.number == number)
    }

    pub fn is_next(&self, number: u32) -> bool {
        self.next.as_ref().is_some_and(|l| l.number == number)
    }

    /// The other takes over, if there's one.
    pub fn switch(&mut self) -> bool {
        let next = self.next.take();
        let is = next.is_some();
        if is {
            self.now = next;
        }
        is
    }

    pub fn drop_next(&mut self) {
        self.next = None;
    }

    fn line(&mut self, session: Option<&str>) -> Line {
        self.made += 1;
        let number = self.made;
        let again = ["--again".to_owned(), session.unwrap_or_default().to_owned()];
        let words = if session.is_some() { again.to_vec() } else { self.words.clone() };
        let (to, bytes) = mpsc::channel::<Vec<u8>>();
        let held = Arc::<Held>::default();
        let (host, tell, its) = (self.host.clone(), self.tell.clone(), held.clone());
        std::thread::spawn(move || {
            let why = carry(&host, &words, number, bytes, &tell, &its).err().map(|e| format!("{e:#}"));
            let _ = tell.send(Came::Lost(number, why));
        });
        Line { number, to, held }
    }

    pub fn say(&self, said: &Said) {
        self.say_with(said, &[]);
    }

    pub fn say_with(&self, said: &Said, after: &[u8]) {
        let mut bytes = Vec::new();
        if let Some(line) = &self.now
            && wire::put(&mut bytes, said, after).is_ok()
        {
            let _ = line.to.send(bytes);
        }
    }
}

/// Connects, and says what comes until it ends.
fn carry(host: &str, words: &[String], number: u32, bytes: mpsc::Receiver<Vec<u8>>, tell: &Sender<Came>, held: &Held) -> anyhow::Result<()> {
    let Connection { child, mut to, from } = crate::connect(host, words, &held.gone)?;
    *held.child.lock().unwrap_or_else(PoisonError::into_inner) = Some(child);
    if held.gone.load(Ordering::SeqCst) {
        held.stop();
        return Ok(());
    }
    std::thread::spawn(move || {
        while let Ok(bytes) = bytes.recv() {
            if to.write_all(&bytes).and_then(|()| to.flush()).is_err() {
                return;
            }
        }
    });
    let read = || -> std::io::Result<()> {
        let mut from = zstd::stream::read::Decoder::new(BufReader::with_capacity(1 << 16, from))?;
        while let Some((told, after)) = wire::take::<Told>(&mut from)? {
            if tell.send(Came::Told(number, told, after)).is_err() {
                return Ok(());
            }
        }
        Ok(())
    };
    read().or_else(|e| if e.kind() == std::io::ErrorKind::UnexpectedEof { Ok(()) } else { Err(e).context("what came wasn't understood") })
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
