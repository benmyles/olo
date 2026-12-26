//! Local IPC primitives: peer credentials, runtime/XDG directories, and named pipes.
//!
//! `PeerCredentials::pid` is `Option<Pid>` to support both Linux `SO_PEERCRED` /
//! FreeBSD `LOCAL_PEERPID` and BSDs whose `getpeereid(3)` only provides `uid` and `gid`.

use std::{
    fs::File,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{
    PalResult,
    process::{Gid, Pid, Uid},
};

/// Verified credentials of the peer connected to a local IPC stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerCredentials {
    pub uid: Uid,
    pub gid: Gid,
    pub pid: Option<Pid>,
}

/// Standard per-user directory layout resolved for the running OS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeDirs {
    pub runtime: PathBuf,
    pub state: PathBuf,
    pub config: PathBuf,
    pub cache: PathBuf,
    pub data: PathBuf,
}

/// Local socket peer-credential inspection (ZST).
pub trait LocalSocketCreds {
    fn peer_credentials<S: LocalSocketRef>(stream: &S) -> PalResult<PeerCredentials>;
}

/// Marker abstraction for passing a platform local stream without exposing `RawFd`
/// in platform-independent APIs; implemented by facade local socket wrappers.
pub trait LocalSocketRef {
    fn raw_handle(&self) -> i64;
}

/// Per-user runtime and XDG directory resolution (ZST).
pub trait RuntimePaths {
    fn runtime_dir() -> PathBuf;
    fn state_dir() -> PathBuf;
    fn config_dir() -> PathBuf;
    fn cache_dir() -> PathBuf;
    fn data_dir() -> PathBuf;
    fn all_dirs() -> RuntimeDirs {
        RuntimeDirs {
            runtime: Self::runtime_dir(),
            state: Self::state_dir(),
            config: Self::config_dir(),
            cache: Self::cache_dir(),
            data: Self::data_dir(),
        }
    }
}

/// Named FIFO pipe creation (ZST).
pub trait NamedPipe {
    fn create_fifo(path: &Path, mode: u32) -> PalResult<()>;
    fn open_read_nonblock(path: &Path) -> PalResult<File>;
    fn open_write_nonblock(path: &Path) -> PalResult<File>;
}

/// Abstract-namespace Unix domain sockets and async SIGIO helpers (ZST).
pub trait AbstractUnixSocket {
    /// Connect to a Linux abstract-namespace Unix socket (`Unsupported` on non-Linux).
    fn connect(name: &[u8]) -> PalResult<std::os::unix::net::UnixStream>;
    /// Bind a Linux abstract-namespace Unix listener (`Unsupported` on non-Linux).
    fn bind(name: &[u8]) -> PalResult<std::os::unix::net::UnixListener>;
    /// Configure `raw_fd` for non-blocking I/O and (where supported) SIGIO delivery to this process.
    fn set_fd_async_sigio(raw_fd: i32) -> bool;
}
