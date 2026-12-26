//! Platform-independent traits and structured types for fine-grained kernel,
//! storage, CPU, fan, Thunderbolt, USB, and cgroup tuning.
//!
//! Backends that do not support a feature report `false` in
//! `SysCapabilities` and return `Err(PalError::Unsupported(_))` (for writes
//! or required operations) or `Ok(None)` / `Ok(Vec::new())` (for optional
//! discovery queries).

use serde::{Deserialize, Serialize};
use crate::PalResult;

/// Active `sched_ext` loadable scheduler state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchedExtInfo {
    pub state: String,
    pub ops: Option<String>,
}

/// Structured block device metadata for I/O scheduler, writeback BDI, and SATA ALPM tuning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockDeviceInfo {
    pub name: String,
    pub rotational: bool,
    pub size_bytes: u64,
    pub scheduler: Option<String>,
    pub available_schedulers: Vec<String>,
    pub bdi_strict_limit: Option<u32>,
    pub bdi_max_bytes: Option<u64>,
    pub bdi_max_ratio: Option<u32>,
    /// SATA host adapter name (for example, `"host2"`) when attached over libata.
    pub ata_host: Option<String>,
    pub model: String,
    pub serial: String,
}

/// Structured PCIe NVMe controller metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NvmeControllerInfo {
    pub name: String,
    pub model: String,
    pub serial: String,
    pub size_bytes: u64,
}

/// Structured Thunderbolt device authorization state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThunderboltDeviceInfo {
    pub id: String,
    pub vendor_name: String,
    pub device_name: String,
    pub unique_id: String,
    pub authorized: bool,
}

/// Snapshot of CPU power tuning knobs and available choices.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CpuTuningSnapshot {
    pub policy_count: usize,
    pub governors: Vec<String>,
    pub governor: String,
    pub epp_choices: Vec<String>,
    pub epp: String,
    pub turbo_supported: bool,
    pub turbo_enabled: bool,
    pub platform_profiles: Vec<String>,
    pub platform_profile: String,
    pub top_percent: Option<u8>,
    pub hwp_floor_percent: Option<u8>,
}

/// Structured snapshot of firmware fan-control hardware capabilities.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FanHardwareInfo {
    pub has_thinkpad_fan: bool,
    pub thinkpad_fan_control_enabled: bool,
    pub has_asus_custom_curves: bool,
    pub platform_profile: Option<String>,
}

/// Stateless provider for fine-grained kernel, storage, CPU, fan, USB, PCI,
/// Thunderbolt, and cgroup tuning (ZST).
pub trait KernelTuningProvider {
    fn read_debug_preempt() -> PalResult<Option<String>>;
    fn read_debug_base_slice_ns() -> PalResult<Option<u64>>;
    fn sched_ext_info() -> PalResult<Option<SchedExtInfo>>;
    fn list_block_devices() -> PalResult<Vec<BlockDeviceInfo>>;
    fn list_nvme_controllers() -> PalResult<Vec<NvmeControllerInfo>>;
    fn sata_link_policy(host: &str) -> PalResult<Option<String>>;
    fn set_sata_link_policy(host: &str, policy: &str) -> PalResult<()>;
    fn list_thunderbolt_devices() -> PalResult<Vec<ThunderboltDeviceInfo>>;
    fn authorize_thunderbolt_device(id: &str) -> PalResult<()>;
    fn set_usb_power_control(port: &str, mode: &str) -> PalResult<()>;
    fn set_pci_power_control(slot: &str, mode: &str) -> PalResult<()>;
    fn trigger_device_uevent(subsystem: &str, device: &str, action: &str) -> PalResult<()>;
    fn read_cgroup_v2(rel_path: &str) -> PalResult<Option<String>>;
    fn write_cgroup_v2(rel_path: &str, value: &str) -> PalResult<()>;
    fn write_module_parameter(module: &str, param: &str, value: &str) -> PalResult<()>;
    fn write_livepatch_enabled(name: &str, enabled: bool) -> PalResult<()>;
    fn cpu_tuning_snapshot() -> PalResult<Option<CpuTuningSnapshot>>;
    fn cpu_hybrid_performance_cpus() -> PalResult<Option<Vec<usize>>>;
    fn cpu_shared_cache_key(cpu: usize) -> PalResult<Option<String>>;
    fn fan_hardware_info() -> PalResult<FanHardwareInfo>;
    /// Turn off an active swap device/file (`swapoff(2)` on Linux; `Unsupported` elsewhere).
    fn swap_off(device_path: &str) -> PalResult<()>;
    /// Open a raw kernel route/traffic-control socket (`NETLINK_ROUTE` on Linux; `Unsupported` elsewhere).
    fn open_route_control_fd() -> PalResult<std::os::fd::OwnedFd>;
    /// Execute a kernel socket-diagnostic dump (`NETLINK_SOCK_DIAG` on Linux; `Unsupported` elsewhere).
    fn dump_sock_diag(request_kind: u16, body: &[u8]) -> PalResult<Vec<(u16, Vec<u8>)>>;
}

/// Process privilege capabilities and network confinement primitives (ZST).
/// Linux: `capget`/`capset`, `PR_SET_KEEPCAPS`, `PR_CAP_AMBIENT`, Landlock TCP rules;
/// non-Linux: `false` / `Unsupported`.
pub trait ProcessPrivilegeControl {
    fn cap_held(cap: u32) -> bool;
    fn keep_caps() -> PalResult<()>;
    fn set_exact_cap(cap: Option<u32>, inheritable: bool) -> PalResult<()>;
    fn ambient_cap_is_set(cap: u32) -> bool;
    fn raise_ambient_cap(cap: u32) -> PalResult<()>;
    fn restrict_tcp_connect_port(port: u16) -> PalResult<()>;
}

/// Stateless NVMe admin command passthrough provider (ZST).
/// Linux: `NVME_IOCTL_ADMIN_CMD` on `/dev/<controller>`; BSD: `NVME_PASSTHROUGH_CMD`.
pub trait NvmeAdminProvider {
    /// Return raw 4096-byte NVMe Identify Controller data.
    fn identify_controller(controller: &str) -> PalResult<Vec<u8>>;
    /// Read the active NVMe operational power state index (0..=31).
    fn get_power_state(controller: &str) -> PalResult<u8>;
    /// Set the active NVMe operational power state index (non-persistent).
    fn set_power_state(controller: &str, state: u8) -> PalResult<()>;
    /// Read the raw 512-byte NVMe SMART / Health Information Log (Log ID 0x02).
    fn smart_health_log(controller: &str) -> PalResult<[u8; 512]>;
}
