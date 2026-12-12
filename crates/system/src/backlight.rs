//! The built-in display's backlight, an external display's when the kernel
//! gives it one, and the keyboard's. Read from sysfs;
//! written through logind's `Session.SetBrightness`, which lets the
//! session's own user change them without root.

use std::path::{Path, PathBuf};

use crate::{Result, bus};

#[derive(Debug, Clone, PartialEq)]
pub struct Backlight {
    /// The sysfs device name ("apple-panel-bl", "intel_backlight").
    pub name: String,
    pub max: u32,
    /// "backlight" or "leds", as logind wants it.
    subsystem: &'static str,
    dir: PathBuf,
}

fn read(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok().map(|s| s.trim().to_owned())
}

/// Where the backlights are, and udev's database.
const CLASS: &str = "/sys/class/backlight";
const UDEV: &str = "/run/udev";

/// A udev property of a backlight (`name` under /sys/class/backlight),
/// from udev's database under `run`.
fn udev_property(run: &Path, name: &str, key: &str) -> Option<String> {
    let data = std::fs::read_to_string(run.join("data").join(format!("+backlight:{name}"))).ok()?;
    let prefix = format!("E:{key}=");
    data.lines().find_map(|l| l.strip_prefix(prefix.as_str())).map(str::to_owned).filter(|v| !v.is_empty())
}

/// The DRM connector a backlight belongs to ("DP-1"), if it is one's: on
/// Apple silicon the display controller gives an external Studio Display
/// a backlight of its own (`dcp-DP-1-bl`, under `card2-DP-1`). A panel's
/// backlight that sysfs doesn't tie to its connector (a DSI panel's, as
/// `ae94000.dsi.0`, under the DSI host) is named by a udev rule:
/// `OLO_CONNECTOR`, as `ENV{OLO_CONNECTOR}="DSI-1"`.
fn connector_of(dir: &Path, run: &Path) -> Option<String> {
    if let Some(c) = dir.file_name().and_then(|n| udev_property(run, &n.to_string_lossy(), "OLO_CONNECTOR")) {
        return Some(c);
    }
    let real = std::fs::canonicalize(dir).ok()?;
    let parent = real.parent()?.file_name()?.to_str()?;
    let rest = parent.strip_prefix("card")?;
    let (n, connector) = rest.split_once('-')?;
    n.chars().all(|c| c.is_ascii_digit()).then(|| connector.to_owned())
}

/// Whether a connector is a built-in panel's.
fn built_in(connector: &str) -> bool {
    ["eDP", "LVDS", "DSI"].iter().any(|p| connector.starts_with(p))
}

/// The backlight of the display on `connector` (an external one the
/// kernel drives, as above), if it has one.
pub fn for_connector(connector: &str) -> Option<Backlight> {
    for_connector_in(Path::new(CLASS), Path::new(UDEV), connector)
}

fn for_connector_in(class: &Path, run: &Path, connector: &str) -> Option<Backlight> {
    std::fs::read_dir(class).ok()?.flatten().find_map(|e| {
        let dir = e.path();
        (connector_of(&dir, run)? == connector).then_some(())?;
        let max: u32 = read(&dir.join("max_brightness"))?.parse().ok().filter(|&m| m > 0)?;
        Some(Backlight { name: e.file_name().to_string_lossy().into_owned(), max, subsystem: "backlight", dir })
    })
}

/// The panel's backlight: firmware and platform interfaces before raw
/// ones, as the kernel recommends; never an external display's. With two
/// built-in panels (the AYN Thor's), a udev rule marks the main one's,
/// the one the brightness keys drive: `OLO_INTERNAL=1`.
pub fn internal() -> Option<Backlight> {
    internal_in(Path::new(CLASS), Path::new(UDEV))
}

/// Whether `connector` is one of the other built-in panels, however
/// many there are: one with a backlight of its own while another panel's
/// is marked `OLO_INTERNAL`. Its
/// brightness is set as an external display's is (`for_connector`).
pub fn other_panel(connector: &str) -> bool {
    other_panel_in(Path::new(CLASS), Path::new(UDEV), connector)
}

fn other_panel_in(class: &Path, run: &Path, connector: &str) -> bool {
    built_in(connector) && marked(class, run).is_some() && for_connector_in(class, run, connector).is_some_and(|b| udev_property(run, &b.name, "OLO_INTERNAL").is_none())
}

/// The backlight a udev rule marks as the main panel's.
fn marked(class: &Path, run: &Path) -> Option<Backlight> {
    std::fs::read_dir(class).ok()?.flatten().find_map(|e| {
        let name = e.file_name().to_string_lossy().into_owned();
        udev_property(run, &name, "OLO_INTERNAL")?;
        let dir = e.path();
        let max: u32 = read(&dir.join("max_brightness"))?.parse().ok().filter(|&m| m > 0)?;
        Some(Backlight { name, max, subsystem: "backlight", dir })
    })
}

fn internal_in(class: &Path, run: &Path) -> Option<Backlight> {
    if let Some(b) = marked(class, run) {
        return Some(b);
    }
    let mut all: Vec<(u8, Backlight)> = std::fs::read_dir(class)
        .ok()?
        .flatten()
        .filter_map(|e| {
            let dir = e.path();
            if connector_of(&dir, run).is_some_and(|c| !built_in(&c)) {
                return None;
            }
            let max: u32 = read(&dir.join("max_brightness"))?.parse().ok().filter(|&m| m > 0)?;
            let rank = match read(&dir.join("type")).as_deref() {
                Some("firmware") => 0,
                Some("platform") => 1,
                _ => 2,
            };
            Some((rank, Backlight { name: e.file_name().to_string_lossy().into_owned(), max, subsystem: "backlight", dir }))
        })
        .collect();
    all.sort_by_key(|(rank, b)| (*rank, b.name.clone()));
    all.into_iter().next().map(|(_, b)| b)
}

/// The keyboard's backlight (an LED class device named `*kbd_backlight`).
pub fn keyboard() -> Option<Backlight> {
    let mut all: Vec<Backlight> = std::fs::read_dir("/sys/class/leds")
        .ok()?
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if !name.ends_with("kbd_backlight") {
                return None;
            }
            let dir = e.path();
            let max: u32 = read(&dir.join("max_brightness"))?.parse().ok().filter(|&m| m > 0)?;
            Some(Backlight { name, max, subsystem: "leds", dir })
        })
        .collect();
    all.sort_by(|a, b| a.name.cmp(&b.name));
    all.into_iter().next()
}

/// Perceived brightness (0–1) to a raw value: the eye's response is far
/// from linear, so the low end gets most of the range.
pub fn to_raw(level: f32, max: u32) -> u32 {
    let level = level.clamp(0.0, 1.0);
    if level == 0.0 {
        return 0;
    }
    ((level * level * max as f32).round() as u32).clamp(1, max)
}

pub fn to_level(raw: u32, max: u32) -> f32 {
    if max == 0 { 0.0 } else { (raw.min(max) as f32 / max as f32).sqrt() }
}

impl Backlight {
    pub fn raw(&self) -> Option<u32> {
        read(&self.dir.join("brightness"))?.parse().ok()
    }

    /// Perceived brightness, 0–1.
    pub fn level(&self) -> Option<f32> {
        Some(to_level(self.raw()?, self.max))
    }

    pub fn set_raw(&self, raw: u32) -> Result<()> {
        let conn = bus::system()?;
        let set =
            |session: &str| bus::call::<_, ()>(conn, "org.freedesktop.login1", session, "org.freedesktop.login1.Session", "SetBrightness", &(self.subsystem, self.name.as_str(), raw.min(self.max)));
        // Our own session if we are in one, else the user's graphical one.
        set("/org/freedesktop/login1/session/auto").or_else(|_| {
            let (_, path): (String, zvariant::OwnedObjectPath) = bus::property(conn, "org.freedesktop.login1", "/org/freedesktop/login1/user/self", "org.freedesktop.login1.User", "Display")?;
            set(path.as_str())
        })
    }

    pub fn set_level(&self, level: f32) -> Result<()> {
        self.set_raw(to_raw(level, self.max))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn perceptual_curve() {
        assert_eq!(to_raw(0.0, 500), 0);
        assert_eq!(to_raw(1.0, 500), 500);
        assert_eq!(to_raw(0.01, 500), 1);
        assert_eq!(to_raw(0.5, 500), 125);
        for raw in [1, 58, 125, 333, 500] {
            assert_eq!(to_raw(to_level(raw, 500), 500), raw);
        }
    }

    /// Writes the current brightness back (no visible change).
    #[test]
    #[ignore]
    fn live_rewrite() {
        let b = internal().expect("a backlight");
        let raw = b.raw().unwrap();
        b.set_raw(raw).expect("logind SetBrightness");
        assert_eq!(b.raw(), Some(raw));
    }

    #[test]
    #[ignore]
    fn live_read_keyboard() {
        let b = keyboard().expect("a keyboard backlight");
        eprintln!("{} raw {:?} of {} = {:?}", b.name, b.raw(), b.max, b.level());
    }

    #[test]
    #[ignore]
    fn live_read() {
        let b = internal().expect("a backlight");
        eprintln!("{} raw {:?} of {} = {:?}", b.name, b.raw(), b.max, b.level());
    }

    /// A stand-in for the AYN Thor: two DSI panels, each backlight under
    /// its DSI host (no `cardN-CONNECTOR` to read), named by udev rules.
    fn thor(marks: bool) -> (PathBuf, PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("olo-backlight-{}-{marks}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let class = root.join("sys/class/backlight");
        let run = root.join("run/udev");
        std::fs::create_dir_all(run.join("data")).unwrap();
        for (name, max, connector, main) in [("ae94000.dsi.0", 4095, "DSI-1", false), ("ae96000.dsi.0", 2047, "DSI-2", true)] {
            let dir = class.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("max_brightness"), format!("{max}\n")).unwrap();
            std::fs::write(dir.join("type"), "raw\n").unwrap();
            if marks {
                let internal = if main { "E:OLO_INTERNAL=1\n" } else { "" };
                std::fs::write(run.join(format!("data/+backlight:{name}")), format!("I:1\nE:OLO_CONNECTOR={connector}\n{internal}")).unwrap();
            }
        }
        (root, class, run)
    }

    #[test]
    fn two_panels_each_their_own_backlight() {
        let (root, class, run) = thor(true);
        // The main panel's is the one marked, not the first by name.
        assert_eq!(internal_in(&class, &run).map(|b| b.name).as_deref(), Some("ae96000.dsi.0"));
        // Each connector finds its own.
        assert_eq!(for_connector_in(&class, &run, "DSI-1").map(|b| (b.name, b.max)), Some(("ae94000.dsi.0".to_owned(), 4095)));
        assert_eq!(for_connector_in(&class, &run, "DSI-2").map(|b| b.name).as_deref(), Some("ae96000.dsi.0"));
        // The bottom panel is one of the others; the top isn't.
        assert!(other_panel_in(&class, &run, "DSI-1"));
        assert!(!other_panel_in(&class, &run, "DSI-2"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn any_number_of_panels() {
        let (root, class, run) = thor(true);
        // A third panel, named by a rule of its own.
        let dir = class.join("ae98000.dsi.0");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("max_brightness"), "1023\n").unwrap();
        std::fs::write(run.join("data/+backlight:ae98000.dsi.0"), "E:OLO_CONNECTOR=DSI-3\n").unwrap();
        assert_eq!(internal_in(&class, &run).map(|b| b.name).as_deref(), Some("ae96000.dsi.0"));
        assert_eq!(for_connector_in(&class, &run, "DSI-3").map(|b| b.name).as_deref(), Some("ae98000.dsi.0"));
        assert!(other_panel_in(&class, &run, "DSI-1") && other_panel_in(&class, &run, "DSI-3"));
        assert!(!other_panel_in(&class, &run, "DSI-2"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn unmarked_panels_as_before() {
        let (root, class, run) = thor(false);
        // No rules: the first by name, as before, and no other panel.
        assert_eq!(internal_in(&class, &run).map(|b| b.name).as_deref(), Some("ae94000.dsi.0"));
        assert_eq!(for_connector_in(&class, &run, "DSI-1"), None);
        assert!(!other_panel_in(&class, &run, "DSI-1"));
        let _ = std::fs::remove_dir_all(root);
    }

    /// Which backlight is whose (read only): `cargo test -p olo-system
    /// live_connectors -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live_connectors() {
        eprintln!("internal: {:?}", internal().map(|b| b.name));
        for c in ["eDP-1", "DP-1", "DP-2", "HDMI-A-1"] {
            eprintln!("{c}: {:?}", for_connector(c).map(|b| (b.name.clone(), b.raw(), b.max)));
        }
    }
}
