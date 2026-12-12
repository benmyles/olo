//! The applications the Shelf shows: those the person keeps on it (one of
//! Olo's own by its program, an installed one by its desktop entry, a
//! launcher or an AppImage by its file), and how each is named, drawn,
//! matched to its windows and started. Apps start as Deskbar starts
//! them: an installed one through `olo_protocol::launch`, so app_server
//! can bring forward a copy that is already running, one of Olo's own by
//! its program, and an AppImage as Deskbar's menu runs it. A launcher
//! opens as Tracker opens it (`olo_folder_view::launchers`).

use std::{
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

use olo_folder_view::launchers;
use olo_protocol::WindowInfo;
use olo_xdg::{
    apps::{OUR_APPS, new_window_app, our_app},
    desktop_entry::{self, DesktopEntry},
    launcher,
    open::Handler,
};
use serde::{Deserialize, Serialize};

/// An application kept on the Shelf, or a spacer between them, as
/// `shelf.json` keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Item {
    /// One of Olo's own, by its program ("olo-terminal").
    Ours(String),
    /// An installed application, by its desktop entry's id.
    Entry(String),
    /// A launcher (a `.desktop` file outside the applications folders)
    /// or an AppImage in `~/AppImages`, by its path.
    File(PathBuf),
    /// A gap as wide as an icon, put among the kept apps by the person
    /// (`"spacer"`). No app is its.
    Spacer,
    /// A gap half as wide (`"small_spacer"`), as macOS's small spacer.
    SmallSpacer,
}

/// How wide a spacer is: an icon's width, or half of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Space {
    Full,
    Half,
}

impl Space {
    /// A spacer this wide, as `shelf.json` keeps it.
    pub fn item(self) -> Item {
        match self {
            Space::Full => Item::Spacer,
            Space::Half => Item::SmallSpacer,
        }
    }
}

impl Item {
    /// Its key among the Shelf's icons.
    pub fn key(&self) -> String {
        match self {
            Item::Ours(bin) => format!("ours:{bin}"),
            Item::Entry(id) => format!("entry:{id}"),
            Item::File(path) => format!("file:{}", path.display()),
            // (Not one of a kind: the Shelf keys each by its place.)
            Item::Spacer | Item::SmallSpacer => "spacer".to_owned(),
        }
    }

    /// How wide it is, if it is a spacer.
    pub fn space(&self) -> Option<Space> {
        match self {
            Item::Spacer => Some(Space::Full),
            Item::SmallSpacer => Some(Space::Half),
            _ => None,
        }
    }
}

/// The app id the windows of Olo's program `bin` have: Olo's Chrome
/// launcher's are Chrome's own.
pub fn ours_app_id(bin: &str) -> String {
    match bin {
        "olo-chrome" => "google-chrome".to_owned(),
        _ => olo_xdg::apps::app_id_of(bin).unwrap_or_else(|| bin.to_owned()),
    }
}

/// What a launcher or an AppImage the Shelf keeps is, read off the UI
/// thread (`resolve_file`).
#[derive(Clone, Debug)]
pub enum FileApp {
    /// As Tracker shows it: by its own name and icon only once Olo can
    /// vouch for what it runs (pull request #21), else by its file's name.
    Launcher(Arc<launchers::Launcher>),
    AppImage(olo_appimage::AppImage),
}

/// Reads what `path` is, a launcher checked against `permissions` or an
/// AppImage. Reads files: on a worker.
pub fn resolve_file(path: &Path, permissions: &OnceLock<launcher::Permissions>) -> Option<FileApp> {
    if launchers::may_be(path) {
        return launchers::read(path, permissions).map(FileApp::Launcher);
    }
    olo_appimage::info(path).map(FileApp::AppImage)
}

/// Whether a file dragged in can be kept on the Shelf, by its path alone,
/// as the drag comes: a launcher, or an AppImage in `~/AppImages`, the
/// folder whose AppImages Deskbar's menu runs.
pub fn keepable(path: &Path) -> bool {
    launchers::may_be(path) || (path.parent() == Some(olo_appimage::dir().as_path()) && path.extension().is_some_and(|x| x.eq_ignore_ascii_case("appimage")))
}

/// What the Shelf knows to tell apps apart: the installed entries and the
/// launchers and AppImages it keeps, as read.
pub struct Known<'a> {
    pub entries: &'a [DesktopEntry],
    pub files: &'a std::collections::HashMap<PathBuf, Option<FileApp>>,
}

impl Known<'_> {
    fn entry(&self, id: &str) -> Option<&DesktopEntry> {
        self.entries.iter().find(|e| e.id == id)
    }

    /// Whether a window with app id `app_id` is `item`'s.
    pub fn is(&self, item: &Item, app_id: &str) -> bool {
        if app_id.is_empty() {
            return false;
        }
        match item {
            Item::Ours(bin) => ours_app_id(bin) == app_id,
            Item::Entry(id) => match self.entry(id) {
                Some(e) => desktop_entry::find_among(std::slice::from_ref(e), app_id).is_some(),
                None => id == app_id,
            },
            // (A launcher Olo can't vouch for has started nothing yet, and
            // claims no other app's windows.)
            Item::File(path) => match self.files.get(path) {
                Some(Some(FileApp::Launcher(l))) => l.application_name().is_some() && desktop_entry::find_among(std::slice::from_ref(&l.entry), app_id).is_some(),
                Some(Some(FileApp::AppImage(a))) => a.id.as_deref() == Some(app_id) || a.wm_class.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(app_id)) || a.seen.iter().any(|s| s == app_id),
                _ => false,
            },
            Item::Spacer | Item::SmallSpacer => false,
        }
    }

    /// What to call `item` and its icon (a name Olo's icons have, a theme
    /// icon's or a file's path).
    pub fn named(&self, item: &Item) -> (String, String) {
        match item {
            Item::Ours(bin) => match our_app(&ours_app_id(bin)).or_else(|| our_app(bin.trim_start_matches("olo-"))) {
                Some((name, icon)) => (name.to_owned(), icon.to_owned()),
                None => (bin.clone(), "application".to_owned()),
            },
            Item::Entry(id) => match self.entry(id) {
                Some(e) => (e.name.clone(), e.icon.clone().unwrap_or_else(|| "application".to_owned())),
                None => (id.rsplit('.').next().unwrap_or(id).to_owned(), "application".to_owned()),
            },
            Item::File(path) => match self.files.get(path) {
                Some(Some(FileApp::Launcher(l))) => (l.label.clone(), l.icon.to_string()),
                Some(Some(FileApp::AppImage(a))) => (a.name.clone(), a.icon.as_ref().map_or_else(|| "application".to_owned(), |p| p.display().to_string())),
                _ if launchers::may_be(path) => (launcher::shown_name(&path.file_name().unwrap_or_default().to_string_lossy()), "application".to_owned()),
                _ => (olo_appimage::name_of_file(path), "application".to_owned()),
            },
            Item::Spacer | Item::SmallSpacer => ("Spacer".to_owned(), String::new()),
        }
    }

    /// What a running app no one keeps is called, and its icon.
    pub fn running_named(&self, app_id: &str, title: &str) -> (String, String) {
        let entry = if our_app(app_id).is_some() { None } else { desktop_entry::find_among(self.entries, app_id) };
        let (name, icon) = olo_xdg::apps::app_name(app_id, entry);
        let name = if name.is_empty() { title.to_owned() } else { name };
        (name, icon.unwrap_or_else(|| "application".to_owned()))
    }

    /// The item a running app is kept as, from one of its windows: one of
    /// Olo's own by its program, another by its installed entry.
    pub fn item_of(&self, app_id: &str) -> Option<Item> {
        if let Some((bin, _, _)) = OUR_APPS.iter().find(|(bin, _, _)| ours_app_id(bin) == app_id) {
            return Some(Item::Ours((*bin).to_owned()));
        }
        if app_id == "olo.preferences" {
            return Some(Item::Ours("olo-preferences".to_owned()));
        }
        desktop_entry::find_among(self.entries, app_id).map(|e| Item::Entry(e.id.clone()))
    }

    /// Who opens files dropped on `item`: the app itself, as Open With
    /// names it.
    pub fn handler(&self, item: &Item) -> Option<Handler> {
        match item {
            Item::Ours(bin) => OUR_APPS.iter().map(|(b, _, _)| *b).chain(["olo-preferences"]).find(|b| *b == bin.as_str()).map(Handler::Ours),
            Item::Entry(id) => self.entry(id).filter(|e| e.takes_files()).map(|e| Handler::Entry(Box::new(e.clone()))),
            Item::File(_) | Item::Spacer | Item::SmallSpacer => None,
        }
    }

    /// The file to show in Tracker for `item`: its launcher, its
    /// AppImage or its entry's file (none for Olo's own).
    pub fn file_of(&self, item: &Item) -> Option<PathBuf> {
        match item {
            Item::Ours(_) | Item::Spacer | Item::SmallSpacer => None,
            Item::Entry(id) => self.entry(id).map(|e| e.path.clone()),
            Item::File(path) => Some(path.clone()),
        }
    }

    /// Starts `item`, as Deskbar's menu starts it. Starts a process (in
    /// a systemd scope of its own, for an installed app) and asks
    /// app_server for a launch token: on a worker.
    pub fn launch(&self, item: &Item) {
        let started = match item {
            Item::Ours(bin) => olo_xdg::spawn_detached(bin),
            Item::Entry(id) => match self.entry(id) {
                Some(e) => olo_protocol::launch::desktop(e, olo_protocol::launch::Mode::Normal),
                None => Err(std::io::Error::other("not installed")),
            },
            // (Tracker's way: it reads the launcher again, starts what it
            // runs if Olo can vouch for it, else shows it and asks, and
            // says what went wrong itself.)
            Item::File(path) if launchers::may_be(path) => {
                launchers::open_path(path);
                return;
            }
            Item::File(path) => olo_appimage::launch(path),
            Item::Spacer | Item::SmallSpacer => return,
        };
        if let Err(e) = started {
            tracing::warn!("starting {}: {e}", item.key());
        }
    }

    /// Another window of `item`, running with windows of app id `app`:
    /// Olo's apps that open one are asked for it (`--new-window`), a
    /// Chromium browser by its own flag, and any other program by running
    /// it again, as Deskbar's New Window does. On a worker.
    pub fn another(&self, item: &Item, app: &str) {
        if new_window_app(app) {
            olo_kit::instance::forward(app, &["--new-window".to_owned()]);
            return;
        }
        let entry = match item {
            Item::Entry(id) => self.entry(id).cloned(),
            Item::Ours(_) | Item::File(_) | Item::Spacer | Item::SmallSpacer => None,
        };
        if let Some(e) = entry
            && olo_protocol::app_keys::CHROMIUM_APPS.contains(&app)
        {
            if let Err(err) = olo_protocol::launch::desktop(&e, olo_protocol::launch::Mode::NewWindow) {
                tracing::warn!("another window of {app}: {err}");
            }
            return;
        }
        self.launch(item);
    }
}

/// The key a running app no one keeps goes by: its app id, else its
/// process, else the window.
pub fn team_key(w: &WindowInfo) -> String {
    if !w.app_id.is_empty() {
        format!("app:{}", w.app_id)
    } else if let Some(pid) = w.pid {
        format!("pid:{pid}")
    } else {
        format!("win:{}", w.id)
    }
}

/// The apps the Shelf keeps the first time it starts, each only if it is
/// installed.
pub const STARTERS: &[&str] = &["olo-tracker", "olo-terminal", "olo-chrome", "olo-mail", "olo-calendar", "olo-todo", "olo-preferences"];

/// [`STARTERS`] that are installed. Searches PATH: on a worker.
pub fn starters() -> Vec<Item> {
    STARTERS.iter().filter(|bin| olo_xdg::find_program(bin).is_some()).map(|bin| Item::Ours((*bin).to_owned())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Chrome web app kept as its installed entry (the
    /// `chrome-ID-Default.desktop` Chrome writes into the applications
    /// folder) gets the running dot whichever app id its windows have
    /// (Chrome's on Wayland is the entry's name, on X11 `crx_ID`), and
    /// Chrome's own windows don't light it.
    #[test]
    fn web_app_entry_owns_its_windows() {
        let id = "kjgfgldnnfoeklkmfkjfagphfepbbdan";
        let dir = crate::test_dir::new("olo-shelf-web-app");
        let path = dir.path().join(format!("chrome-{id}-Default.desktop"));
        std::fs::write(
            &path,
            format!(
                "#!/usr/bin/env xdg-open\n[Desktop Entry]\nVersion=1.0\nTerminal=false\nType=Application\nName=Weather Web\nExec=/opt/google/chrome/google-chrome --profile-directory=Default --app-id={id}\nIcon=chrome-{id}-Default\nStartupWMClass=crx_{id}\n"
            ),
        )
        .unwrap();
        let entries = vec![desktop_entry::parse_file(&path).expect("Chrome's entry")];
        let files = std::collections::HashMap::new();
        let known = Known { entries: &entries, files: &files };
        let item = Item::Entry(entries[0].id.clone());
        assert!(known.is(&item, &format!("chrome-{id}-Default")));
        assert!(known.is(&item, &format!("crx_{id}")));
        assert!(!known.is(&item, "google-chrome"));
    }

    /// A launcher kept on the Shelf shows as Tracker shows it (pull
    /// request #21). Until Olo can vouch for what it runs, it goes by its
    /// file's name and the application icon and claims no app's windows,
    /// so a launcher can't pass itself off as another app. Once the person
    /// has allowed what it runs, it shows by its own name and owns its
    /// windows.
    #[test]
    fn a_launcher_is_named_only_once_vouched_for() {
        let dir = crate::test_dir::new("olo-shelf-launcher");
        let path = dir.path().join("weather.desktop");
        std::fs::write(&path, "[Desktop Entry]\nType=Application\nName=Files\nExec=/bin/true --weather\nIcon=system-file-manager\nStartupWMClass=org.example.Weather\n").unwrap();
        let kept = dir.path().join("trusted-launchers");
        let shown = || {
            let permissions = OnceLock::new();
            let _ = permissions.set(launcher::Permissions::from_entries(&[], &kept));
            let files = std::collections::HashMap::from([(path.clone(), resolve_file(&path, &permissions))]);
            let known = Known { entries: &[], files: &files };
            let item = Item::File(path.clone());
            let (name, icon) = known.named(&item);
            (name, icon, known.is(&item, "org.example.Weather"))
        };
        assert_eq!(shown(), ("weather.desktop".to_owned(), "application".to_owned(), false));
        launcher::Launch::of(&launcher::read(&path).expect("a launcher"), None).expect("a command").start_allowed_in(&kept, |_| Ok(())).unwrap();
        let (name, _, owns) = shown();
        assert_eq!((name.as_str(), owns), ("Files", true));
    }
}
