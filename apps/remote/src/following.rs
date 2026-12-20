//! `--follow`: keeps a connection to a computer that some workspace belongs
//! to, for Deskbar (docs/designs/remote-workspaces.md). What comes from
//! there goes to standard output, with how the connection is; what Deskbar
//! asks comes on standard input, and its end ends this. The notifications of
//! programs there are shown here, with that computer's name.

use std::{
    collections::HashMap,
    io::{BufRead as _, BufReader, Read as _, Write as _},
    process::{Child, ChildStdin},
    sync::{
        Arc, Mutex, PoisonError,
        mpsc::{self, RecvTimeoutError},
    },
    time::{Duration, Instant},
};

use anyhow::Context as _;
use olo_kit::notify::{Note as Shown, NoteEvent, NoteId, NoteKind, Notifier};
use olo_protocol::{deskbar::Widget, far::host_name};
use olo_system::far::{Ask, Line, Note, Say};

/// How long after a connection is lost another is tried, and after each that
/// fails the next.
const AGAIN: [u64; 6] = [1, 2, 5, 10, 30, 60];
/// One that lasted this long was a good one: the waits start over.
const LASTED: Duration = Duration::from_secs(60);

/// What it's asked goes by this, while there is a connection.
#[derive(Default)]
struct Out {
    to: Option<ChildStdin>,
    /// What to read there, asked again of every connection.
    reads: Vec<Widget>,
}

impl Out {
    fn ask(&mut self, what: &Ask) {
        let Some(to) = &mut self.to else { return };
        let line = serde_json::to_string(what).expect("what is asked is plain data");
        // (One that has gone is seen to go where it's read.)
        let _ = writeln!(to, "{line}").and_then(|()| to.flush());
    }
}

type Shared = Arc<Mutex<Out>>;

fn lock<T>(of: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn follow(host: &str) -> anyhow::Result<()> {
    let out = Shared::default();
    let (look, looks) = mpsc::channel();
    let its = out.clone();
    std::thread::Builder::new().name("asked".into()).spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            let Ok(ask) = serde_json::from_str::<Ask>(&line) else { continue };
            let mut out = lock(&its);
            if let Ask::Read(widgets) = &ask {
                out.reads.clone_from(widgets);
            }
            out.ask(&ask);
            drop(out);
            if matches!(ask, Ask::Look) {
                let _ = look.send(());
            }
        }
        // (Deskbar has gone, or wants this no more. The end of what goes
        // there ends the other side.)
        std::process::exit(0);
    })?;
    let mut notes = Notes { host: host.to_owned(), out: out.clone(), by: HashMap::new() };
    let mut failed = 0;
    loop {
        say(&Say::Line(Line::Connecting));
        let started = Instant::now();
        let why = match once(host, &out, &mut notes) {
            Ok(why) => why,
            Err(e) => format!("{e:#}"),
        };
        notes.forget();
        say(&Say::Line(Line::Lost(why)));
        failed = if started.elapsed() > LASTED { 0 } else { failed + 1 };
        let wait = Duration::from_secs(AGAIN[failed.min(AGAIN.len() - 1)]);
        while looks.try_recv().is_ok() {}
        if let Err(RecvTimeoutError::Disconnected) = looks.recv_timeout(wait) {
            return Ok(());
        }
    }
}

/// One connection, until it ends: why it did.
fn once(host: &str, out: &Shared, notes: &mut Notes) -> anyhow::Result<String> {
    let mut child = crate::plain(host, &["--follow".to_owned()])?;
    let from = child.stdout.take().context("no way from it")?;
    let mut errors = child.stderr.take().context("nothing said by it")?;
    let said = std::thread::spawn(move || {
        let mut said = Vec::new();
        // (All of it is read, so that it never waits to say more.)
        let _ = errors.read_to_end(&mut said);
        String::from_utf8_lossy(&said).into_owned()
    });
    {
        let mut out = lock(out);
        out.to = child.stdin.take();
        let reads = out.reads.clone();
        out.ask(&Ask::Read(reads));
    }
    let mut up = false;
    for line in BufReader::new(from).lines() {
        let Ok(line) = line else {
            let _ = child.kill();
            break;
        };
        // (What a shell there prints as it starts is none of it.)
        let Ok(what) = serde_json::from_str::<Say>(&line) else { continue };
        if !std::mem::replace(&mut up, true) {
            say(&Say::Line(Line::Up));
        }
        match what {
            Say::Note(note) => notes.show(note),
            Say::NoteGone(id) => notes.close(id),
            Say::Line(_) => {}
            other => say(&other),
        }
    }
    lock(out).to = None;
    Ok(reason(host, child, up, &said.join().unwrap_or_default()))
}

/// Why a connection ended, for the person.
fn reason(host: &str, mut child: Child, up: bool, said: &str) -> String {
    let name = host_name(host);
    let last = said.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or_default();
    match child.wait().ok().and_then(|status| status.code()) {
        _ if up => olo_kit::tr!("The connection to {} was lost.", name),
        // (255 is ssh's own.)
        Some(255) if !last.is_empty() => last.to_owned(),
        Some(126 | 127) => olo_kit::tr!("Olo's programs aren't in ~/olo-host on {}.", name),
        Some(2) => olo_kit::tr!("{} has another version of Olo's programs. Give both computers the same one.", name),
        _ if !last.is_empty() => last.to_owned(),
        _ => olo_kit::tr!("{} can't be reached.", name),
    }
}

fn say(what: &Say) {
    let line = serde_json::to_string(what).expect("what is said is plain data");
    let mut out = std::io::stdout().lock();
    if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
        std::process::exit(0);
    }
}

/// The notifications from there that show here, by the programs' names. Each
/// name has a sender of its own, as an application here has.
struct Notes {
    host: String,
    out: Shared,
    by: HashMap<String, Sender>,
}

struct Sender {
    notifier: Notifier,
    /// Which is which: there, and here.
    ids: Arc<Mutex<Vec<(u32, NoteId)>>>,
}

impl Notes {
    fn show(&mut self, note: Note) {
        let app = if note.app.is_empty() { host_name(&self.host).to_owned() } else { olo_kit::tr!("{} on {}", note.app, host_name(&self.host)) };
        let out = &self.out;
        let sender = self.by.entry(app).or_insert_with_key(|app| {
            let ids = Arc::<Mutex<Vec<(u32, NoteId)>>>::default();
            let (its, out) = (ids.clone(), out.clone());
            let notifier = Notifier::with_events(app, "olo-remote", move |event| {
                let there = |id: NoteId| lock(&its).iter().find(|(_, here)| *here == id).map(|(there, _)| *there);
                match event {
                    NoteEvent::Action { id, key, .. } => {
                        if let Some(there) = there(id) {
                            lock(&out).ask(&Ask::Chose(there, key));
                        }
                    }
                    NoteEvent::Closed { id } => {
                        if let Some(there) = there(id) {
                            lock(&its).retain(|(_, here)| *here != id);
                            lock(&out).ask(&Ask::Gone(there));
                        }
                    }
                    NoteEvent::Replied { .. } => {}
                }
            });
            Sender { notifier, ids }
        });
        let mut shown = Shown::new(note.title).body(note.body);
        if !note.icon.is_empty() {
            shown = shown.icon(note.icon);
        }
        if note.urgent {
            shown = shown.kind(NoteKind::Error);
        }
        for (key, label) in note.actions {
            shown = shown.action(key, label);
        }
        let mut ids = lock(&sender.ids);
        let before = ids.iter().find(|(there, _)| *there == note.id).map(|(_, here)| *here);
        let here = sender.notifier.show(before, shown);
        if before.is_none() {
            ids.push((note.id, here));
        }
    }

    fn close(&mut self, id: u32) {
        for sender in self.by.values() {
            let mut ids = lock(&sender.ids);
            if let Some(at) = ids.iter().position(|(there, _)| *there == id) {
                let (_, here) = ids.remove(at);
                sender.notifier.close(here);
            }
        }
    }

    /// The next connection numbers its own from the start: those shown stay,
    /// and are nobody's there any more.
    fn forget(&mut self) {
        for sender in self.by.values() {
            lock(&sender.ids).clear();
        }
    }
}
