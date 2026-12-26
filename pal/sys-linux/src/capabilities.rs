//! Linux runtime/static capability matrix for `olo-pal-sys-api`.

use std::path::Path;
use olo_pal_sys_api::capabilities::{
    SysCapabilities, SysCapabilityProvider as SysCapabilityProviderTrait,
};

#[derive(Debug, Default, Clone, Copy)]
pub struct SysCapabilityProvider;

impl SysCapabilityProviderTrait for SysCapabilityProvider {
    fn capabilities() -> SysCapabilities {
        let has_iio = Path::new("/sys/bus/iio/devices").is_dir();
        let has_cpufreq = Path::new("/sys/devices/system/cpu/cpufreq").is_dir();
        let has_backlight = Path::new("/sys/class/backlight").is_dir()
            || Path::new("/sys/class/leds").is_dir();
        let has_hidraw = Path::new("/sys/class/hidraw").is_dir();
        let has_nvme = Path::new("/sys/class/nvme").is_dir();
        let has_scsi_host = Path::new("/sys/class/scsi_host").is_dir();
        let has_thunderbolt = Path::new("/sys/bus/thunderbolt/devices").is_dir();
        let has_usb = Path::new("/sys/bus/usb/devices").is_dir();
        let has_cgroup_v2 = Path::new("/sys/fs/cgroup/cgroup.controllers").exists();
        let has_selinux = Path::new("/sys/fs/selinux/enforce").exists();
        let has_sched_ext = Path::new("/sys/kernel/sched_ext").is_dir();
        let has_platform_profile = Path::new("/sys/firmware/acpi/platform_profile").exists();
        let has_thinkpad_fan = Path::new("/proc/acpi/ibm/fan").exists();
        let has_asus_curves = std::fs::read_dir("/sys/class/hwmon")
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| {
                std::fs::read_to_string(e.path().join("name"))
                    .is_ok_and(|n| n.trim() == "asus_custom_fan_curve")
            });

        SysCapabilities {
            power_profiles: has_platform_profile,
            backlight_control: has_backlight,
            hid_monitor_brightness: has_hidraw,
            ambient_light_sensor: has_iio,
            accelerometer_tilt: has_iio,
            human_presence_sensor: has_iio,
            fan_curve_control: has_thinkpad_fan || has_asus_curves,
            cpu_power_tuning: has_cpufreq,
            gpu_power_tuning: Path::new("/sys/bus/pci/devices").is_dir(),
            nvme_power_tuning: has_nvme,
            sata_alpm_tuning: has_scsi_host,
            kernel_sched_tuning: true,
            sched_ext: has_sched_ext,
            kernel_modules: Path::new("/sys/module").is_dir(),
            selinux: has_selinux,
            thunderbolt_security: has_thunderbolt,
            usb_power_tuning: has_usb,
            cgroup_v2: has_cgroup_v2,
            zram_swap: Path::new("/proc/swaps").exists(),
            udev_rules: Path::new("/run/udev").is_dir() || Path::new("/etc/udev/rules.d").is_dir(),
            virtual_terminals: Path::new("/dev/tty0").exists(),
            nvme_smart: has_nvme,
            usb_raw_descriptors: Path::new("/dev/bus/usb").is_dir(),
        }
    }
}
