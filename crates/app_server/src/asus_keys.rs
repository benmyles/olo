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
//! - F10, the camera key, is KEY_CAMERA once: the kernel never hears it
//!   let go. Each press sends ASUS's report `5a 85 XX` (XX the firmware's
//!   own state, 10 and 01 in turn), and hid-asus maps usage 0x85 of
//!   ASUS's page (0xff31) to KEY_CAMERA; with 0x85 in every report, the
//!   HID layer sees no change after the first, sends no press, and the
//!   kernel repeats the first 30 times a second until another key of
//!   that page (F12) comes. So Olo reads the keyboard's ASUS interface
//!   itself (`watch_camera_key`, its hidraw node, which Olo Doctor's rule
//!   `74-olo-asus-keys.rules` gives the session) and takes each report as
//!   a press; KEY_CAMERA itself only gets a release written back to the
//!   keyboard's input device (`release_camera`), which stops the
//!   repeating. Without the rule, the first press works.
//! - F12, ASUS's own key, is KEY_PROG1: Preferences ▸ Power, where ASUS's
//!   own program has its power and fan settings.
//!
//! The emoji key (F8, KEY_EMOJI_PICKER) and the rest are any keyboard's
//! and are handled where those are (power.rs). F4, the keyboard's light,
//! sends nothing: the kernel changes the light itself, and Olo follows it
//! (`Backlight::watch_hw_changed`).

use std::{
    collections::BTreeSet,
    os::fd::{AsRawFd as _, OwnedFd, RawFd},
    path::{Path, PathBuf},
    sync::Mutex,
};

/// ASUS's USB vendor id.
const ASUS: u32 = 0x0b05;
/// What hid-asus calls a laptop's own keyboard.
pub const N_KEY: &str = "N-KEY Device";
/// ASUS's own key report, and the camera key's usage in it.
const REPORT: u8 = 0x5a;
const CAMERA_USAGE: u8 = 0x85;
/// The start of the report descriptor of the keyboard's ASUS interface:
/// ASUS's usage page (0xff31), its usage 0x76, an application
/// collection, report 0x5a (an ASUS ProArt PX13's interface 0).
const DESCRIPTOR: &[u8] = &[0x06, 0x31, 0xff, 0x09, 0x76, 0xa1, 0x01, 0x85, 0x5a];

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
    /// The camera key as the kernel had it, while Olo reads its presses
    /// from the ASUS interface: let go of, and nothing more.
    CameraHeld,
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
    /// The camera key's presses come from the ASUS interface
    /// (`watch_camera_key`), not from KEY_CAMERA.
    pub reading: bool,
    /// Which reader is the one: each started counts one up, and what an
    /// older one says as it ends (its node gone with the keyboard) is
    /// let be.
    pub reader: u64,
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
        if !self.devices.is_empty() && self.devices.remove(&device()) {
            // (Its ASUS interface goes with it: one that comes again is
            // read afresh.)
            self.reading = false;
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
                match key {
                    KEY_PROG1 => Route::Control,
                    _ if self.reading => Route::CameraHeld,
                    _ => Route::Camera,
                }
            }
            (KEY_CAMERA | KEY_PROG1, false) if self.taken.remove(&key) => Route::Swallow,
            _ => Route::Pass,
        }
    }
}

/// Whether a report of the ASUS interface is the camera key's.
pub fn camera_report(report: &[u8]) -> bool {
    report.len() >= 2 && report[0] == REPORT && report[1] == CAMERA_USAGE
}

/// The hidraw node of an ASUS laptop keyboard's ASUS interface under
/// `sys` (`/sys`, or a test's tree), by its vendor and its report
/// descriptor: never the interface typed on.
pub fn key_interface(sys: &Path) -> Option<PathBuf> {
    std::fs::read_dir(sys.join("class/hidraw")).ok()?.flatten().find_map(|e| {
        let dev = e.path().join("device");
        let uevent = std::fs::read_to_string(dev.join("uevent")).ok()?;
        let asus = uevent.lines().any(|l| l.strip_prefix("HID_ID=").is_some_and(|id| id.to_ascii_uppercase().contains(":00000B05:")));
        (asus && std::fs::read(dev.join("report_descriptor")).ok()?.starts_with(DESCRIPTOR)).then(|| PathBuf::from("/dev").join(e.file_name()))
    })
}

/// Reads the ASUS interface `node` on a thread of its own, asleep in the
/// kernel between reports: `pressed` is called for each camera key's
/// report, and the thread ends when it says false or the node goes (the
/// keyboard gone, the computer suspended and its USB found again),
/// dropping `pressed`. Err where it can't be opened (Olo Doctor's rule
/// not installed).
pub fn watch_camera_key(node: &Path, mut pressed: impl FnMut() -> bool + Send + 'static) -> std::io::Result<()> {
    use std::io::Read as _;
    let mut file = std::fs::File::open(node)?;
    std::thread::Builder::new().name("asus-keys".into()).spawn(move || {
        let mut buf = [0u8; 64];
        loop {
            match file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if camera_report(&buf[..n]) && !pressed() {
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
    })?;
    Ok(())
}

/// The ASUS keyboards' input devices as libinput has them open (a copy
/// of each descriptor, from `contacts`), to write the camera key's
/// release to.
static OPEN: Mutex<Vec<(RawFd, OwnedFd)>> = Mutex::new(Vec::new());

/// An input device opened for libinput (`fd` the one it reads), kept
/// when it is an ASUS laptop's keyboard (`name`).
pub fn opened(name: &str, fd: &OwnedFd) {
    if name.contains(N_KEY)
        && let Ok(copy) = fd.try_clone()
        && let Ok(mut open) = OPEN.lock()
    {
        open.push((fd.as_raw_fd(), copy));
    }
}

/// The input device read through `fd` closed.
pub fn closed(fd: RawFd) {
    if let Ok(mut open) = OPEN.lock() {
        open.retain(|(raw, _)| *raw != fd);
    }
}

/// Tells the kernel the camera key is let go, on each ASUS keyboard's
/// input device (a device takes events written to it as its own): its
/// repeating stops. A device that doesn't have the key down ignores it.
pub fn release_camera() {
    // struct input_event: the time (ignored on writing), type, code,
    // value; the release, then the report's end (EV_SYN).
    fn event(kind: u16, code: u16, value: i32) -> [u8; 24] {
        let mut e = [0u8; 24];
        e[16..18].copy_from_slice(&kind.to_ne_bytes());
        e[18..20].copy_from_slice(&code.to_ne_bytes());
        e[20..24].copy_from_slice(&value.to_ne_bytes());
        e
    }
    let mut events = [0u8; 48];
    events[..24].copy_from_slice(&event(1, KEY_CAMERA as u16, 0));
    events[24..].copy_from_slice(&event(0, 0, 0));
    let Ok(open) = OPEN.lock() else { return };
    for (_, fd) in open.iter() {
        // SAFETY: a descriptor of ours, and 48 bytes of ours.
        unsafe { libc::write(fd.as_raw_fd(), events.as_ptr().cast(), events.len()) };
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

    /// The PX13's camera key: three presses read from its ASUS interface
    /// (2026-12-12), each a report, found by its descriptor and not the
    /// typing interface's; KEY_CAMERA, which came once, is a press only
    /// while that interface isn't read.
    #[test]
    fn the_camera_key() {
        let presses: [&[u8]; 3] = [&[0x5a, 0x85, 0x10, 0, 0, 0], &[0x5a, 0x85, 0x01, 0, 0, 0], &[0x5a, 0x85, 0x10, 0, 0, 0]];
        assert!(presses.iter().all(|r| camera_report(r)));
        assert!(!camera_report(&[0x5a, 0x7c, 0, 0, 0, 0]) && !camera_report(&[0x02, 0x85]));
        let root = std::env::temp_dir().join(format!("olo-asus-keys-{}", std::process::id()));
        let w = |p: &str, c: &[u8]| {
            let p = root.join(p);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, c).unwrap();
        };
        let id = b"HID_ID=0003:00000B05:000019B6\nHID_NAME=ASUSTeK Computer Inc. N-KEY Device\n";
        w("class/hidraw/hidraw1/device/uevent", id);
        w("class/hidraw/hidraw1/device/report_descriptor", &[0x06, 0x31, 0xff, 0x09, 0x76, 0xa1, 0x01, 0x85, 0x5a, 0x19, 0x00]);
        w("class/hidraw/hidraw3/device/uevent", id);
        w("class/hidraw/hidraw3/device/report_descriptor", &[0x05, 0x01, 0x09, 0x06, 0xa1, 0x01, 0x85, 0x01]);
        assert_eq!(key_interface(&root), Some(PathBuf::from("/dev/hidraw1")));
        let _ = std::fs::remove_dir_all(&root);

        let mut k = px13();
        assert_eq!(k.route(|| "event4".into(), KEY_CAMERA, true, 252_311_293), Route::Pass);
        assert!(k.add("event4".into(), "ASUSTeK Computer Inc. N-KEY Device", 0x0b05));
        assert_eq!(k.route(|| "event4".into(), KEY_CAMERA, true, 252_311_293), Route::Camera);
        assert_eq!(k.route(|| "event4".into(), KEY_CAMERA, false, 257_058_360), Route::Swallow);
        k.reading = true;
        assert_eq!(k.route(|| "event4".into(), KEY_CAMERA, true, 260_000_000), Route::CameraHeld);
    }
}
