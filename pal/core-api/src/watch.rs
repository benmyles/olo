//! Event-driven filesystem watching primitives.
//!
//! Designed so Linux implements this via `inotify` and BSD implements it via
//! `kqueue(EVFILT_VNODE)`. In particular, `WatchEvent::name` is `Option<OsString>`
//! because `kqueue` reports directory modifications without always naming the
//! changed child entry.

use std::{ffi::OsString, path::Path, time::Duration};

use crate::PalResult;

/// Opaque token returned when adding a watch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WatchToken(pub u64);

/// Bitmask of filesystem events to subscribe to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WatchMask(u32);

impl WatchMask {
    pub const CREATE: Self = Self(1 << 0);
    pub const DELETE: Self = Self(1 << 1);
    pub const MODIFY: Self = Self(1 << 2);
    pub const ATTRIB: Self = Self(1 << 3);
    pub const CLOSE_WRITE: Self = Self(1 << 4);
    pub const MOVED_FROM: Self = Self(1 << 5);
    pub const MOVED_TO: Self = Self(1 << 6);
    pub const DELETE_SELF: Self = Self(1 << 7);
    pub const MOVE_SELF: Self = Self(1 << 8);
    pub const ONLY_DIR: Self = Self(1 << 9);
    pub const EXCL_UNLINK: Self = Self(1 << 10);
    pub const OPEN: Self = Self(1 << 11);
    pub const MASK_ADD: Self = Self(1 << 12);

    pub const fn empty() -> Self {
        Self(0)
    }

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    pub const fn bits(self) -> u32 {
        self.0
    }
}

/// Normalized event kind emitted by `FsWatcher`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchEventKind {
    Created,
    Deleted,
    Modified,
    MetadataChanged,
    ClosedAfterWrite,
    MovedFrom,
    MovedTo,
    SelfDeleted,
    SelfMoved,
    WatchRemoved,
    QueueOverflow,
    Opened,
}

/// Single normalized filesystem watch event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchEvent {
    pub token: WatchToken,
    pub kind: WatchEventKind,
    /// Child entry name when the backend supplies one (`inotify`); `None` on
    /// directory-level coalesced notifications (`kqueue`) or self/overflow events.
    pub name: Option<OsString>,
    pub is_dir: bool,
    pub cookie: u32,
}

/// Readiness outcome returned by `FsWatcher::wait_ready`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WatchWaitResult {
    pub events_ready: bool,
    pub woken: bool,
}

/// Event-driven kernel filesystem watcher handle (`Send + Sync` so a background
/// waiter thread can sleep while other threads register/remove watches or wake it).
pub trait FsWatcher: Sized + Send + Sync {
    type Pinned: crate::fs::PinnedPath;

    fn open() -> PalResult<Self>;
    fn watch_path(&self, path: &Path, mask: WatchMask) -> PalResult<WatchToken>;
    /// Watch an already-pinned file or directory handle without re-resolving its path.
    fn watch_pinned(&self, pinned: &Self::Pinned, mask: WatchMask) -> PalResult<WatchToken>;
    fn unwatch(&self, token: WatchToken) -> PalResult<()>;
    /// Wake a concurrent `wait_events` / `wait_ready` call from another thread.
    fn wake(&self) -> PalResult<()>;
    /// Sleep until events or a `wake()` arrives (or until `timeout` elapses).
    /// When `wake_only` is true, only `wake()` interrupts the sleep (used for burst coalescing).
    fn wait_ready(&self, timeout: Option<Duration>, wake_only: bool) -> PalResult<WatchWaitResult>;
    /// Non-blockingly drain all currently queued watch events into `out`.
    fn drain_events(&self, out: &mut Vec<WatchEvent>) -> PalResult<usize>;
    /// Wait for events up to `timeout` (`None` blocks until event or wake) and drain them into `out`.
    fn wait_events(&self, timeout: Option<Duration>, out: &mut Vec<WatchEvent>) -> PalResult<usize> {
        let ready = self.wait_ready(timeout, false)?;
        if !ready.events_ready {
            return Ok(0);
        }
        self.drain_events(out)
    }
}
