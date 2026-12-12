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
//!   itself (its hidraw node, which Olo Doctor's rule
//!   `72-olo-asus-keys.rules` gives the session) and takes each report as
//!   a press; KEY_CAMERA itself only gets a release written back to the
//!   keyboard's input device, which stops the repeating. Without the
//!   rule, the first press works.
//!
//! Each ASUS keyboard has a [`Reader`] of its own, on a thread of its own
//! (Ben's review, 2026-12-12): it finds the ASUS interface of the same
//! USB device as the keyboard's input device, the one libinput reads
//! (`interface_for`), reads its reports, and writes the releases to that
//! input device; app_server's loop only asks it, and drops it as the
//! keyboard goes, which ends the thread.
//! - F12, ASUS's own key, is KEY_PROG1: Preferences ▸ Power, where ASUS's
//!   own program has its power and fan settings.
//!
//! The emoji key (F8, KEY_EMOJI_PICKER) and the rest are any keyboard's
//! and are handled where those are (power.rs). F4, the keyboard's light,
//! sends nothing: the kernel changes the light itself, and Olo follows it
//! (`Backlight::watch_hw_changed`).

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::Read as _,
    os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd},
    path::{Path, PathBuf},
    sync::{Mutex, mpsc},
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
pub const KEY_LEFTMETA: u32 = 125;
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
    /// Each keyboard's reader (by its device's id), and whether it reads
    /// the keyboard's ASUS interface: the camera key's presses come from
    /// there then, not from KEY_CAMERA.
    pub readers: BTreeMap<String, (Reader, bool)>,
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
            let device = device();
            // (Its reader ends with it: one that comes again is read
            // afresh.)
            self.devices.remove(&device);
            self.readers.remove(&device);
        }
    }

    /// The camera key's release written to `device`'s input device, by
    /// its reader.
    pub fn release(&self, device: &str) {
        if let Some((reader, _)) = self.readers.get(device) {
            reader.ask(Ask::Release);
        }
    }

    /// `device`'s ASUS interface looked for again where it isn't read
    /// (Olo Doctor's rule may have come since the keyboard did).
    pub fn read_again(&self, device: &str) {
        if let Some((reader, false)) = self.readers.get(device) {
            reader.ask(Ask::ReadAgain);
        }
    }

    /// A key from `device` at `micros` (the kernel's time): what it is.
    pub fn route(&mut self, device: impl FnOnce() -> String, key: u32, pressed: bool, micros: u64) -> Route {
        if self.devices.is_empty() {
            return Route::Pass;
        }
        let device = device();
        if !self.devices.contains(&device) {
            return Route::Pass;
        }
        let reading = self.readers.get(&device).is_some_and(|(_, reading)| *reading);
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
                    _ if reading => Route::CameraHeld,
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

/// The hidraw node of an ASUS laptop keyboard's ASUS interface: the one
/// of the same USB device as its input device (`input`, the input
/// device's sysfs folder: libinput's syspath), an ASUS one (USB 0b05),
/// found by its report descriptor; never the interface typed on, nor
/// another keyboard's. `sys` is `/sys`, or a test's tree; the node is in
/// `dev`.
pub fn interface_for(sys: &Path, dev: &Path, input: &Path) -> Option<PathBuf> {
    let usb = usb_device(input)?;
    std::fs::read_dir(sys.join("class/hidraw")).ok()?.flatten().find_map(|e| {
        let hid = e.path().join("device").canonicalize().ok()?;
        (usb_device(&hid).as_ref() == Some(&usb) && std::fs::read(hid.join("report_descriptor")).ok()?.starts_with(DESCRIPTOR)).then(|| dev.join(e.file_name()))
    })
}

/// The ASUS USB device `path` (a sysfs folder) is part of.
fn usb_device(path: &Path) -> Option<PathBuf> {
    let path = path.canonicalize().ok()?;
    let device = path.ancestors().find(|d| d.join("idVendor").is_file())?;
    let vendor = std::fs::read_to_string(device.join("idVendor")).ok()?;
    (u32::from_str_radix(vendor.trim(), 16).ok()? == ASUS).then(|| device.to_owned())
}

/// What a keyboard's reader is asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    /// The camera key's release, to its input device.
    Release,
    /// Its ASUS interface looked for and opened again.
    ReadAgain,
}

/// What a keyboard's reader says, on its own thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Said {
    /// Whether it reads the ASUS interface now (false: Olo Doctor's rule
    /// isn't installed, or the interface went).
    Reading(bool),
    /// A press of the camera key.
    Camera,
}

/// A keyboard's reader: its thread, asked through a channel and woken by
/// an eventfd. Dropped, the thread ends.
#[derive(Debug)]
pub struct Reader {
    asks: mpsc::Sender<Option<Ask>>,
    wake: std::sync::Arc<OwnedFd>,
}

impl Reader {
    /// The thread asked, without waiting for it.
    pub fn ask(&self, ask: Ask) {
        if self.asks.send(Some(ask)).is_ok() {
            wake(&self.wake);
        }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        let _ = self.asks.send(None);
        wake(&self.wake);
    }
}

fn wake(fd: &OwnedFd) {
    let one = 1u64;
    // SAFETY: eight bytes of ours to an eventfd of ours.
    unsafe { libc::write(fd.as_raw_fd(), (&one as *const u64).cast(), 8) };
}

/// A reader for the keyboard whose input device is `input` (its sysfs
/// folder) and which libinput reads through `keys` (a copy of its
/// descriptor, `opened`), on a thread of its own: its ASUS interface
/// found (`interface_for`) and opened there, and `said` called there
/// with what it reads.
pub fn start(input: PathBuf, keys: Option<OwnedFd>, said: impl FnMut(Said) -> bool + Send + 'static) -> std::io::Result<Reader> {
    let open = move || interface_for(Path::new("/sys"), Path::new("/dev"), &input).and_then(|node| File::open(node).ok());
    serve(open, keys, said)
}

/// The reader's thread: the ASUS interface from `open` (asked again on
/// `Ask::ReadAgain`), the releases written to `keys`.
fn serve(mut open: impl FnMut() -> Option<File> + Send + 'static, keys: Option<OwnedFd>, mut said: impl FnMut(Said) -> bool + Send + 'static) -> std::io::Result<Reader> {
    // SAFETY: a new eventfd, ours.
    let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: just made, and owned by nothing else.
    let woken = std::sync::Arc::new(unsafe { OwnedFd::from_raw_fd(fd) });
    let (asks, asked) = mpsc::channel::<Option<Ask>>();
    let wake = woken.clone();
    std::thread::Builder::new().name("asus-keys".into()).spawn(move || {
        let mut interface = open();
        if !said(Said::Reading(interface.is_some())) {
            return;
        }
        let mut buf = [0u8; 64];
        loop {
            let hid = interface.as_ref().map_or(-1, |f| f.as_raw_fd());
            let mut fds = [libc::pollfd { fd: woken.as_raw_fd(), events: libc::POLLIN, revents: 0 }, libc::pollfd { fd: hid, events: libc::POLLIN, revents: 0 }];
            // SAFETY: poll on our own descriptors.
            if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return;
            }
            if fds[0].revents != 0 {
                // SAFETY: eight bytes of ours from an eventfd of ours.
                unsafe { libc::read(woken.as_raw_fd(), buf.as_mut_ptr().cast(), 8) };
                for ask in asked.try_iter() {
                    match ask {
                        None => return,
                        Some(Ask::Release) => {
                            if let Some(keys) = &keys {
                                release_camera(keys);
                            }
                        }
                        Some(Ask::ReadAgain) if interface.is_none() => {
                            interface = open();
                            if interface.is_some() && !said(Said::Reading(true)) {
                                return;
                            }
                        }
                        Some(Ask::ReadAgain) => {}
                    }
                }
            }
            if fds[1].revents != 0
                && let Some(file) = &mut interface
            {
                match file.read(&mut buf) {
                    Ok(n) if n > 0 => {
                        if camera_report(&buf[..n]) && !said(Said::Camera) {
                            return;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    // (Gone: the keyboard with it, or its USB found again
                    // after a suspend; its reader is dropped as it goes.)
                    _ => {
                        interface = None;
                        if !said(Said::Reading(false)) {
                            return;
                        }
                    }
                }
            }
        }
    })?;
    Ok(Reader { asks, wake })
}

/// The ASUS keyboards' input devices as libinput has them open: each one's
/// node and a copy of its descriptor, for its reader to write the camera
/// key's release to.
static OPEN: Mutex<Vec<(PathBuf, RawFd, OwnedFd)>> = Mutex::new(Vec::new());

/// An input device opened for libinput (`fd` the one it reads, `node`
/// its path), kept when it is an ASUS laptop's keyboard (`name`).
pub fn opened(node: &Path, name: &str, fd: &OwnedFd) {
    if name.contains(N_KEY)
        && let Ok(copy) = fd.try_clone()
        && let Ok(mut open) = OPEN.lock()
    {
        open.push((node.to_owned(), fd.as_raw_fd(), copy));
    }
}

/// The input device read through `fd` closed.
pub fn closed(fd: RawFd) {
    if let Ok(mut open) = OPEN.lock() {
        open.retain(|(_, raw, _)| *raw != fd);
    }
}

/// A copy of the descriptor libinput reads the input device `node`
/// through (`/dev/input/event5`).
pub fn keys_of(node: &Path) -> Option<OwnedFd> {
    OPEN.lock().ok()?.iter().find(|(n, ..)| n == node).and_then(|(_, _, fd)| fd.try_clone().ok())
}

/// Tells the kernel the camera key is let go, on the keyboard's input
/// device `keys` (a device takes events written to it as its own): its
/// repeating stops. A device that doesn't have the key down ignores it.
fn release_camera(keys: &OwnedFd) {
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
    // SAFETY: a descriptor of ours, and 48 bytes of ours.
    unsafe { libc::write(keys.as_raw_fd(), events.as_ptr().cast(), events.len()) };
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

    /// A reader asked for nothing: what a keyboard has while its ASUS
    /// interface is (or isn't) read.
    fn idle_reader() -> Reader {
        serve(|| None, None, |_| true).unwrap()
    }

    /// The PX13's camera key: three presses read from its ASUS interface
    /// (2026-12-12), each a report; the interface found by its USB device
    /// (the keyboard's own, not another ASUS keyboard's) and its
    /// descriptor (not the typing interface's); KEY_CAMERA, which came
    /// once, is a press only while that interface isn't read.
    #[test]
    fn the_camera_key() {
        let presses: [&[u8]; 3] = [&[0x5a, 0x85, 0x10, 0, 0, 0], &[0x5a, 0x85, 0x01, 0, 0, 0], &[0x5a, 0x85, 0x10, 0, 0, 0]];
        assert!(presses.iter().all(|r| camera_report(r)));
        assert!(!camera_report(&[0x5a, 0x7c, 0, 0, 0, 0]) && !camera_report(&[0x02, 0x85]));
        let root = PathBuf::from(format!("/var/tmp/olo-asus-keys-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let w = |p: &str, c: &[u8]| {
            let p = root.join(p);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, c).unwrap();
        };
        let asus = [0x06, 0x31, 0xff, 0x09, 0x76, 0xa1, 0x01, 0x85, 0x5a, 0x19, 0x00];
        // The PX13's keyboard (USB 3-3): its ASUS interface (1.0) and the
        // one typed on (1.2); another ASUS keyboard plugged in (5-1).
        w("devices/usb3/3-3/idVendor", b"0b05\n");
        w("devices/usb3/3-3/3-3:1.0/0003:0B05:19B6.0001/report_descriptor", &asus);
        w("devices/usb3/3-3/3-3:1.2/0003:0B05:19B6.0003/report_descriptor", &[0x05, 0x01, 0x09, 0x06, 0xa1, 0x01, 0x85, 0x01]);
        w("devices/usb3/3-3/3-3:1.2/0003:0B05:19B6.0003/input/input12/event5/uevent", b"");
        w("devices/usb5/5-1/idVendor", b"0b05\n");
        w("devices/usb5/5-1/5-1:1.0/0003:0B05:1A30.0004/report_descriptor", &asus);
        for (node, hid) in [("hidraw2", "usb5/5-1/5-1:1.0/0003:0B05:1A30.0004"), ("hidraw1", "usb3/3-3/3-3:1.0/0003:0B05:19B6.0001"), ("hidraw3", "usb3/3-3/3-3:1.2/0003:0B05:19B6.0003")] {
            std::fs::create_dir_all(root.join("sys/class/hidraw").join(node)).unwrap();
            std::os::unix::fs::symlink(root.join("devices").join(hid), root.join("sys/class/hidraw").join(node).join("device")).unwrap();
        }
        let input = root.join("devices/usb3/3-3/3-3:1.2/0003:0B05:19B6.0003/input/input12/event5");
        assert_eq!(interface_for(&root.join("sys"), Path::new("/dev"), &input), Some(PathBuf::from("/dev/hidraw1")));
        let _ = std::fs::remove_dir_all(&root);

        let mut k = px13();
        assert_eq!(k.route(|| "event4".into(), KEY_CAMERA, true, 252_311_293), Route::Pass);
        assert!(k.add("event4".into(), "ASUSTeK Computer Inc. N-KEY Device", 0x0b05));
        assert_eq!(k.route(|| "event4".into(), KEY_CAMERA, true, 252_311_293), Route::Camera);
        assert_eq!(k.route(|| "event4".into(), KEY_CAMERA, false, 257_058_360), Route::Swallow);
        k.readers.insert("event4".into(), (idle_reader(), true));
        assert_eq!(k.route(|| "event4".into(), KEY_CAMERA, true, 260_000_000), Route::CameraHeld);
        // Gone, and back: its reader went with it.
        k.remove(|| "event4".into());
        assert!(k.readers.is_empty());
    }

    /// Presses as fast as the PX13's firmware sends them, read one report
    /// each; the releases written to the keyboard's own input device, one
    /// for each asked; and the reader's thread ended as the keyboard goes.
    #[test]
    fn quick_presses_and_the_reader_ends_with_its_keyboard() {
        const GUARD: std::time::Duration = std::time::Duration::from_secs(75);
        let mut pair = [0; 2];
        // SAFETY: a new socket pair, ours (the interface's reports keep
        // their bounds, as hidraw's do).
        assert_eq!(unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0, pair.as_mut_ptr()) }, 0);
        // SAFETY: just made, each owned once.
        let (ours, firmware) = unsafe { (File::from_raw_fd(pair[0]), File::from_raw_fd(pair[1])) };
        let mut pipe = [0; 2];
        // SAFETY: a new pipe, ours: the keyboard's input device.
        assert_eq!(unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
        // SAFETY: just made, each owned once.
        let (mut device, keys) = unsafe { (File::from_raw_fd(pipe[0]), OwnedFd::from_raw_fd(pipe[1])) };
        let (tx, said) = mpsc::channel();
        let mut interface = Some(ours);
        let reader = serve(move || interface.take(), Some(keys), move |s| tx.send(s).is_ok()).unwrap();
        assert_eq!(said.recv_timeout(GUARD), Ok(Said::Reading(true)));

        use std::io::Write as _;
        for i in 0..8u8 {
            (&firmware).write_all(&[0x5a, 0x85, if i % 2 == 0 { 0x10 } else { 0x01 }, 0, 0, 0]).unwrap();
        }
        for _ in 0..8 {
            assert_eq!(said.recv_timeout(GUARD), Ok(Said::Camera));
        }
        for _ in 0..3 {
            reader.ask(Ask::Release);
        }
        let (read, got) = mpsc::channel();
        std::thread::spawn(move || {
            let mut written = [0u8; 3 * 48];
            let _ = read.send(device.read_exact(&mut written).map(|()| written).ok());
        });
        let written = got.recv_timeout(GUARD).expect("the releases within the hang guard").expect("the releases written");
        for event in written.chunks(24) {
            let (kind, code) = (u16::from_ne_bytes([event[16], event[17]]), u16::from_ne_bytes([event[18], event[19]]));
            assert!(matches!((kind, code), (1, 212) | (0, 0)), "a release of KEY_CAMERA, or the report's end: {kind} {code}");
        }

        drop(reader);
        assert_eq!(said.recv_timeout(GUARD), Err(mpsc::RecvTimeoutError::Disconnected), "the reader's thread ends with its keyboard");
    }
}
