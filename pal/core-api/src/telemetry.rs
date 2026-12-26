//! System-wide telemetry: host identity, CPU, memory, load, pressure, disk I/O,
//! network counters, and open sockets.
//!
//! Designed for BSD (`sysctl`, `devstat`, `getifaddrs`) and Linux (`/proc/*`, `/sys/*`).

use std::{net::SocketAddr, time::Duration};

use serde::{Deserialize, Serialize};

use crate::{PalResult, process::Pid};

/// Static host identification metadata.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostIdentity {
    pub hostname: String,
    pub os_name: String,
    pub os_release: String,
    pub boot_id: Option<String>,
    pub machine_vendor: Option<String>,
    pub machine_model: Option<String>,
}

/// Cumulative CPU time counters in nanoseconds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CpuTimes {
    pub user_ns: u64,
    pub nice_ns: u64,
    pub system_ns: u64,
    pub idle_ns: u64,
    pub iowait_ns: u64,
    pub irq_ns: u64,
    pub softirq_ns: u64,
    pub steal_ns: u64,
}

impl CpuTimes {
    pub const fn total_ns(&self) -> u64 {
        self.user_ns
            .saturating_add(self.nice_ns)
            .saturating_add(self.system_ns)
            .saturating_add(self.idle_ns)
            .saturating_add(self.iowait_ns)
            .saturating_add(self.irq_ns)
            .saturating_add(self.softirq_ns)
            .saturating_add(self.steal_ns)
    }

    pub const fn busy_ns(&self) -> u64 {
        self.total_ns().saturating_sub(self.idle_ns.saturating_add(self.iowait_ns))
    }
}

/// Idle-state statistics for one CPU core.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CpuIdleState {
    pub name: String,
    pub time_us: u64,
    pub usage: u64,
}

/// Snapshot for a single logical CPU core.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CpuCoreSnapshot {
    pub index: u32,
    pub online: bool,
    pub times: CpuTimes,
    pub frequency_khz: Option<u64>,
    pub min_frequency_khz: Option<u64>,
    pub max_frequency_khz: Option<u64>,
    pub highest_perf: Option<u64>,
    pub package_id: Option<u32>,
    pub core_siblings: Vec<u32>,
    pub scaling_driver: Option<String>,
    pub governor: Option<String>,
    pub available_governors: Vec<String>,
    pub energy_performance_preference: Option<String>,
    pub thermal_throttle_count: Option<u64>,
    pub idle_states: Vec<CpuIdleState>,
}

/// System-wide CPU snapshot.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CpuSnapshot {
    pub model_name: Option<String>,
    pub total: CpuTimes,
    pub cores: Vec<CpuCoreSnapshot>,
    pub context_switches: Option<u64>,
    pub interrupts: Option<u64>,
}

/// Compressed-memory / zram device metrics.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZramDevice {
    pub name: String,
    pub algorithm: String,
    pub original_bytes: u64,
    pub compressed_bytes: u64,
    pub mem_used_bytes: u64,
    pub disk_size_bytes: u64,
}

/// System-wide memory and swap snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemorySnapshot {
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub free_bytes: u64,
    pub cached_bytes: u64,
    pub buffers_bytes: u64,
    pub active_bytes: u64,
    pub inactive_bytes: u64,
    pub dirty_bytes: u64,
    pub shmem_bytes: u64,
    pub slab_reclaimable_bytes: u64,
    pub slab_unreclaimable_bytes: u64,
    pub swap_total_bytes: u64,
    pub swap_free_bytes: u64,
    pub swap_cached_bytes: u64,
    pub page_faults_major: Option<u64>,
    pub page_faults_minor: Option<u64>,
    pub page_faults_total: Option<u64>,
    pub swap_in_pages: Option<u64>,
    pub swap_out_pages: Option<u64>,
    pub inactive_file_bytes: Option<u64>,
    pub mapped_bytes: Option<u64>,
    pub raw_counters_kb: Vec<(String, u64)>,
    pub zram: Vec<ZramDevice>,
}

/// Kernel VM dirty-page writeback counters and thresholds (in pages).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmWritebackStats {
    pub dirty_pages: u64,
    pub writeback_pages: u64,
    pub dirty_threshold_pages: u64,
    pub dirty_background_threshold_pages: u64,
}

/// Active swap area summary.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwapDeviceInfo {
    pub path: String,
    /// Short device name without OS device-directory prefix (e.g. `"zram0"`).
    pub device_name: String,
    pub is_zram: bool,
    pub kind: String,
    pub size_bytes: u64,
    pub used_bytes: u64,
    pub priority: i32,
}

/// 1, 5, and 15 minute load averages.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct LoadAverage {
    pub one: f64,
    pub five: f64,
    pub fifteen: f64,
    pub running_threads: Option<u32>,
    pub total_threads: Option<u32>,
}

/// Stall percentages over 10s, 60s, and 300s windows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct PressureAverages {
    pub avg10: f64,
    pub avg60: f64,
    pub avg300: f64,
    pub total_us: u64,
}

/// Resource kind for pressure stall information.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PressureResource {
    Cpu,
    Memory,
    Io,
    Irq,
}

/// Pressure stall snapshot for one resource (unavailable on BSD -> `Option`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PressureSnapshot {
    pub resource: PressureResource,
    pub some: PressureAverages,
    pub full: Option<PressureAverages>,
}

/// Cumulative I/O counters for one block device.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskIoCounter {
    pub device: String,
    pub reads_completed: u64,
    pub writes_completed: u64,
    pub read_bytes: u64,
    pub write_bytes: u64,
    pub read_time_ms: u64,
    pub write_time_ms: u64,
    pub io_in_progress: u64,
    pub io_time_ms: u64,
}

/// Cumulative byte/packet counters for one network interface.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetDevCounter {
    pub interface: String,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub rx_packets: u64,
    pub tx_packets: u64,
    pub rx_errors: u64,
    pub tx_errors: u64,
    pub rx_drops: u64,
    pub tx_drops: u64,
}

/// Transport protocol of an open socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SocketProto {
    Tcp4,
    Tcp6,
    Udp4,
    Udp6,
}

/// Snapshot of one open network socket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenSocket {
    pub proto: SocketProto,
    pub local: SocketAddr,
    pub remote: SocketAddr,
    pub state: String,
    pub socket_id: u64,
    pub owner_uid: Option<crate::process::Uid>,
    pub owner_pid: Option<Pid>,
}

/// Snapshot of one open Unix domain socket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenUnixSocket {
    pub socket_id: u64,
    pub path: Option<String>,
    pub is_listening: bool,
}

/// System-wide kernel file descriptor and watch limits.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemLimits {
    pub open_files_allocated: Option<u64>,
    pub open_files_max: Option<u64>,
    pub max_user_watches: Option<u64>,
    pub max_user_instances: Option<u64>,
    pub overflow_uid: Option<u32>,
}

/// Stateless system telemetry queries (ZST).
pub trait SystemTelemetry {
    fn host_identity() -> PalResult<HostIdentity>;
    fn boot_time() -> PalResult<std::time::SystemTime>;
    fn uptime() -> PalResult<Duration>;
    fn load_average() -> PalResult<LoadAverage>;
    fn cpu_snapshot() -> PalResult<CpuSnapshot>;
    fn memory_snapshot() -> PalResult<MemorySnapshot>;
    fn pressure(resource: PressureResource) -> PalResult<Option<PressureSnapshot>>;
    fn disk_io_counters() -> PalResult<Vec<DiskIoCounter>>;
    fn net_dev_counters() -> PalResult<Vec<NetDevCounter>>;
    fn open_sockets() -> PalResult<Vec<OpenSocket>>;
    fn open_unix_sockets() -> PalResult<Vec<OpenUnixSocket>>;
    fn kernel_cmdline() -> PalResult<String>;
    fn system_limits() -> PalResult<SystemLimits>;
    fn vm_writeback_stats() -> PalResult<VmWritebackStats>;
    fn irq_count(name: &str) -> PalResult<Option<u64>>;
    fn package_thermal_throttle() -> PalResult<Option<(u64, u64)>>;
    fn read_sysctl(key: &str) -> PalResult<Option<String>>;
    fn write_sysctl(key: &str, value: &str) -> PalResult<()>;
    fn set_cpu_policy_governor(policy: u32, governor: &str) -> PalResult<()>;
    fn swap_devices() -> PalResult<Vec<SwapDeviceInfo>>;
}

/// Event-driven memory pressure trigger handle (Linux PSI `POLLPRI`; `Unsupported` on BSD).
pub trait PressureWatcher: Sized + Send {
    fn watch_memory(stall: Duration, window: Duration) -> PalResult<Self>;
    /// Block until a trigger fires or `timeout` elapses. Returns `true` if triggered.
    fn wait_trigger(&self, timeout: Option<Duration>) -> PalResult<bool>;
    /// Consume the watcher and yield its underlying OS file handle for external event loops.
    fn into_file(self) -> PalResult<std::fs::File>;
}
