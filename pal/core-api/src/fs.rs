//! Filesystem primitives: mount tables, mount change watching, TOCTOU-safe
//! pinned paths, atomic operations, file locking, extended attributes, and
//! sealed in-memory files.
//!
//! Designed for BSD (`getmntinfo`, `EVFILT_FS`, `*at()`, `extattr_*`, `SHM_ANON`)
//! and Linux (`/proc/self/mountinfo` + `POLLPRI`, `O_PATH`, `renameat2`, `user.*`,
//! `memfd_create`).

use std::{
    ffi::OsStr,
    fs::File,
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::PalResult;

/// Classification of a mounted filesystem.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MountKind {
    Local,
    Remote,
    Fuse,
    Virtual,
    Autofs,
}

/// Structured entry from the OS mount table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountEntry {
    pub mount_point: PathBuf,
    /// Root path within the mounted filesystem (for bind mounts and btrfs subvolumes).
    pub mount_root: PathBuf,
    pub source: String,
    pub fs_type: String,
    pub kind: MountKind,
    pub read_only: bool,
    pub device_id: Option<(u32, u32)>,
}

/// Filesystem capacity and inode statistics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsSpaceInfo {
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub available_bytes: u64,
    pub total_inodes: u64,
    pub free_inodes: u64,
    pub block_size: u64,
}

/// Unique file identity on a host (device + inode).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FileIdentity {
    pub device: u64,
    pub inode: u64,
}

/// Atomic rename behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenameMode {
    /// Fail with `PalError::AlreadyExists` if destination already exists.
    NoReplace,
    /// Atomically swap source and destination.
    Exchange,
}

/// Mode for acquiring an advisory file lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockMode {
    Shared,
    Exclusive,
}

/// Stateless mount-table query capability (ZST).
pub trait MountTableProvider {
    fn list_mounts() -> PalResult<Vec<MountEntry>>;
    fn space_info(path: &Path) -> PalResult<FsSpaceInfo>;
    /// Map canonical block-device paths to user-visible filesystem labels.
    fn volume_labels() -> PalResult<Vec<(PathBuf, String)>>;
    /// True if a mount source string identifies a loopback or memory-disk device.
    fn is_loop_source(source: &str) -> bool;
}

/// Event-driven mount-table change watcher (no polling).
/// Linux: `POLLPRI` on `/proc/self/mountinfo`; BSD: `kqueue(EVFILT_FS)`.
pub trait MountWatcher: Sized + Send {
    fn open() -> PalResult<Self>;
    /// Block until the mount table changes or `timeout` elapses. Returns `true` if changed.
    fn wait_change(&self, timeout: Option<Duration>) -> PalResult<bool>;
}

/// TOCTOU-safe pinned reference to a file or directory (replaces Linux
/// `O_PATH` + `/proc/self/fd/{}` reopening across the codebase).
///
/// Operations execute relative to the pinned handle via `*at()` semantics so
/// concurrent symlink swaps along ancestor paths cannot redirect them.
pub trait PinnedPath: Sized + Send {
    /// Pin an existing directory without following a trailing symlink.
    fn open_dir(path: &Path) -> PalResult<Self>;
    /// Pin an existing entry (file, directory, or symlink) without following a trailing symlink.
    fn open_entry(path: &Path) -> PalResult<Self>;
    /// Pin an existing entry following symlinks (useful for checking file type before reopening).
    fn open_following(path: &Path) -> PalResult<Self>;
    /// Pin a direct child entry relative to this pinned directory without following symlinks.
    fn open_child(&self, name: &OsStr) -> PalResult<Self>;
    /// True if the pinned object is a regular file.
    fn is_regular_file(&self) -> PalResult<bool>;
    /// Change permissions on the pinned inode without path re-lookup.
    fn set_mode(&self, mode: u32) -> PalResult<()>;
    /// Reopen the pinned regular file for reading (refusing symlinks/FIFOs if `nonblock`).
    fn reopen_read(&self, nonblock: bool) -> PalResult<File>;
    /// Reopen the pinned regular file for writing.
    fn reopen_write(&self, truncate: bool) -> PalResult<File>;
    /// Open a relative regular file inside this pinned directory without following symlinks.
    fn open_file_read(&self, name: &OsStr, nonblock: bool) -> PalResult<File>;
    /// Create a new regular file inside this pinned directory (atomic `O_CREAT | O_EXCL | O_NOFOLLOW`).
    fn create_file_new(&self, name: &OsStr, mode: u32) -> PalResult<File>;
    /// Create a subdirectory inside this pinned directory.
    fn create_dir(&self, name: &OsStr, mode: u32) -> PalResult<()>;
    /// Remove a file or empty directory inside this pinned directory.
    fn unlink(&self, name: &OsStr, is_dir: bool) -> PalResult<()>;
    /// List direct entry names inside this pinned directory without path re-lookup.
    fn read_dir_names(&self) -> PalResult<Vec<std::ffi::OsString>>;
    /// Bind a Unix domain listener socket named `name` inside this pinned directory
    /// without path traversal races or 108-byte path length overflow.
    fn bind_unix_listener(&self, name: &OsStr) -> PalResult<std::os::unix::net::UnixListener>;
    /// Connect to a Unix domain socket named `name` inside this pinned directory
    /// without path traversal races or 108-byte path length overflow.
    fn connect_unix_stream(&self, name: &OsStr) -> PalResult<std::os::unix::net::UnixStream>;
    /// Read the symlink target of `name` inside this pinned directory.
    fn read_link_child(&self, name: &OsStr) -> PalResult<PathBuf>;
    /// File identity (device + inode) of the pinned object.
    fn identity(&self) -> PalResult<FileIdentity>;
    /// Best-effort canonical path for diagnostics only (never required for correctness).
    fn debug_path(&self) -> Option<PathBuf>;
}

/// Options for opening a relative path strictly beneath an open directory without following symlinks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OpenBeneathFlags {
    pub read: bool,
    pub directory: bool,
    pub nonblock: bool,
    pub no_xdev: bool,
}

/// Atomic filesystem operations and metadata utilities (ZST).
pub trait AtomicFsOps {
    fn rename_atomic(from: &Path, to: &Path, mode: RenameMode) -> PalResult<()>;
    fn identity(path: &Path, follow_symlinks: bool) -> PalResult<FileIdentity>;
    fn set_permissions_nofollow(path: &Path, mode: u32) -> PalResult<()>;
    fn sync_dir(path: &Path) -> PalResult<()>;
    /// Reopen an already-open file handle read-only via a fresh file description (independent seek offset).
    fn reopen_file_readonly(file: &File) -> PalResult<File>;
    /// Reopen an already-open file handle read-write via a fresh file description.
    fn reopen_file_readwrite(file: &File) -> PalResult<File>;
    /// Materialize an open anonymous/unlinked file handle at `dest` without path races.
    fn link_file_at(file: &File, dest: &Path) -> PalResult<()>;
    /// Build a `Command` targeting an already-open executable file handle (`fexecve` / fd path).
    fn command_for_open_file(file: &File) -> PalResult<std::process::Command>;
    /// Return a best-effort OS path referencing an open file descriptor when passing to external tools (e.g. ffmpeg).
    fn fd_path_for_tool(raw_fd: i32) -> PalResult<PathBuf>;
    /// Open a POSIX shared memory object read-only (`shm_open`), independent of `/dev/shm`.
    fn open_shared_memory_readonly(name: &str) -> PalResult<File>;
    /// Unlink a POSIX shared memory object (`shm_unlink`), independent of `/dev/shm`.
    fn unlink_shared_memory(name: &str) -> PalResult<()>;
    /// Open `relative` strictly beneath `parent` without following any symlinks (Linux `openat2`, POSIX component walk).
    fn open_beneath_nofollow(parent: &File, relative: &Path, flags: OpenBeneathFlags) -> PalResult<File>;
    /// Clone file extents copy-on-write (`FICLONE` on Linux; `Ok(false)` where unsupported).
    fn reflink_file(src: &File, dst: &File) -> PalResult<bool>;
    /// True if `raw_fd` refers to a filesystem mount root (`statx(STATX_ATTR_MOUNT_ROOT)` on Linux; `false` elsewhere).
    fn is_mount_root_fd(raw_fd: i32) -> bool;
    /// Creation timestamp `(sec, nsec)` of `raw_fd` (`statx(STATX_BTIME)` on Linux; `None` elsewhere).
    fn birthtime_fd(raw_fd: i32) -> Option<(i64, i64)>;
    /// Change permissions on an open `O_PATH` or regular file descriptor without following symlinks.
    fn chmod_fd_nofollow(raw_fd: i32, mode: u32) -> PalResult<()>;
    /// Check access (`R_OK`/`W_OK`/`X_OK` bitmask) directly on an open file descriptor (`faccessat2(AT_EMPTY_PATH)`).
    /// Returns `PalError::Unsupported` when the OS cannot check access by fd alone.
    fn check_fd_access(raw_fd: i32, mode: u32) -> PalResult<bool>;
    /// Platform-conventional shared library filename (e.g. `libva.so.2` on ELF/Linux, `libva.2.dylib` on Mach-O).
    fn shared_library_name(base: &str, soversion: Option<&str>) -> String;
}

/// Kernel file-lease primitives (Linux `F_SETLEASE` / `F_GETLEASE`; `Unsupported` elsewhere) (ZST).
pub trait FileLease {
    fn acquire_read(raw_fd: i32) -> PalResult<()>;
    fn acquire_write(raw_fd: i32) -> PalResult<()>;
    /// True if a read lease is still held on `raw_fd` (true on platforms without file leases).
    fn is_read_held(raw_fd: i32) -> bool;
    fn is_held_and_release(raw_fd: i32) -> bool;
    fn release(raw_fd: i32) -> PalResult<()>;
}

/// Advisory file locking on open files (ZST).
pub trait FileLock {
    fn lock(file: &File, mode: LockMode, nonblocking: bool) -> PalResult<()>;
    fn unlock(file: &File) -> PalResult<()>;
}

/// User-namespace extended file attributes (ZST).
///
/// Keys are logical names WITHOUT any OS namespace prefix (e.g. `"olo.line_wrap"`).
/// Linux prepends `"user."`; FreeBSD targets `EXTATTR_NAMESPACE_USER`.
pub trait ExtendedAttrs {
    fn get(path: &Path, key: &str) -> PalResult<Option<Vec<u8>>>;
    fn set(path: &Path, key: &str, value: &[u8]) -> PalResult<()>;
    fn remove(path: &Path, key: &str) -> PalResult<()>;
    fn list(path: &Path) -> PalResult<Vec<String>>;
    fn get_file(file: &File, key: &str) -> PalResult<Option<Vec<u8>>>;
    fn set_file(file: &File, key: &str, value: &[u8]) -> PalResult<()>;
    fn remove_file(file: &File, key: &str) -> PalResult<()>;
    fn list_file(file: &File) -> PalResult<Vec<String>>;
}

/// Anonymous in-memory file supporting sealing (Linux `memfd_create`, BSD `shm_open(SHM_ANON)`).
pub trait SealedMemFile: Sized + Send {
    fn create(name: &str, size: usize) -> PalResult<Self>;
    fn write_all(&mut self, data: &[u8]) -> PalResult<()>;
    fn seal_readonly(&mut self) -> PalResult<()>;
    fn into_file(self) -> File;
}
