//! In-memory mock backend implementing `olo-pal-core-api` traits.
//!
//! Tests in platform-independent crates can configure deterministic process
//! tables, mount tables, telemetry snapshots, and hardware readings without
//! creating fake `/proc` or `/sys` directory trees on disk.

use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::{Path, PathBuf},
    sync::OnceLock,
    time::Duration,
};

use olo_pal_core_api::{
    PalError, PalResult,
    fs::{FsSpaceInfo, MountEntry, MountTableProvider as MountTableProviderTrait},
    hardware::{BatteryInfo, PowerSupplyProvider as PowerSupplyProviderTrait, SensorProvider as SensorProviderTrait, SensorReading},
    process::{
        BlockedSyscall, ContextSwitches, DrmClientUsage, ExecutableInfo, FileLockInfo, Gid,
        MemoryMapRegion, OpenFileInfo, Pid, ProcessCapabilities,
        ProcessInspector as ProcessInspectorTrait, ProcessIo, ProcessLimits, ProcessMemory,
        ProcessSummary, ProcessToken, ThreadInfo, Tid, Uid,
    },
    telemetry::{
        CpuSnapshot, DiskIoCounter, HostIdentity, LoadAverage, MemorySnapshot, NetDevCounter,
        OpenSocket, OpenUnixSocket, PressureResource, PressureSnapshot, SwapDeviceInfo,
        SystemLimits, SystemTelemetry as SystemTelemetryTrait, VmWritebackStats,
    },
};
use olo_sync::Mutex;

/// Configurable in-memory process entry for mock tests.
#[derive(Debug, Clone)]
pub struct MockProcess {
    pub summary: ProcessSummary,
    pub executable: Option<ExecutableInfo>,
    pub working_dir: Option<PathBuf>,
    pub command_line: Vec<OsString>,
    pub environment: Vec<(OsString, OsString)>,
    pub memory: ProcessMemory,
    pub io: ProcessIo,
    pub context_switches: ContextSwitches,
    pub threads: Vec<ThreadInfo>,
    pub open_files: Vec<OpenFileInfo>,
    pub service_group: Option<String>,
}

#[derive(Debug, Default)]
pub struct MockState {
    pub current_pid: u32,
    pub parent_pid: u32,
    pub current_uid: u32,
    pub current_gid: u32,
    pub processes: BTreeMap<Pid, MockProcess>,
    pub usernames: BTreeMap<Uid, String>,
    pub mounts: Vec<MountEntry>,
    pub space_by_path: BTreeMap<PathBuf, FsSpaceInfo>,
    pub host_identity: HostIdentity,
    pub uptime: Duration,
    pub load_average: LoadAverage,
    pub cpu_snapshot: CpuSnapshot,
    pub memory_snapshot: MemorySnapshot,
    pub pressure: BTreeMap<u8, PressureSnapshot>,
    pub disk_io: Vec<DiskIoCounter>,
    pub net_dev: Vec<NetDevCounter>,
    pub open_sockets: Vec<OpenSocket>,
    pub limits: SystemLimits,
    pub battery: Option<BatteryInfo>,
    pub mains_online: Option<bool>,
    pub sensors: Vec<SensorReading>,
}

static STATE: OnceLock<Mutex<MockState>> = OnceLock::new();

fn state() -> &'static Mutex<MockState> {
    STATE.get_or_init(|| Mutex::new(MockState::default()))
}

/// Mutate the global mock state for a test case.
pub fn with_state<R>(f: impl FnOnce(&mut MockState) -> R) -> R {
    let mut guard = state().lock().unwrap_or_else(|e| e.into_inner());
    f(&mut guard)
}

/// Reset all mock tables to empty defaults.
pub fn reset() {
    with_state(|s| *s = MockState::default());
}

#[derive(Debug, Default, Clone, Copy)]
pub struct MockProcessInspector;

impl ProcessInspectorTrait for MockProcessInspector {
    fn current_pid() -> Pid {
        with_state(|s| Pid(s.current_pid))
    }
    fn parent_pid() -> Pid {
        with_state(|s| Pid(s.parent_pid))
    }
    fn current_uid() -> Uid {
        with_state(|s| Uid(s.current_uid))
    }
    fn effective_uid() -> Uid {
        with_state(|s| Uid(s.current_uid))
    }
    fn current_gid() -> Gid {
        with_state(|s| Gid(s.current_gid))
    }
    fn current_tid() -> Tid {
        with_state(|s| Tid(s.current_pid))
    }
    fn is_alive(pid: Pid) -> bool {
        with_state(|s| s.processes.contains_key(&pid))
    }
    fn token(pid: Pid) -> PalResult<ProcessToken> {
        with_state(|s| s.processes.get(&pid).map(|p| p.summary.token).ok_or(PalError::NotFound))
    }
    fn list_pids() -> PalResult<Vec<Pid>> {
        Ok(with_state(|s| s.processes.keys().copied().collect()))
    }
    fn name(pid: Pid) -> PalResult<String> {
        with_state(|s| s.processes.get(&pid).map(|p| p.summary.name.clone()).ok_or(PalError::NotFound))
    }
    fn summary(pid: Pid) -> PalResult<ProcessSummary> {
        with_state(|s| s.processes.get(&pid).map(|p| p.summary.clone()).ok_or(PalError::NotFound))
    }
    fn executable(pid: Pid) -> PalResult<ExecutableInfo> {
        with_state(|s| s.processes.get(&pid).and_then(|p| p.executable.clone()).ok_or(PalError::NotFound))
    }
    fn current_executable() -> PalResult<ExecutableInfo> {
        let pid = Self::current_pid();
        Self::executable(pid)
    }
    fn executable_identity(pid: Pid) -> PalResult<olo_pal_core_api::fs::FileIdentity> {
        with_state(|s| {
            s.processes
                .get(&pid)
                .map(|_| olo_pal_core_api::fs::FileIdentity { device: 1, inode: u64::from(pid.0) })
                .ok_or(PalError::NotFound)
        })
    }
    fn current_executable_identity() -> PalResult<olo_pal_core_api::fs::FileIdentity> {
        Self::executable_identity(Self::current_pid())
    }
    fn working_dir(pid: Pid) -> PalResult<PathBuf> {
        with_state(|s| s.processes.get(&pid).and_then(|p| p.working_dir.clone()).ok_or(PalError::NotFound))
    }
    fn command_line(pid: Pid) -> PalResult<Vec<OsString>> {
        with_state(|s| s.processes.get(&pid).map(|p| p.command_line.clone()).ok_or(PalError::NotFound))
    }
    fn environment(pid: Pid) -> PalResult<Vec<(OsString, OsString)>> {
        with_state(|s| s.processes.get(&pid).map(|p| p.environment.clone()).ok_or(PalError::NotFound))
    }
    fn direct_children(pid: Pid) -> PalResult<Vec<Pid>> {
        Ok(with_state(|s| {
            s.processes
                .values()
                .filter(|p| p.summary.parent == Some(pid))
                .map(|p| p.summary.token.pid)
                .collect()
        }))
    }
    fn memory(pid: Pid) -> PalResult<ProcessMemory> {
        with_state(|s| s.processes.get(&pid).map(|p| p.memory).ok_or(PalError::NotFound))
    }
    fn io(pid: Pid) -> PalResult<ProcessIo> {
        with_state(|s| s.processes.get(&pid).map(|p| p.io).ok_or(PalError::NotFound))
    }
    fn context_switches(pid: Pid) -> PalResult<ContextSwitches> {
        with_state(|s| s.processes.get(&pid).map(|p| p.context_switches).ok_or(PalError::NotFound))
    }
    fn all_thread_context_switches(pid: Pid) -> PalResult<ContextSwitches> {
        Self::context_switches(pid)
    }
    fn process_of_thread(tid: Tid) -> PalResult<Pid> {
        with_state(|s| {
            for p in s.processes.values() {
                if p.summary.token.pid.0 == tid.0 || p.threads.iter().any(|t| t.tid == tid) {
                    return Ok(p.summary.token.pid);
                }
            }
            Err(PalError::NotFound)
        })
    }
    fn current_umask() -> PalResult<u32> {
        Ok(0o022)
    }
    fn threads(pid: Pid) -> PalResult<Vec<ThreadInfo>> {
        with_state(|s| s.processes.get(&pid).map(|p| p.threads.clone()).ok_or(PalError::NotFound))
    }
    fn open_files(pid: Pid) -> PalResult<Vec<OpenFileInfo>> {
        with_state(|s| s.processes.get(&pid).map(|p| p.open_files.clone()).ok_or(PalError::NotFound))
    }
    fn open_file_count(pid: Pid) -> PalResult<usize> {
        with_state(|s| s.processes.get(&pid).map(|p| p.open_files.len()).ok_or(PalError::NotFound))
    }
    fn service_group(pid: Pid) -> PalResult<Option<String>> {
        with_state(|s| s.processes.get(&pid).map(|p| p.service_group.clone()).ok_or(PalError::NotFound))
    }
    fn username(uid: Uid) -> Option<String> {
        with_state(|s| s.usernames.get(&uid).cloned())
    }
    fn limits(_pid: Pid) -> PalResult<ProcessLimits> { Ok(ProcessLimits::default()) }
    fn oom_score_adj(_pid: Pid) -> PalResult<Option<i32>> { Ok(None) }
    fn no_new_privs(_pid: Pid) -> PalResult<Option<bool>> { Ok(None) }
    fn root_dir(_pid: Pid) -> PalResult<PathBuf> { Ok(PathBuf::from("/")) }
    fn open_current_executable() -> PalResult<std::fs::File> { Err(PalError::Unsupported("mock::open_current_executable")) }
    fn open_executable(_pid: Pid) -> PalResult<std::fs::File> { Err(PalError::Unsupported("mock::open_executable")) }
    fn file_locks() -> PalResult<Vec<FileLockInfo>> { Ok(Vec::new()) }
    fn capabilities(_pid: Pid) -> PalResult<ProcessCapabilities> { Ok(ProcessCapabilities::default()) }
    fn memory_maps(_pid: Pid) -> PalResult<Vec<MemoryMapRegion>> { Ok(Vec::new()) }
    fn blocked_syscall(_pid: Pid) -> PalResult<Option<BlockedSyscall>> { Ok(None) }
    fn pid_namespace_id(_pid: Pid) -> PalResult<Option<String>> { Ok(None) }
    fn in_user_namespace() -> PalResult<bool> { Ok(false) }
    fn pidfd_target(_raw_fd: i32) -> PalResult<Option<Pid>> { Ok(None) }
    fn service_group_pids(_group_path: &str) -> PalResult<Vec<Pid>> { Ok(Vec::new()) }
    fn drm_clients(_pid: Pid) -> PalResult<Vec<DrmClientUsage>> { Ok(Vec::new()) }
    fn command_for_current_executable() -> PalResult<std::process::Command> { Err(PalError::Unsupported("mock::command_for_current_executable")) }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct MockMountTableProvider;

impl MountTableProviderTrait for MockMountTableProvider {
    fn list_mounts() -> PalResult<Vec<MountEntry>> {
        Ok(with_state(|s| s.mounts.clone()))
    }
    fn space_info(path: &Path) -> PalResult<FsSpaceInfo> {
        with_state(|s| s.space_by_path.get(path).copied().ok_or(PalError::NotFound))
    }
    fn volume_labels() -> PalResult<Vec<(PathBuf, String)>> {
        Ok(Vec::new())
    }
    fn is_loop_source(source: &str) -> bool {
        source.starts_with("/dev/loop")
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct MockSystemTelemetry;

impl SystemTelemetryTrait for MockSystemTelemetry {
    fn host_identity() -> PalResult<HostIdentity> { Ok(with_state(|s| s.host_identity.clone())) }
    fn boot_time() -> PalResult<std::time::SystemTime> { Ok(std::time::UNIX_EPOCH) }
    fn uptime() -> PalResult<Duration> { Ok(with_state(|s| s.uptime)) }
    fn load_average() -> PalResult<LoadAverage> { Ok(with_state(|s| s.load_average)) }
    fn cpu_snapshot() -> PalResult<CpuSnapshot> { Ok(with_state(|s| s.cpu_snapshot.clone())) }
    fn memory_snapshot() -> PalResult<MemorySnapshot> { Ok(with_state(|s| s.memory_snapshot.clone())) }
    fn pressure(resource: PressureResource) -> PalResult<Option<PressureSnapshot>> {
        let key = match resource {
            PressureResource::Cpu => 0,
            PressureResource::Memory => 1,
            PressureResource::Io => 2,
            PressureResource::Irq => 3,
        };
        Ok(with_state(|s| s.pressure.get(&key).copied()))
    }
    fn disk_io_counters() -> PalResult<Vec<DiskIoCounter>> { Ok(with_state(|s| s.disk_io.clone())) }
    fn net_dev_counters() -> PalResult<Vec<NetDevCounter>> { Ok(with_state(|s| s.net_dev.clone())) }
    fn open_sockets() -> PalResult<Vec<OpenSocket>> { Ok(with_state(|s| s.open_sockets.clone())) }
    fn open_unix_sockets() -> PalResult<Vec<OpenUnixSocket>> { Ok(Vec::new()) }
    fn kernel_cmdline() -> PalResult<String> { Ok(String::new()) }
    fn system_limits() -> PalResult<SystemLimits> { Ok(with_state(|s| s.limits)) }
    fn vm_writeback_stats() -> PalResult<VmWritebackStats> { Ok(VmWritebackStats::default()) }
    fn irq_count(_name: &str) -> PalResult<Option<u64>> { Ok(None) }
    fn package_thermal_throttle() -> PalResult<Option<(u64, u64)>> { Ok(None) }
    fn read_sysctl(_key: &str) -> PalResult<Option<String>> { Ok(None) }
    fn write_sysctl(_key: &str, _value: &str) -> PalResult<()> { Ok(()) }
    fn set_cpu_policy_governor(_policy: u32, _governor: &str) -> PalResult<()> { Ok(()) }
    fn swap_devices() -> PalResult<Vec<SwapDeviceInfo>> { Ok(Vec::new()) }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct MockPowerSupplyProvider;

impl PowerSupplyProviderTrait for MockPowerSupplyProvider {
    fn battery() -> PalResult<Option<BatteryInfo>> { Ok(with_state(|s| s.battery.clone())) }
    fn mains_online() -> PalResult<Option<bool>> { Ok(with_state(|s| s.mains_online)) }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct MockSensorProvider;

impl SensorProviderTrait for MockSensorProvider {
    fn read_all() -> PalResult<Vec<SensorReading>> { Ok(with_state(|s| s.sensors.clone())) }
}
