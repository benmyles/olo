//! `--follow`: keeps a connection to a computer that some workspace belongs
//! to, for Deskbar (docs/designs/remote-workspaces.md). What comes from
//! there goes to standard output, with how the connection is; what Deskbar
//! asks comes on standard input, and its end ends this. The notifications of
//! programs there are shown here, with that computer's name. What it says of
//! its applications and desktop folder is kept on disk for the command
//! palette and the desktop (`olo_protocol::far::described`).
//!
//! Both computers have the same build of Olo's programs, or nothing more is
//! done: where that computer has none, or another, this one gives it its own
//! when Deskbar asks ([`Ask::SetUp`]).

use std::{
    collections::HashMap,
    io::{BufRead as _, BufReader, Read as _, Write as _},
    path::PathBuf,
    process::{Child, ChildStdin, Stdio},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    time::{Duration, Instant},
};

use anyhow::{Context as _, bail};
use olo_kit::notify::{Note as Shown, NoteEvent, NoteId, NoteKind, Notifier};
use olo_protocol::{
    deskbar::Widget,
    far::{Described, HERE, describe, host_name},
};
use olo_system::far::{Ask, Line, Note, Say};

/// How long after a connection is lost another is tried, and after each that
/// fails the next.
const AGAIN: [u64; 6] = [1, 2, 5, 10, 30, 60];
/// One that lasted this long was a good one: the waits start over.
const LASTED: Duration = Duration::from_secs(60);
/// How much of the package goes at a time when setting that computer up.
const PIECE: usize = 256 * 1024;

// What this computer takes from that one, which it trusts no further than
// to say what it has: past these, the rest is left out (or, for a line,
// the connection ends).
/// The longest line it says.
const LONGEST_LINE: usize = 8 << 20;
/// What is kept of what it writes to standard error.
const SAID: u64 = 64 << 10;
/// Its applications.
const APPS: usize = 2000;
/// The files of its desktop folder shown (olo-outside sends no more).
const FILES: usize = 500;
/// The programs whose notifications are shown, each with a sender here.
const SENDERS: usize = 64;
/// The notifications of each kept track of.
const NOTES: usize = 200;
/// A name or a title, in characters.
const NAME: usize = 256;
/// A path or a notification's text, in characters.
const TEXT: usize = 4096;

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

/// What wakes the follower while there's no connection.
enum Wake {
    Look,
    SetUp,
}

/// Why a connection ended.
enum End {
    Lost(String),
    NotSetUp,
    OtherBuild,
}

/// The build of Olo's programs this computer gives others: the package
/// `apps/remote/pack.sh` made, and its build (written beside it).
pub struct Package {
    pub path: PathBuf,
    pub build: String,
}

/// This computer's package for others: `OLO_HOST_PACKAGE`, else one
/// installed with Olo (`share/olo/olo-host.tar.gz` beside `bin`), else a
/// build folder's (`target/olo-host.tar.gz`, beside `target/debug`).
pub fn package() -> Option<Package> {
    let beside = std::env::current_exe().ok().and_then(|me| Some(me.parent()?.to_owned()));
    let named = std::env::var_os("OLO_HOST_PACKAGE").filter(|p| !p.is_empty()).map(PathBuf::from);
    let candidates = named.into_iter().chain(beside.iter().flat_map(|bin| [bin.join("../share/olo/olo-host.tar.gz"), bin.join("../olo-host.tar.gz")]));
    candidates.filter(|path| path.is_file()).find_map(|path| {
        let stem = path.to_str()?.strip_suffix(".tar.gz")?;
        let build = std::fs::read_to_string(format!("{stem}.build")).ok()?.trim().to_owned();
        (!build.is_empty()).then_some(Package { path, build })
    })
}

/// What's known of that computer, kept on disk as it changes.
struct Known {
    host: String,
    now: Described,
    kept: Option<Described>,
}

impl Known {
    fn change(&mut self, how: impl FnOnce(&mut Described)) {
        how(&mut self.now);
        if self.kept.as_ref() != Some(&self.now) {
            match describe(&self.host, &self.now) {
                Ok(()) => self.kept = Some(self.now.clone()),
                Err(e) => eprintln!("olo-remote: couldn't keep what's known of {}: {e}", self.host),
            }
        }
    }
}

pub fn follow(host: &str) -> anyhow::Result<()> {
    let out = Shared::default();
    let known = Arc::new(Mutex::new(Known { host: host.to_owned(), now: olo_protocol::far::described(host).unwrap_or_default(), kept: None }));
    lock(&known).change(|d| d.up = false);
    let (wake, wakes) = mpsc::channel();
    let setting = Arc::new(Mutex::new(None::<Child>));
    let stopped = Arc::new(AtomicBool::new(false));
    let (its, its_known, its_setting, its_stopped) = (out.clone(), known.clone(), setting.clone(), stopped.clone());
    std::thread::Builder::new().name("asked".into()).spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            let Ok(ask) = serde_json::from_str::<Ask>(&line) else { continue };
            match ask {
                Ask::SetUp => drop(wake.send(Wake::SetUp)),
                Ask::StopSetUp => {
                    its_stopped.store(true, Ordering::Release);
                    if let Some(child) = lock(&its_setting).as_mut() {
                        let _ = child.kill();
                    }
                }
                ask => {
                    let mut out = lock(&its);
                    if let Ask::Read(widgets) = &ask {
                        out.reads.clone_from(widgets);
                    }
                    out.ask(&ask);
                    drop(out);
                    if matches!(ask, Ask::Look) {
                        let _ = wake.send(Wake::Look);
                    }
                }
            }
        }
        // (Deskbar has gone, or wants this no more. The end of what goes
        // there ends the other side.)
        lock(&its_known).change(|d| d.up = false);
        if let Some(child) = lock(&its_setting).as_mut() {
            let _ = child.kill();
        }
        std::process::exit(0);
    })?;
    let package = if host == HERE { None } else { package() };
    let mut notes = Notes { host: host.to_owned(), out: out.clone(), by: HashMap::new() };
    let mut failed = 0;
    loop {
        say(&Say::Line(Line::Connecting));
        let started = Instant::now();
        let end = once(host, package.as_ref(), &out, &mut notes, &known).unwrap_or_else(|e| End::Lost(format!("{e:#}")));
        notes.forget();
        lock(&known).change(|d| d.up = false);
        let has = package.is_some();
        let wait = match end {
            End::Lost(why) => {
                say(&Say::Line(Line::Lost(why)));
                failed = if started.elapsed() > LASTED { 0 } else { failed + 1 };
                Some(Duration::from_secs(AGAIN[failed.min(AGAIN.len() - 1)]))
            }
            // (Nothing changes there by itself: it's looked at again when
            // the person comes to it, or it's set up.)
            End::NotSetUp => {
                say(&Say::Line(Line::NotSetUp { package: has }));
                None
            }
            End::OtherBuild => {
                say(&Say::Line(Line::OtherBuild { package: has }));
                None
            }
        };
        while wakes.try_recv().is_ok() {}
        let woke = match wait {
            Some(wait) => match wakes.recv_timeout(wait) {
                Ok(woke) => Some(woke),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            },
            None => Some(wakes.recv()?),
        };
        if let (Some(Wake::SetUp), Some(package)) = (woke, &package) {
            stopped.store(false, Ordering::Release);
            match set_up(host, package, &setting, &stopped) {
                Ok(()) => failed = 0,
                Err(_) if stopped.load(Ordering::Acquire) => {}
                Err(e) => couldnt_set_up(host, &format!("{e:#}")),
            }
        }
    }
}

/// One connection, until it ends: why it did.
fn once(host: &str, package: Option<&Package>, out: &Shared, notes: &mut Notes, known: &Mutex<Known>) -> anyhow::Result<End> {
    let mut child = crate::plain(host, &["--follow".to_owned()])?;
    let from = child.stdout.take().context("no way from it")?;
    let mut errors = child.stderr.take().context("nothing said by it")?;
    let said = std::thread::spawn(move || heard(&mut errors));
    let mut up = false;
    let mut other = false;
    let mut from = BufReader::new(from);
    loop {
        let Some(line) = next_line(&mut from) else {
            let _ = child.kill();
            break;
        };
        // (What a shell there prints as it starts is none of it.)
        let Ok(what) = serde_json::from_str::<Say>(&line) else { continue };
        if !std::mem::replace(&mut up, true) {
            // (One that says nothing of its build is older than this.)
            let build = match &what {
                Say::Hello { build } => Some(build.as_str()),
                _ => None,
            };
            if let Some(package) = package
                && build != Some(package.build.as_str())
            {
                other = true;
                let _ = child.kill();
                break;
            }
            let mut out = lock(out);
            out.to = child.stdin.take();
            let reads = out.reads.clone();
            out.ask(&Ask::Read(reads));
            drop(out);
            lock(known).change(|d| d.up = true);
            say(&Say::Line(Line::Up));
        }
        match what {
            Say::Note(note) => notes.show(note),
            Say::NoteGone(id) => notes.close(id),
            Say::Line(_) | Say::Hello { .. } => {}
            Say::Apps(apps) => {
                let apps = kept_apps(apps);
                lock(known).change(|d| d.apps.clone_from(&apps));
                say(&Say::Apps(apps));
            }
            Say::Desktop { home, files } => lock(known).change(|d| {
                d.home = if home.starts_with('/') { clean(&home, TEXT) } else { String::new() };
                d.desktop = kept_files(files);
            }),
            other => say(&other),
        }
    }
    lock(out).to = None;
    // (What it was saying goes nowhere now: a program there still writing
    // it ends, and with it what it writes to standard error.)
    drop(from);
    let said = said.join().unwrap_or_default();
    let code = child.wait().ok().and_then(|status| status.code());
    Ok(match code {
        _ if other => End::OtherBuild,
        _ if up => End::Lost(olo_kit::tr!("The connection to {} was lost.", host_name(host))),
        // (No olo-outside there; one that doesn't know --follow says how
        // it's used.)
        Some(126 | 127) => End::NotSetUp,
        Some(2) => End::OtherBuild,
        _ => End::Lost(reason(host, code, &said)),
    })
}

/// The next line it says: None at its end, or when it can't be read, or
/// is longer than any it should say.
fn next_line(from: &mut impl std::io::BufRead) -> Option<String> {
    let mut line = Vec::new();
    let n = from.by_ref().take(LONGEST_LINE as u64 + 1).read_until(b'\n', &mut line).ok()?;
    if n == 0 || (line.len() > LONGEST_LINE && line.last() != Some(&b'\n')) {
        return None;
    }
    String::from_utf8(line).ok().map(|line| line.trim_end_matches(['\n', '\r']).to_owned())
}

/// The last of what it wrote to standard error, all of it read so that it
/// never waits to write more.
fn heard(errors: &mut impl std::io::Read) -> String {
    let mut said = Vec::new();
    let _ = errors.by_ref().take(SAID).read_to_end(&mut said);
    let _ = std::io::copy(errors, &mut std::io::sink());
    String::from_utf8_lossy(&said).into_owned()
}

/// `text` with no control characters, at most `most` characters long.
fn clean(text: &str, most: usize) -> String {
    text.chars().filter(|c| !c.is_control()).take(most).collect()
}

/// An icon's name, which is looked for among this computer's icons: one
/// that names a file is of a file there, and is none here.
fn icon_name(icon: &str) -> String {
    if icon.contains(['/', '\\']) || icon.starts_with('.') { String::new() } else { clean(icon, NAME) }
}

/// Its applications, as far as they are shown here.
fn kept_apps(apps: Vec<olo_protocol::far::App>) -> Vec<olo_protocol::far::App> {
    apps.into_iter()
        .filter(|a| !a.command.is_empty())
        .take(APPS)
        .map(|a| olo_protocol::far::App {
            id: clean(&a.id, NAME),
            name: clean(&a.name, NAME),
            icon: icon_name(&a.icon),
            categories: a.categories.iter().take(16).map(|c| clean(c, NAME)).collect(),
            command: a.command.iter().take(64).map(|w| w.chars().take(TEXT).collect()).collect(),
        })
        .collect()
}

/// The files of its desktop folder: each a name in that folder, and no more
/// of them than it would send.
fn kept_files(files: Vec<olo_protocol::far::FarFile>) -> Vec<olo_protocol::far::FarFile> {
    files
        .into_iter()
        .filter(|f| !f.name.is_empty() && f.name != "." && f.name != ".." && !f.name.contains(['/', '\0']) && f.name.len() <= 255)
        .take(FILES)
        .collect()
}

/// Why a connection couldn't be made, for the person.
fn reason(host: &str, code: Option<i32>, said: &str) -> String {
    let last = said.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or_default();
    match code {
        // (255 is ssh's own.)
        _ if !last.is_empty() => last.to_owned(),
        _ => olo_kit::tr!("{} can't be reached.", host_name(host)),
    }
}

/// What is run there to set it up: the package comes on standard input,
/// and goes in place of `~/olo-host` whole, or not at all. A build that
/// programs still run from is kept until the next, since they read its
/// files as they go.
const SET_UP: &str = r#"set -eu
[ "$(uname -m)" = x86_64 ] || { echo "Olo's programs are for x86-64 computers, and this is $(uname -m)." >&2; exit 3; }
new=$(mktemp -d "$HOME/.olo-host-new.XXXXXX")
trap 'rm -rf "$new"' EXIT
tar -xzf - -C "$new"
[ -x "$new/olo-host/olo-outside" ] || { echo "The package has no olo-outside." >&2; exit 4; }
old="$HOME/.olo-host-old"
if [ -e "$HOME/olo-host" ] || [ -L "$HOME/olo-host" ]; then
    rm -rf "$old"
    mv "$HOME/olo-host" "$old"
fi
mv "$new/olo-host" "$HOME/olo-host"
running=$(find "${XDG_CACHE_HOME:-$HOME/.cache}/olo-outside" -maxdepth 1 -name '*.sock' 2>/dev/null | head -n 1)
[ -n "$running" ] || rm -rf "$old"
"#;

/// `--set-up`: gives `host` this computer's build of Olo's programs now,
/// saying how far it has got as Deskbar is told ([`Line::SettingUp`]). A
/// follower of it waiting to be asked connects when its workspace is next
/// shown.
pub fn set_up_now(host: &str) -> anyhow::Result<()> {
    if host == HERE {
        bail!("this computer has Olo's programs already");
    }
    let Some(package) = package() else {
        bail!("this computer has no package of Olo's programs to give it (apps/remote/pack.sh makes one)");
    };
    set_up(host, &package, &Mutex::new(None), &AtomicBool::new(false))
}

/// Gives `host` this computer's build of Olo's programs, saying how far it
/// has got. Stopped by killing what `setting` holds.
fn set_up(host: &str, package: &Package, setting: &Mutex<Option<Child>>, stopped: &AtomicBool) -> anyhow::Result<()> {
    let mut from = std::fs::File::open(&package.path).with_context(|| format!("couldn't read {}", package.path.display()))?;
    let of = from.metadata()?.len();
    say(&Say::Line(Line::SettingUp { sent: 0, of }));
    let mut command = crate::race::ssh("ssh", host, SET_UP, &["-o", "BatchMode=yes"]);
    let mut child = command.stdout(Stdio::null()).stderr(Stdio::piped()).spawn().context("ssh couldn't be started")?;
    let mut to = child.stdin.take().context("no way to it")?;
    let mut errors = child.stderr.take().context("nothing said by it")?;
    let said = std::thread::spawn(move || heard(&mut errors));
    *lock(setting) = Some(child);
    let (mut sent, mut told) = (0u64, 0u64);
    let mut piece = vec![0; PIECE];
    loop {
        let n = from.read(&mut piece)?;
        if n == 0 || stopped.load(Ordering::Acquire) {
            break;
        }
        // (Its end, when it ends or is stopped, is seen as it's waited for.)
        if to.write_all(&piece[..n]).is_err() {
            break;
        }
        sent += n as u64;
        // (Told at each hundredth, no more often.)
        if (sent * 100 / of.max(1)) > told {
            told = sent * 100 / of.max(1);
            say(&Say::Line(Line::SettingUp { sent, of }));
        }
    }
    drop(to);
    let mut child = lock(setting).take().context("stopped")?;
    if stopped.load(Ordering::Acquire) {
        let _ = child.kill();
    }
    let status = child.wait()?;
    let said = said.join().unwrap_or_default();
    if !status.success() {
        let last = said.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or_default();
        if last.is_empty() {
            bail!("{status}");
        }
        bail!("{last}");
    }
    Ok(())
}

/// Says in a notification why `host` couldn't be set up.
fn couldnt_set_up(host: &str, why: &str) {
    let notifier = Notifier::with_events("Olo Remote", "olo-remote", |_| {});
    notifier.show(None, Shown::new(olo_kit::tr!("Olo couldn’t be set up on {}", host_name(host))).body(why).kind(NoteKind::Error));
    notifier.sync(Duration::from_secs(5));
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
        let app = clean(&note.app, NAME);
        let app = if app.is_empty() { host_name(&self.host).to_owned() } else { olo_kit::tr!("{} on {}", app, host_name(&self.host)) };
        // (A program new to it past so many is shown as the computer's.)
        let app = if self.by.contains_key(&app) || self.by.len() < SENDERS { app } else { host_name(&self.host).to_owned() };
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
        let mut shown = Shown::new(clean(&note.title, NAME)).body(note.body.chars().filter(|c| *c == '\n' || !c.is_control()).take(TEXT).collect::<String>());
        let icon = icon_name(&note.icon);
        if !icon.is_empty() {
            shown = shown.icon(icon);
        }
        if note.urgent {
            shown = shown.kind(NoteKind::Error);
        }
        for (key, label) in note.actions.into_iter().take(8) {
            shown = shown.action(clean(&key, NAME), clean(&label, NAME));
        }
        let mut ids = lock(&sender.ids);
        let before = ids.iter().find(|(there, _)| *there == note.id).map(|(_, here)| *here);
        let here = sender.notifier.show(before, shown);
        if before.is_none() {
            // (The oldest is forgotten: still shown, but nobody's there.)
            if ids.len() >= NOTES {
                ids.remove(0);
            }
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
