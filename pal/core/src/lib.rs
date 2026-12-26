//! Platform-independent export layer for Olo's core OS abstraction layer.
//!
//! Platform-independent crates import only `olo-pal-core` (never any
//! `olo-pal-core-<os>` crate). Internally this crate chooses the active
//! backend via `#[cfg(target_os)]` and wraps every backend type in a
//! `#[repr(transparent)]` newtype with private inner storage so backend
//! implementation details cannot leak through the type system.

#[cfg(all(target_os = "linux", not(olo_pal_stub)))]
use olo_pal_core_linux as backend;
#[cfg(not(all(target_os = "linux", not(olo_pal_stub))))]
use olo_pal_core_stub as backend;

pub use olo_pal_core_api::{PalError, PalResult};

pub mod capabilities {
    pub use olo_pal_core_api::capabilities::{
        CapabilityProvider as CapabilityProviderTrait, CoreCapabilities,
    };

    use crate::backend::capabilities as imp;

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct CapabilityProvider(imp::CapabilityProvider);

    impl CapabilityProvider {
        pub const fn new() -> Self {
            Self(imp::CapabilityProvider)
        }
    }

    impl CapabilityProviderTrait for CapabilityProvider {
        #[inline]
        fn capabilities() -> CoreCapabilities {
            imp::CapabilityProvider::capabilities()
        }
    }
}

pub mod process {
    use std::{ffi::OsString, path::PathBuf, time::Duration};

    use olo_pal_core_api::PalResult;
    pub use olo_pal_core_api::process::{
        BlockedSyscall, ContextSwitches, DrmClientUsage, ExecutableInfo, FileLockInfo, Gid,
        MemoryMapRegion, OpenFileInfo, Pid, ProcessCapabilities,
        ProcessControl as ProcessControlTrait, ProcessExecWatcher as ProcessExecWatcherTrait,
        ProcessHandle as ProcessHandleTrait, ProcessInspector as ProcessInspectorTrait, ProcessIo, ProcessLimits, ProcessMemory,
        ProcessState, ProcessSummary, ProcessToken, Signal, ThreadInfo, Tid, Uid, WaitOutcome,
    };

    use crate::backend::process as imp;

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct ProcessInspector(imp::ProcessInspector);

    impl ProcessInspector {
        pub const fn new() -> Self {
            Self(imp::ProcessInspector)
        }
    }

    impl ProcessInspectorTrait for ProcessInspector {
        #[inline] fn current_pid() -> Pid { imp::ProcessInspector::current_pid() }
        #[inline] fn parent_pid() -> Pid { imp::ProcessInspector::parent_pid() }
        #[inline] fn current_uid() -> Uid { imp::ProcessInspector::current_uid() }
        #[inline] fn effective_uid() -> Uid { imp::ProcessInspector::effective_uid() }
        #[inline] fn current_gid() -> Gid { imp::ProcessInspector::current_gid() }
        #[inline] fn current_tid() -> Tid { imp::ProcessInspector::current_tid() }
        #[inline] fn is_alive(pid: Pid) -> bool { imp::ProcessInspector::is_alive(pid) }
        #[inline] fn is_same_process(token: ProcessToken) -> bool { imp::ProcessInspector::is_same_process(token) }
        #[inline] fn token(pid: Pid) -> PalResult<ProcessToken> { imp::ProcessInspector::token(pid) }
        #[inline] fn list_pids() -> PalResult<Vec<Pid>> { imp::ProcessInspector::list_pids() }
        #[inline] fn name(pid: Pid) -> PalResult<String> { imp::ProcessInspector::name(pid) }
        #[inline] fn summary(pid: Pid) -> PalResult<ProcessSummary> { imp::ProcessInspector::summary(pid) }
        #[inline] fn executable(pid: Pid) -> PalResult<ExecutableInfo> { imp::ProcessInspector::executable(pid) }
        #[inline] fn current_executable() -> PalResult<ExecutableInfo> { imp::ProcessInspector::current_executable() }
        #[inline] fn executable_identity(pid: Pid) -> PalResult<olo_pal_core_api::fs::FileIdentity> { imp::ProcessInspector::executable_identity(pid) }
        #[inline] fn current_executable_identity() -> PalResult<olo_pal_core_api::fs::FileIdentity> { imp::ProcessInspector::current_executable_identity() }
        #[inline] fn working_dir(pid: Pid) -> PalResult<PathBuf> { imp::ProcessInspector::working_dir(pid) }
        #[inline] fn command_line(pid: Pid) -> PalResult<Vec<OsString>> { imp::ProcessInspector::command_line(pid) }
        #[inline] fn environment(pid: Pid) -> PalResult<Vec<(OsString, OsString)>> { imp::ProcessInspector::environment(pid) }
        #[inline] fn direct_children(pid: Pid) -> PalResult<Vec<Pid>> { imp::ProcessInspector::direct_children(pid) }
        #[inline] fn memory(pid: Pid) -> PalResult<ProcessMemory> { imp::ProcessInspector::memory(pid) }
        #[inline] fn io(pid: Pid) -> PalResult<ProcessIo> { imp::ProcessInspector::io(pid) }
        #[inline] fn context_switches(pid: Pid) -> PalResult<ContextSwitches> { imp::ProcessInspector::context_switches(pid) }
        #[inline] fn all_thread_context_switches(pid: Pid) -> PalResult<ContextSwitches> { imp::ProcessInspector::all_thread_context_switches(pid) }
        #[inline] fn process_of_thread(tid: Tid) -> PalResult<Pid> { imp::ProcessInspector::process_of_thread(tid) }
        #[inline] fn current_umask() -> PalResult<u32> { imp::ProcessInspector::current_umask() }
        #[inline] fn threads(pid: Pid) -> PalResult<Vec<ThreadInfo>> { imp::ProcessInspector::threads(pid) }
        #[inline] fn open_files(pid: Pid) -> PalResult<Vec<OpenFileInfo>> { imp::ProcessInspector::open_files(pid) }
        #[inline] fn open_file_count(pid: Pid) -> PalResult<usize> { imp::ProcessInspector::open_file_count(pid) }
        #[inline] fn service_group(pid: Pid) -> PalResult<Option<String>> { imp::ProcessInspector::service_group(pid) }
        #[inline] fn username(uid: Uid) -> Option<String> { imp::ProcessInspector::username(uid) }
        #[inline] fn limits(pid: Pid) -> PalResult<ProcessLimits> { imp::ProcessInspector::limits(pid) }
        #[inline] fn oom_score_adj(pid: Pid) -> PalResult<Option<i32>> { imp::ProcessInspector::oom_score_adj(pid) }
        #[inline] fn no_new_privs(pid: Pid) -> PalResult<Option<bool>> { imp::ProcessInspector::no_new_privs(pid) }
        #[inline] fn root_dir(pid: Pid) -> PalResult<PathBuf> { imp::ProcessInspector::root_dir(pid) }
        #[inline] fn open_current_executable() -> PalResult<std::fs::File> { imp::ProcessInspector::open_current_executable() }
        #[inline] fn open_executable(pid: Pid) -> PalResult<std::fs::File> { imp::ProcessInspector::open_executable(pid) }
        #[inline] fn file_locks() -> PalResult<Vec<FileLockInfo>> { imp::ProcessInspector::file_locks() }
        #[inline] fn capabilities(pid: Pid) -> PalResult<ProcessCapabilities> { imp::ProcessInspector::capabilities(pid) }
        #[inline] fn memory_maps(pid: Pid) -> PalResult<Vec<MemoryMapRegion>> { imp::ProcessInspector::memory_maps(pid) }
        #[inline] fn blocked_syscall(pid: Pid) -> PalResult<Option<BlockedSyscall>> { imp::ProcessInspector::blocked_syscall(pid) }
        #[inline] fn pid_namespace_id(pid: Pid) -> PalResult<Option<String>> { imp::ProcessInspector::pid_namespace_id(pid) }
        #[inline] fn in_user_namespace() -> PalResult<bool> { imp::ProcessInspector::in_user_namespace() }
        #[inline] fn pidfd_target(raw_fd: i32) -> PalResult<Option<Pid>> { imp::ProcessInspector::pidfd_target(raw_fd) }
        #[inline] fn service_group_pids(group_path: &str) -> PalResult<Vec<Pid>> { imp::ProcessInspector::service_group_pids(group_path) }
        #[inline] fn drm_clients(pid: Pid) -> PalResult<Vec<DrmClientUsage>> { imp::ProcessInspector::drm_clients(pid) }
        #[inline] fn command_for_current_executable() -> PalResult<std::process::Command> { imp::ProcessInspector::command_for_current_executable() }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct ProcessControl(imp::ProcessControl);

    impl ProcessControl {
        pub const fn new() -> Self {
            Self(imp::ProcessControl)
        }
    }

    impl ProcessControlTrait for ProcessControl {
        #[inline] fn send_signal(pid: Pid, signal: Signal) -> PalResult<()> { imp::ProcessControl::send_signal(pid, signal) }
        #[inline] fn send_signal_group(pgid: Pid, signal: Signal) -> PalResult<()> { imp::ProcessControl::send_signal_group(pgid, signal) }
        #[inline] fn set_current_thread_name(name: &str) -> PalResult<()> { imp::ProcessControl::set_current_thread_name(name) }
        #[inline] fn set_oom_score_adj(pid: Pid, score: i32) -> PalResult<()> { imp::ProcessControl::set_oom_score_adj(pid, score) }
        #[inline] fn realtime_signal(offset: u32) -> Option<i32> { imp::ProcessControl::realtime_signal(offset) }
        #[inline] fn unshare_fd_table() -> PalResult<()> { imp::ProcessControl::unshare_fd_table() }
        #[inline] fn get_process_rlimit(pid: Pid, resource: &str) -> PalResult<(u64, u64)> { imp::ProcessControl::get_process_rlimit(pid, resource) }
        #[inline] fn set_process_rlimit(pid: Pid, resource: &str, soft: Option<u64>, hard: Option<u64>) -> PalResult<()> { imp::ProcessControl::set_process_rlimit(pid, resource, soft, hard) }
    }

    #[repr(transparent)]
    #[derive(Debug)]
    pub struct ProcessHandle(imp::ProcessHandle);

    impl ProcessHandleTrait for ProcessHandle {
        #[inline] fn open(pid: Pid) -> PalResult<Self> { imp::ProcessHandle::open(pid).map(Self) }
        #[inline] fn open_nonblocking(pid: Pid) -> PalResult<Self> { imp::ProcessHandle::open_nonblocking(pid).map(Self) }
        #[inline] fn pid(&self) -> Pid { self.0.pid() }
        #[inline] fn send_signal(&self, signal: Signal) -> PalResult<()> { self.0.send_signal(signal) }
        #[inline] fn send_raw_signal(&self, sig: i32) -> PalResult<()> { self.0.send_raw_signal(sig) }
        #[inline] fn raw_fd(&self) -> Option<i32> { self.0.raw_fd() }
        #[inline] fn into_owned_fd(self) -> PalResult<std::os::fd::OwnedFd> { self.0.into_owned_fd() }
        #[inline] fn wait_exit(&self, timeout: Option<Duration>) -> PalResult<WaitOutcome> { self.0.wait_exit(timeout) }
    }

    #[repr(transparent)]
    #[derive(Debug)]
    pub struct ProcessExecWatcher(imp::ProcessExecWatcher);

    impl ProcessExecWatcherTrait for ProcessExecWatcher {
        #[inline] fn open() -> PalResult<Self> { imp::ProcessExecWatcher::open().map(Self) }
        #[inline] fn raw_fd(&self) -> Option<i32> { self.0.raw_fd() }
        #[inline] fn next_exec_pid(&self) -> PalResult<Option<Pid>> { self.0.next_exec_pid() }
    }
}

pub mod fs {
    use std::{
        ffi::OsStr,
        fs::File,
        path::{Path, PathBuf},
        time::Duration,
    };

    use olo_pal_core_api::PalResult;
    pub use olo_pal_core_api::fs::{
        AtomicFsOps as AtomicFsOpsTrait, ExtendedAttrs as ExtendedAttrsTrait, FileIdentity,
        FileLease as FileLeaseTrait, FileLock as FileLockTrait, FsSpaceInfo, LockMode, MountEntry,
        MountKind, MountTableProvider as MountTableProviderTrait, MountWatcher as MountWatcherTrait,
        OpenBeneathFlags, PinnedPath as PinnedPathTrait, RenameMode,
        SealedMemFile as SealedMemFileTrait,
    };

    use crate::backend::fs as imp;

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct MountTableProvider(imp::MountTableProvider);

    impl MountTableProvider {
        pub const fn new() -> Self { Self(imp::MountTableProvider) }
    }

    impl MountTableProviderTrait for MountTableProvider {
        #[inline] fn list_mounts() -> PalResult<Vec<MountEntry>> { imp::MountTableProvider::list_mounts() }
        #[inline] fn space_info(path: &Path) -> PalResult<FsSpaceInfo> { imp::MountTableProvider::space_info(path) }
        #[inline] fn volume_labels() -> PalResult<Vec<(PathBuf, String)>> { imp::MountTableProvider::volume_labels() }
        #[inline] fn is_loop_source(source: &str) -> bool { imp::MountTableProvider::is_loop_source(source) }
    }

    #[repr(transparent)]
    #[derive(Debug)]
    pub struct MountWatcher(imp::MountWatcher);

    impl MountWatcherTrait for MountWatcher {
        #[inline] fn open() -> PalResult<Self> { imp::MountWatcher::open().map(Self) }
        #[inline] fn wait_change(&self, timeout: Option<Duration>) -> PalResult<bool> { self.0.wait_change(timeout) }
    }

    #[repr(transparent)]
    #[derive(Debug)]
    pub struct PinnedPath(pub(crate) imp::PinnedPath);

    impl PinnedPathTrait for PinnedPath {
        #[inline] fn open_dir(path: &Path) -> PalResult<Self> { imp::PinnedPath::open_dir(path).map(Self) }
        #[inline] fn open_entry(path: &Path) -> PalResult<Self> { imp::PinnedPath::open_entry(path).map(Self) }
        #[inline] fn open_following(path: &Path) -> PalResult<Self> { imp::PinnedPath::open_following(path).map(Self) }
        #[inline] fn open_child(&self, name: &OsStr) -> PalResult<Self> { self.0.open_child(name).map(Self) }
        #[inline] fn is_regular_file(&self) -> PalResult<bool> { self.0.is_regular_file() }
        #[inline] fn set_mode(&self, mode: u32) -> PalResult<()> { self.0.set_mode(mode) }
        #[inline] fn reopen_read(&self, nonblock: bool) -> PalResult<File> { self.0.reopen_read(nonblock) }
        #[inline] fn reopen_write(&self, truncate: bool) -> PalResult<File> { self.0.reopen_write(truncate) }
        #[inline] fn open_file_read(&self, name: &OsStr, nonblock: bool) -> PalResult<File> { self.0.open_file_read(name, nonblock) }
        #[inline] fn create_file_new(&self, name: &OsStr, mode: u32) -> PalResult<File> { self.0.create_file_new(name, mode) }
        #[inline] fn create_dir(&self, name: &OsStr, mode: u32) -> PalResult<()> { self.0.create_dir(name, mode) }
        #[inline] fn unlink(&self, name: &OsStr, is_dir: bool) -> PalResult<()> { self.0.unlink(name, is_dir) }
        #[inline] fn read_dir_names(&self) -> PalResult<Vec<std::ffi::OsString>> { self.0.read_dir_names() }
        #[inline] fn bind_unix_listener(&self, name: &OsStr) -> PalResult<std::os::unix::net::UnixListener> { self.0.bind_unix_listener(name) }
        #[inline] fn connect_unix_stream(&self, name: &OsStr) -> PalResult<std::os::unix::net::UnixStream> { self.0.connect_unix_stream(name) }
        #[inline] fn read_link_child(&self, name: &OsStr) -> PalResult<PathBuf> { self.0.read_link_child(name) }
        #[inline] fn identity(&self) -> PalResult<FileIdentity> { self.0.identity() }
        #[inline] fn debug_path(&self) -> Option<PathBuf> { self.0.debug_path() }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct AtomicFsOps(imp::AtomicFsOps);

    impl AtomicFsOps {
        pub const fn new() -> Self { Self(imp::AtomicFsOps) }
    }

    impl AtomicFsOpsTrait for AtomicFsOps {
        #[inline] fn rename_atomic(from: &Path, to: &Path, mode: RenameMode) -> PalResult<()> { imp::AtomicFsOps::rename_atomic(from, to, mode) }
        #[inline] fn identity(path: &Path, follow_symlinks: bool) -> PalResult<FileIdentity> { imp::AtomicFsOps::identity(path, follow_symlinks) }
        #[inline] fn set_permissions_nofollow(path: &Path, mode: u32) -> PalResult<()> { imp::AtomicFsOps::set_permissions_nofollow(path, mode) }
        #[inline] fn sync_dir(path: &Path) -> PalResult<()> { imp::AtomicFsOps::sync_dir(path) }
        #[inline] fn reopen_file_readonly(file: &File) -> PalResult<File> { imp::AtomicFsOps::reopen_file_readonly(file) }
        #[inline] fn reopen_file_readwrite(file: &File) -> PalResult<File> { imp::AtomicFsOps::reopen_file_readwrite(file) }
        #[inline] fn link_file_at(file: &File, dest: &Path) -> PalResult<()> { imp::AtomicFsOps::link_file_at(file, dest) }
        #[inline] fn command_for_open_file(file: &File) -> PalResult<std::process::Command> { imp::AtomicFsOps::command_for_open_file(file) }
        #[inline] fn fd_path_for_tool(raw_fd: i32) -> PalResult<PathBuf> { imp::AtomicFsOps::fd_path_for_tool(raw_fd) }
        #[inline] fn open_shared_memory_readonly(name: &str) -> PalResult<File> { imp::AtomicFsOps::open_shared_memory_readonly(name) }
        #[inline] fn unlink_shared_memory(name: &str) -> PalResult<()> { imp::AtomicFsOps::unlink_shared_memory(name) }
        #[inline] fn open_beneath_nofollow(parent: &File, relative: &Path, flags: OpenBeneathFlags) -> PalResult<File> { imp::AtomicFsOps::open_beneath_nofollow(parent, relative, flags) }
        #[inline] fn reflink_file(src: &File, dst: &File) -> PalResult<bool> { imp::AtomicFsOps::reflink_file(src, dst) }
        #[inline] fn is_mount_root_fd(raw_fd: i32) -> bool { imp::AtomicFsOps::is_mount_root_fd(raw_fd) }
        #[inline] fn birthtime_fd(raw_fd: i32) -> Option<(i64, i64)> { imp::AtomicFsOps::birthtime_fd(raw_fd) }
        #[inline] fn chmod_fd_nofollow(raw_fd: i32, mode: u32) -> PalResult<()> { imp::AtomicFsOps::chmod_fd_nofollow(raw_fd, mode) }
        #[inline] fn check_fd_access(raw_fd: i32, mode: u32) -> PalResult<bool> { imp::AtomicFsOps::check_fd_access(raw_fd, mode) }
        #[inline] fn shared_library_name(base: &str, soversion: Option<&str>) -> String { imp::AtomicFsOps::shared_library_name(base, soversion) }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct FileLease(imp::FileLease);

    impl FileLease {
        pub const fn new() -> Self { Self(imp::FileLease) }
    }

    impl FileLeaseTrait for FileLease {
        #[inline] fn acquire_read(raw_fd: i32) -> PalResult<()> { imp::FileLease::acquire_read(raw_fd) }
        #[inline] fn acquire_write(raw_fd: i32) -> PalResult<()> { imp::FileLease::acquire_write(raw_fd) }
        #[inline] fn is_read_held(raw_fd: i32) -> bool { imp::FileLease::is_read_held(raw_fd) }
        #[inline] fn is_held_and_release(raw_fd: i32) -> bool { imp::FileLease::is_held_and_release(raw_fd) }
        #[inline] fn release(raw_fd: i32) -> PalResult<()> { imp::FileLease::release(raw_fd) }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct FileLock(imp::FileLock);

    impl FileLock {
        pub const fn new() -> Self { Self(imp::FileLock) }
    }

    impl FileLockTrait for FileLock {
        #[inline] fn lock(file: &File, mode: LockMode, nonblocking: bool) -> PalResult<()> { imp::FileLock::lock(file, mode, nonblocking) }
        #[inline] fn unlock(file: &File) -> PalResult<()> { imp::FileLock::unlock(file) }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct ExtendedAttrs(imp::ExtendedAttrs);

    impl ExtendedAttrs {
        pub const fn new() -> Self { Self(imp::ExtendedAttrs) }
    }

    impl ExtendedAttrsTrait for ExtendedAttrs {
        #[inline] fn get(path: &Path, key: &str) -> PalResult<Option<Vec<u8>>> { imp::ExtendedAttrs::get(path, key) }
        #[inline] fn set(path: &Path, key: &str, value: &[u8]) -> PalResult<()> { imp::ExtendedAttrs::set(path, key, value) }
        #[inline] fn remove(path: &Path, key: &str) -> PalResult<()> { imp::ExtendedAttrs::remove(path, key) }
        #[inline] fn list(path: &Path) -> PalResult<Vec<String>> { imp::ExtendedAttrs::list(path) }
        #[inline] fn get_file(file: &File, key: &str) -> PalResult<Option<Vec<u8>>> { imp::ExtendedAttrs::get_file(file, key) }
        #[inline] fn set_file(file: &File, key: &str, value: &[u8]) -> PalResult<()> { imp::ExtendedAttrs::set_file(file, key, value) }
        #[inline] fn remove_file(file: &File, key: &str) -> PalResult<()> { imp::ExtendedAttrs::remove_file(file, key) }
        #[inline] fn list_file(file: &File) -> PalResult<Vec<String>> { imp::ExtendedAttrs::list_file(file) }
    }

    #[repr(transparent)]
    #[derive(Debug)]
    pub struct SealedMemFile(imp::SealedMemFile);

    impl SealedMemFileTrait for SealedMemFile {
        #[inline] fn create(name: &str, size: usize) -> PalResult<Self> { imp::SealedMemFile::create(name, size).map(Self) }
        #[inline] fn write_all(&mut self, data: &[u8]) -> PalResult<()> { self.0.write_all(data) }
        #[inline] fn seal_readonly(&mut self) -> PalResult<()> { self.0.seal_readonly() }
        #[inline] fn into_file(self) -> File { self.0.into_file() }
    }
}

pub mod watch {
    use std::{path::Path, time::Duration};

    use olo_pal_core_api::PalResult;
    pub use olo_pal_core_api::watch::{
        FsWatcher as FsWatcherTrait, WatchEvent, WatchEventKind, WatchMask, WatchToken,
        WatchWaitResult,
    };

    use crate::backend::watch as imp;

    #[repr(transparent)]
    #[derive(Debug)]
    pub struct FsWatcher(imp::FsWatcher);

    impl FsWatcherTrait for FsWatcher {
        type Pinned = crate::fs::PinnedPath;

        #[inline] fn open() -> PalResult<Self> { imp::FsWatcher::open().map(Self) }
        #[inline] fn watch_path(&self, path: &Path, mask: WatchMask) -> PalResult<WatchToken> { self.0.watch_path(path, mask) }
        #[inline] fn watch_pinned(&self, pinned: &crate::fs::PinnedPath, mask: WatchMask) -> PalResult<WatchToken> { self.0.watch_pinned(&pinned.0, mask) }
        #[inline] fn unwatch(&self, token: WatchToken) -> PalResult<()> { self.0.unwatch(token) }
        #[inline] fn wake(&self) -> PalResult<()> { self.0.wake() }
        #[inline] fn wait_ready(&self, timeout: Option<Duration>, wake_only: bool) -> PalResult<WatchWaitResult> { self.0.wait_ready(timeout, wake_only) }
        #[inline] fn drain_events(&self, out: &mut Vec<WatchEvent>) -> PalResult<usize> { self.0.drain_events(out) }
        #[inline] fn wait_events(&self, timeout: Option<Duration>, out: &mut Vec<WatchEvent>) -> PalResult<usize> {
            self.0.wait_events(timeout, out)
        }
    }
}

pub mod ipc {
    use std::{
        fs::File,
        path::{Path, PathBuf},
    };

    use olo_pal_core_api::PalResult;
    pub use olo_pal_core_api::ipc::{
        AbstractUnixSocket as AbstractUnixSocketTrait, LocalSocketCreds as LocalSocketCredsTrait,
        LocalSocketRef, NamedPipe as NamedPipeTrait, PeerCredentials, RuntimeDirs,
        RuntimePaths as RuntimePathsTrait,
    };

    use crate::backend::ipc as imp;

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct LocalSocketCreds(imp::LocalSocketCreds);

    impl LocalSocketCreds {
        pub const fn new() -> Self { Self(imp::LocalSocketCreds) }
    }

    impl LocalSocketCredsTrait for LocalSocketCreds {
        #[inline]
        fn peer_credentials<S: LocalSocketRef>(stream: &S) -> PalResult<PeerCredentials> {
            imp::LocalSocketCreds::peer_credentials(stream)
        }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct RuntimePaths(imp::RuntimePaths);

    impl RuntimePaths {
        pub const fn new() -> Self { Self(imp::RuntimePaths) }
    }

    impl RuntimePathsTrait for RuntimePaths {
        #[inline] fn runtime_dir() -> PathBuf { imp::RuntimePaths::runtime_dir() }
        #[inline] fn state_dir() -> PathBuf { imp::RuntimePaths::state_dir() }
        #[inline] fn config_dir() -> PathBuf { imp::RuntimePaths::config_dir() }
        #[inline] fn cache_dir() -> PathBuf { imp::RuntimePaths::cache_dir() }
        #[inline] fn data_dir() -> PathBuf { imp::RuntimePaths::data_dir() }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct NamedPipe(imp::NamedPipe);

    impl NamedPipe {
        pub const fn new() -> Self { Self(imp::NamedPipe) }
    }

    impl NamedPipeTrait for NamedPipe {
        #[inline] fn create_fifo(path: &Path, mode: u32) -> PalResult<()> { imp::NamedPipe::create_fifo(path, mode) }
        #[inline] fn open_read_nonblock(path: &Path) -> PalResult<File> { imp::NamedPipe::open_read_nonblock(path) }
        #[inline] fn open_write_nonblock(path: &Path) -> PalResult<File> { imp::NamedPipe::open_write_nonblock(path) }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct AbstractUnixSocket(imp::AbstractUnixSocket);

    impl AbstractUnixSocket {
        pub const fn new() -> Self { Self(imp::AbstractUnixSocket) }
    }

    impl AbstractUnixSocketTrait for AbstractUnixSocket {
        #[inline] fn connect(name: &[u8]) -> PalResult<std::os::unix::net::UnixStream> { imp::AbstractUnixSocket::connect(name) }
        #[inline] fn bind(name: &[u8]) -> PalResult<std::os::unix::net::UnixListener> { imp::AbstractUnixSocket::bind(name) }
        #[inline] fn set_fd_async_sigio(raw_fd: i32) -> bool { imp::AbstractUnixSocket::set_fd_async_sigio(raw_fd) }
    }
}

pub mod pty {
    use std::fs::File;

    use olo_pal_core_api::{PalResult, process::Pid};
    pub use olo_pal_core_api::pty::{
        PtyMaster as PtyMasterTrait, PtyProvider as PtyProviderTrait, PtySize,
        PtySlave as PtySlaveTrait,
    };

    use crate::backend::pty as imp;

    #[repr(transparent)]
    #[derive(Debug)]
    pub struct PtyMaster(imp::PtyMaster);

    impl PtyMasterTrait for PtyMaster {
        #[inline] fn resize(&self, size: PtySize) -> PalResult<()> { self.0.resize(size) }
        #[inline] fn foreground_pgrp(&self) -> PalResult<Option<Pid>> { self.0.foreground_pgrp() }
        #[inline] fn try_clone_file(&self) -> PalResult<File> { self.0.try_clone_file() }
        #[inline] fn into_file(self) -> File { self.0.into_file() }
    }

    #[repr(transparent)]
    #[derive(Debug)]
    pub struct PtySlave(imp::PtySlave);

    impl PtySlaveTrait for PtySlave {
        #[inline] fn into_file(self) -> File { self.0.into_file() }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct PtyProvider(imp::PtyProvider);

    impl PtyProvider {
        pub const fn new() -> Self { Self(imp::PtyProvider) }
    }

    impl PtyProviderTrait for PtyProvider {
        type Master = PtyMaster;
        type Slave = PtySlave;

        #[inline]
        fn open(size: PtySize) -> PalResult<(Self::Master, Self::Slave)> {
            imp::PtyProvider::open(size).map(|(m, s)| (PtyMaster(m), PtySlave(s)))
        }
    }
}

pub mod sched {
    use olo_pal_core_api::{
        PalResult,
        process::{Pid, Signal, Tid},
    };
    pub use olo_pal_core_api::sched::{
        AllocatorControl as AllocatorControlTrait, IoPriorityClass,
        ProcessHardening as ProcessHardeningTrait, ResourceKind, ResourceLimit, SchedulePolicy,
        ThreadScheduler as ThreadSchedulerTrait, UtilClamp,
    };

    use crate::backend::sched as imp;

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct ThreadScheduler(imp::ThreadScheduler);

    impl ThreadScheduler {
        pub const fn new() -> Self { Self(imp::ThreadScheduler) }
    }

    impl ThreadSchedulerTrait for ThreadScheduler {
        #[inline] fn set_nice(pid: Pid, nice: i32) -> PalResult<()> { imp::ThreadScheduler::set_nice(pid, nice) }
        #[inline] fn set_policy(tid: Tid, policy: SchedulePolicy, reset_on_fork: bool) -> PalResult<()> { imp::ThreadScheduler::set_policy(tid, policy, reset_on_fork) }
        #[inline] fn get_policy(tid: Tid) -> PalResult<SchedulePolicy> { imp::ThreadScheduler::get_policy(tid) }
        #[inline] fn set_util_clamp(tid: Tid, clamp: UtilClamp) -> PalResult<()> { imp::ThreadScheduler::set_util_clamp(tid, clamp) }
        #[inline] fn get_util_clamp(tid: Tid) -> PalResult<UtilClamp> { imp::ThreadScheduler::get_util_clamp(tid) }
        #[inline] fn set_io_priority(pid: Pid, prio: IoPriorityClass) -> PalResult<()> { imp::ThreadScheduler::set_io_priority(pid, prio) }
        #[inline] fn get_io_priority(pid: Pid) -> PalResult<i32> { imp::ThreadScheduler::get_io_priority(pid) }
        #[inline] fn set_io_priority_raw(pid: Pid, raw: i32) -> PalResult<()> { imp::ThreadScheduler::set_io_priority_raw(pid, raw) }
        #[inline] fn set_deadline(tid: Tid, runtime_ns: u64, deadline_ns: u64, period_ns: u64, reset_on_fork: bool) -> PalResult<()> {
            imp::ThreadScheduler::set_deadline(tid, runtime_ns, deadline_ns, period_ns, reset_on_fork)
        }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct AllocatorControl(imp::AllocatorControl);

    impl AllocatorControl {
        pub const fn new() -> Self { Self(imp::AllocatorControl) }
    }

    impl AllocatorControlTrait for AllocatorControl {
        #[inline] fn trim_heap() -> bool { imp::AllocatorControl::trim_heap() }
        #[inline] fn tune_streaming_heap(mmap_threshold: usize, trim_threshold: usize) -> bool {
            imp::AllocatorControl::tune_streaming_heap(mmap_threshold, trim_threshold)
        }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct ProcessHardening(imp::ProcessHardening);

    impl ProcessHardening {
        pub const fn new() -> Self { Self(imp::ProcessHardening) }
    }

    impl ProcessHardeningTrait for ProcessHardening {
        #[inline] fn set_dumpable(dumpable: bool) -> PalResult<()> { imp::ProcessHardening::set_dumpable(dumpable) }
        #[inline] fn is_dumpable() -> PalResult<bool> { imp::ProcessHardening::is_dumpable() }
        #[inline] fn set_parent_death_signal(signal: Signal) -> PalResult<()> { imp::ProcessHardening::set_parent_death_signal(signal) }
        #[inline] fn clear_parent_death_signal() -> PalResult<()> { imp::ProcessHardening::clear_parent_death_signal() }
        #[inline] fn mark_fds_cloexec_from(first_fd: u32) -> PalResult<()> { imp::ProcessHardening::mark_fds_cloexec_from(first_fd) }
        #[inline] fn close_fds_from(first_fd: u32) -> PalResult<()> { imp::ProcessHardening::close_fds_from(first_fd) }
        #[inline] fn close_fds_from_except(first_fd: u32, keep_fd: u32) -> PalResult<()> { imp::ProcessHardening::close_fds_from_except(first_fd, keep_fd) }
        #[inline] fn get_rlimit(kind: ResourceKind) -> PalResult<ResourceLimit> { imp::ProcessHardening::get_rlimit(kind) }
        #[inline] fn set_rlimit(kind: ResourceKind, limit: ResourceLimit) -> PalResult<()> { imp::ProcessHardening::set_rlimit(kind, limit) }
    }
}

pub mod telemetry {
    use std::time::Duration;

    use olo_pal_core_api::PalResult;
    pub use olo_pal_core_api::telemetry::{
        CpuCoreSnapshot, CpuIdleState, CpuSnapshot, CpuTimes, DiskIoCounter, HostIdentity,
        LoadAverage, MemorySnapshot, NetDevCounter, OpenSocket, OpenUnixSocket, PressureAverages,
        PressureResource, PressureSnapshot, PressureWatcher as PressureWatcherTrait, SocketProto,
        SwapDeviceInfo, SystemLimits, SystemTelemetry as SystemTelemetryTrait, VmWritebackStats,
        ZramDevice,
    };

    use crate::backend::telemetry as imp;

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct SystemTelemetry(imp::SystemTelemetry);

    impl SystemTelemetry {
        pub const fn new() -> Self { Self(imp::SystemTelemetry) }
    }

    impl SystemTelemetryTrait for SystemTelemetry {
        #[inline] fn host_identity() -> PalResult<HostIdentity> { imp::SystemTelemetry::host_identity() }
        #[inline] fn boot_time() -> PalResult<std::time::SystemTime> { imp::SystemTelemetry::boot_time() }
        #[inline] fn uptime() -> PalResult<Duration> { imp::SystemTelemetry::uptime() }
        #[inline] fn load_average() -> PalResult<LoadAverage> { imp::SystemTelemetry::load_average() }
        #[inline] fn cpu_snapshot() -> PalResult<CpuSnapshot> { imp::SystemTelemetry::cpu_snapshot() }
        #[inline] fn memory_snapshot() -> PalResult<MemorySnapshot> { imp::SystemTelemetry::memory_snapshot() }
        #[inline] fn pressure(resource: PressureResource) -> PalResult<Option<PressureSnapshot>> { imp::SystemTelemetry::pressure(resource) }
        #[inline] fn disk_io_counters() -> PalResult<Vec<DiskIoCounter>> { imp::SystemTelemetry::disk_io_counters() }
        #[inline] fn net_dev_counters() -> PalResult<Vec<NetDevCounter>> { imp::SystemTelemetry::net_dev_counters() }
        #[inline] fn open_sockets() -> PalResult<Vec<OpenSocket>> { imp::SystemTelemetry::open_sockets() }
        #[inline] fn open_unix_sockets() -> PalResult<Vec<OpenUnixSocket>> { imp::SystemTelemetry::open_unix_sockets() }
        #[inline] fn kernel_cmdline() -> PalResult<String> { imp::SystemTelemetry::kernel_cmdline() }
        #[inline] fn system_limits() -> PalResult<SystemLimits> { imp::SystemTelemetry::system_limits() }
        #[inline] fn vm_writeback_stats() -> PalResult<VmWritebackStats> { imp::SystemTelemetry::vm_writeback_stats() }
        #[inline] fn irq_count(name: &str) -> PalResult<Option<u64>> { imp::SystemTelemetry::irq_count(name) }
        #[inline] fn package_thermal_throttle() -> PalResult<Option<(u64, u64)>> { imp::SystemTelemetry::package_thermal_throttle() }
        #[inline] fn read_sysctl(key: &str) -> PalResult<Option<String>> { imp::SystemTelemetry::read_sysctl(key) }
        #[inline] fn write_sysctl(key: &str, value: &str) -> PalResult<()> { imp::SystemTelemetry::write_sysctl(key, value) }
        #[inline] fn set_cpu_policy_governor(policy: u32, governor: &str) -> PalResult<()> { imp::SystemTelemetry::set_cpu_policy_governor(policy, governor) }
        #[inline] fn swap_devices() -> PalResult<Vec<SwapDeviceInfo>> { imp::SystemTelemetry::swap_devices() }
    }

    #[repr(transparent)]
    #[derive(Debug)]
    pub struct PressureWatcher(imp::PressureWatcher);

    impl PressureWatcherTrait for PressureWatcher {
        #[inline] fn watch_memory(stall: Duration, window: Duration) -> PalResult<Self> { imp::PressureWatcher::watch_memory(stall, window).map(Self) }
        #[inline] fn wait_trigger(&self, timeout: Option<Duration>) -> PalResult<bool> { self.0.wait_trigger(timeout) }
        #[inline] fn into_file(self) -> PalResult<std::fs::File> { self.0.into_file() }
    }
}

pub mod hardware {
    use olo_pal_core_api::PalResult;
    pub use olo_pal_core_api::hardware::{
        AmbientLight, AmbientSensorProvider as AmbientSensorProviderTrait, BacklightDevice,
        BacklightId, BacklightKind, BacklightProvider as BacklightProviderTrait, BatteryInfo,
        BatteryState, BlockDeviceInfo, BlockDeviceProvider as BlockDeviceProviderTrait,
        DrmConnectorEdid, FanControlMode, FanStatus, GpuDeviceInfo,
        GpuHardwareProvider as GpuHardwareProviderTrait, GpuLoadSample, GpuPowerState, GpuVendor,
        NvidiaRuntimePm, Orientation, PlatformProfileProvider as PlatformProfileProviderTrait,
        PowerSupplyProvider as PowerSupplyProviderTrait,
        RadioSwitchProvider as RadioSwitchProviderTrait, RfkillKind, RfkillState, SensorKind,
        SensorProvider as SensorProviderTrait, SensorReading,
        ThermalFanControl as ThermalFanControlTrait,
    };

    use crate::backend::hardware as imp;

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct PowerSupplyProvider(imp::PowerSupplyProvider);
    impl PowerSupplyProviderTrait for PowerSupplyProvider {
        #[inline] fn battery() -> PalResult<Option<BatteryInfo>> { imp::PowerSupplyProvider::battery() }
        #[inline] fn mains_online() -> PalResult<Option<bool>> { imp::PowerSupplyProvider::mains_online() }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct BacklightProvider(imp::BacklightProvider);
    impl BacklightProviderTrait for BacklightProvider {
        #[inline] fn list_display_backlights() -> PalResult<Vec<BacklightDevice>> { imp::BacklightProvider::list_display_backlights() }
        #[inline] fn keyboard_backlight() -> PalResult<Option<BacklightDevice>> { imp::BacklightProvider::keyboard_backlight() }
        #[inline] fn read_brightness(id: &BacklightId) -> PalResult<u32> { imp::BacklightProvider::read_brightness(id) }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct SensorProvider(imp::SensorProvider);
    impl SensorProviderTrait for SensorProvider {
        #[inline] fn read_all() -> PalResult<Vec<SensorReading>> { imp::SensorProvider::read_all() }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct GpuHardwareProvider(imp::GpuHardwareProvider);
    impl GpuHardwareProviderTrait for GpuHardwareProvider {
        #[inline] fn list_gpus() -> PalResult<Vec<GpuDeviceInfo>> { imp::GpuHardwareProvider::list_gpus() }
        #[inline] fn sample_load(id: &str) -> PalResult<GpuLoadSample> { imp::GpuHardwareProvider::sample_load(id) }
        #[inline] fn list_connector_edids() -> PalResult<Vec<DrmConnectorEdid>> { imp::GpuHardwareProvider::list_connector_edids() }
        #[inline] fn char_device_driver(major: u32, minor: u32) -> PalResult<Option<String>> { imp::GpuHardwareProvider::char_device_driver(major, minor) }
        #[inline] fn nvidia_runtime_pm(pci_id: &str) -> PalResult<Option<NvidiaRuntimePm>> { imp::GpuHardwareProvider::nvidia_runtime_pm(pci_id) }
        #[inline] fn list_render_nodes() -> PalResult<Vec<std::path::PathBuf>> { imp::GpuHardwareProvider::list_render_nodes() }
        #[inline] fn open_render_node_by_dev(dev: u64) -> PalResult<std::fs::File> { imp::GpuHardwareProvider::open_render_node_by_dev(dev) }
        #[inline] fn boot_render_node() -> PalResult<Option<std::path::PathBuf>> { imp::GpuHardwareProvider::boot_render_node() }
        #[inline] fn nvidia_device_nodes() -> PalResult<Vec<std::path::PathBuf>> { imp::GpuHardwareProvider::nvidia_device_nodes() }
        #[inline] fn drm_device_dir() -> PalResult<Option<std::path::PathBuf>> { imp::GpuHardwareProvider::drm_device_dir() }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct BlockDeviceProvider(imp::BlockDeviceProvider);
    impl BlockDeviceProviderTrait for BlockDeviceProvider {
        #[inline] fn list_block_devices() -> PalResult<Vec<BlockDeviceInfo>> { imp::BlockDeviceProvider::list_block_devices() }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct RadioSwitchProvider(imp::RadioSwitchProvider);
    impl RadioSwitchProviderTrait for RadioSwitchProvider {
        #[inline] fn list_switches() -> PalResult<Vec<RfkillState>> { imp::RadioSwitchProvider::list_switches() }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct AmbientSensorProvider(imp::AmbientSensorProvider);
    impl AmbientSensorProviderTrait for AmbientSensorProvider {
        #[inline] fn ambient_light() -> PalResult<Option<AmbientLight>> { imp::AmbientSensorProvider::ambient_light() }
        #[inline] fn orientation() -> PalResult<Option<Orientation>> { imp::AmbientSensorProvider::orientation() }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct ThermalFanControl(imp::ThermalFanControl);
    impl ThermalFanControlTrait for ThermalFanControl {
        #[inline] fn is_supported() -> bool { imp::ThermalFanControl::is_supported() }
        #[inline] fn current_rpm() -> PalResult<Option<u32>> { imp::ThermalFanControl::current_rpm() }
        #[inline] fn status() -> PalResult<Option<FanStatus>> { imp::ThermalFanControl::status() }
        #[inline] fn set_mode(mode: FanControlMode) -> PalResult<()> { imp::ThermalFanControl::set_mode(mode) }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct PlatformProfileProvider(imp::PlatformProfileProvider);
    impl PlatformProfileProviderTrait for PlatformProfileProvider {
        #[inline] fn current_profile() -> PalResult<Option<String>> { imp::PlatformProfileProvider::current_profile() }
        #[inline] fn available_profiles() -> PalResult<Vec<String>> { imp::PlatformProfileProvider::available_profiles() }
    }
}

pub mod net {
    use std::{net::{IpAddr, TcpStream}, time::Duration};

    use olo_pal_core_api::PalResult;
    pub use olo_pal_core_api::net::{
        NetChangeEvent, NetInterfaceInfo, NetTopologyProvider as NetTopologyProviderTrait,
        RouteInfo, RouteWatcher as RouteWatcherTrait,
        SocketStatsProvider as SocketStatsProviderTrait, TcpMetrics,
    };

    use crate::backend::net as imp;

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct NetTopologyProvider(imp::NetTopologyProvider);
    impl NetTopologyProviderTrait for NetTopologyProvider {
        #[inline] fn list_interfaces() -> PalResult<Vec<NetInterfaceInfo>> { imp::NetTopologyProvider::list_interfaces() }
        #[inline] fn route_for(destination: IpAddr) -> PalResult<Option<RouteInfo>> { imp::NetTopologyProvider::route_for(destination) }
        #[inline] fn available_congestion_controls() -> PalResult<Vec<String>> { imp::NetTopologyProvider::available_congestion_controls() }
        #[inline] fn active_congestion_control() -> PalResult<Option<String>> { imp::NetTopologyProvider::active_congestion_control() }
    }

    #[repr(transparent)]
    #[derive(Debug)]
    pub struct RouteWatcher(imp::RouteWatcher);
    impl RouteWatcherTrait for RouteWatcher {
        #[inline] fn open() -> PalResult<Self> { imp::RouteWatcher::open().map(Self) }
        #[inline] fn wake(&self) -> PalResult<()> { self.0.wake() }
        #[inline] fn wait_event(&self, timeout: Option<Duration>) -> PalResult<Option<NetChangeEvent>> { self.0.wait_event(timeout) }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct SocketStatsProvider(imp::SocketStatsProvider);
    impl SocketStatsProviderTrait for SocketStatsProvider {
        #[inline] fn tcp_metrics(stream: &TcpStream) -> PalResult<TcpMetrics> { imp::SocketStatsProvider::tcp_metrics(stream) }
    }
}

pub mod crash {
    use std::path::PathBuf;

    use olo_pal_core_api::PalResult;
    pub use olo_pal_core_api::crash::{
        CrashContext, CrashContextProvider as CrashContextProviderTrait, LoadedModule,
        SystemLogSink as SystemLogSinkTrait,
    };

    use crate::backend::crash as imp;

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct CrashContextProvider(imp::CrashContextProvider);
    impl CrashContextProviderTrait for CrashContextProvider {
        #[inline] fn load_bias() -> PalResult<u64> { imp::CrashContextProvider::load_bias() }
        #[inline] fn default_crash_dir() -> PathBuf { imp::CrashContextProvider::default_crash_dir() }
        #[inline] fn is_stderr_null() -> bool { imp::CrashContextProvider::is_stderr_null() }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct SystemLogSink(imp::SystemLogSink);
    impl SystemLogSinkTrait for SystemLogSink {
        #[inline] fn attach_stderr(program_name: &str) -> PalResult<bool> { imp::SystemLogSink::attach_stderr(program_name) }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        fs::MountTableProvider,
        process::ProcessInspector,
        pty::PtyProvider,
        telemetry::SystemTelemetry,
    };

    #[test]
    fn zst_wrappers_are_zero_sized() {
        assert_eq!(std::mem::size_of::<ProcessInspector>(), 0);
        assert_eq!(std::mem::size_of::<MountTableProvider>(), 0);
        assert_eq!(std::mem::size_of::<SystemTelemetry>(), 0);
        assert_eq!(std::mem::size_of::<PtyProvider>(), 0);
    }

    #[cfg(all(target_os = "linux", not(olo_pal_stub)))]
    #[test]
    fn linux_backend_smoke() {
        use super::{
            fs::MountTableProviderTrait,
            process::ProcessInspectorTrait,
            pty::{PtyProviderTrait, PtySize},
            telemetry::SystemTelemetryTrait,
        };
        let me = ProcessInspector::current_pid();
        assert!(ProcessInspector::is_alive(me));
        let summary = ProcessInspector::summary(me).unwrap();
        assert_eq!(summary.token.pid, me);
        assert!(ProcessInspector::is_same_process(summary.token));
        let exe = ProcessInspector::current_executable().unwrap();
        assert!(!exe.path.as_os_str().is_empty());

        let mounts = MountTableProvider::list_mounts().unwrap();
        assert!(!mounts.is_empty());

        let mem = SystemTelemetry::memory_snapshot().unwrap();
        assert!(mem.total_bytes > 0);

        let host = SystemTelemetry::host_identity().unwrap();
        assert_eq!(host.os_name, "Linux");
        assert!(!host.os_release.is_empty());

        let (_master, _slave) = PtyProvider::open(PtySize::default()).unwrap();
    }
}
