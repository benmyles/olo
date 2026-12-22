//! One connection's shared state: what its RDP handlers (display, input,
//! sound, clipboard) and the service's loop each need of it, from the
//! moment the device connects until the computer is given back.

use std::{
    os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
};

use ironrdp_server::ServerEvent;
use olo_protocol::remote_desktop::{Device, Input, Size};
use tokio::sync::{mpsc, watch};

/// Where the device wants this computer's sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SoundAt {
    /// On the device (the usual).
    Device,
    /// At this computer: the device asked for it to stay here.
    Computer,
    /// Nowhere: the device asked for none.
    Nowhere,
}

/// What one connection's handlers share.
pub struct Session {
    /// Who it is, as app_server's curtain says: its address until the
    /// password has passed, then its name from Tailscale if it has one.
    device: Mutex<Device>,
    /// Sound and the clipboard, as Preferences had them when it connected.
    pub sound: bool,
    pub clipboard: bool,
    /// app_server's Remote Desktop socket, and the Wayland display
    /// REMOTE-1 is captured from (None: `WAYLAND_DISPLAY`'s).
    pub app_server: PathBuf,
    pub wayland: Option<String>,
    /// The device's scale (its `desktop_scale_factor`, 100 to 500), once
    /// it has said.
    pub scale: Mutex<Option<u32>>,
    pub sound_at: Mutex<SoundAt>,
    /// The connection's events (EGFX's messages, sound, the clipboard,
    /// the end), once the server has given them.
    pub events: Mutex<Option<mpsc::UnboundedSender<ServerEvent>>>,
    /// The device's keys and pointer, on to app_server, from Enter on.
    pub input: Mutex<Option<mpsc::UnboundedSender<Vec<Input>>>>,
    /// A new size the device asked for, on to app_server.
    pub resize: Mutex<Option<mpsc::UnboundedSender<Size>>>,
    /// Whether the session is locked; locked until app_server says
    /// otherwise (the clipboard is shared only while it's open).
    pub locked: watch::Sender<bool>,
    /// Set once the computer is to be given back: every thread of the
    /// connection ends.
    pub stop: AtomicBool,
    /// Wakes the capture thread (a frame acknowledged, EGFX ready, stop).
    pub wake: Wake,
    /// EGFX is ready for frames.
    pub gfx_ready: AtomicBool,
    /// Whether app_server's remote session is still open: false before
    /// Enter and once app_server has closed it, which the next device
    /// waits for.
    pub open: watch::Sender<bool>,
}

impl Session {
    pub fn new(device: Device, sound: bool, clipboard: bool, app_server: PathBuf, wayland: Option<String>) -> std::io::Result<Arc<Session>> {
        Ok(Arc::new(Session {
            device: Mutex::new(device),
            sound,
            clipboard,
            app_server,
            wayland,
            scale: Mutex::new(None),
            sound_at: Mutex::new(SoundAt::Device),
            events: Mutex::new(None),
            input: Mutex::new(None),
            resize: Mutex::new(None),
            locked: watch::channel(true).0,
            stop: AtomicBool::new(false),
            wake: Wake::new()?,
            gfx_ready: AtomicBool::new(false),
            open: watch::channel(false).0,
        }))
    }

    pub fn device(&self) -> Device {
        self.device.lock().unwrap().clone()
    }

    pub fn set_device(&self, device: Device) {
        *self.device.lock().unwrap() = device;
    }

    /// Send the connection an event; false once it has gone.
    pub fn send(&self, event: ServerEvent) -> bool {
        self.events.lock().unwrap().as_ref().is_some_and(|s| s.send(event).is_ok())
    }

    /// Whether the clipboard may be shared now: ticked, and the session
    /// open (never while it's locked).
    pub fn clipboard_open(&self) -> bool {
        self.clipboard && !*self.locked.borrow() && !self.stopping()
    }

    pub fn stopping(&self) -> bool {
        self.stop.load(SeqCst)
    }

    /// End every thread of the connection.
    pub fn stop(&self) {
        self.stop.store(true, SeqCst);
        self.wake.poke();
        *self.input.lock().unwrap() = None;
        *self.resize.lock().unwrap() = None;
    }

    /// Wait until app_server has closed the remote session (at once if
    /// it never opened one): only then does it take another.
    pub async fn closed(&self) {
        let mut open = self.open.subscribe();
        let _ = open.wait_for(|open| !open).await;
    }
}

/// A pipe that wakes a thread waiting in `poll` beside its other
/// descriptors.
pub struct Wake {
    read: OwnedFd,
    write: OwnedFd,
}

impl Wake {
    fn new() -> std::io::Result<Wake> {
        let mut fds = [0; 2];
        // SAFETY: pipe2 into two ints, each owned from here on.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: the two descriptors pipe2 made.
        Ok(unsafe { Wake { read: OwnedFd::from_raw_fd(fds[0]), write: OwnedFd::from_raw_fd(fds[1]) } })
    }

    pub fn poke(&self) {
        // SAFETY: one byte to our own pipe (a full pipe is awake anyway).
        unsafe { libc::write(self.write.as_raw_fd(), [1u8].as_ptr().cast(), 1) };
    }

    pub fn drain(&self) {
        let mut buf = [0u8; 64];
        // SAFETY: reading our own non-blocking pipe.
        while unsafe { libc::read(self.read.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) } > 0 {}
    }

    pub fn fd(&self) -> RawFd {
        self.read.as_raw_fd()
    }
}
