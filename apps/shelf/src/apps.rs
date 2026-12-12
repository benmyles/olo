//! The applications the Shelf shows: those the person keeps on it (one of
//! Olo's own by its program, or an installed one by its desktop entry),
//! and how each is named, drawn, matched to its windows and started.
//! Apps start as Deskbar starts them: an installed one through
//! `olo_protocol::launch`, so app_server can bring forward a copy that
//! is already running, and one of Olo's own by its program.

use std::path::PathBuf;

use olo_protocol::WindowInfo;
use olo_xdg::{
    apps::{OUR_APPS, new_window_app, our_app},
    desktop_entry::{self, DesktopEntry},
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

/// What the Shelf knows to tell apps apart: the installed entries.
pub struct Known<'a> {
    pub entries: &'a [DesktopEntry],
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
            Item::Spacer | Item::SmallSpacer => None,
        }
    }

    /// The file to show in Tracker for `item`: its entry's file (none for
    /// Olo's own).
    pub fn file_of(&self, item: &Item) -> Option<PathBuf> {
        match item {
            Item::Ours(_) | Item::Spacer | Item::SmallSpacer => None,
            Item::Entry(id) => self.entry(id).map(|e| e.path.clone()),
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
            Item::Ours(_) | Item::Spacer | Item::SmallSpacer => None,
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
        let dir = std::env::temp_dir().join(format!("olo-shelf-web-app-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("chrome-{id}-Default.desktop"));
        std::fs::write(
            &path,
            format!(
                "#!/usr/bin/env xdg-open\n[Desktop Entry]\nVersion=1.0\nTerminal=false\nType=Application\nName=Weather Web\nExec=/opt/google/chrome/google-chrome --profile-directory=Default --app-id={id}\nIcon=chrome-{id}-Default\nStartupWMClass=crx_{id}\n"
            ),
        )
        .unwrap();
        let entry = desktop_entry::parse_file(&path);
        std::fs::remove_dir_all(&dir).unwrap();
        let entries = vec![entry.expect("Chrome's entry")];
        let known = Known { entries: &entries };
        let item = Item::Entry(entries[0].id.clone());
        assert!(known.is(&item, &format!("chrome-{id}-Default")));
        assert!(known.is(&item, &format!("crx_{id}")));
        assert!(!known.is(&item, "google-chrome"));
    }
}
