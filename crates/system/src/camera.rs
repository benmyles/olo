//! The computer's own cameras, off and on: a laptop's camera key (an ASUS
//! ProArt PX13's F10, `KEY_CAMERA`; `KEY_CAMERA_ACCESS_TOGGLE` on others)
//! takes them from every program at once. A camera is a USB device with a
//! video interface (class 0x0e) on a port the firmware says is fixed (not
//! one a webcam is plugged into). Off is the kernel's own: the device's
//! `authorized` is 0, its drivers let go and its nodes gone, so nothing
//! can open it, however it asks; on, it's 1 and the device comes back as
//! at start-up. Its infrared camera, in the same module, goes with it
//! (Face unlock then waits for it).
//!
//! `authorized` is root's to write. The session starts
//! `olo-camera@off.service` or `@on.service`, which runs
//! `olo-camera-switch` as root, and Olo's polkit rule lets the person at
//! the computer start those two and nothing else (both installed by Olo
//! Doctor, "camera-switch"). Reading needs nothing.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

/// The unit the session starts for `on` (`olo-camera@.service`).
pub fn unit(on: bool) -> String {
    format!("olo-camera@{}.service", if on { "on" } else { "off" })
}

/// A built-in camera, as sysfs has it.
#[derive(Debug, Clone, PartialEq)]
pub struct Camera {
    /// Its USB device's folder (`/sys/bus/usb/devices/1-1`).
    pub dir: PathBuf,
    /// What it calls itself ("ASUS FHD webcam").
    pub name: String,
    /// Whether the kernel lets it work (`authorized`).
    pub on: bool,
}

fn read(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok().map(|s| s.trim().to_owned())
}

/// The built-in cameras under `sys` (`/sys`, or a test's tree): USB
/// devices on fixed ports with a video interface.
pub fn built_in(sys: &Path) -> Vec<Camera> {
    let Ok(dir) = std::fs::read_dir(sys.join("bus/usb/devices")) else { return Vec::new() };
    let mut cameras: Vec<Camera> = dir
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            // (Devices, not their interfaces ("1-1:1.0") or root hubs.)
            if name.contains(':') || name.starts_with("usb") {
                return None;
            }
            let dir = e.path();
            if read(&dir.join("removable")).as_deref() != Some("fixed") {
                return None;
            }
            let video = std::fs::read_dir(&dir).ok()?.flatten().any(|i| i.file_name().to_string_lossy().contains(':') && read(&i.path().join("bInterfaceClass")).as_deref() == Some("0e"));
            // (Off, its interfaces are gone: one it turned off says so.)
            let on = read(&dir.join("authorized")).as_deref() != Some("0");
            (video || !on && marked(&dir)).then(|| Camera { name: read(&dir.join("product")).unwrap_or_else(|| name.clone()), dir, on })
        })
        .collect();
    cameras.sort_by(|a, b| a.dir.cmp(&b.dir));
    cameras
}

/// What tells a camera turned off from another device whose interfaces
/// went with it: Olo's own mark, left by `switch` (its name in
/// `/run/olo-camera`).
fn marked(dir: &Path) -> bool {
    let Some(name) = dir.file_name() else { return false };
    marks(dir).join(name).is_file()
}

/// Where `switch` marks the cameras it turned off: under `/run` beside
/// the `sys` given (a test's tree has its own).
fn marks(device: &Path) -> PathBuf {
    // device = SYS/bus/usb/devices/NAME
    let sys = device.ancestors().nth(4).unwrap_or(Path::new("/sys"));
    let root = sys.parent().unwrap_or(Path::new("/"));
    root.join("run/olo-camera")
}

/// Whether the built-in cameras are off: there is one, and none is on.
pub fn off(sys: &Path) -> bool {
    let all = built_in(sys);
    !all.is_empty() && all.iter().all(|c| !c.on)
}

/// Turns every built-in camera under `sys` off or on (root: what
/// `olo-camera-switch` does). Each is marked as it goes off, so it is
/// still known as a camera while its interfaces are gone.
pub fn switch(sys: &Path, on: bool) -> std::io::Result<usize> {
    let cameras = built_in(sys);
    let mut done = 0;
    for c in &cameras {
        if c.on == on {
            continue;
        }
        let name = c.dir.file_name().map(|n| n.to_owned()).unwrap_or_default();
        let marks = marks(&c.dir);
        if !on {
            std::fs::create_dir_all(&marks)?;
            std::fs::write(marks.join(&name), &c.name)?;
        }
        std::fs::write(c.dir.join("authorized"), if on { "1" } else { "0" })?;
        if on {
            let _ = std::fs::remove_file(marks.join(&name));
        }
        done += 1;
    }
    Ok(done)
}

/// Asks root's helper to turn the built-in cameras off or on, and waits
/// (at most five seconds) for it (a blocking call: from a worker). Err
/// where the helper isn't installed or polkit refuses.
pub fn ask(on: bool) -> crate::Result<()> {
    crate::systemd::start_afresh(&unit(on), Duration::from_secs(5))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A ProArt PX13's camera module (its RGB and infrared cameras, one
    /// USB device on a fixed port, read 2026-12-11), its keyboard, and a
    /// webcam plugged in.
    fn px13(root: &Path) -> PathBuf {
        let sys = root.join("sys");
        let dev = |name: &str, removable: &str, product: &str, interfaces: &[&str]| {
            let d = sys.join("bus/usb/devices").join(name);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("removable"), format!("{removable}\n")).unwrap();
            std::fs::write(d.join("authorized"), "1\n").unwrap();
            std::fs::write(d.join("product"), format!("{product}\n")).unwrap();
            for (i, c) in interfaces.iter().enumerate() {
                let f = d.join(format!("{name}:1.{i}"));
                std::fs::create_dir_all(&f).unwrap();
                std::fs::write(f.join("bInterfaceClass"), format!("{c}\n")).unwrap();
            }
        };
        dev("1-1", "fixed", "ASUS FHD webcam", &["0e", "0e", "0e", "0e", "03", "fe"]);
        dev("3-3", "fixed", "N-KEY Device", &["03", "03", "03"]);
        dev("5-1", "removable", "Logitech BRIO", &["0e", "0e", "01"]);
        sys
    }

    /// The key turns the built-in camera off (the kernel's `authorized`)
    /// and on again, never a webcam plugged in nor the keyboard; off, it
    /// is still known as the camera though the kernel took its
    /// interfaces away.
    #[test]
    fn off_and_on_again() {
        let root = std::env::temp_dir().join(format!("olo-camera-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let sys = px13(&root);
        let cams = built_in(&sys);
        assert_eq!(cams.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["ASUS FHD webcam"]);
        assert!(!off(&sys));
        assert_eq!(switch(&sys, false).unwrap(), 1);
        let auth = |n: &str| std::fs::read_to_string(sys.join("bus/usb/devices").join(n).join("authorized")).unwrap();
        assert_eq!(auth("1-1").trim(), "0");
        assert_eq!(auth("5-1").trim(), "1");
        assert_eq!(auth("3-3").trim(), "1");
        // (As the kernel does: its interfaces go.)
        for i in 0..6 {
            std::fs::remove_dir_all(sys.join(format!("bus/usb/devices/1-1/1-1:1.{i}"))).unwrap();
        }
        assert!(off(&sys));
        assert_eq!(switch(&sys, true).unwrap(), 1);
        assert_eq!(auth("1-1").trim(), "1");
        assert!(!off(&sys));
        let _ = std::fs::remove_dir_all(&root);
    }
}
