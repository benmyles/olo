//! What the Shelf keeps on disk: `~/.config/olo/shelf.json` (the apps and
//! folders it keeps, in order, and its settings, which Preferences ▸ Shelf
//! edits too), and its login item
//! (`~/.config/autostart/olo-shelf.desktop`), which Olo's session starts
//! as it starts any other. The login item is there while the Shelf is
//! shown and gone while it is off: there is no setting of its own. The
//! file is the Shelf's own, out of app_server's settings, so an app that
//! is off adds nothing to app_server's protocol.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::apps::Item;

/// The screen's edge the Shelf is along.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Edge {
    Left,
    #[default]
    Bottom,
    Right,
}

impl Edge {
    pub const ALL: [Edge; 3] = [Edge::Left, Edge::Bottom, Edge::Right];

    /// Its menu item's words and command.
    pub fn item(self) -> (&'static str, &'static str) {
        match self {
            Edge::Left => ("Left", "edge:left"),
            Edge::Bottom => ("Bottom", "edge:bottom"),
            Edge::Right => ("Right", "edge:right"),
        }
    }

    /// A surface's anchors along this edge, as long as the display (top,
    /// bottom, left, right).
    pub fn anchor(self) -> (bool, bool, bool, bool) {
        match self {
            Edge::Left => (true, true, true, false),
            Edge::Bottom => (false, true, true, true),
            Edge::Right => (true, true, false, true),
        }
    }

    /// Along the left or the right edge, not the bottom.
    pub fn side(self) -> bool {
        self != Edge::Bottom
    }
}

/// How fast the Shelf slides away and back, and its icons ease back to
/// their size.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Speed {
    /// At once.
    Off,
    #[default]
    Fast,
    Normal,
    Slow,
}

impl Speed {
    pub const ALL: [Speed; 4] = [Speed::Off, Speed::Fast, Speed::Normal, Speed::Slow];

    /// How long a slide or an ease takes.
    pub fn duration(self) -> std::time::Duration {
        std::time::Duration::from_millis(match self {
            Speed::Off => 0,
            Speed::Fast => 120,
            Speed::Normal => 220,
            Speed::Slow => 400,
        })
    }

    /// Its menu item's words and command.
    pub fn item(self) -> (&'static str, &'static str) {
        match self {
            Speed::Off => ("Off", "speed:off"),
            Speed::Fast => ("Fast", "speed:fast"),
            Speed::Normal => ("Normal", "speed:normal"),
            Speed::Slow => ("Slow", "speed:slow"),
        }
    }
}

/// How much the icons grow under the pointer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Magnification {
    Off,
    Small,
    #[default]
    Medium,
    Large,
}

impl Magnification {
    pub const ALL: [Magnification; 4] = [Magnification::Off, Magnification::Small, Magnification::Medium, Magnification::Large];

    /// The size an icon `size` points across grows to: a third bigger
    /// (Small), two thirds (Medium: 48 to 80) or four thirds (Large: 48
    /// to 112), on even points (whole device pixels at 1×, 1.5× and 2×)
    /// and at most 128. None when off.
    pub fn of(self, size: f32) -> Option<f32> {
        let thirds = match self {
            Magnification::Off => return None,
            Magnification::Small => 4.0,
            Magnification::Medium => 5.0,
            Magnification::Large => 7.0,
        };
        Some(((size * thirds / 6.0).round() * 2.0).min(128.0))
    }

    /// Its menu item's words and command.
    pub fn item(self) -> (&'static str, &'static str) {
        match self {
            Magnification::Off => ("Off", "magnify:off"),
            Magnification::Small => ("Small", "magnify:small"),
            Magnification::Medium => ("Medium", "magnify:medium"),
            Magnification::Large => ("Large", "magnify:large"),
        }
    }
}

/// The icon sizes the Shelf's menu offers: words, points.
pub const SIZES: [(&str, u32); 3] = [("Small", 32), ("Medium", 48), ("Large", 64)];

/// `shelf.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShelfFile {
    /// The Shelf is on, and starts at login. Off (Preferences ▸ Shelf), it
    /// quits and no longer starts at login; turned on there, it starts.
    /// Off until then: Olo starts without the Shelf.
    pub shown: bool,
    /// The apps kept, left to right (top to bottom on a side).
    pub kept: Vec<Item>,
    /// The folders kept, after the apps and before the Trash.
    pub folders: Vec<PathBuf>,
    /// The screen's edge it is along.
    pub edge: Edge,
    /// The icons' size, in points (32 to 64).
    pub size: u32,
    /// How much icons grow under the pointer.
    pub magnification: Magnification,
    /// The Shelf slides away while the pointer isn't on it, and leaves
    /// windows the whole screen.
    pub autohide: bool,
    /// How fast it slides and eases.
    pub speed: Speed,
    /// How long after the pointer leaves it the Shelf hides.
    pub hide_after_ms: u32,
}

impl Default for ShelfFile {
    fn default() -> Self {
        ShelfFile { shown: false, kept: Vec::new(), folders: Vec::new(), edge: Edge::Bottom, size: 48, magnification: Magnification::Medium, autohide: false, speed: Speed::Fast, hide_after_ms: 250 }
    }
}

impl ShelfFile {
    /// The icons' size, held to what the Shelf can draw.
    pub fn size(&self) -> f32 {
        self.size.clamp(32, 64) as f32
    }

    /// The size icons grow to, if they do.
    pub fn magnified(&self) -> Option<f32> {
        self.magnification.of(self.size()).filter(|m| *m > self.size())
    }

    pub fn hide_after(&self) -> std::time::Duration {
        std::time::Duration::from_millis(u64::from(self.hide_after_ms.min(5000)))
    }
}

pub fn path() -> PathBuf {
    olo_xdg::config_dir().join("shelf.json")
}

/// What `shelf.json` says: None if there is none yet (the Shelf's first
/// start). A file that can't be read as one is left as it is, and the
/// Shelf starts from the defaults. Reads a file: on a worker.
pub fn load() -> Option<ShelfFile> {
    let text = std::fs::read_to_string(path()).ok()?;
    match serde_json::from_str(&text) {
        Ok(f) => Some(f),
        Err(e) => {
            tracing::warn!("{} isn't the Shelf's file ({e}); starting from the defaults", path().display());
            Some(ShelfFile::default())
        }
    }
}

/// Writes `file` whole, in place of what was there. On a worker.
pub fn save(file: &ShelfFile) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(file).map_err(std::io::Error::other)? + "\n";
    olo_xdg::replace_file(&path(), text.as_bytes())
}

/// Where login items are.
fn autostart_dir() -> PathBuf {
    let home = || PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home().join(".config")).join("autostart")
}

/// The Shelf's login item.
pub fn login_item() -> PathBuf {
    autostart_dir().join("olo-shelf.desktop")
}

/// Whether the Shelf starts at login. Looks at a file: on a worker.
pub fn starts_at_login() -> bool {
    login_item().is_file()
}

/// Has the Shelf start at login, or not (`shown`). Before the Shelf's
/// window opens, or on a worker.
pub fn set_login(on: bool) -> std::io::Result<()> {
    let item = login_item();
    if !on {
        return match std::fs::remove_file(&item) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    if let Some(dir) = item.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(item, "[Desktop Entry]\nType=Application\nName=Shelf\nComment=Kept and running applications along an edge of the screen\nExec=olo-shelf\nOnlyShowIn=Olo;\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::Item;

    /// Spacers are kept in `shelf.json` among the apps, as `"spacer"` or
    /// `"small_spacer"`, and read back in their places and widths: a
    /// change to how they are written would lose them, or make the whole
    /// file unreadable (the Shelf then starts from its defaults, and the
    /// person's kept apps are gone).
    #[test]
    fn spacers_keep_their_places() {
        let text = r#"{"kept": [{"ours": "olo-tracker"}, "spacer", {"entry": "org.gnome.Maps"}, "small_spacer", "spacer"]}"#;
        let file: ShelfFile = serde_json::from_str(text).expect("a Shelf file with spacers");
        assert_eq!(file.kept, [Item::Ours("olo-tracker".into()), Item::Spacer, Item::Entry("org.gnome.Maps".into()), Item::SmallSpacer, Item::Spacer]);
        let again: ShelfFile = serde_json::from_str(&serde_json::to_string(&file).expect("written")).expect("read back");
        assert_eq!(again, file);
    }
}
