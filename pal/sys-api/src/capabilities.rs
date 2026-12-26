//! Platform capability matrix for OS desktop services and hardware tuning.
//!
//! Callers check `SysCapabilities` before exposing OS-specific tuning UI,
//! hardware controls, or platform diagnostic checks. On platforms without a
//! feature, the flag is `false` and the corresponding PAL method returns
//! `Err(PalError::Unsupported(_))` or empty/none discovery results.

use serde::{Deserialize, Serialize};

/// Feature matrix describing which Tier-2 desktop service and hardware/kernel
/// tuning capabilities are supported by the active platform backend.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SysCapabilities {
    /// ACPI / firmware platform power profiles (quiet, balanced, performance).
    pub power_profiles: bool,
    /// Built-in display and keyboard backlight control.
    pub backlight_control: bool,
    /// USB HID external monitor brightness control (Studio Display, UltraFine).
    pub hid_monitor_brightness: bool,
    /// Ambient light sensor for automatic brightness adjustment.
    pub ambient_light_sensor: bool,
    /// Display accelerometer for automatic tablet-mode rotation.
    pub accelerometer_tilt: bool,
    /// Human presence and attention sensor.
    pub human_presence_sensor: bool,
    /// Firmware fan curve and fan level control (ThinkPad, ASUS).
    pub fan_curve_control: bool,
    /// CPU frequency scaling, turbo/boost, EPP, and HWP tuning.
    pub cpu_power_tuning: bool,
    /// GPU frequency, power profile, and runtime power management tuning.
    pub gpu_power_tuning: bool,
    /// NVMe operational power-state tuning.
    pub nvme_power_tuning: bool,
    /// SATA Aggressive Link Power Management (ALPM) tuning.
    pub sata_alpm_tuning: bool,
    /// Kernel scheduler preemption, base slice, dirty writeback, and block I/O tuning.
    pub kernel_sched_tuning: bool,
    /// Loadable kernel scheduler extensions (`sched_ext` / `scx_lavd`).
    pub sched_ext: bool,
    /// Loadable kernel module and livepatch diagnostics.
    pub kernel_modules: bool,
    /// SELinux enforcement and file-label management.
    pub selinux: bool,
    /// Thunderbolt security authorization management.
    pub thunderbolt_security: bool,
    /// USB / PCI runtime power-control autosuspend tuning.
    pub usb_power_tuning: bool,
    /// cgroup v2 session hierarchy and CPU/IO weight controls.
    pub cgroup_v2: bool,
    /// Swap and zram device inspection and management.
    pub zram_swap: bool,
    /// Device rule / uevent trigger management.
    pub udev_rules: bool,
    /// Virtual terminal (VT) switching and controlling-TTY attachment.
    pub virtual_terminals: bool,
    /// NVMe SMART health log admin passthrough.
    pub nvme_smart: bool,
    /// Raw USB descriptor inspection for camera extension units.
    pub usb_raw_descriptors: bool,
}

impl SysCapabilities {
    /// Capability matrix with all features disabled (used by stub/minimal backends).
    pub const NONE: Self = Self {
        power_profiles: false,
        backlight_control: false,
        hid_monitor_brightness: false,
        ambient_light_sensor: false,
        accelerometer_tilt: false,
        human_presence_sensor: false,
        fan_curve_control: false,
        cpu_power_tuning: false,
        gpu_power_tuning: false,
        nvme_power_tuning: false,
        sata_alpm_tuning: false,
        kernel_sched_tuning: false,
        sched_ext: false,
        kernel_modules: false,
        selinux: false,
        thunderbolt_security: false,
        usb_power_tuning: false,
        cgroup_v2: false,
        zram_swap: false,
        udev_rules: false,
        virtual_terminals: false,
        nvme_smart: false,
        usb_raw_descriptors: false,
    };
}

/// Stateless provider for querying the active platform's Tier-2 capability matrix.
pub trait SysCapabilityProvider {
    fn capabilities() -> SysCapabilities;
}
