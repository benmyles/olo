//! Fallback `Unsupported` backend for `olo-pal-core-api`.
//!
//! Selected by `olo-pal-core` on targets without a native backend (or when
//! `olo_pal_stub` is set during decoupling verification). Zero OS dependencies.

use olo_pal_core_api::PalError;

fn unsupported<T>(feature: &'static str) -> olo_pal_core_api::PalResult<T> {
    Err(PalError::Unsupported(feature))
}

pub mod capabilities {
    use olo_pal_core_api::capabilities::{
        CapabilityProvider as CapabilityProviderTrait, CoreCapabilities,
    };

    #[derive(Debug, Default, Clone, Copy)]
    pub struct CapabilityProvider;

    impl CapabilityProviderTrait for CapabilityProvider {
        fn capabilities() -> CoreCapabilities {
            CoreCapabilities::NONE
        }
    }
}

pub mod process {
    use std::{ffi::OsString, path::PathBuf, time::Duration};

    use olo_pal_core_api::{
        PalResult,
        process::{
            BlockedSyscall, ContextSwitches, DrmClientUsage, ExecutableInfo, FileLockInfo, Gid,
            MemoryMapRegion, OpenFileInfo, Pid, ProcessCapabilities,
            ProcessControl as ProcessControlTrait, ProcessExecWatcher as ProcessExecWatcherTrait,
            ProcessHandle as ProcessHandleTrait, ProcessInspector as ProcessInspectorTrait,
            ProcessIo, ProcessLimits, ProcessMemory,
            ProcessSummary, ProcessToken, Signal, ThreadInfo, Tid, Uid, WaitOutcome,
        },
    };

    use crate::unsupported;

    #[derive(Debug, Default, Clone, Copy)]
    pub struct ProcessInspector;

    impl ProcessInspectorTrait for ProcessInspector {
        fn current_pid() -> Pid { Pid(std::process::id()) }
        fn parent_pid() -> Pid { Pid(0) }
        fn current_uid() -> Uid { Uid(0) }
        fn effective_uid() -> Uid { Uid(0) }
        fn current_gid() -> Gid { Gid(0) }
        fn current_tid() -> Tid { Tid(0) }
        fn is_alive(_pid: Pid) -> bool { false }
        fn token(_pid: Pid) -> PalResult<ProcessToken> { unsupported("process::token") }
        fn list_pids() -> PalResult<Vec<Pid>> { unsupported("process::list_pids") }
        fn name(_pid: Pid) -> PalResult<String> { unsupported("process::name") }
        fn summary(_pid: Pid) -> PalResult<ProcessSummary> { unsupported("process::summary") }
        fn executable(_pid: Pid) -> PalResult<ExecutableInfo> { unsupported("process::executable") }
        fn current_executable() -> PalResult<ExecutableInfo> {
            let path = std::env::current_exe().map_err(olo_pal_core_api::PalError::from_io)?;
            Ok(ExecutableInfo { path, deleted: false })
        }
        fn executable_identity(_pid: Pid) -> PalResult<olo_pal_core_api::fs::FileIdentity> { unsupported("process::executable_identity") }
        fn current_executable_identity() -> PalResult<olo_pal_core_api::fs::FileIdentity> { unsupported("process::current_executable_identity") }
        fn working_dir(_pid: Pid) -> PalResult<PathBuf> { unsupported("process::working_dir") }
        fn command_line(_pid: Pid) -> PalResult<Vec<OsString>> { unsupported("process::command_line") }
        fn environment(_pid: Pid) -> PalResult<Vec<(OsString, OsString)>> { unsupported("process::environment") }
        fn direct_children(_pid: Pid) -> PalResult<Vec<Pid>> { unsupported("process::direct_children") }
        fn memory(_pid: Pid) -> PalResult<ProcessMemory> { unsupported("process::memory") }
        fn io(_pid: Pid) -> PalResult<ProcessIo> { unsupported("process::io") }
        fn context_switches(_pid: Pid) -> PalResult<ContextSwitches> { unsupported("process::context_switches") }
        fn all_thread_context_switches(_pid: Pid) -> PalResult<ContextSwitches> { unsupported("process::all_thread_context_switches") }
        fn process_of_thread(_tid: Tid) -> PalResult<Pid> { unsupported("process::process_of_thread") }
        fn current_umask() -> PalResult<u32> { unsupported("process::current_umask") }
        fn threads(_pid: Pid) -> PalResult<Vec<ThreadInfo>> { unsupported("process::threads") }
        fn open_files(_pid: Pid) -> PalResult<Vec<OpenFileInfo>> { unsupported("process::open_files") }
        fn open_file_count(_pid: Pid) -> PalResult<usize> { unsupported("process::open_file_count") }
        fn service_group(_pid: Pid) -> PalResult<Option<String>> { unsupported("process::service_group") }
        fn username(_uid: Uid) -> Option<String> { None }
        fn limits(_pid: Pid) -> PalResult<ProcessLimits> { unsupported("process::limits") }
        fn oom_score_adj(_pid: Pid) -> PalResult<Option<i32>> { Ok(None) }
        fn no_new_privs(_pid: Pid) -> PalResult<Option<bool>> { Ok(None) }
        fn root_dir(_pid: Pid) -> PalResult<PathBuf> { unsupported("process::root_dir") }
        fn open_current_executable() -> PalResult<std::fs::File> { unsupported("process::open_current_executable") }
        fn open_executable(_pid: Pid) -> PalResult<std::fs::File> { unsupported("process::open_executable") }
        fn file_locks() -> PalResult<Vec<FileLockInfo>> { unsupported("process::file_locks") }
        fn capabilities(_pid: Pid) -> PalResult<ProcessCapabilities> { unsupported("process::capabilities") }
        fn memory_maps(_pid: Pid) -> PalResult<Vec<MemoryMapRegion>> { unsupported("process::memory_maps") }
        fn blocked_syscall(_pid: Pid) -> PalResult<Option<BlockedSyscall>> { Ok(None) }
        fn pid_namespace_id(_pid: Pid) -> PalResult<Option<String>> { Ok(None) }
        fn in_user_namespace() -> PalResult<bool> { Ok(false) }
        fn pidfd_target(_raw_fd: i32) -> PalResult<Option<Pid>> { unsupported("process::pidfd_target") }
        fn service_group_pids(_group_path: &str) -> PalResult<Vec<Pid>> { unsupported("process::service_group_pids") }
        fn drm_clients(_pid: Pid) -> PalResult<Vec<DrmClientUsage>> { Ok(Vec::new()) }
        fn command_for_current_executable() -> PalResult<std::process::Command> {
            let exe = std::env::current_exe().map_err(olo_pal_core_api::PalError::from_io)?;
            Ok(std::process::Command::new(exe))
        }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct ProcessControl;

    impl ProcessControlTrait for ProcessControl {
        fn send_signal(_pid: Pid, _signal: Signal) -> PalResult<()> { unsupported("process::send_signal") }
        fn send_signal_group(_pgid: Pid, _signal: Signal) -> PalResult<()> { unsupported("process::send_signal_group") }
        fn set_current_thread_name(_name: &str) -> PalResult<()> { unsupported("process::set_current_thread_name") }
        fn set_oom_score_adj(_pid: Pid, _score: i32) -> PalResult<()> { unsupported("process::set_oom_score_adj") }
        fn realtime_signal(_offset: u32) -> Option<i32> { None }
        fn unshare_fd_table() -> PalResult<()> { unsupported("process::unshare_fd_table") }
        fn get_process_rlimit(_pid: Pid, _resource: &str) -> PalResult<(u64, u64)> { unsupported("process::get_process_rlimit") }
        fn set_process_rlimit(_pid: Pid, _resource: &str, _soft: Option<u64>, _hard: Option<u64>) -> PalResult<()> { unsupported("process::set_process_rlimit") }
    }

    #[derive(Debug)]
    pub struct ProcessHandle {
        pid: Pid,
    }

    impl ProcessHandleTrait for ProcessHandle {
        fn open(_pid: Pid) -> PalResult<Self> { unsupported("process::ProcessHandle::open") }
        fn open_nonblocking(_pid: Pid) -> PalResult<Self> { unsupported("process::ProcessHandle::open_nonblocking") }
        fn pid(&self) -> Pid { self.pid }
        fn send_signal(&self, _signal: Signal) -> PalResult<()> { unsupported("process::ProcessHandle::send_signal") }
        fn send_raw_signal(&self, _sig: i32) -> PalResult<()> { unsupported("process::ProcessHandle::send_raw_signal") }
        fn raw_fd(&self) -> Option<i32> { None }
        fn into_owned_fd(self) -> PalResult<std::os::fd::OwnedFd> { unsupported("process::ProcessHandle::into_owned_fd") }
        fn wait_exit(&self, _timeout: Option<Duration>) -> PalResult<WaitOutcome> { unsupported("process::ProcessHandle::wait_exit") }
    }

    #[derive(Debug)]
    pub struct ProcessExecWatcher(());

    impl ProcessExecWatcherTrait for ProcessExecWatcher {
        fn open() -> PalResult<Self> { unsupported("process::ProcessExecWatcher::open") }
        fn raw_fd(&self) -> Option<i32> { None }
        fn next_exec_pid(&self) -> PalResult<Option<Pid>> { unsupported("process::ProcessExecWatcher::next_exec_pid") }
    }
}

pub mod fs {
    use std::{
        ffi::OsStr,
        fs::File,
        path::{Path, PathBuf},
        time::Duration,
    };

    use olo_pal_core_api::{
        PalResult,
        fs::{
            AtomicFsOps as AtomicFsOpsTrait, ExtendedAttrs as ExtendedAttrsTrait, FileIdentity,
            FileLease as FileLeaseTrait, FileLock as FileLockTrait, FsSpaceInfo, LockMode,
            MountEntry, MountTableProvider as MountTableProviderTrait,
            MountWatcher as MountWatcherTrait, OpenBeneathFlags, PinnedPath as PinnedPathTrait,
            RenameMode, SealedMemFile as SealedMemFileTrait,
        },
    };

    use crate::unsupported;

    #[derive(Debug, Default, Clone, Copy)]
    pub struct MountTableProvider;

    impl MountTableProviderTrait for MountTableProvider {
        fn list_mounts() -> PalResult<Vec<MountEntry>> { unsupported("fs::list_mounts") }
        fn space_info(_path: &Path) -> PalResult<FsSpaceInfo> { unsupported("fs::space_info") }
        fn volume_labels() -> PalResult<Vec<(PathBuf, String)>> { Ok(Vec::new()) }
        fn is_loop_source(_source: &str) -> bool { false }
    }

    #[derive(Debug)]
    pub struct MountWatcher(());

    impl MountWatcherTrait for MountWatcher {
        fn open() -> PalResult<Self> { unsupported("fs::MountWatcher::open") }
        fn wait_change(&self, _timeout: Option<Duration>) -> PalResult<bool> { unsupported("fs::MountWatcher::wait_change") }
    }

    #[derive(Debug)]
    pub struct PinnedPath(());

    impl PinnedPathTrait for PinnedPath {
        fn open_dir(_path: &Path) -> PalResult<Self> { unsupported("fs::PinnedPath::open_dir") }
        fn open_entry(_path: &Path) -> PalResult<Self> { unsupported("fs::PinnedPath::open_entry") }
        fn open_following(_path: &Path) -> PalResult<Self> { unsupported("fs::PinnedPath::open_following") }
        fn open_child(&self, _name: &OsStr) -> PalResult<Self> { unsupported("fs::PinnedPath::open_child") }
        fn is_regular_file(&self) -> PalResult<bool> { unsupported("fs::PinnedPath::is_regular_file") }
        fn set_mode(&self, _mode: u32) -> PalResult<()> { unsupported("fs::PinnedPath::set_mode") }
        fn reopen_read(&self, _nonblock: bool) -> PalResult<File> { unsupported("fs::PinnedPath::reopen_read") }
        fn reopen_write(&self, _truncate: bool) -> PalResult<File> { unsupported("fs::PinnedPath::reopen_write") }
        fn open_file_read(&self, _name: &OsStr, _nonblock: bool) -> PalResult<File> { unsupported("fs::PinnedPath::open_file_read") }
        fn create_file_new(&self, _name: &OsStr, _mode: u32) -> PalResult<File> { unsupported("fs::PinnedPath::create_file_new") }
        fn create_dir(&self, _name: &OsStr, _mode: u32) -> PalResult<()> { unsupported("fs::PinnedPath::create_dir") }
        fn unlink(&self, _name: &OsStr, _is_dir: bool) -> PalResult<()> { unsupported("fs::PinnedPath::unlink") }
        fn read_dir_names(&self) -> PalResult<Vec<std::ffi::OsString>> { unsupported("fs::PinnedPath::read_dir_names") }
        fn bind_unix_listener(&self, _name: &OsStr) -> PalResult<std::os::unix::net::UnixListener> { unsupported("fs::PinnedPath::bind_unix_listener") }
        fn connect_unix_stream(&self, _name: &OsStr) -> PalResult<std::os::unix::net::UnixStream> { unsupported("fs::PinnedPath::connect_unix_stream") }
        fn read_link_child(&self, _name: &OsStr) -> PalResult<PathBuf> { unsupported("fs::PinnedPath::read_link_child") }
        fn identity(&self) -> PalResult<FileIdentity> { unsupported("fs::PinnedPath::identity") }
        fn debug_path(&self) -> Option<PathBuf> { None }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct AtomicFsOps;

    impl AtomicFsOpsTrait for AtomicFsOps {
        fn rename_atomic(_from: &Path, _to: &Path, _mode: RenameMode) -> PalResult<()> { unsupported("fs::rename_atomic") }
        fn identity(_path: &Path, _follow_symlinks: bool) -> PalResult<FileIdentity> { unsupported("fs::identity") }
        fn set_permissions_nofollow(_path: &Path, _mode: u32) -> PalResult<()> { unsupported("fs::set_permissions_nofollow") }
        fn sync_dir(_path: &Path) -> PalResult<()> { unsupported("fs::sync_dir") }
        fn reopen_file_readonly(_file: &File) -> PalResult<File> { unsupported("fs::reopen_file_readonly") }
        fn reopen_file_readwrite(_file: &File) -> PalResult<File> { unsupported("fs::reopen_file_readwrite") }
        fn link_file_at(_file: &File, _dest: &Path) -> PalResult<()> { unsupported("fs::link_file_at") }
        fn command_for_open_file(_file: &File) -> PalResult<std::process::Command> { unsupported("fs::command_for_open_file") }
        fn fd_path_for_tool(_raw_fd: i32) -> PalResult<PathBuf> { unsupported("fs::fd_path_for_tool") }
        fn open_shared_memory_readonly(_name: &str) -> PalResult<File> { unsupported("fs::open_shared_memory_readonly") }
        fn unlink_shared_memory(_name: &str) -> PalResult<()> { unsupported("fs::unlink_shared_memory") }
        fn open_beneath_nofollow(_parent: &File, _relative: &Path, _flags: OpenBeneathFlags) -> PalResult<File> { unsupported("fs::open_beneath_nofollow") }
        fn reflink_file(_src: &File, _dst: &File) -> PalResult<bool> { Ok(false) }
        fn is_mount_root_fd(_raw_fd: i32) -> bool { false }
        fn birthtime_fd(_raw_fd: i32) -> Option<(i64, i64)> { None }
        fn chmod_fd_nofollow(_raw_fd: i32, _mode: u32) -> PalResult<()> { unsupported("fs::chmod_fd_nofollow") }
        fn check_fd_access(_raw_fd: i32, _mode: u32) -> PalResult<bool> { unsupported("fs::check_fd_access") }
        fn shared_library_name(base: &str, soversion: Option<&str>) -> String {
            match soversion {
                Some(v) if !v.is_empty() => format!("lib{base}.so.{v}"),
                _ => format!("lib{base}.so"),
            }
        }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct FileLease;

    impl FileLeaseTrait for FileLease {
        fn acquire_read(_raw_fd: i32) -> PalResult<()> { unsupported("fs::FileLease::acquire_read") }
        fn acquire_write(_raw_fd: i32) -> PalResult<()> { unsupported("fs::FileLease::acquire_write") }
        fn is_read_held(_raw_fd: i32) -> bool { true }
        fn is_held_and_release(_raw_fd: i32) -> bool { false }
        fn release(_raw_fd: i32) -> PalResult<()> { Ok(()) }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct FileLock;

    impl FileLockTrait for FileLock {
        fn lock(_file: &File, _mode: LockMode, _nonblocking: bool) -> PalResult<()> { unsupported("fs::FileLock::lock") }
        fn unlock(_file: &File) -> PalResult<()> { unsupported("fs::FileLock::unlock") }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct ExtendedAttrs;

    impl ExtendedAttrsTrait for ExtendedAttrs {
        fn get(_path: &Path, _key: &str) -> PalResult<Option<Vec<u8>>> { unsupported("fs::ExtendedAttrs::get") }
        fn set(_path: &Path, _key: &str, _value: &[u8]) -> PalResult<()> { unsupported("fs::ExtendedAttrs::set") }
        fn remove(_path: &Path, _key: &str) -> PalResult<()> { unsupported("fs::ExtendedAttrs::remove") }
        fn list(_path: &Path) -> PalResult<Vec<String>> { unsupported("fs::ExtendedAttrs::list") }
        fn get_file(_file: &File, _key: &str) -> PalResult<Option<Vec<u8>>> { unsupported("fs::ExtendedAttrs::get_file") }
        fn set_file(_file: &File, _key: &str, _value: &[u8]) -> PalResult<()> { unsupported("fs::ExtendedAttrs::set_file") }
        fn remove_file(_file: &File, _key: &str) -> PalResult<()> { unsupported("fs::ExtendedAttrs::remove_file") }
        fn list_file(_file: &File) -> PalResult<Vec<String>> { unsupported("fs::ExtendedAttrs::list_file") }
    }

    #[derive(Debug)]
    pub struct SealedMemFile(());

    impl SealedMemFileTrait for SealedMemFile {
        fn create(_name: &str, _size: usize) -> PalResult<Self> { unsupported("fs::SealedMemFile::create") }
        fn write_all(&mut self, _data: &[u8]) -> PalResult<()> { unsupported("fs::SealedMemFile::write_all") }
        fn seal_readonly(&mut self) -> PalResult<()> { unsupported("fs::SealedMemFile::seal_readonly") }
        fn into_file(self) -> File { unreachable!("SealedMemFile::create always returns Unsupported on stub") }
    }
}

pub mod watch {
    use std::{path::Path, time::Duration};

    use olo_pal_core_api::{
        PalResult,
        watch::{FsWatcher as FsWatcherTrait, WatchEvent, WatchMask, WatchToken, WatchWaitResult},
    };

    use crate::{fs::PinnedPath, unsupported};

    #[derive(Debug)]
    pub struct FsWatcher(());

    impl FsWatcherTrait for FsWatcher {
        type Pinned = PinnedPath;

        fn open() -> PalResult<Self> { unsupported("watch::FsWatcher::open") }
        fn watch_path(&self, _path: &Path, _mask: WatchMask) -> PalResult<WatchToken> { unsupported("watch::FsWatcher::watch_path") }
        fn watch_pinned(&self, _pinned: &PinnedPath, _mask: WatchMask) -> PalResult<WatchToken> { unsupported("watch::FsWatcher::watch_pinned") }
        fn unwatch(&self, _token: WatchToken) -> PalResult<()> { unsupported("watch::FsWatcher::unwatch") }
        fn wake(&self) -> PalResult<()> { unsupported("watch::FsWatcher::wake") }
        fn wait_ready(&self, _timeout: Option<Duration>, _wake_only: bool) -> PalResult<WatchWaitResult> {
            unsupported("watch::FsWatcher::wait_ready")
        }
        fn drain_events(&self, _out: &mut Vec<WatchEvent>) -> PalResult<usize> {
            unsupported("watch::FsWatcher::drain_events")
        }
    }
}

pub mod ipc {
    use std::{
        fs::File,
        path::{Path, PathBuf},
    };

    use olo_pal_core_api::{
        PalResult,
        ipc::{
            AbstractUnixSocket as AbstractUnixSocketTrait,
            LocalSocketCreds as LocalSocketCredsTrait, LocalSocketRef, NamedPipe as NamedPipeTrait,
            PeerCredentials, RuntimePaths as RuntimePathsTrait,
        },
    };

    use crate::unsupported;

    #[derive(Debug, Default, Clone, Copy)]
    pub struct LocalSocketCreds;

    impl LocalSocketCredsTrait for LocalSocketCreds {
        fn peer_credentials<S: LocalSocketRef>(_stream: &S) -> PalResult<PeerCredentials> {
            unsupported("ipc::peer_credentials")
        }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct RuntimePaths;

    impl RuntimePathsTrait for RuntimePaths {
        fn runtime_dir() -> PathBuf {
            std::env::var_os("XDG_RUNTIME_DIR")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .unwrap_or_else(std::env::temp_dir)
        }
        fn state_dir() -> PathBuf {
            std::env::var_os("XDG_STATE_HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
                .unwrap_or_else(std::env::temp_dir)
        }
        fn config_dir() -> PathBuf {
            std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
                .unwrap_or_else(std::env::temp_dir)
        }
        fn cache_dir() -> PathBuf {
            std::env::var_os("XDG_CACHE_HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
                .unwrap_or_else(std::env::temp_dir)
        }
        fn data_dir() -> PathBuf {
            std::env::var_os("XDG_DATA_HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
                .unwrap_or_else(std::env::temp_dir)
        }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct NamedPipe;

    impl NamedPipeTrait for NamedPipe {
        fn create_fifo(_path: &Path, _mode: u32) -> PalResult<()> { unsupported("ipc::NamedPipe::create_fifo") }
        fn open_read_nonblock(_path: &Path) -> PalResult<File> { unsupported("ipc::NamedPipe::open_read_nonblock") }
        fn open_write_nonblock(_path: &Path) -> PalResult<File> { unsupported("ipc::NamedPipe::open_write_nonblock") }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct AbstractUnixSocket;

    impl AbstractUnixSocketTrait for AbstractUnixSocket {
        fn connect(_name: &[u8]) -> PalResult<std::os::unix::net::UnixStream> { unsupported("ipc::AbstractUnixSocket::connect") }
        fn bind(_name: &[u8]) -> PalResult<std::os::unix::net::UnixListener> { unsupported("ipc::AbstractUnixSocket::bind") }
        fn set_fd_async_sigio(_raw_fd: i32) -> bool { false }
    }
}

pub mod pty {
    use std::fs::File;

    use olo_pal_core_api::{
        PalResult,
        process::Pid,
        pty::{PtyMaster as PtyMasterTrait, PtyProvider as PtyProviderTrait, PtySize, PtySlave as PtySlaveTrait},
    };

    use crate::unsupported;

    #[derive(Debug)]
    pub struct PtyMaster(());

    impl PtyMasterTrait for PtyMaster {
        fn resize(&self, _size: PtySize) -> PalResult<()> { unsupported("pty::PtyMaster::resize") }
        fn foreground_pgrp(&self) -> PalResult<Option<Pid>> { unsupported("pty::PtyMaster::foreground_pgrp") }
        fn try_clone_file(&self) -> PalResult<File> { unsupported("pty::PtyMaster::try_clone_file") }
        fn into_file(self) -> File { unreachable!("PtyProvider::open always returns Unsupported on stub") }
    }

    #[derive(Debug)]
    pub struct PtySlave(());

    impl PtySlaveTrait for PtySlave {
        fn into_file(self) -> File { unreachable!("PtyProvider::open always returns Unsupported on stub") }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct PtyProvider;

    impl PtyProviderTrait for PtyProvider {
        type Master = PtyMaster;
        type Slave = PtySlave;

        fn open(_size: PtySize) -> PalResult<(Self::Master, Self::Slave)> {
            unsupported("pty::PtyProvider::open")
        }
    }
}

pub mod sched {
    use olo_pal_core_api::{
        PalResult,
        process::{Pid, Signal, Tid},
        sched::{
            AllocatorControl as AllocatorControlTrait, IoPriorityClass,
            ProcessHardening as ProcessHardeningTrait, ResourceKind, ResourceLimit, SchedulePolicy,
            ThreadScheduler as ThreadSchedulerTrait, UtilClamp,
        },
    };

    use crate::unsupported;

    #[derive(Debug, Default, Clone, Copy)]
    pub struct ThreadScheduler;

    impl ThreadSchedulerTrait for ThreadScheduler {
        fn set_nice(_pid: Pid, _nice: i32) -> PalResult<()> { unsupported("sched::set_nice") }
        fn set_policy(_tid: Tid, _policy: SchedulePolicy, _reset_on_fork: bool) -> PalResult<()> { unsupported("sched::set_policy") }
        fn get_policy(_tid: Tid) -> PalResult<SchedulePolicy> { unsupported("sched::get_policy") }
        fn set_util_clamp(_tid: Tid, _clamp: UtilClamp) -> PalResult<()> { unsupported("sched::set_util_clamp") }
        fn get_util_clamp(_tid: Tid) -> PalResult<UtilClamp> { unsupported("sched::get_util_clamp") }
        fn set_io_priority(_pid: Pid, _prio: IoPriorityClass) -> PalResult<()> { unsupported("sched::set_io_priority") }
        fn get_io_priority(_pid: Pid) -> PalResult<i32> { Ok(0) }
        fn set_io_priority_raw(_pid: Pid, _raw: i32) -> PalResult<()> { unsupported("sched::set_io_priority_raw") }
        fn set_deadline(_tid: Tid, _runtime_ns: u64, _deadline_ns: u64, _period_ns: u64, _reset_on_fork: bool) -> PalResult<()> { unsupported("sched::set_deadline") }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct AllocatorControl;

    impl AllocatorControlTrait for AllocatorControl {
        fn trim_heap() -> bool { false }
        fn tune_streaming_heap(_mmap_threshold: usize, _trim_threshold: usize) -> bool { false }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct ProcessHardening;

    impl ProcessHardeningTrait for ProcessHardening {
        fn set_dumpable(_dumpable: bool) -> PalResult<()> { unsupported("sched::set_dumpable") }
        fn is_dumpable() -> PalResult<bool> { unsupported("sched::is_dumpable") }
        fn set_parent_death_signal(_signal: Signal) -> PalResult<()> { unsupported("sched::set_parent_death_signal") }
        fn clear_parent_death_signal() -> PalResult<()> { unsupported("sched::clear_parent_death_signal") }
        fn mark_fds_cloexec_from(_first_fd: u32) -> PalResult<()> { unsupported("sched::mark_fds_cloexec_from") }
        fn close_fds_from(_first_fd: u32) -> PalResult<()> { unsupported("sched::close_fds_from") }
        fn close_fds_from_except(_first_fd: u32, _keep_fd: u32) -> PalResult<()> { unsupported("sched::close_fds_from_except") }
        fn get_rlimit(_kind: ResourceKind) -> PalResult<ResourceLimit> { unsupported("sched::get_rlimit") }
        fn set_rlimit(_kind: ResourceKind, _limit: ResourceLimit) -> PalResult<()> { unsupported("sched::set_rlimit") }
    }
}

pub mod telemetry {
    use std::time::Duration;

    use olo_pal_core_api::{
        PalResult,
        telemetry::{
            CpuSnapshot, DiskIoCounter, HostIdentity, LoadAverage, MemorySnapshot, NetDevCounter,
            OpenSocket, OpenUnixSocket, PressureResource, PressureSnapshot,
            PressureWatcher as PressureWatcherTrait, SwapDeviceInfo, SystemLimits,
            SystemTelemetry as SystemTelemetryTrait, VmWritebackStats,
        },
    };

    use crate::unsupported;

    #[derive(Debug, Default, Clone, Copy)]
    pub struct SystemTelemetry;

    impl SystemTelemetryTrait for SystemTelemetry {
        fn host_identity() -> PalResult<HostIdentity> { unsupported("telemetry::host_identity") }
        fn boot_time() -> PalResult<std::time::SystemTime> { unsupported("telemetry::boot_time") }
        fn uptime() -> PalResult<Duration> { unsupported("telemetry::uptime") }
        fn load_average() -> PalResult<LoadAverage> { unsupported("telemetry::load_average") }
        fn cpu_snapshot() -> PalResult<CpuSnapshot> { unsupported("telemetry::cpu_snapshot") }
        fn memory_snapshot() -> PalResult<MemorySnapshot> { unsupported("telemetry::memory_snapshot") }
        fn pressure(_resource: PressureResource) -> PalResult<Option<PressureSnapshot>> { Ok(None) }
        fn disk_io_counters() -> PalResult<Vec<DiskIoCounter>> { unsupported("telemetry::disk_io_counters") }
        fn net_dev_counters() -> PalResult<Vec<NetDevCounter>> { unsupported("telemetry::net_dev_counters") }
        fn open_sockets() -> PalResult<Vec<OpenSocket>> { unsupported("telemetry::open_sockets") }
        fn open_unix_sockets() -> PalResult<Vec<OpenUnixSocket>> { unsupported("telemetry::open_unix_sockets") }
        fn kernel_cmdline() -> PalResult<String> { unsupported("telemetry::kernel_cmdline") }
        fn system_limits() -> PalResult<SystemLimits> { unsupported("telemetry::system_limits") }
        fn vm_writeback_stats() -> PalResult<VmWritebackStats> { unsupported("telemetry::vm_writeback_stats") }
        fn irq_count(_name: &str) -> PalResult<Option<u64>> { Ok(None) }
        fn package_thermal_throttle() -> PalResult<Option<(u64, u64)>> { Ok(None) }
        fn read_sysctl(_key: &str) -> PalResult<Option<String>> { unsupported("telemetry::read_sysctl") }
        fn write_sysctl(_key: &str, _value: &str) -> PalResult<()> { unsupported("telemetry::write_sysctl") }
        fn set_cpu_policy_governor(_policy: u32, _governor: &str) -> PalResult<()> { unsupported("telemetry::set_cpu_policy_governor") }
        fn swap_devices() -> PalResult<Vec<SwapDeviceInfo>> { Ok(Vec::new()) }
    }

    #[derive(Debug)]
    pub struct PressureWatcher(());

    impl PressureWatcherTrait for PressureWatcher {
        fn watch_memory(_stall: Duration, _window: Duration) -> PalResult<Self> {
            unsupported("telemetry::PressureWatcher::watch_memory")
        }
        fn wait_trigger(&self, _timeout: Option<Duration>) -> PalResult<bool> {
            unsupported("telemetry::PressureWatcher::wait_trigger")
        }
        fn into_file(self) -> PalResult<std::fs::File> {
            unsupported("telemetry::PressureWatcher::into_file")
        }
    }
}

pub mod hardware {
    use olo_pal_core_api::{
        PalResult,
        hardware::{
            AmbientLight, AmbientSensorProvider as AmbientSensorProviderTrait, BacklightDevice,
            BacklightId, BacklightProvider as BacklightProviderTrait, BatteryInfo, BlockDeviceInfo,
            BlockDeviceProvider as BlockDeviceProviderTrait, DrmConnectorEdid, FanControlMode,
            FanStatus, GpuDeviceInfo, GpuHardwareProvider as GpuHardwareProviderTrait, GpuLoadSample,
            NvidiaRuntimePm, Orientation, PlatformProfileProvider as PlatformProfileProviderTrait,
            PowerSupplyProvider as PowerSupplyProviderTrait,
            RadioSwitchProvider as RadioSwitchProviderTrait, RfkillState,
            SensorProvider as SensorProviderTrait, SensorReading,
            ThermalFanControl as ThermalFanControlTrait,
        },
    };

    use crate::unsupported;

    #[derive(Debug, Default, Clone, Copy)]
    pub struct PowerSupplyProvider;
    impl PowerSupplyProviderTrait for PowerSupplyProvider {
        fn battery() -> PalResult<Option<BatteryInfo>> { unsupported("hardware::battery") }
        fn mains_online() -> PalResult<Option<bool>> { unsupported("hardware::mains_online") }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct BacklightProvider;
    impl BacklightProviderTrait for BacklightProvider {
        fn list_display_backlights() -> PalResult<Vec<BacklightDevice>> { unsupported("hardware::list_display_backlights") }
        fn keyboard_backlight() -> PalResult<Option<BacklightDevice>> { unsupported("hardware::keyboard_backlight") }
        fn read_brightness(_id: &BacklightId) -> PalResult<u32> { unsupported("hardware::read_brightness") }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct SensorProvider;
    impl SensorProviderTrait for SensorProvider {
        fn read_all() -> PalResult<Vec<SensorReading>> { unsupported("hardware::sensors") }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct GpuHardwareProvider;
    impl GpuHardwareProviderTrait for GpuHardwareProvider {
        fn list_gpus() -> PalResult<Vec<GpuDeviceInfo>> { unsupported("hardware::list_gpus") }
        fn sample_load(_id: &str) -> PalResult<GpuLoadSample> { unsupported("hardware::sample_load") }
        fn list_connector_edids() -> PalResult<Vec<DrmConnectorEdid>> { Ok(Vec::new()) }
        fn char_device_driver(_major: u32, _minor: u32) -> PalResult<Option<String>> { Ok(None) }
        fn nvidia_runtime_pm(_pci_id: &str) -> PalResult<Option<NvidiaRuntimePm>> { Ok(None) }
        fn list_render_nodes() -> PalResult<Vec<std::path::PathBuf>> { Ok(Vec::new()) }
        fn open_render_node_by_dev(_dev: u64) -> PalResult<std::fs::File> { unsupported("hardware::open_render_node_by_dev") }
        fn boot_render_node() -> PalResult<Option<std::path::PathBuf>> { Ok(None) }
        fn nvidia_device_nodes() -> PalResult<Vec<std::path::PathBuf>> { Ok(Vec::new()) }
        fn drm_device_dir() -> PalResult<Option<std::path::PathBuf>> { Ok(None) }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct BlockDeviceProvider;
    impl BlockDeviceProviderTrait for BlockDeviceProvider {
        fn list_block_devices() -> PalResult<Vec<BlockDeviceInfo>> { unsupported("hardware::list_block_devices") }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct RadioSwitchProvider;
    impl RadioSwitchProviderTrait for RadioSwitchProvider {
        fn list_switches() -> PalResult<Vec<RfkillState>> { unsupported("hardware::list_switches") }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct AmbientSensorProvider;
    impl AmbientSensorProviderTrait for AmbientSensorProvider {
        fn ambient_light() -> PalResult<Option<AmbientLight>> { Ok(None) }
        fn orientation() -> PalResult<Option<Orientation>> { Ok(None) }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct ThermalFanControl;
    impl ThermalFanControlTrait for ThermalFanControl {
        fn is_supported() -> bool { false }
        fn current_rpm() -> PalResult<Option<u32>> { unsupported("hardware::ThermalFanControl::current_rpm") }
        fn status() -> PalResult<Option<FanStatus>> { Ok(None) }
        fn set_mode(_mode: FanControlMode) -> PalResult<()> { unsupported("hardware::ThermalFanControl::set_mode") }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct PlatformProfileProvider;
    impl PlatformProfileProviderTrait for PlatformProfileProvider {
        fn current_profile() -> PalResult<Option<String>> { Ok(None) }
        fn available_profiles() -> PalResult<Vec<String>> { Ok(Vec::new()) }
    }
}

pub mod net {
    use std::{net::IpAddr, time::Duration};

    use olo_pal_core_api::{
        PalResult,
        net::{
            NetChangeEvent, NetInterfaceInfo, NetTopologyProvider as NetTopologyProviderTrait,
            RouteInfo, RouteWatcher as RouteWatcherTrait,
            SocketStatsProvider as SocketStatsProviderTrait, TcpMetrics,
        },
    };

    use crate::unsupported;

    #[derive(Debug, Default, Clone, Copy)]
    pub struct NetTopologyProvider;
    impl NetTopologyProviderTrait for NetTopologyProvider {
        fn list_interfaces() -> PalResult<Vec<NetInterfaceInfo>> { unsupported("net::list_interfaces") }
        fn route_for(_destination: IpAddr) -> PalResult<Option<RouteInfo>> { unsupported("net::route_for") }
        fn available_congestion_controls() -> PalResult<Vec<String>> { unsupported("net::available_congestion_controls") }
        fn active_congestion_control() -> PalResult<Option<String>> { unsupported("net::active_congestion_control") }
    }

    #[derive(Debug)]
    pub struct RouteWatcher(());
    impl RouteWatcherTrait for RouteWatcher {
        fn open() -> PalResult<Self> { unsupported("net::RouteWatcher::open") }
        fn wake(&self) -> PalResult<()> { unsupported("net::RouteWatcher::wake") }
        fn wait_event(&self, _timeout: Option<Duration>) -> PalResult<Option<NetChangeEvent>> {
            unsupported("net::RouteWatcher::wait_event")
        }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct SocketStatsProvider;
    impl SocketStatsProviderTrait for SocketStatsProvider {
        fn tcp_metrics(_stream: &std::net::TcpStream) -> PalResult<TcpMetrics> { unsupported("net::tcp_metrics") }
    }
}

pub mod crash {
    use std::path::PathBuf;

    use olo_pal_core_api::{
        PalResult,
        crash::{CrashContextProvider as CrashContextProviderTrait, SystemLogSink as SystemLogSinkTrait},
    };

    use crate::unsupported;

    #[derive(Debug, Default, Clone, Copy)]
    pub struct CrashContextProvider;
    impl CrashContextProviderTrait for CrashContextProvider {
        fn load_bias() -> PalResult<u64> { unsupported("crash::load_bias") }
        fn default_crash_dir() -> PathBuf { std::env::temp_dir().join("olo-crashes") }
        fn is_stderr_null() -> bool { false }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct SystemLogSink;
    impl SystemLogSinkTrait for SystemLogSink {
        fn attach_stderr(_program_name: &str) -> PalResult<bool> { Ok(false) }
    }
}
