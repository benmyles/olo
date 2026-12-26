//! Process inspection, identity, lifecycle handles, and signals.
//!
//! Designed around common BSD (`sysctl`/`libprocstat`/`kqueue`) and Linux
//! (`procfs`/`pidfd`) semantics. Durations use `std::time::Duration` rather
//! than kernel clock ticks, and PID reuse is guarded by opaque `ProcessToken`
//! values.

use std::{ffi::OsString, path::PathBuf, time::Duration};

use serde::{Deserialize, Serialize};

use crate::PalResult;

/// Operating-system process identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Pid(pub u32);

impl Pid {
    pub const fn as_raw(self) -> u32 {
        self.0
    }

    pub const fn as_i32(self) -> i32 {
        self.0 as i32
    }
}

/// Operating-system user identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Uid(pub u32);

impl Uid {
    pub const fn as_raw(self) -> u32 {
        self.0
    }
}

/// Operating-system group identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Gid(pub u32);

impl Gid {
    pub const fn as_raw(self) -> u32 {
        self.0
    }
}

/// Operating-system thread identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Tid(pub u32);

/// Opaque identity pairing a `Pid` with a platform-monotonic start identifier
/// so callers can tell whether a PID was reused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProcessToken {
    pub pid: Pid,
    /// Platform-monotonic start token (clock ticks on Linux, start timestamp on BSD).
    pub start_id: u64,
}

/// High-level execution state of a process or thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProcessState {
    Running,
    Sleeping,
    DiskSleep,
    Stopped,
    TracingStop,
    Zombie,
    Dead,
    Idle,
    Unknown,
}

impl ProcessState {
    /// Short single-letter indicator matching standard process tables.
    pub const fn code(self) -> char {
        match self {
            Self::Running => 'R',
            Self::Sleeping => 'S',
            Self::DiskSleep => 'D',
            Self::Stopped => 'T',
            Self::TracingStop => 't',
            Self::Zombie => 'Z',
            Self::Dead => 'X',
            Self::Idle => 'I',
            Self::Unknown => '?',
        }
    }
}

/// Executable image resolved for a running process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutableInfo {
    /// Path to the executable image on disk (with any trailing `" (deleted)"` stripped).
    pub path: PathBuf,
    /// True if the underlying binary was unlinked or replaced since process launch.
    pub deleted: bool,
}

/// Basic process metadata cheap to fetch for every running process.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProcessSummary {
    pub token: ProcessToken,
    pub parent: Option<Pid>,
    pub pgrp: Pid,
    pub session: Pid,
    pub uid: Uid,
    pub effective_uid: Uid,
    pub name: String,
    pub state: ProcessState,
    pub nice: i32,
    pub threads: u32,
    pub cpu_user: Duration,
    pub cpu_system: Duration,
    /// Time elapsed since boot when this process started, if available.
    pub started_since_boot: Option<Duration>,
    /// Resident memory in bytes.
    pub rss_bytes: u64,
    /// True if this is a kernel thread (no user-space address space).
    pub is_kernel_thread: bool,
    /// Logical CPU index the process last executed on, if available.
    pub last_cpu: Option<u32>,
    /// Controlling terminal device number (`tty_nr`), or 0 if none.
    pub tty_nr: u64,
}

/// Memory breakdown for a single process.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessMemory {
    pub rss_bytes: u64,
    pub virtual_bytes: u64,
    pub shared_bytes: u64,
    pub anon_rss_bytes: Option<u64>,
    pub peak_rss_bytes: Option<u64>,
    pub private_dirty_bytes: Option<u64>,
    pub swap_bytes: Option<u64>,
    pub pss_bytes: Option<u64>,
    pub pss_anon_bytes: Option<u64>,
    pub pss_file_bytes: Option<u64>,
    pub pss_shmem_bytes: Option<u64>,
}

/// Cumulative I/O counters for a single process.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessIo {
    pub read_bytes: u64,
    pub write_bytes: u64,
    pub syscr_bytes: u64,
    pub syscw_bytes: u64,
}

/// Information about a single thread belonging to a process.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThreadInfo {
    pub tid: Tid,
    pub name: String,
    pub state: ProcessState,
    pub nice: i32,
    pub cpu_user: Duration,
    pub cpu_system: Duration,
    pub wait_channel: Option<String>,
    pub last_cpu: Option<u32>,
}

/// Resource limits for a target process.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessLimits {
    pub open_files_soft: Option<u64>,
    pub open_files_hard: Option<u64>,
    pub max_processes_soft: Option<u64>,
    pub max_processes_hard: Option<u64>,
    pub locked_memory_soft: Option<u64>,
    pub locked_memory_hard: Option<u64>,
    pub rt_time_soft_us: Option<u64>,
    pub rt_time_hard_us: Option<u64>,
}

/// System-wide advisory file lock entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileLockInfo {
    pub pid: Option<Pid>,
    pub dev_major: u32,
    pub dev_minor: u32,
    pub inode: u64,
    pub is_write: bool,
    pub is_waiting: bool,
}

/// Effective and permitted privilege capability masks of a process.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessCapabilities {
    pub effective: u64,
    pub permitted: u64,
}

/// Single virtual memory mapping of a process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryMapRegion {
    pub start: u64,
    pub end: u64,
    pub perms: String,
    pub path: Option<String>,
}

/// Snapshot of a process currently blocked inside a system call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockedSyscall {
    pub number: i64,
    pub args: [u64; 6],
}

/// Per-process GPU DRM client memory and engine usage (from fdinfo).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DrmClientUsage {
    pub driver: String,
    pub client_id: u64,
    pub pdev: Option<String>,
    pub memory_resident_bytes: u64,
    pub memory_total_bytes: u64,
    pub engine_busy_ns: Vec<(String, u64)>,
}

/// Summary of an open file descriptor held by a process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenFileInfo {
    pub fd: i32,
    pub target: PathBuf,
    /// Socket inode or kernel object identifier, when the descriptor refers to a socket.
    pub socket_id: Option<u64>,
    /// True if the descriptor targets a terminal or pseudo-terminal device.
    pub is_tty: bool,
}

/// Context-switch counters for a process.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextSwitches {
    pub voluntary: u64,
    pub nonvoluntary: u64,
}

/// POSIX/Unix signals supported by `ProcessControl` and `ProcessHandle`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Signal {
    Hup,
    Int,
    Quit,
    Kill,
    Term,
    Stop,
    Cont,
    Usr1,
    Usr2,
    Urg,
}

/// Outcome of waiting on a process handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitOutcome {
    Exited,
    TimedOut,
}

/// Stateless process inspection capability (implemented by a ZST unit type).
pub trait ProcessInspector {
    fn current_pid() -> Pid;
    fn parent_pid() -> Pid;
    fn current_uid() -> Uid;
    fn effective_uid() -> Uid;
    fn current_gid() -> Gid;
    fn current_tid() -> Tid;

    /// Returns true if a process with `pid` currently exists.
    fn is_alive(pid: Pid) -> bool;

    /// Returns true if `token` still matches a live process (guarding against PID reuse).
    fn is_same_process(token: ProcessToken) -> bool {
        Self::token(token.pid).is_ok_and(|t| t == token)
    }

    /// Lightweight identity token for `pid`.
    fn token(pid: Pid) -> PalResult<ProcessToken>;

    /// Enumerate all visible process IDs.
    fn list_pids() -> PalResult<Vec<Pid>>;

    /// Short process name (typically 15 bytes on Linux, `ki_comm` on BSD).
    fn name(pid: Pid) -> PalResult<String>;

    /// Basic process summary (parent, state, nice, CPU time, RSS, start token).
    fn summary(pid: Pid) -> PalResult<ProcessSummary>;

    /// Executable image path and whether it was replaced/deleted on disk.
    fn executable(pid: Pid) -> PalResult<ExecutableInfo>;

    /// Executable image of the calling process.
    fn current_executable() -> PalResult<ExecutableInfo>;

    /// Filesystem identity (device + inode) of the executable running as `pid`.
    fn executable_identity(pid: Pid) -> PalResult<crate::fs::FileIdentity>;

    /// Filesystem identity (device + inode) of the calling process's executable.
    fn current_executable_identity() -> PalResult<crate::fs::FileIdentity>;

    /// Current working directory of `pid`.
    fn working_dir(pid: Pid) -> PalResult<PathBuf>;

    /// Process command line arguments.
    fn command_line(pid: Pid) -> PalResult<Vec<OsString>>;

    /// Environment key-value pairs of `pid` (when permitted).
    fn environment(pid: Pid) -> PalResult<Vec<(OsString, OsString)>>;

    /// Direct child process IDs of `pid`.
    fn direct_children(pid: Pid) -> PalResult<Vec<Pid>>;

    /// Detailed memory counters of `pid`.
    fn memory(pid: Pid) -> PalResult<ProcessMemory>;

    /// Cumulative disk I/O counters of `pid`.
    fn io(pid: Pid) -> PalResult<ProcessIo>;

    /// Context-switch counters of `pid` (main thread).
    fn context_switches(pid: Pid) -> PalResult<ContextSwitches>;

    /// Summed context-switch counters across all threads of `pid`.
    fn all_thread_context_switches(pid: Pid) -> PalResult<ContextSwitches>;

    /// Resolve the owning process (`Tgid`) of thread `tid`.
    fn process_of_thread(tid: Tid) -> PalResult<Pid>;

    /// Non-mutating query of the current process umask.
    fn current_umask() -> PalResult<u32>;

    /// Threads belonging to `pid`.
    fn threads(pid: Pid) -> PalResult<Vec<ThreadInfo>>;

    /// Open file descriptors of `pid` (when permitted).
    fn open_files(pid: Pid) -> PalResult<Vec<OpenFileInfo>>;

    /// Count of open file descriptors of `pid`.
    fn open_file_count(pid: Pid) -> PalResult<usize>;

    /// Process group / cgroup / service unit path if the OS groups processes.
    fn service_group(pid: Pid) -> PalResult<Option<String>>;

    /// Resolve a user name for `uid` (from system user database).
    fn username(uid: Uid) -> Option<String>;

    /// Resource limits of `pid`.
    fn limits(pid: Pid) -> PalResult<ProcessLimits>;

    /// Out-of-memory killer score adjustment of `pid` (Linux `-1000..=1000`; `None` if unsupported).
    fn oom_score_adj(pid: Pid) -> PalResult<Option<i32>>;

    /// Whether the process has `NoNewPrivs` set (if available).
    fn no_new_privs(pid: Pid) -> PalResult<Option<bool>>;

    /// Root directory of `pid` (e.g. chroot / mount namespace root).
    fn root_dir(pid: Pid) -> PalResult<PathBuf>;

    /// Open a read-only handle to the calling process's executable binary.
    fn open_current_executable() -> PalResult<std::fs::File>;

    /// Open a read-only handle to `pid`'s executable binary.
    fn open_executable(pid: Pid) -> PalResult<std::fs::File>;

    /// Enumerate advisory file locks currently held on the system.
    fn file_locks() -> PalResult<Vec<FileLockInfo>>;

    /// Privilege capability bitmasks of `pid` (`Unsupported` on platforms without POSIX/Linux caps).
    fn capabilities(pid: Pid) -> PalResult<ProcessCapabilities>;

    /// Virtual memory mappings of `pid` (`Unsupported` where unavailable).
    fn memory_maps(pid: Pid) -> PalResult<Vec<MemoryMapRegion>>;

    /// Currently executing / blocked syscall of `pid`, if inspectable.
    fn blocked_syscall(pid: Pid) -> PalResult<Option<BlockedSyscall>>;

    /// Opaque PID namespace identifier of `pid`, if the OS supports PID namespaces.
    fn pid_namespace_id(pid: Pid) -> PalResult<Option<String>>;

    /// Whether the current process runs inside a non-initial user namespace.
    fn in_user_namespace() -> PalResult<bool>;

    /// Resolve the target `Pid` referenced by a process file descriptor (e.g. Linux `pidfd`).
    fn pidfd_target(raw_fd: i32) -> PalResult<Option<Pid>>;

    /// Member PIDs of a service group / cgroup path.
    fn service_group_pids(group_path: &str) -> PalResult<Vec<Pid>>;

    /// Per-process DRM GPU client memory/engine usage (from fdinfo).
    fn drm_clients(pid: Pid) -> PalResult<Vec<DrmClientUsage>>;

    /// Build a `Command` that re-executes the calling process's own binary (even if replaced on disk).
    fn command_for_current_executable() -> PalResult<std::process::Command>;
}

/// Stateless process signaling and control capability (ZST unit type).
pub trait ProcessControl {
    fn send_signal(pid: Pid, signal: Signal) -> PalResult<()>;
    fn send_signal_group(pgid: Pid, signal: Signal) -> PalResult<()>;
    fn set_current_thread_name(name: &str) -> PalResult<()>;
    fn set_oom_score_adj(pid: Pid, score: i32) -> PalResult<()>;
    /// Real-time signal number at `SIGRTMIN + offset`, if supported by the OS.
    fn realtime_signal(offset: u32) -> Option<i32>;
    /// Unshare the calling thread's file-descriptor table (Linux `unshare(CLONE_FILES)`).
    fn unshare_fd_table() -> PalResult<()>;
    /// Read `(soft, hard)` resource limit for `pid` by logical resource name (`"nofile"`, `"memlock"`, etc.).
    /// `u64::MAX` represents unlimited (`RLIM_INFINITY`).
    fn get_process_rlimit(pid: Pid, resource: &str) -> PalResult<(u64, u64)>;
    /// Set `(soft, hard)` resource limit for `pid` by logical resource name.
    /// `None` represents unlimited (`RLIM_INFINITY`).
    fn set_process_rlimit(pid: Pid, resource: &str, soft: Option<u64>, hard: Option<u64>) -> PalResult<()>;
}

/// Race-free handle referencing a specific running process instance
/// (`pidfd` on Linux, `kqueue(EVFILT_PROC)` / `procdesc` on BSD).
pub trait ProcessHandle: Sized + Send {
    fn open(pid: Pid) -> PalResult<Self>;
    fn open_nonblocking(pid: Pid) -> PalResult<Self>;
    fn pid(&self) -> Pid;
    fn send_signal(&self, signal: Signal) -> PalResult<()>;
    fn send_raw_signal(&self, sig: i32) -> PalResult<()>;
    /// Underlying pollable descriptor if the platform exposes one (`pidfd`).
    fn raw_fd(&self) -> Option<i32>;
    /// Consume this handle and return its underlying pollable `OwnedFd`, if supported.
    fn into_owned_fd(self) -> PalResult<std::os::fd::OwnedFd>;
    /// Wait until the process exits or `timeout` elapses (`None` waits indefinitely).
    fn wait_exit(&self, timeout: Option<Duration>) -> PalResult<WaitOutcome>;
    fn is_exited(&self) -> PalResult<bool> {
        Ok(self.wait_exit(Some(Duration::ZERO))? == WaitOutcome::Exited)
    }
}

/// Event-driven watcher for system-wide process exec events
/// (Linux `NETLINK_CONNECTOR` `PROC_EVENT_EXEC`; `Unsupported` where unavailable).
pub trait ProcessExecWatcher: Sized + Send {
    fn open() -> PalResult<Self>;
    fn raw_fd(&self) -> Option<i32>;
    /// Read the next `exec` event PID (`Ok(None)` for non-exec packets or `EAGAIN`).
    fn next_exec_pid(&self) -> PalResult<Option<Pid>>;
}
