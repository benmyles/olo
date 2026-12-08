//! The files of a remote host, as the views reach them by `rex://HOST/PATH`
//! paths: listed, looked at, a folder made, renamed, written, read to a
//! local copy. A view never speaks to a host itself; the app that holds it
//! gives it a [`Remote`] ([`set`]: Tracker's speaks to Olo Rex), and
//! without one a remote path is said to be out of reach.

use std::{
    path::PathBuf,
    sync::{OnceLock, atomic::AtomicBool},
};

use olo_files::progress::CancelWake;
use olo_kit_base::tracker::RexPath;

use crate::fs::Entry;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostState {
    Connected,
    Connecting,
    Reconnecting,
    Disconnected,
    Error(String),
    RexNotRunning,
    Unknown,
}

impl HostState {
    pub fn from_wire(state: &str, err: Option<String>) -> Self {
        match state {
            "connected" => HostState::Connected,
            "connecting" => HostState::Connecting,
            "reconnecting" => HostState::Reconnecting,
            "disconnected" => HostState::Disconnected,
            "error" => HostState::Error(err.unwrap_or_else(|| "connection error".into())),
            _ => HostState::Unknown,
        }
    }

    pub fn is_connected(&self) -> bool {
        *self == HostState::Connected
    }
}

#[derive(Debug, Clone)]
pub struct HostInfo {
    pub label: String,
    pub state: HostState,
}

#[derive(Debug, Clone)]
pub struct ListResult {
    pub host: String,
    pub resolved: String,
    pub free_bytes: Option<u64>,
    pub entries: Vec<Entry>,
}

#[derive(Debug, Clone)]
pub struct StatResult {
    pub host: String,
    pub resolved: String,
    pub exists: bool,
    pub entry: Option<Entry>,
    pub endpoint_id: Option<String>,
    pub dev: Option<u64>,
    pub ino: Option<u64>,
    pub size: Option<u64>,
    pub mtime_secs: Option<i64>,
    pub mtime_nanos: Option<u32>,
    pub ctime_secs: Option<i64>,
    pub ctime_nanos: Option<u32>,
    /// `lstat` (non-following) identity fields identifying the directory entry
    /// itself (including valid and dangling symlinks) for verified removal.
    pub lstat_dev: Option<u64>,
    pub lstat_ino: Option<u64>,
    pub lstat_size: Option<u64>,
    pub lstat_mtime_secs: Option<i64>,
    pub lstat_mtime_nanos: Option<u32>,
    pub lstat_ctime_secs: Option<i64>,
    pub lstat_ctime_nanos: Option<u32>,
}

/// A remote host's files, for the views (what Tracker's `rex.rs` answers).
pub trait Remote: Send + Sync + 'static {
    /// The hosts there are, and how each is.
    fn hosts(&self) -> Result<Vec<HostInfo>, String>;
    fn host_state(&self, host: &str) -> HostState;
    fn list(&self, rex: &RexPath, hidden: bool) -> Result<ListResult, String>;
    /// [`Remote::list`], given up as soon as `cancel` is set (`wake` wakes
    /// what it waits on).
    fn list_cancellable(&self, rex: &RexPath, hidden: bool, cancel: &AtomicBool, wake: Option<&CancelWake>) -> Result<ListResult, String>;
    fn stat(&self, rex: &RexPath) -> Result<StatResult, String>;
    fn stat_cancellable(&self, rex: &RexPath, cancel: &AtomicBool, wake: Option<&CancelWake>) -> Result<StatResult, String>;
    /// A new folder (`unique`: at a free name if that one is taken): where
    /// it was made, and its item.
    fn mkdir(&self, rex: &RexPath, unique: bool) -> Result<(RexPath, Option<Entry>), String>;
    fn rename(&self, from: &RexPath, to: &RexPath, unique: bool) -> Result<RexPath, String>;
    fn write_file(&self, rex: &RexPath, unique: bool, bytes: &[u8]) -> Result<RexPath, String>;
    /// The file copied to this computer, to open: where the copy is.
    fn read_to_cache(&self, rex: &RexPath) -> Result<PathBuf, String>;
}

static REMOTE: OnceLock<Box<dyn Remote>> = OnceLock::new();

/// The app's way to its remote hosts, given once as it starts.
pub fn set(remote: impl Remote) {
    let _ = REMOTE.set(Box::new(remote));
}

fn remote() -> Result<&'static dyn Remote, String> {
    REMOTE.get().map(|r| &**r).ok_or_else(|| "Remote hosts can’t be reached from here.".to_owned())
}

pub fn hosts() -> Result<Vec<HostInfo>, String> {
    remote()?.hosts()
}

pub fn host_state(host: &str) -> HostState {
    remote().map_or(HostState::Unknown, |r| r.host_state(host))
}

pub fn list(rex: &RexPath, hidden: bool) -> Result<ListResult, String> {
    remote()?.list(rex, hidden)
}

pub fn list_cancellable(rex: &RexPath, hidden: bool, cancel: &AtomicBool, wake: Option<&CancelWake>) -> Result<ListResult, String> {
    remote()?.list_cancellable(rex, hidden, cancel, wake)
}

pub fn stat(rex: &RexPath) -> Result<StatResult, String> {
    remote()?.stat(rex)
}

pub fn stat_cancellable(rex: &RexPath, cancel: &AtomicBool, wake: Option<&CancelWake>) -> Result<StatResult, String> {
    remote()?.stat_cancellable(rex, cancel, wake)
}

pub fn mkdir(rex: &RexPath, unique: bool) -> Result<(RexPath, Option<Entry>), String> {
    remote()?.mkdir(rex, unique)
}

pub fn rename(from: &RexPath, to: &RexPath, unique: bool) -> Result<RexPath, String> {
    remote()?.rename(from, to, unique)
}

pub fn write_file(rex: &RexPath, unique: bool, bytes: &[u8]) -> Result<RexPath, String> {
    remote()?.write_file(rex, unique, bytes)
}

pub fn read_to_cache(rex: &RexPath) -> Result<PathBuf, String> {
    remote()?.read_to_cache(rex)
}
