//! Tells the Deskbar of another computer about this one, for as long as it
//! listens (`olo_system::far`): this build, the applications here, what
//! runs, the desktop folder, what its widgets measure, and notifications.
//! Nothing is read or sent while nothing changes.

use std::{
    collections::HashMap,
    io::{BufRead as _, Write as _},
    path::{Path, PathBuf},
    sync::mpsc::{self, RecvTimeoutError},
    time::{Duration, Instant},
};

use olo_protocol::deskbar::Widget;
use olo_system::{
    far::{App, Ask, FarFile, Say},
    meters::{self, Reader},
};
use olo_xdg::{apps::OUR_APPS, desktop_entry::DesktopEntry};

use crate::{notes::Notes, sessions};

/// A change is told once no other has come for this long.
const SETTLE: Duration = Duration::from_millis(200);

/// How many of the desktop folder's files are told of, at most.
const FILES: usize = 500;

enum Look {
    Apps,
    Running,
    Desktop,
}

pub fn serve(folder: &Path) -> anyhow::Result<()> {
    say(&Say::Hello { build: build() });
    let (look, looks) = mpsc::channel();
    // (Asked for first, so that nothing is missed in between.)
    let watches = {
        let (running, apps, desktop) = (look.clone(), look.clone(), look.clone());
        (
            olo_kit::watch::watch_dir_entries([folder.to_owned()], &[], move |_| drop(running.send(Look::Running))),
            olo_kit::watch::watch(olo_xdg::desktop_entry::app_dirs(), move |_| drop(apps.send(Look::Apps))),
            olo_kit::watch::watch_dir_entries([desktop_folder()], &[], move |_| drop(desktop.send(Look::Desktop))),
        )
    };
    let (read, widgets) = mpsc::channel();
    let its = folder.to_owned();
    std::thread::Builder::new().name("looks".into()).spawn(move || answer(&looks, &its))?;
    std::thread::Builder::new().name("reads".into()).spawn(move || measure(&widgets))?;
    let notes = Notes::take();
    say(&Say::Sources(meters::sources()));
    for line in std::io::stdin().lock().lines() {
        match serde_json::from_str(&line?)? {
            Ask::Look => {
                let _ = look.send(Look::Running);
                let _ = look.send(Look::Desktop);
            }
            Ask::Read(widgets) => drop(read.send(widgets)),
            Ask::Chose(id, action) => notes.iter().for_each(|n| n.chose(id, &action)),
            Ask::Gone(id) => notes.iter().for_each(|n| n.gone(id)),
            // (The other computer's own to do.)
            Ask::SetUp | Ask::StopSetUp => {}
        }
    }
    drop(watches);
    Ok(())
}

/// Says something to the computer that listens. If it doesn't any more,
/// this has nothing left to do.
pub fn say(what: &Say) {
    let line = serde_json::to_string(what).expect("what is said is plain data");
    let mut out = std::io::stdout().lock();
    if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
        std::process::exit(0);
    }
}

/// This build of Olo's programs, as `pack.sh` wrote it beside them (the
/// programs run as the loader in `olo-host/lib`): empty for one not packed.
pub fn build() -> String {
    let Some(beside) = std::env::current_exe().ok().and_then(|me| Some(me.parent()?.to_owned())) else { return String::new() };
    [beside.join("BUILD"), beside.join("../BUILD")].iter().find_map(|at| std::fs::read_to_string(at).ok()).map(|b| b.trim().to_owned()).unwrap_or_default()
}

fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_default()
}

fn desktop_folder() -> PathBuf {
    home().join("Desktop")
}

/// What the desktop folder holds, but what's hidden.
fn desktop() -> Say {
    let mut files: Vec<FarFile> = std::fs::read_dir(desktop_folder())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok().filter(|n| !n.starts_with('.'))?;
            // (A link is said as what it leads to.)
            let its = std::fs::metadata(entry.path()).or_else(|_| entry.metadata()).ok()?;
            let modified = its.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs());
            Some(FarFile { name, dir: its.is_dir(), size: its.len(), mode: std::os::unix::fs::PermissionsExt::mode(&its.permissions()), modified })
        })
        .take(FILES)
        .collect();
    files.sort_by(|a, b| a.name.cmp(&b.name));
    Say::Desktop { home: home().to_string_lossy().into_owned(), files }
}

fn answer(looks: &mpsc::Receiver<Look>, folder: &Path) {
    let (mut apps, mut running, mut files) = (true, true, true);
    loop {
        if std::mem::take(&mut apps) {
            say(&Say::Apps(installed()));
        }
        if std::mem::take(&mut running) {
            say(&Say::Running(sessions::list(folder)));
        }
        if std::mem::take(&mut files) {
            say(&desktop());
        }
        let Ok(mut next) = looks.recv() else { return };
        loop {
            match next {
                Look::Apps => apps = true,
                Look::Running => running = true,
                Look::Desktop => files = true,
            }
            match looks.recv_timeout(SETTLE) {
                Ok(another) => next = another,
                Err(_) => break,
            }
        }
    }
}

/// Olo's applications that came with this, then the others here that have
/// windows.
fn installed() -> Vec<App> {
    let beside: Option<PathBuf> = std::env::current_exe().ok().and_then(|me| Some(me.parent()?.to_owned()));
    let ours = OUR_APPS
        .iter()
        .filter(|(program, ..)| beside.as_ref().is_some_and(|folder| folder.join(program).exists()))
        .map(|(program, name, icon)| App { id: (*program).into(), name: (*name).into(), icon: (*icon).into(), categories: Vec::new(), command: vec![(*program).into()] });
    ours.chain(olo_xdg::desktop_entry::all().into_iter().filter_map(other)).collect()
}

fn other(entry: DesktopEntry) -> Option<App> {
    let command = entry.command().and_then(|c| shlex::split(&c)).filter(|words| !words.is_empty())?;
    let program = command[0].rsplit('/').next().unwrap_or_default();
    // (One that needs a terminal has none here; and those of an Olo
    // installed here are of another build than this.)
    let hidden = entry.no_display || entry.terminal || program.starts_with("olo-");
    let there = |program: &str| if program.contains('/') { Path::new(program).exists() } else { olo_xdg::find_program(program).is_some() };
    if hidden || !there(&command[0]) || !entry.try_exec.as_deref().is_none_or(there) {
        return None;
    }
    Some(App { id: entry.id, name: entry.name, icon: entry.icon.unwrap_or_default(), categories: entry.categories, command })
}

/// Reads what the widgets measure, each when it's due. With none, it waits
/// to be asked.
fn measure(asked: &mpsc::Receiver<Vec<Widget>>) {
    let mut reading: Vec<(Widget, Reader, Instant)> = Vec::new();
    loop {
        let next = match reading.iter().map(|(_, _, due)| *due).min() {
            None => asked.recv().map_err(|_| RecvTimeoutError::Disconnected),
            Some(due) => asked.recv_timeout(due.saturating_duration_since(Instant::now())),
        };
        match next {
            Ok(widgets) => {
                let mut before: HashMap<u32, (Widget, Reader, Instant)> = reading.drain(..).map(|r| (r.0.id, r)).collect();
                reading = widgets
                    .into_iter()
                    .map(|w| match before.remove(&w.id) {
                        Some((was, reader, due)) if was.measure == w.measure && was.every_ms == w.every_ms => (w, reader, due),
                        _ => (w, Reader::new(), Instant::now()),
                    })
                    .collect();
            }
            Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {
                let now = Instant::now();
                let mut read = Vec::new();
                for (widget, reader, due) in reading.iter_mut().filter(|(_, _, due)| *due <= now) {
                    read.extend(reader.read(&widget.measure).map(|r| (widget.id, r)));
                    // (Late, from now: they don't bunch up.)
                    *due = (*due + widget.every()).max(now);
                }
                if !read.is_empty() {
                    say(&Say::Readings(read));
                }
            }
        }
    }
}
