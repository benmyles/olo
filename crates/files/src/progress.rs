//! What a file job says of how far it has got, and how it is stopped: the
//! counters a worker moves and a status line reads ([`Progress`]), what
//! counts as progress ([`Progress::fraction`]), and the Stop that wakes a
//! worker blocked on a socket at once ([`CancelWake`]). Tracker's jobs and
//! the Armada daemon's, the same.

use olo_sync::Mutex;
use std::{
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};

/// Counters the worker updates and the status window reads.
#[derive(Debug, Default)]
pub struct Progress {
    pub total_bytes: AtomicU64,
    pub done_bytes: AtomicU64,
    pub total_items: AtomicU64,
    pub done_items: AtomicU64,
    /// Still measuring what there is to do.
    pub counting: AtomicBool,
    /// Name of the item being worked on.
    pub current: Mutex<String>,
}

impl Progress {
    /// 0–1. Each item counts as `ITEM_COST` bytes of work as well as its
    /// size, so thousands of tiny files and one huge one both move the bar
    /// at the pace the job actually goes.
    pub fn fraction(&self) -> f32 {
        const ITEM_COST: f64 = 64.0 * 1024.0;
        let (tb, db) = (self.total_bytes.load(Ordering::Relaxed), self.done_bytes.load(Ordering::Relaxed));
        let (ti, di) = (self.total_items.load(Ordering::Relaxed), self.done_items.load(Ordering::Relaxed));
        let total = tb as f64 + ti as f64 * ITEM_COST;
        if total == 0.0 || self.counting.load(Ordering::Relaxed) {
            return 0.0;
        }
        ((db.min(tb) as f64 + di.min(ti) as f64 * ITEM_COST) / total).min(1.0) as f32
    }

    /// The item being worked on now, by its name (as the status shows it).
    pub fn set_current(&self, name: String) {
        if let Ok(mut c) = self.current.lock() {
            *c = name;
        }
    }
}

/// The error a stopped job unwinds with.
pub fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "cancelled")
}

/// Wakeable `eventfd` paired with a job's cancel flag so blocking Unix-socket
/// waits (Tracker's Rex calls) observe Stop immediately with zero 200 ms
/// polling.
#[derive(Debug)]
pub struct CancelWake(Option<OwnedFd>);

impl Default for CancelWake {
    fn default() -> Self {
        Self::new()
    }
}

impl CancelWake {
    pub fn new() -> Self {
        // SAFETY: eventfd(0, EFD_NONBLOCK | EFD_CLOEXEC) returns a fresh fd or -1.
        let fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        if fd < 0 {
            Self(None)
        } else {
            // SAFETY: fd >= 0 is a freshly created owned descriptor.
            Self(Some(unsafe { OwnedFd::from_raw_fd(fd) }))
        }
    }

    pub fn wake(&self) {
        if let Some(fd) = &self.0 {
            let one: u64 = 1;
            // SAFETY: writing 8 bytes to a non-blocking eventfd is thread-safe.
            let _ = unsafe { libc::write(fd.as_raw_fd(), (&raw const one).cast::<libc::c_void>(), 8) };
        }
    }

    pub fn raw_fd(&self) -> Option<RawFd> {
        self.0.as_ref().map(AsRawFd::as_raw_fd)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn progress(total_bytes: u64, done_bytes: u64, total_items: u64, done_items: u64) -> Progress {
        let p = Progress::default();
        p.total_bytes.store(total_bytes, Ordering::Relaxed);
        p.done_bytes.store(done_bytes, Ordering::Relaxed);
        p.total_items.store(total_items, Ordering::Relaxed);
        p.done_items.store(done_items, Ordering::Relaxed);
        p
    }

    /// What a bar shows: nothing while still counting; thousands of empty
    /// files move it as items, one big file as bytes; never past the end
    /// when a file grew while it was copied.
    #[test]
    fn what_counts_as_progress() {
        let counting = progress(1 << 30, 1 << 29, 1, 0);
        counting.counting.store(true, Ordering::Relaxed);
        assert_eq!(counting.fraction(), 0.0);
        assert_eq!(progress(0, 0, 0, 0).fraction(), 0.0);
        assert!((progress(0, 0, 10_000, 5_000).fraction() - 0.5).abs() < 1e-6);
        assert!((progress(1 << 30, 1 << 29, 1, 0).fraction() - 0.5).abs() < 0.001);
        assert_eq!(progress(100, 300, 1, 1).fraction(), 1.0);
    }
}
