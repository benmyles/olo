//! Launchers in a folder: `.desktop` files, such as the ones Chrome puts
//! on the desktop for its web apps. Views show each one as the application
//! it starts, with that application's name and icon, and its actions
//! follow Open in the item's menu. Edit Name changes the name it shows.
//! Opening one starts it, after asking first when Olo can't vouch for
//! what it runs (`olo_xdg::launcher`). A launcher whose program is gone
//! is drawn as a broken link is, and opening it names the program.

use std::{collections::HashSet, path::Path, sync::Arc};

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

/// The launcher in the file at `path` (named `name`), if it is one. It
/// reads the file and looks for its icon and program: for a worker, as a
/// folder is listed.
pub(crate) fn read(path: &Path, name: &str) -> Option<Arc<Launcher>> {
    if !name.ends_with(".desktop") {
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

/// Opens launcher `e`, or its action `action`. A trusted launcher
/// (`olo_xdg::launcher::trusted`) starts at once. Any other shows its
/// command and asks first, and Launch trusts it from then on. One whose
/// program is gone says so. It reads files and starts a program, so it
/// runs on a worker, with `e` read just before.
pub(crate) fn open(e: &Entry, action: Option<&str>) {
    let Some(l) = &e.launcher else { return };
    let name = l.entry.name.clone();
    if let Some(program) = &l.missing {
        crate::fs::cannot_open(format!("{}\n\n{}", olo_kit::tr!("“{}” can’t be opened.", name), olo_kit::tr!("The program it runs isn’t on this computer: {}.", program)));
        return;
    }
    if xl::trusted(&l.entry) {
        launch(&l.entry, action);
        return;
    }
    let command = xl::command_text(&l.entry, action).unwrap_or_default();
    // (The command goes on a list line of its own, so a long one wraps
    // under itself instead of running into the sentences around it. The
    // advice follows a paragraph below.)
    let text = format!(
        "{}\n\n{}\n• {command}\n\n{}",
        olo_kit::tr!("Launch “{}”?", name),
        olo_kit::tr!("It isn’t one of your installed applications, and it runs:"),
        olo_kit::tr!("Launch it only if you know where it came from. After that it opens without asking, until what it runs changes.")
    );
    let (entry, action) = (l.entry.clone(), action.map(str::to_owned));
    // (The labels are given in English, as for every alert. The alert
    // translates them, and it maps Escape to Cancel by that name.)
    let _ = olo_kit::widgets::open_app_alert("Tracker", "warning", &text, &["Cancel", "Launch"], move |choice| {
        if choice != Some(1) {
            return;
        }
        if let Err(e) = xl::trust(&entry) {
            tracing::warn!("keeping {} as trusted: {e}", entry.path.display());
        }
        launch(&entry, action.as_deref());
    });
}

fn launch(entry: &DesktopEntry, action: Option<&str>) {
    if let Err(e) = xl::launch(entry, action) {
        crate::fs::cannot_open(olo_kit::tr!("Couldn’t launch “{}”: {}", entry.name, e));
    }
}

/// Sets the name the launcher at `path` shows (Edit Name on a launcher).
/// The file keeps its own name.
pub fn set_name(path: &Path, name: &str) -> std::io::Result<()> {
    xl::set_name(path, name)
}
