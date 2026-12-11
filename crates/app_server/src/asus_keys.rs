//! An ASUS laptop's own keyboard ("ASUSTeK Computer Inc. N-KEY Device",
//! hid-asus, USB 0b05): the keys of its top row that Olo would otherwise
//! not know. Read from a ProArt PX13 (HN7306WV) on 2026-12-11, each key
//! pressed with Fn:
//!
//! - F7, the display key, comes as Windows' own shortcut for it: Super,
//!   then P a millisecond later (.622257, .623274), and Super is held
//!   until Fn is let go (twelve seconds later there, every key between
//!   pressed with it). Olo makes it Preferences ▸ Display, as a ThinkPad's
//!   KEY_SWITCHVIDEOMODE, and lets Super go at once.
//! - F10, the camera key, is KEY_CAMERA, and its release comes only with
//!   the next key of its kind (five seconds later there): it acts on the
//!   press.
//! - F12, ASUS's own key, is KEY_PROG1: Preferences ▸ Power, where ASUS's
//!   own program has its power and fan settings.
//!
//! The emoji key (F8, KEY_EMOJI_PICKER) and the rest are any keyboard's
//! and are handled where those are (power.rs). F4, the keyboard's light,
//! sends nothing: the kernel changes the light itself, and Olo follows it
//! (`Backlight::watch_hw_changed`).

use std::collections::BTreeSet;

/// ASUS's USB vendor id.
const ASUS: u32 = 0x0b05;
/// What hid-asus calls a laptop's own keyboard.
const N_KEY: &str = "N-KEY Device";

const KEY_P: u32 = 25;
const KEY_LEFTMETA: u32 = 125;
pub const KEY_PROG1: u32 = 148;
pub const KEY_CAMERA: u32 = 212;
/// The firmware's Super and its P come this close; a person's, never
/// (a quick typist's are tens of milliseconds apart).
const DISPLAY_KEY_WITHIN_US: u64 = 10_000;

/// What a key of the row is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// Not the row's: as any key.
    Pass,
    /// Taken (a release of a key acted on).
    Swallow,
    /// The display key: Super is to be let go, and Preferences ▸ Display.
    Display,
    /// The camera key.
    Camera,
    /// ASUS's own key.
    Control,
}

#[derive(Debug, Default)]
pub struct Keyboards {
    devices: BTreeSet<String>,
    /// When this keyboard's Super went down, while it's down.
    super_at: Option<u64>,
    /// The display key's P and Super, to be taken when they're let go.
    taken_p: bool,
    taken_super: bool,
    /// The camera and ASUS keys' releases, to be taken.
    taken: BTreeSet<u32>,
}

/// Whether a device is an ASUS laptop's own keyboard.
pub fn is_asus_keyboard(name: &str, vendor: u32) -> bool {
    vendor == ASUS && name.contains(N_KEY)
}

impl Keyboards {
    pub fn add(&mut self, device: String, name: &str, vendor: u32) -> bool {
        is_asus_keyboard(name, vendor) && self.devices.insert(device)
    }

    pub fn remove(&mut self, device: impl FnOnce() -> String) {
        if !self.devices.is_empty() {
            self.devices.remove(&device());
        }
    }

    /// A key from `device` at `micros` (the kernel's time): what it is.
    pub fn route(&mut self, device: impl FnOnce() -> String, key: u32, pressed: bool, micros: u64) -> Route {
        if self.devices.is_empty() || !self.devices.contains(&device()) {
            return Route::Pass;
        }
        match (key, pressed) {
            (KEY_LEFTMETA, true) => {
                self.super_at = Some(micros);
                Route::Pass
            }
            (KEY_LEFTMETA, false) => {
                self.super_at = None;
                if std::mem::take(&mut self.taken_super) { Route::Swallow } else { Route::Pass }
            }
            (KEY_P, true) if self.super_at.is_some_and(|at| micros.saturating_sub(at) <= DISPLAY_KEY_WITHIN_US) => {
                self.super_at = None;
                self.taken_p = true;
                self.taken_super = true;
                Route::Display
            }
            (KEY_P, false) if std::mem::take(&mut self.taken_p) => Route::Swallow,
            (KEY_CAMERA | KEY_PROG1, true) => {
                self.taken.insert(key);
                if key == KEY_CAMERA { Route::Camera } else { Route::Control }
            }
            (KEY_CAMERA | KEY_PROG1, false) if self.taken.remove(&key) => Route::Swallow,
            _ => Route::Pass,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px13() -> Keyboards {
        let mut k = Keyboards::default();
        assert!(k.add("event5".into(), "ASUSTeK Computer Inc. N-KEY Device", 0x0b05));
        assert!(!k.add("event26".into(), "Keychron Q6 Max Keyboard", 0x3434));
        k
    }

    /// The PX13's F7 as recorded: Super and P a millisecond apart, P let
    /// go, Super held twelve seconds (Fn held through F8 to F12). The
    /// display key, P and the late Super taken; Super pressed by a person
    /// and P after it, or on another keyboard, stay Super+P.
    #[test]
    fn the_display_key() {
        let mut k = px13();
        let on = |k: &mut Keyboards, dev: &str, key, pressed, t| k.route(|| dev.to_owned(), key, pressed, t);
        assert_eq!(on(&mut k, "event5", KEY_LEFTMETA, true, 246_622_257), Route::Pass);
        assert_eq!(on(&mut k, "event5", KEY_P, true, 246_623_274), Route::Display);
        assert_eq!(on(&mut k, "event5", KEY_P, false, 246_827_254), Route::Swallow);
        assert_eq!(on(&mut k, "event5", KEY_PROG1, true, 257_058_360), Route::Control);
        assert_eq!(on(&mut k, "event5", KEY_PROG1, false, 257_256_353), Route::Swallow);
        assert_eq!(on(&mut k, "event5", KEY_LEFTMETA, false, 258_553_380), Route::Swallow);
        // A person's Super+P.
        assert_eq!(on(&mut k, "event5", KEY_LEFTMETA, true, 300_000_000), Route::Pass);
        assert_eq!(on(&mut k, "event5", KEY_P, true, 300_045_000), Route::Pass);
        assert_eq!(on(&mut k, "event5", KEY_P, false, 300_120_000), Route::Pass);
        assert_eq!(on(&mut k, "event5", KEY_LEFTMETA, false, 300_200_000), Route::Pass);
        // Another keyboard's, however quick, and its PROG1.
        assert_eq!(on(&mut k, "event26", KEY_LEFTMETA, true, 400_000_000), Route::Pass);
        assert_eq!(on(&mut k, "event26", KEY_P, true, 400_000_500), Route::Pass);
        assert_eq!(on(&mut k, "event26", KEY_PROG1, true, 400_100_000), Route::Pass);
    }

    /// The camera key acts as it's pressed; its release, five seconds
    /// later with the next key, is taken.
    #[test]
    fn the_camera_key() {
        let mut k = px13();
        assert_eq!(k.route(|| "event5".into(), KEY_CAMERA, true, 252_311_293), Route::Camera);
        assert_eq!(k.route(|| "event5".into(), KEY_CAMERA, false, 257_058_360), Route::Swallow);
    }
}
