//! The touch screens plugged in: which display each is on, and its
//! fingers' slots kept apart from every other touch screen's.
//!
//! A computer with two touch screens (the AYN Thor's two panels, DSI-1
//! and DSI-2) needs each one's touches on its own display, and each
//! screen numbers its fingers from 0: a finger on each was slot 0 twice,
//! so the touch pointer's two-finger state never ended and every later
//! touch was taken for a second finger (touch froze). The display is the
//! one udev's `WL_OUTPUT` names on the device (the connector, as
//! libinput's documentation and Weston read it), else the built-in one
//! (`AnvilState::touch_output`).

use std::path::Path;

use smithay::backend::input::TouchSlot;

/// Slots each touch screen has to itself: the first keeps its own
/// numbers, the next one's start at 64, the one after at 128, and so on
/// for as many screens as are plugged in.
const SLOTS: u32 = 64;

/// One touch screen.
#[derive(Debug)]
struct Screen {
    /// The device's id (`Device::id`).
    id: String,
    /// The connector udev's `WL_OUTPUT` names, if it names one.
    output: Option<String>,
    /// Which block of `SLOTS` its fingers are numbered in.
    block: u32,
}

/// The touch screens plugged in.
#[derive(Debug, Default)]
pub struct TouchScreens {
    screens: Vec<Screen>,
}

impl TouchScreens {
    /// A touch screen plugged in, on `output` if udev names one. Its
    /// slots are the lowest block no other screen has.
    pub fn add(&mut self, id: String, output: Option<String>) {
        if self.screens.iter().any(|s| s.id == id) {
            return;
        }
        let block = (0..).find(|b| self.screens.iter().all(|s| s.block != *b)).unwrap_or(0);
        self.screens.push(Screen { id, output, block });
    }

    /// A touch screen unplugged.
    pub fn remove(&mut self, id: &str) {
        self.screens.retain(|s| s.id != id);
    }

    pub fn is_empty(&self) -> bool {
        self.screens.is_empty()
    }

    /// The connector a touch screen's `WL_OUTPUT` names.
    pub fn output_of(&self, id: &str) -> Option<&str> {
        self.screens.iter().find(|s| s.id == id)?.output.as_deref()
    }

    /// Every touch screen's named connector (None: one that names none).
    pub fn outputs(&self) -> impl Iterator<Item = Option<&str>> {
        self.screens.iter().map(|s| s.output.as_deref())
    }

    /// A finger's slot, unique across touch screens. A slot of none (-1)
    /// and an unknown device's are left as they are.
    pub fn slot(&self, id: &str, slot: TouchSlot) -> TouchSlot {
        let raw = i32::from(slot);
        let Some(screen) = self.screens.iter().find(|s| s.id == id) else { return slot };
        if raw < 0 || screen.block == 0 {
            return slot;
        }
        TouchSlot::from(Some(screen.block * SLOTS + raw as u32 % SLOTS))
    }
}

/// The connector udev's `WL_OUTPUT` names for an input device, read from
/// udev's database under `run` (`/run/udev`). `syspath` is the device's
/// (its `eventN` node, or the `inputN` above it, whose `eventN` child is
/// read then): the node's `dev` file gives its number, and
/// `run/data/cMAJOR:MINOR` its properties.
pub fn wl_output(syspath: &Path, run: &Path) -> Option<String> {
    let read = |node: &Path| {
        let number = std::fs::read_to_string(node.join("dev")).ok()?;
        let data = std::fs::read_to_string(run.join("data").join(format!("c{}", number.trim()))).ok()?;
        data.lines().find_map(|l| l.strip_prefix("E:WL_OUTPUT=")).map(str::to_owned).filter(|v| !v.is_empty())
    };
    read(syspath).or_else(|| std::fs::read_dir(syspath).ok()?.flatten().filter(|e| e.file_name().to_string_lossy().starts_with("event")).find_map(|e| read(&e.path())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(n: u32) -> TouchSlot {
        TouchSlot::from(Some(n))
    }

    #[test]
    fn two_screens_fingers_stay_apart() {
        let mut screens = TouchScreens::default();
        screens.add("top".into(), Some("DSI-2".into()));
        screens.add("bottom".into(), Some("DSI-1".into()));
        // A finger on each, both slot 0 to their screens: two fingers.
        assert_eq!(screens.slot("top", slot(0)), slot(0));
        assert_eq!(screens.slot("bottom", slot(0)), slot(64));
        assert_ne!(screens.slot("top", slot(1)), screens.slot("bottom", slot(1)));
        // No slot stays none.
        assert_eq!(i32::from(screens.slot("bottom", TouchSlot::from(None))), -1);
        assert_eq!(screens.output_of("bottom"), Some("DSI-1"));
        assert_eq!(screens.output_of("gone"), None);
    }

    #[test]
    fn any_number_of_screens() {
        let mut screens = TouchScreens::default();
        for n in 0..5 {
            screens.add(format!("screen-{n}"), Some(format!("DSI-{n}")));
        }
        // Each screen's slot 0 is its own: 0, 64, 128, 192, 256.
        let zeros: Vec<i32> = (0..5).map(|n| i32::from(screens.slot(&format!("screen-{n}"), slot(0)))).collect();
        assert_eq!(zeros, [0, 64, 128, 192, 256]);
        assert_eq!(screens.output_of("screen-4"), Some("DSI-4"));
    }

    #[test]
    fn a_replugged_screen_takes_the_free_block() {
        let mut screens = TouchScreens::default();
        screens.add("a".into(), None);
        screens.add("b".into(), None);
        screens.remove("a");
        // The block "a" left is free again; "b" keeps its own.
        screens.add("c".into(), None);
        assert_eq!(screens.slot("c", slot(3)), slot(3));
        assert_eq!(screens.slot("b", slot(3)), slot(67));
        // Added twice (a device seen again): one screen.
        screens.add("c".into(), None);
        assert_eq!(screens.outputs().count(), 2);
    }

    #[test]
    fn wl_output_from_udevs_database() {
        let dir = std::env::temp_dir().join(format!("olo-touch-screens-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let input = dir.join("sys/devices/platform/touch/input/input7");
        let event = input.join("event5");
        std::fs::create_dir_all(&event).unwrap();
        std::fs::write(event.join("dev"), "13:69\n").unwrap();
        let run = dir.join("run");
        std::fs::create_dir_all(run.join("data")).unwrap();
        std::fs::write(run.join("data/c13:69"), "I:123\nE:ID_INPUT=1\nE:ID_INPUT_TOUCHSCREEN=1\nE:WL_OUTPUT=DSI-1\nG:seat\n").unwrap();
        // From the event node, and from the input node above it.
        assert_eq!(wl_output(&event, &run).as_deref(), Some("DSI-1"));
        assert_eq!(wl_output(&input, &run).as_deref(), Some("DSI-1"));
        // None set: none.
        std::fs::write(run.join("data/c13:69"), "E:ID_INPUT=1\n").unwrap();
        assert_eq!(wl_output(&event, &run), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
