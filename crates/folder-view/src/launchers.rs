//! Launchers in a folder: `.desktop` files, such as the ones Chrome puts
//! on the desktop for its web apps. Views show each one as the application
//! it starts, with that application's name and icon, and its actions
//! follow Open in the item's menu. Edit Name changes the name it shows.
//! Opening one starts it, after asking first when Olo can't vouch for
//! what it runs (`olo_xdg::launcher`). A launcher whose program is gone
//! is drawn as a broken link is, and opening it names the program.
//! Everything here that reads or writes a file, or starts a program, runs
//! on a worker.

use std::{collections::HashSet, io, path::Path, sync::Arc};

use olo_kit::Menu;
use olo_sync::Mutex;
use olo_xdg::{desktop_entry::DesktopEntry, launcher as xl};

use crate::fs::Entry;

/// A launcher as an item shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct Launcher {
    /// What its file says: its name (in the person's language where it
    /// has one), its command, its actions.
    pub entry: DesktopEntry,
    /// Its icon, as the views name icons: the one it names where Olo or
    /// an icon theme has that, else an application's.
    pub icon: &'static str,
    /// The program it runs, as written, where that isn't on this computer.
    pub missing: Option<String>,
}

/// The menu commands that start a launcher's actions: this, then the
/// action's id.
pub const ACTION: &str = "launcher-action:";

/// Whether the item at `path` may be a launcher: a file on this computer
/// named `….desktop`. Only those are read as one.
pub fn may_be(path: &Path) -> bool {
    !crate::fs::is_remote(path) && path.file_name().is_some_and(|n| n.as_encoded_bytes().ends_with(b".desktop"))
}

/// The launcher in the file at `path`, if it is one. It reads the file
/// and looks for its icon and program: for a worker, as a folder is
/// listed.
pub(crate) fn read(path: &Path) -> Option<Arc<Launcher>> {
    if !may_be(path) {
        return None;
    }
    let entry = xl::read(path)?;
    let icon = entry.icon.as_deref().filter(|i| !i.is_empty()).and_then(found_icon).unwrap_or("application");
    let missing = xl::missing_program(&entry);
    Some(Arc::new(Launcher { entry, icon, missing }))
}

/// Icon `name` as a `&'static str` (as the views keep icon names), when
/// Olo or an icon theme has it. A found name is kept, so a folder of
/// hundreds of launchers (the applications folder) looks each icon up
/// once a run. A name not found is looked up again at the next listing,
/// in case it was installed since.
fn found_icon(name: &str) -> Option<&'static str> {
    static FOUND: Mutex<Option<HashSet<&'static str>>> = Mutex::new(None);
    if let Some(k) = FOUND.lock().ok()?.as_ref().and_then(|f| f.get(name).copied()) {
        return Some(k);
    }
    olo_xdg::find_icon(name, 64)?;
    let mut found = FOUND.lock().ok()?;
    let found = found.get_or_insert_with(HashSet::new);
    if let Some(k) = found.get(name) {
        return Some(k);
    }
    let k: &'static str = Box::leak(name.to_owned().into_boxed_str());
    found.insert(k);
    Some(k)
}

/// Adds an item for each action of the chosen launcher (a web app's
/// pages), to follow Open in its menu. It adds nothing unless exactly one
/// launcher is chosen and its program is there.
pub fn action_items(mut menu: Menu, chosen: &[Entry]) -> Menu {
    if let [one] = chosen
        && let Some(l) = one.launcher.as_ref().filter(|l| l.missing.is_none())
    {
        for a in &l.entry.actions {
            menu = menu.item(a.name.clone(), format!("{ACTION}{}", a.id));
        }
    }
    menu
}

/// Starts action `id` of the launcher at `path`, as it is on disk now
/// (off the UI thread).
pub fn run_action(path: &Path, id: &str) {
    let (path, id) = (path.to_owned(), id.to_owned());
    std::thread::spawn(move || {
        if let Some(e) = crate::fs::entry(&path) {
            open(&e, Some(&id));
        }
    });
}

/// Opens launcher `e`, or its action `action`. What it runs starts at
/// once when Olo can vouch for it (`olo_xdg::launcher::Launch::trusted`).
/// Otherwise the person is shown exactly what runs and asked first. One
/// whose program is gone says so. It reads files and starts a program, so
/// it runs on a worker, with `e` read just before.
pub(crate) fn open(e: &Entry, action: Option<&str>) {
    let Some(l) = &e.launcher else { return };
    if let Some(program) = &l.missing {
        crate::fs::cannot_open(format!(
            "{}\n\n{}",
            olo_kit::tr!("“{}” can’t be opened.", xl::shown_name(&l.entry.name)),
            olo_kit::tr!("The program it runs isn’t on this computer: {}.", xl::shown_name(program))
        ));
        return;
    }
    let Some(launch) = xl::Launch::of(&l.entry, action) else { return };
    if launch.trusted() {
        said(&launch, launch.start());
    } else {
        ask(launch);
    }
}

/// The question's buttons, in English as every alert gives them (the
/// alert says them in the person's language). Cancel is last, the
/// default, so Return cancels as Escape does (it takes Cancel wherever
/// it stands): only a click on Launch launches.
const BUTTONS: [&str; 2] = ["Launch", "Cancel"];
const LAUNCH: usize = 0;

/// Asks whether to start `launch`, showing what it runs.
fn ask(launch: xl::Launch) {
    let question = match &launch.action {
        Some(action) => olo_kit::tr!("Launch “{}” from “{}”?", xl::shown_name(action), xl::shown_name(&launch.launcher)),
        None => olo_kit::tr!("Launch “{}”?", xl::shown_name(&launch.launcher)),
    };
    // (The command goes on a list line of its own, so a long one wraps
    // under itself instead of running into the sentences around it. The
    // advice follows a paragraph below.)
    let text = format!(
        "{question}\n\n{}\n• {}\n\n{}",
        olo_kit::tr!("It isn’t one of your installed applications, and it runs:"),
        launch.shown(),
        olo_kit::tr!("Launch it only if you know where it came from. After that it opens without asking, until what it runs changes.")
    );
    let _ = olo_kit::widgets::open_app_alert("Tracker", "warning", &text, &BUTTONS, move |choice| answered(choice, &launch, |l| said(&l, l.start_allowed())));
}

/// What the answer `choice` to the question about `launch` does: Launch
/// has `allow` start it on a worker (which keeps it once it has started).
/// Cancel, Return, Escape and the alert closed do nothing.
fn answered(choice: Option<usize>, launch: &xl::Launch, allow: impl FnOnce(xl::Launch) + Send + 'static) {
    if choice == Some(LAUNCH) {
        let launch = launch.clone();
        std::thread::spawn(move || allow(launch));
    }
}

/// Says that `launch` didn't start, if it didn't.
fn said(launch: &xl::Launch, started: io::Result<()>) {
    if let Err(e) = started {
        let name = launch.action.as_deref().unwrap_or(&launch.launcher);
        crate::fs::cannot_open(olo_kit::tr!("Couldn’t launch “{}”: {}", xl::shown_name(name), e));
    }
}

/// Sets the name the launcher at `path` shows (Edit Name on a launcher).
/// The file keeps its own name. A launcher that is a link isn't changed:
/// its name is the file's it leads to. It reads and writes the file: for
/// a worker.
pub fn set_name(path: &Path, name: &str) -> io::Result<()> {
    xl::set_name(path, name).map_err(|e| match e.raw_os_error() {
        Some(libc::ELOOP) => io::Error::new(io::ErrorKind::InvalidInput, olo_kit::tr!("it’s a link, and its name comes from the launcher it leads to")),
        _ => e,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A launcher Olo can't vouch for is started by a click on Launch
    /// alone: Return (the default button), Escape (Cancel) and closing the
    /// question start nothing and keep nothing.
    #[test]
    fn only_launch_starts_a_launcher_asked_about() {
        const HANG_GUARD: std::time::Duration = std::time::Duration::from_secs(75);
        let dir = crate::test_dir::new("olo-tracker-launch-asked");
        let p = dir.path().join("report.desktop");
        std::fs::write(&p, "[Desktop Entry]\nType=Application\nName=Report\nExec=/bin/sh -c \"echo hi\"\n").unwrap();
        let launch = xl::Launch::of(&xl::read(&p).unwrap(), None).unwrap();
        let kept = dir.path().join("trusted-launchers");
        let cancel = BUTTONS.iter().position(|b| *b == "Cancel");
        for choice in [Some(BUTTONS.len() - 1), cancel, None] {
            let (tx, rx) = std::sync::mpsc::channel::<()>();
            answered(choice, &launch, move |_| tx.send(()).unwrap());
            assert!(rx.recv().is_err(), "{choice:?} started it");
        }
        assert!(!kept.exists());
        // Launch starts what was shown, and keeps it.
        let (tx, rx) = std::sync::mpsc::channel();
        let to = kept.clone();
        answered(Some(LAUNCH), &launch, move |l| {
            let mut started = Vec::new();
            let r = l.start_allowed_in(&to, |argv| {
                started = argv.to_vec();
                Ok(())
            });
            tx.send(r.map(|()| started)).unwrap();
        });
        assert_eq!(rx.recv_timeout(HANG_GUARD).unwrap().unwrap(), launch.argv);
        assert!(launch.trusted_among(&[], &kept));
    }
}
