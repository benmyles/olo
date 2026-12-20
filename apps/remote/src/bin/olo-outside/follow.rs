//! Tells the Deskbar of another computer about this one, for as long as it
//! listens (`olo_system::far`): the applications here, what runs, what its
//! widgets measure, and notifications. Nothing is read or sent while nothing
//! changes.

use std::{
    collections::HashMap,
    io::{BufRead as _, Write as _},
    path::{Path, PathBuf},
    sync::mpsc::{self, RecvTimeoutError},
    time::{Duration, Instant},
};

use olo_protocol::deskbar::Widget;
use olo_system::{
    far::{App, Ask, Say},
    meters::{self, Reader},
};
use olo_xdg::{apps::OUR_APPS, desktop_entry::DesktopEntry};

use crate::{notes::Notes, sessions};

/// A change is told once no other has come for this long.
const SETTLE: Duration = Duration::from_millis(200);

enum Look {
    Apps,
    Running,
}

pub fn serve(folder: &Path) -> anyhow::Result<()> {
    let (look, looks) = mpsc::channel();
    // (Asked for first, so that nothing is missed in between.)
    let watches = {
        let (running, apps) = (look.clone(), look.clone());
        (
            olo_kit::watch::watch_dir_entries([folder.to_owned()], &[], move |_| drop(running.send(Look::Running))),
            olo_kit::watch::watch(olo_xdg::desktop_entry::app_dirs(), move |_| drop(apps.send(Look::Apps))),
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
            Ask::Look => drop(look.send(Look::Running)),
            Ask::Read(widgets) => drop(read.send(widgets)),
            Ask::Chose(id, action) => notes.iter().for_each(|n| n.chose(id, &action)),
            Ask::Gone(id) => notes.iter().for_each(|n| n.gone(id)),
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

fn answer(looks: &mpsc::Receiver<Look>, folder: &Path) {
    let (mut apps, mut running) = (true, true);
    loop {
        if std::mem::take(&mut apps) {
            say(&Say::Apps(installed()));
        }
        if std::mem::take(&mut running) {
            say(&Say::Running(sessions::list(folder)));
        }
        let Ok(mut next) = looks.recv() else { return };
        loop {
            match next {
                Look::Apps => apps = true,
                Look::Running => running = true,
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
