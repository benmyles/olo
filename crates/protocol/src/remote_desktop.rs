//! Remote Desktop's private socket (issue #152): how
//! `olo-remote-desktop`, the person's own Remote Desktop service, asks
//! app_server for the display a connected device sees (`REMOTE-1`) and
//! gives it the device's keys and pointer.
//!
//! Only the app_server that holds the seat offers the socket, never a
//! test desktop or an Agent Screen, and it takes one client at a time.
//! That client is the service, either a program that the session which
//! started app_server started too, or a process of the person's
//! `olo-remote-desktop.service`. In both cases it runs
//! `olo-remote-desktop` from beside app_server, as the same user.
//! Anyone else is refused. One JSON line goes each way per message, as
//! on app_server's IPC.
//!
//! The order of what happens is the security story:
//!
//! - On `Enter`, app_server locks the session and holds off the
//!   computer's own keyboard, pointer and touch. It puts its displays to
//!   sleep and adds REMOTE-1 with every window on it. Only then does it
//!   answer `Entered`. The service captures REMOTE-1 after that, never
//!   before.
//! - When the socket closes for any reason, or on `Leave`, app_server
//!   locks the session, gives the windows back to the computer's
//!   displays, removes REMOTE-1 and lets the computer's input through to
//!   the lock screen.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The display a connected device sees.
pub const OUTPUT: &str = "REMOTE-1";
/// The program that may connect: beside app_server.
pub const PROGRAM: &str = "olo-remote-desktop";
/// The person's systemd user unit that runs it before sign-in.
pub const UNIT: &str = "olo-remote-desktop.service";

/// REMOTE-1 is never smaller than this, in points.
pub const LEAST_POINTS: (u32, u32) = (1280, 800);
/// REMOTE-1 is never larger than this, in pixels.
pub const MOST_PIXELS: (u32, u32) = (3840, 2160);

/// Where app_server offers the socket, in the runtime folder (mode 0600).
pub fn socket(runtime: &Path, display: &str) -> PathBuf {
    runtime.join(format!("olo-{display}-remote"))
}

/// Who is connected, as the computer tells the person at it (the
/// curtain on its own displays).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    /// Its name from Tailscale, else its address. Never the name an RDP
    /// client claims for itself.
    pub name: String,
    /// The network it came over, as Remote Desktop's panel names it
    /// ("Tailscale", "Wi-Fi “Harbor”").
    pub network: String,
}

/// REMOTE-1's size in pixels and its scale.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Size {
    pub width: u32,
    pub height: u32,
    pub scale: f64,
}

impl Size {
    /// The size REMOTE-1 takes for what a device asked: its scale rounded
    /// to 1, 1.25, 1.5, 1.75 or 2, at least [`LEAST_POINTS`] (a smaller
    /// scale first, then more pixels in the same shape), at most
    /// [`MOST_PIXELS`] (which wins for a shape too long for both), each
    /// side even.
    pub fn fitted(self) -> Size {
        let scale = if self.scale.is_finite() { ((self.scale * 4.0).round() / 4.0).clamp(1.0, 2.0) } else { 1.0 };
        let (mut w, mut h) = (self.width.max(1) as f64, self.height.max(1) as f64);
        let (least_w, least_h) = (LEAST_POINTS.0 as f64, LEAST_POINTS.1 as f64);
        let mut scale = scale;
        while scale > 1.0 && (w / scale < least_w || h / scale < least_h) {
            scale -= 0.25;
        }
        let grow = (least_w * scale / w).max(least_h * scale / h).max(1.0);
        (w, h) = (w * grow, h * grow);
        let shrink = (w / MOST_PIXELS.0 as f64).max(h / MOST_PIXELS.1 as f64).max(1.0);
        (w, h) = (w / shrink, h / shrink);
        let even = |v: f64, most: u32| ((v.round() as u32).div_ceil(2) * 2).min(most);
        Size { width: even(w, MOST_PIXELS.0), height: even(h, MOST_PIXELS.1), scale }
    }
}

/// What the service asks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Ask {
    /// A device has passed the Remote Desktop password: lock the session,
    /// hold off the computer's own input, darken its displays and add
    /// REMOTE-1 at `size`. Answered with `Entered` once it is all done.
    Enter { device: Device, size: Size },
    /// The device's display changed size (Display Control). Answered
    /// with `Resized`.
    Resize { size: Size },
    /// The device's keys and pointer, in order.
    Input { events: Vec<Input> },
    /// The device has gone. Closing the socket does the same.
    Leave,
}

/// One of the device's keys or pointer movements.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Input {
    /// The pointer to (x, y) in REMOTE-1's pixels.
    Pointer { x: f64, y: f64 },
    /// An evdev button (0x110 left, 0x111 right, 0x112 middle, 0x113 and
    /// 0x114 back and forward).
    Button { button: u32, pressed: bool },
    /// An evdev key, typed on the session's own keyboard layout.
    Key { key: u32, pressed: bool },
    /// A character by its keysym, for devices that send characters
    /// rather than keys (phones and tablets).
    Keysym { keysym: u32, pressed: bool },
    /// A wheel turned by whole notches (positive: down, right).
    Wheel { dx: i32, dy: i32 },
}

/// What app_server tells the service.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Said {
    /// REMOTE-1 is there at `size`, the session locked and the computer's
    /// own input held off: capture it now.
    Entered { size: Size },
    /// REMOTE-1 now has `size`.
    Resized { size: Size },
    /// Whether the session is locked: after `Entered`, and whenever it
    /// changes while a device is connected.
    Locked { locked: bool },
    /// app_server ended the remote session itself: disconnect the device.
    Ended { why: Ending },
    /// The request can't be done (`message` says why). A refused
    /// connection gets this before the socket closes.
    Refused { message: String },
}

/// Why app_server ended a remote session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ending {
    /// Someone pressed Return at the computer.
    Console,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fit(width: u32, height: u32, scale: f64) -> (u32, u32, f64) {
        let s = Size { width, height, scale }.fitted();
        (s.width, s.height, s.scale)
    }

    // What a device's display gets: its own size where that is room
    // enough, a scale that leaves 1280 × 800 points, never a larger
    // picture than 4K.
    #[test]
    fn a_devices_display_gets_room_for_the_desktop() {
        assert_eq!(fit(2880, 1800, 2.0), (2880, 1800, 2.0), "a MacBook's display as it is");
        assert_eq!(fit(1920, 1080, 1.3), (1920, 1080, 1.25), "the scale rounded to a quarter");
        assert_eq!(fit(1920, 1200, 2.0), (1920, 1200, 1.5), "2x would leave 960 × 600 points");
        assert_eq!(fit(1024, 768, 1.0), (1280, 960, 1.0), "too small: more pixels in the same shape");
        assert_eq!(fit(5120, 2880, 2.0), (3840, 2160, 2.0), "a 5K display sent as 4K");
        assert_eq!(fit(1365, 1025, 1.0), (1366, 1026, 1.0), "each side even, for the encoder");
        assert_eq!(fit(1920, 1080, f64::NAN), (1920, 1080, 1.0), "no scale given");
    }
}
