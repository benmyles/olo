//! Shelf: where the Shelf is and how it behaves. The Shelf keeps these in a
//! file of its own (`~/.config/olo/shelf.json`, apps/shelf/src/file.rs), not
//! in app_server's settings: the panel reads that file and writes its keys
//! back, and the Shelf follows the file as it changes (and so does the
//! panel, as the Shelf's own menu changes it too).

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use olo_kit::{
    SharedString,
    widgets::{CheckBox, MenuField},
};
use serde_json::{Map, Value};

use crate::{PanelView, form::Ui, panel};

/// Where the menus' labels end.
const DIVIDER: f32 = 112.0;

/// What the panel shows: the Shelf's file, as read.
#[derive(Clone, Default)]
struct Read {
    file: Map<String, Value>,
}

pub struct State {
    read: Arc<Mutex<Option<Read>>>,
    _watch: Option<olo_kit::watch::Watch>,
}

impl State {
    pub fn new() -> State {
        // (Tests, the layout lint: the Shelf on, with the rest at its
        // defaults, at once, not this computer's file.)
        if cfg!(test) {
            let file = Map::from_iter([("shown".to_owned(), Value::from(true))]);
            return State { read: Arc::new(Mutex::new(Some(Read { file }))), _watch: None };
        }
        let read: Arc<Mutex<Option<Read>>> = Arc::default();
        let update = {
            let read = read.clone();
            move || {
                *read.lock().unwrap_or_else(|e| e.into_inner()) = Some(Read { file: load() });
                olo_kit::proxy().send(crate::Msg::Redraw);
            }
        };
        let first = update.clone();
        std::thread::spawn(first);
        let watch = olo_kit::watch::watch([path()], move |_| update());
        State { read, _watch: watch }
    }

    fn now(&self) -> Read {
        self.read.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default()
    }

    /// `key` set to `value` here at once, and in the file on a worker (read
    /// again there first, so what the Shelf wrote meanwhile, such as the
    /// apps it keeps, stays).
    fn set(&self, key: &'static str, value: Value) {
        if let Some(r) = self.read.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            r.file.insert(key.to_owned(), value.clone());
        }
        std::thread::spawn(move || {
            let mut file = load();
            file.insert(key.to_owned(), value);
            if let Err(e) = save(&file) {
                tracing::warn!("couldn't write {}: {e}", path().display());
            }
        });
    }

    /// The Shelf turned on or off, and with it whether it starts at login:
    /// off, the running Shelf reads the file and quits, and its login item
    /// goes; on, the login item is written and the Shelf started once the
    /// file says so. Turned on for the first time, with no file yet, the
    /// Shelf writes its own as it starts, with its starter apps kept.
    fn set_shown(&self, on: bool) {
        if let Some(r) = self.read.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            r.file.insert("shown".to_owned(), Value::from(on));
        }
        std::thread::spawn(move || {
            let mut file = load();
            if !(on && file.is_empty()) {
                file.insert("shown".to_owned(), Value::from(on));
                if let Err(e) = save(&file) {
                    tracing::warn!("couldn't write {}: {e}", path().display());
                    return;
                }
            }
            if let Err(e) = set_login(on) {
                tracing::warn!("couldn't change the Shelf's login item: {e}");
            }
            // (The Shelf beside this program: a build's, in a build.)
            let shelf = std::env::current_exe().map_or_else(|_| PathBuf::from("olo-shelf"), |exe| PathBuf::from(exe.to_string_lossy().trim_end_matches(" (deleted)")).with_file_name("olo-shelf"));
            if on && let Err(e) = olo_xdg::open::spawn(&[shelf.into_os_string()]) {
                tracing::warn!("couldn't start the Shelf: {e}");
            }
        });
    }
}

/// Has the Shelf start at login, or not, as the Shelf does itself
/// (apps/shelf/src/file.rs, `set_login`). On a worker.
fn set_login(on: bool) -> std::io::Result<()> {
    let item = login_item();
    if !on {
        return std::fs::remove_file(&item).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) });
    }
    item.parent().map_or(Ok(()), std::fs::create_dir_all)?;
    std::fs::write(&item, "[Desktop Entry]\nType=Application\nName=Shelf\nComment=Kept and running applications along an edge of the screen\nExec=olo-shelf\nOnlyShowIn=Olo;\n")
}

fn state_of(v: &mut PanelView) -> Option<&mut State> {
    match &mut v.state {
        panel::State::Shelf(st) => Some(st),
        _ => None,
    }
}

/// The Shelf's file.
fn path() -> PathBuf {
    olo_xdg::config_dir().join("shelf.json")
}

/// The Shelf's login item (as the Shelf writes it).
fn login_item() -> PathBuf {
    let home = || PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home().join(".config")).join("autostart").join("olo-shelf.desktop")
}

/// The Shelf's file as keys and values (none when there is none yet, or it
/// can't be read). Reads a file: on a worker.
fn load() -> Map<String, Value> {
    std::fs::read_to_string(path()).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).and_then(|v| v.as_object().cloned()).unwrap_or_default()
}

/// Writes the Shelf's file whole, in place of what was there. On a worker.
fn save(file: &Map<String, Value>) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(file).map_err(std::io::Error::other)? + "\n";
    olo_xdg::replace_file(&path(), text.as_bytes())
}

/// A labelled menu of `choices` (the file's value, its words) for `key`,
/// `default` while the file doesn't say. (`label` is a literal, handed on
/// as one so the kit translates it: an owned copy stayed English, and
/// German showed "Magnification:".)
fn choice(ui: &mut Ui, read: &Read, key: &'static str, label: &'static str, choices: &'static [(&'static str, &'static str)], default: &str, enabled: bool) {
    let now = read.file.get(key).and_then(Value::as_str).unwrap_or(default);
    let selected = choices.iter().position(|(v, _)| *v == now).unwrap_or(0);
    let names: Vec<SharedString> = choices.iter().map(|(_, n)| olo_kit::words::of_text(n)).collect();
    let set = ui.on_view(move |v: &mut PanelView, i: &usize, cx| {
        if let (Some(st), Some((value, _))) = (state_of(v), choices.get(*i)) {
            st.set(key, Value::from(*value));
        }
        cx.notify();
    });
    ui.add(MenuField::new(format!("shelf-{key}"), names, selected).label(label).divider(DIVIDER).enabled(enabled).on_change(set));
}

const EDGES: &[(&str, &str)] = &[("left", "Left"), ("bottom", "Bottom"), ("right", "Right")];
const MAGNIFICATIONS: &[(&str, &str)] = &[("off", "Off"), ("small", "Small"), ("medium", "Medium"), ("large", "Large")];
const SPEEDS: &[(&str, &str)] = &[("off", "Off"), ("fast", "Fast"), ("normal", "Normal"), ("slow", "Slow")];
/// The icon sizes, as the Shelf's menu offers them: points, words.
const SIZES: &[(u64, &str)] = &[(32, "Small"), (48, "Medium"), (64, "Large")];

pub fn ui(ui: &mut Ui, st: &mut State) {
    let read = st.now();
    // (Off, the Shelf's settings stay as they are, greyed, for when it's
    // back.)
    // (Off by default: Olo starts without the Shelf.)
    let shown = read.file.get("shown").and_then(Value::as_bool).unwrap_or(false);
    let toggle = ui.on_view(|v: &mut PanelView, on: &bool, cx| {
        if let Some(st) = state_of(v) {
            st.set_shown(*on);
        }
        cx.notify();
    });
    ui.add_mark(CheckBox::new("Show the Shelf", shown).on_toggle(toggle));
    // (How to have the running applications on the Shelf alone, said
    // only while Deskbar lists them too, whether the Shelf is on or not,
    // so the panel is as tall before its file is read on a worker as
    // after.)
    if ui.s.deskbar.list_apps {
        ui.note("Deskbar lists running applications too. To list them only on the Shelf, turn off “List running applications” in Preferences ▸ Deskbar.");
    }
    ui.bbox("Place", |ui| {
        choice(ui, &read, "edge", "Position:", EDGES, "bottom", shown);
        let hides = read.file.get("autohide").and_then(Value::as_bool).unwrap_or(false);
        let toggle = ui.on_view(|v: &mut PanelView, on: &bool, cx| {
            if let Some(st) = state_of(v) {
                st.set("autohide", Value::from(*on));
            }
            cx.notify();
        });
        ui.add(CheckBox::new("Hide automatically", hides).enabled(shown).on_toggle(toggle));
        choice(ui, &read, "speed", "Animation:", SPEEDS, "fast", shown);
    });
    ui.bbox("Icons", |ui| {
        // (A size the file has that the menu doesn't offer: the nearest.)
        let size = read.file.get("size").and_then(Value::as_u64).unwrap_or(48);
        let selected = SIZES.iter().enumerate().min_by_key(|(_, (s, _))| s.abs_diff(size)).map_or(1, |(i, _)| i);
        let names: Vec<SharedString> = SIZES.iter().map(|(_, n)| olo_kit::words::of_text(n)).collect();
        let set = ui.on_view(|v: &mut PanelView, i: &usize, cx| {
            if let (Some(st), Some((points, _))) = (state_of(v), SIZES.get(*i)) {
                st.set("size", Value::from(*points));
            }
            cx.notify();
        });
        ui.add(MenuField::new("shelf-size", names, selected).label("Size:").divider(DIVIDER).enabled(shown).on_change(set));
        choice(ui, &read, "magnification", "Magnification:", MAGNIFICATIONS, "medium", shown);
    });
}
