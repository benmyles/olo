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

/// The helper's unit, as Olo Doctor installs it in `/etc/systemd/system`.
pub const UNIT_FILE: &str = "olo-camera@.service";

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

/// What a USB device is, whether or not the kernel lets it work: its
/// vendor's and product's ids and its serial number, as its descriptor
/// says them (sysfs keeps them while it's off).
fn identity(dir: &Path) -> String {
    let id = |f: &str| read(&dir.join(f)).unwrap_or_default();
    format!("{}:{} {}", id("idVendor"), id("idProduct"), id("serial")).trim_end().to_owned()
}

/// The built-in cameras under `sys` (`/sys`, or a test's tree): USB
/// devices on fixed ports with a video interface, and those Olo turned
/// off. Err where the USB devices can't be read; none where there are
/// none.
pub fn built_in(sys: &Path) -> std::io::Result<Vec<Camera>> {
    let dir = match std::fs::read_dir(sys.join("bus/usb/devices")) {
        Ok(dir) => dir,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut cameras = Vec::new();
    for e in dir {
        let e = e?;
        let name = e.file_name().to_string_lossy().into_owned();
        // (Devices, not their interfaces ("1-1:1.0") or root hubs.)
        if name.contains(':') || name.starts_with("usb") {
            continue;
        }
        let dir = e.path();
        if read(&dir.join("removable")).as_deref() != Some("fixed") {
            continue;
        }
        let video = std::fs::read_dir(&dir)?.flatten().any(|i| i.file_name().to_string_lossy().contains(':') && read(&i.path().join("bInterfaceClass")).as_deref() == Some("0e"));
        // (Off, its interfaces are gone: one Olo turned off says so.)
        let on = read(&dir.join("authorized")).as_deref() != Some("0");
        if video || !on && mark(&dir).is_some() {
            cameras.push(Camera { name: read(&dir.join("product")).unwrap_or_else(|| name.clone()), dir, on });
        }
    }
    cameras.sort_by(|a, b| a.dir.cmp(&b.dir));
    Ok(cameras)
}

/// Olo's mark on a camera it turned off (in `/run/olo-camera`, by its
/// port): the device's identity then, which tells it from another
/// device whose interfaces went with it, and from a different device on
/// that port since.
fn mark(dir: &Path) -> Option<String> {
    let name = dir.file_name()?;
    read(&marks(dir).join(name)).map(|m| m.lines().next().unwrap_or_default().to_owned())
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
pub fn off(sys: &Path) -> std::io::Result<bool> {
    let all = built_in(sys)?;
    Ok(!all.is_empty() && all.iter().all(|c| !c.on))
}

/// What became of one camera as `switch` turned it.
#[derive(Debug, Clone, PartialEq)]
pub struct Switched {
    pub name: String,
    /// Err: why it wasn't turned (and it's as it was).
    pub result: Result<(), String>,
}

/// Turns every built-in camera under `sys` off or on (root: what
/// `olo-camera-switch` does), each one by itself: one that fails is
/// left as it was, and the rest are turned. A camera is marked with its
/// identity as it goes off, so it's still known as a camera while its
/// interfaces are gone; one is turned on only where it carries Olo's
/// mark and is the same device (Ben's review, 2026-12-12: "verify it's
/// the same device the key turned off"). Each write is read back.
pub fn switch(sys: &Path, on: bool) -> std::io::Result<Vec<Switched>> {
    let mut out = Vec::new();
    for c in built_in(sys)?.into_iter().filter(|c| c.on != on) {
        let result = if on { turn_on(&c) } else { turn_off(&c) };
        out.push(Switched { name: c.name, result });
    }
    Ok(out)
}

fn authorize(c: &Camera, on: bool) -> Result<(), String> {
    let file = c.dir.join("authorized");
    std::fs::write(&file, if on { "1" } else { "0" }).map_err(|e| e.to_string())?;
    match read(&file).as_deref() {
        Some(v) if v == if on { "1" } else { "0" } => Ok(()),
        other => Err(format!("the kernel says {}", other.unwrap_or("nothing"))),
    }
}

fn turn_off(c: &Camera) -> Result<(), String> {
    let marks = marks(&c.dir);
    let name = c.dir.file_name().map(|n| marks.join(n)).ok_or("no name")?;
    std::fs::create_dir_all(&marks).and_then(|()| std::fs::write(&name, format!("{}\n{}\n", identity(&c.dir), c.name))).map_err(|e| format!("can't mark it: {e}"))?;
    authorize(c, false).inspect_err(|_| {
        // (Still on: not Olo's to turn on later.)
        let _ = std::fs::remove_file(&name);
    })
}

fn turn_on(c: &Camera) -> Result<(), String> {
    match mark(&c.dir) {
        Some(id) if id == identity(&c.dir) => {}
        Some(_) => return Err("another device is on its port now".into()),
        None => return Err("Olo didn't turn it off".into()),
    }
    authorize(c, true)?;
    if let Some(name) = c.dir.file_name() {
        let _ = std::fs::remove_file(marks(&c.dir).join(name));
    }
    Ok(())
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
            std::fs::write(d.join("idVendor"), "3277\n").unwrap();
            std::fs::write(d.join("idProduct"), "0059\n").unwrap();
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
        let root = PathBuf::from(format!("/var/tmp/olo-camera-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let sys = px13(&root);
        let cams = built_in(&sys).unwrap();
        assert_eq!(cams.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["ASUS FHD webcam"]);
        assert!(!off(&sys).unwrap());
        assert_eq!(switch(&sys, false).unwrap(), [Switched { name: "ASUS FHD webcam".into(), result: Ok(()) }]);
        let auth = |n: &str| std::fs::read_to_string(sys.join("bus/usb/devices").join(n).join("authorized")).unwrap();
        assert_eq!(auth("1-1").trim(), "0");
        assert_eq!(auth("5-1").trim(), "1");
        assert_eq!(auth("3-3").trim(), "1");
        // (As the kernel does: its interfaces go.)
        for i in 0..6 {
            std::fs::remove_dir_all(sys.join(format!("bus/usb/devices/1-1/1-1:1.{i}"))).unwrap();
        }
        assert!(off(&sys).unwrap());
        assert_eq!(switch(&sys, true).unwrap(), [Switched { name: "ASUS FHD webcam".into(), result: Ok(()) }]);
        assert_eq!(auth("1-1").trim(), "1");
        assert!(!off(&sys).unwrap());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A camera is turned on only where it's the device Olo turned off
    /// (another on its port since stays off), one that fails is named and
    /// left unmarked, and USB that can't be read is an error, never "on".
    #[test]
    fn only_the_same_camera_comes_back() {
        let root = PathBuf::from(format!("/var/tmp/olo-camera-same-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let sys = px13(&root);
        let cam = sys.join("bus/usb/devices/1-1");
        switch(&sys, false).unwrap();
        // Another camera module on that port since.
        std::fs::write(cam.join("idProduct"), "00ff\n").unwrap();
        let done = switch(&sys, true).unwrap();
        assert_eq!(done.len(), 1);
        assert!(done[0].result.is_err(), "{done:?}");
        assert_eq!(std::fs::read_to_string(cam.join("authorized")).unwrap().trim(), "0");

        // A camera the kernel won't let go of: named, and not marked as
        // Olo's to turn on.
        let sys = px13(&root.join("stuck"));
        let auth = sys.join("bus/usb/devices/1-1/authorized");
        std::fs::remove_file(&auth).unwrap();
        std::fs::create_dir(&auth).unwrap();
        let done = switch(&sys, false).unwrap();
        assert!(done[0].result.is_err(), "{done:?}");
        assert!(!root.join("stuck/run/olo-camera/1-1").exists());

        let unreadable = root.join("unreadable/sys/bus/usb/devices");
        std::fs::create_dir_all(unreadable.parent().unwrap()).unwrap();
        std::fs::write(&unreadable, "").unwrap();
        assert!(built_in(&root.join("unreadable/sys")).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}
