//! Linux capability matrix implementation for `olo-pal-core`.

use std::path::Path;

use olo_pal_core_api::capabilities::{
    CapabilityProvider as CapabilityProviderTrait, CoreCapabilities,
};

#[derive(Debug, Default, Clone, Copy)]
pub struct CapabilityProvider;

impl CapabilityProviderTrait for CapabilityProvider {
    fn capabilities() -> CoreCapabilities {
        CoreCapabilities {
            process_smaps_pss: true,
            process_memory_maps: true,
            process_namespaces: true,
            process_capabilities: true,
            process_fdinfo: true,
            process_syscall_inspection: true,
            process_oom_score: true,
            psi_pressure: Path::new("/proc/pressure/memory").exists(),
            cgroup_v2: Path::new("/sys/fs/cgroup/cgroup.controllers").exists(),
            user_namespaces: Path::new("/proc/self/uid_map").exists(),
            exec_from_fd: true,
            cpu_freq_scaling: Path::new("/sys/devices/system/cpu/cpufreq").exists(),
            cpu_thermal_throttle: Path::new("/sys/devices/system/cpu/cpu0/thermal_throttle").exists(),
            cpu_hybrid_topology: Path::new("/sys/devices/cpu_core/cpus").exists(),
            sysctl_tuning: Path::new("/proc/sys").exists(),
            iio_ambient_light: Path::new("/sys/bus/iio/devices").exists(),
            iio_accelerometer: Path::new("/sys/bus/iio/devices").exists(),
            iio_human_presence: Path::new("/sys/bus/iio/devices").exists(),
            drm_edid: Path::new("/sys/class/drm").exists(),
            gpu_drm_fdinfo: true,
            gpu_runtime_pm: Path::new("/sys/bus/pci/devices").exists(),
            fan_curve_control: Path::new("/sys/class/hwmon").exists(),
            mount_root_info: true,
        }
    }
}
