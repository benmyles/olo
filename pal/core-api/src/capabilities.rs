//! Static and runtime feature matrix for `olo-pal-core`.
//!
//! Callers query `CapabilityProvider::capabilities()` to hide or disable
//! platform-specific UI panels, tuning controls, and diagnostics when running
//! on an OS where a capability is not supported. Every optional method also
//! returns `PalError::Unsupported` (or `Ok(None)`) on unsupported platforms.

use serde::{Deserialize, Serialize};

/// Feature matrix describing which optional core OS capabilities are supported
/// by the active PAL backend.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoreCapabilities {
    pub process_smaps_pss: bool,
    pub process_memory_maps: bool,
    pub process_namespaces: bool,
    pub process_capabilities: bool,
    pub process_fdinfo: bool,
    pub process_syscall_inspection: bool,
    pub process_oom_score: bool,
    pub psi_pressure: bool,
    pub cgroup_v2: bool,
    pub user_namespaces: bool,
    pub exec_from_fd: bool,
    pub cpu_freq_scaling: bool,
    pub cpu_thermal_throttle: bool,
    pub cpu_hybrid_topology: bool,
    pub sysctl_tuning: bool,
    pub iio_ambient_light: bool,
    pub iio_accelerometer: bool,
    pub iio_human_presence: bool,
    pub drm_edid: bool,
    pub gpu_drm_fdinfo: bool,
    pub gpu_runtime_pm: bool,
    pub fan_curve_control: bool,
    pub mount_root_info: bool,
}

impl CoreCapabilities {
    /// All capabilities disabled (used by stub backends and as a safe baseline).
    pub const NONE: Self = Self {
        process_smaps_pss: false,
        process_memory_maps: false,
        process_namespaces: false,
        process_capabilities: false,
        process_fdinfo: false,
        process_syscall_inspection: false,
        process_oom_score: false,
        psi_pressure: false,
        cgroup_v2: false,
        user_namespaces: false,
        exec_from_fd: false,
        cpu_freq_scaling: false,
        cpu_thermal_throttle: false,
        cpu_hybrid_topology: false,
        sysctl_tuning: false,
        iio_ambient_light: false,
        iio_accelerometer: false,
        iio_human_presence: false,
        drm_edid: false,
        gpu_drm_fdinfo: false,
        gpu_runtime_pm: false,
        fan_curve_control: false,
        mount_root_info: false,
    };
}

/// Stateless query for the active backend's core capability matrix (ZST).
pub trait CapabilityProvider {
    fn capabilities() -> CoreCapabilities;
}
