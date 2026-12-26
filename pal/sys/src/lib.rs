//! Platform-independent export layer for Olo's OS desktop services PAL.
//!
//! Selects the active OS backend via `#[cfg(target_os)]` and wraps every
//! backend type in `#[repr(transparent)]` with private inner storage.

#[cfg(all(target_os = "linux", not(olo_pal_stub)))]
use olo_pal_sys_linux as backend;
#[cfg(not(all(target_os = "linux", not(olo_pal_stub))))]
use olo_pal_sys_stub as backend;

pub use olo_pal_core_api::{PalError, PalResult};

pub mod capabilities {
    pub use olo_pal_sys_api::capabilities::{
        SysCapabilities, SysCapabilityProvider as SysCapabilityProviderTrait,
    };
    use crate::backend::capabilities as imp;

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct SysCapabilityProvider(imp::SysCapabilityProvider);

    impl SysCapabilityProviderTrait for SysCapabilityProvider {
        #[inline]
        fn capabilities() -> SysCapabilities {
            imp::SysCapabilityProvider::capabilities()
        }
    }
}

pub mod tuning {
    use olo_pal_core_api::PalResult;
    pub use olo_pal_sys_api::tuning::{
        BlockDeviceInfo, CpuTuningSnapshot, FanHardwareInfo,
        KernelTuningProvider as KernelTuningProviderTrait, NvmeAdminProvider as NvmeAdminProviderTrait,
        NvmeControllerInfo, ProcessPrivilegeControl as ProcessPrivilegeControlTrait, SchedExtInfo,
        ThunderboltDeviceInfo,
    };
    use crate::backend::tuning as imp;

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct KernelTuningProvider(imp::KernelTuningProvider);

    impl KernelTuningProviderTrait for KernelTuningProvider {
        #[inline] fn read_debug_preempt() -> PalResult<Option<String>> { imp::KernelTuningProvider::read_debug_preempt() }
        #[inline] fn read_debug_base_slice_ns() -> PalResult<Option<u64>> { imp::KernelTuningProvider::read_debug_base_slice_ns() }
        #[inline] fn sched_ext_info() -> PalResult<Option<SchedExtInfo>> { imp::KernelTuningProvider::sched_ext_info() }
        #[inline] fn list_block_devices() -> PalResult<Vec<BlockDeviceInfo>> { imp::KernelTuningProvider::list_block_devices() }
        #[inline] fn list_nvme_controllers() -> PalResult<Vec<NvmeControllerInfo>> { imp::KernelTuningProvider::list_nvme_controllers() }
        #[inline] fn sata_link_policy(host: &str) -> PalResult<Option<String>> { imp::KernelTuningProvider::sata_link_policy(host) }
        #[inline] fn set_sata_link_policy(host: &str, policy: &str) -> PalResult<()> { imp::KernelTuningProvider::set_sata_link_policy(host, policy) }
        #[inline] fn list_thunderbolt_devices() -> PalResult<Vec<ThunderboltDeviceInfo>> { imp::KernelTuningProvider::list_thunderbolt_devices() }
        #[inline] fn authorize_thunderbolt_device(id: &str) -> PalResult<()> { imp::KernelTuningProvider::authorize_thunderbolt_device(id) }
        #[inline] fn set_usb_power_control(port: &str, mode: &str) -> PalResult<()> { imp::KernelTuningProvider::set_usb_power_control(port, mode) }
        #[inline] fn set_pci_power_control(slot: &str, mode: &str) -> PalResult<()> { imp::KernelTuningProvider::set_pci_power_control(slot, mode) }
        #[inline] fn trigger_device_uevent(subsystem: &str, device: &str, action: &str) -> PalResult<()> { imp::KernelTuningProvider::trigger_device_uevent(subsystem, device, action) }
        #[inline] fn read_cgroup_v2(rel_path: &str) -> PalResult<Option<String>> { imp::KernelTuningProvider::read_cgroup_v2(rel_path) }
        #[inline] fn write_cgroup_v2(rel_path: &str, value: &str) -> PalResult<()> { imp::KernelTuningProvider::write_cgroup_v2(rel_path, value) }
        #[inline] fn write_module_parameter(module: &str, param: &str, value: &str) -> PalResult<()> { imp::KernelTuningProvider::write_module_parameter(module, param, value) }
        #[inline] fn write_livepatch_enabled(name: &str, enabled: bool) -> PalResult<()> { imp::KernelTuningProvider::write_livepatch_enabled(name, enabled) }
        #[inline] fn cpu_tuning_snapshot() -> PalResult<Option<CpuTuningSnapshot>> { imp::KernelTuningProvider::cpu_tuning_snapshot() }
        #[inline] fn cpu_hybrid_performance_cpus() -> PalResult<Option<Vec<usize>>> { imp::KernelTuningProvider::cpu_hybrid_performance_cpus() }
        #[inline] fn cpu_shared_cache_key(cpu: usize) -> PalResult<Option<String>> { imp::KernelTuningProvider::cpu_shared_cache_key(cpu) }
        #[inline] fn fan_hardware_info() -> PalResult<FanHardwareInfo> { imp::KernelTuningProvider::fan_hardware_info() }
        #[inline] fn swap_off(device_path: &str) -> PalResult<()> { imp::KernelTuningProvider::swap_off(device_path) }
        #[inline] fn open_route_control_fd() -> PalResult<std::os::fd::OwnedFd> { imp::KernelTuningProvider::open_route_control_fd() }
        #[inline] fn dump_sock_diag(request_kind: u16, body: &[u8]) -> PalResult<Vec<(u16, Vec<u8>)>> { imp::KernelTuningProvider::dump_sock_diag(request_kind, body) }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct ProcessPrivilegeControl(imp::ProcessPrivilegeControl);

    impl ProcessPrivilegeControlTrait for ProcessPrivilegeControl {
        #[inline] fn cap_held(cap: u32) -> bool { imp::ProcessPrivilegeControl::cap_held(cap) }
        #[inline] fn keep_caps() -> PalResult<()> { imp::ProcessPrivilegeControl::keep_caps() }
        #[inline] fn set_exact_cap(cap: Option<u32>, inheritable: bool) -> PalResult<()> { imp::ProcessPrivilegeControl::set_exact_cap(cap, inheritable) }
        #[inline] fn ambient_cap_is_set(cap: u32) -> bool { imp::ProcessPrivilegeControl::ambient_cap_is_set(cap) }
        #[inline] fn raise_ambient_cap(cap: u32) -> PalResult<()> { imp::ProcessPrivilegeControl::raise_ambient_cap(cap) }
        #[inline] fn restrict_tcp_connect_port(port: u16) -> PalResult<()> { imp::ProcessPrivilegeControl::restrict_tcp_connect_port(port) }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct NvmeAdminProvider(imp::NvmeAdminProvider);

    impl NvmeAdminProviderTrait for NvmeAdminProvider {
        #[inline] fn identify_controller(controller: &str) -> PalResult<Vec<u8>> { imp::NvmeAdminProvider::identify_controller(controller) }
        #[inline] fn get_power_state(controller: &str) -> PalResult<u8> { imp::NvmeAdminProvider::get_power_state(controller) }
        #[inline] fn set_power_state(controller: &str, state: u8) -> PalResult<()> { imp::NvmeAdminProvider::set_power_state(controller, state) }
        #[inline] fn smart_health_log(controller: &str) -> PalResult<[u8; 512]> { imp::NvmeAdminProvider::smart_health_log(controller) }
    }
}

pub mod power {
    use olo_pal_core_api::PalResult;
    pub use olo_pal_sys_api::power::{
        LidState, PowerAction, PowerControl as PowerControlTrait, PowerProfile,
        PowerProfileControl as PowerProfileControlTrait,
        SessionInhibitor as SessionInhibitorTrait,
        VirtualTerminalControl as VirtualTerminalControlTrait,
    };
    use crate::backend::power as imp;

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct PowerControl(imp::PowerControl);
    impl PowerControlTrait for PowerControl {
        #[inline] fn can_perform(action: PowerAction) -> PalResult<bool> { imp::PowerControl::can_perform(action) }
        #[inline] fn perform(action: PowerAction) -> PalResult<()> { imp::PowerControl::perform(action) }
        #[inline] fn lid_state() -> PalResult<LidState> { imp::PowerControl::lid_state() }
        #[inline] fn set_backlight_percent(device_id: &str, percent: f32) -> PalResult<()> { imp::PowerControl::set_backlight_percent(device_id, percent) }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct PowerProfileControl(imp::PowerProfileControl);
    impl PowerProfileControlTrait for PowerProfileControl {
        #[inline] fn current_profile() -> PalResult<Option<PowerProfile>> { imp::PowerProfileControl::current_profile() }
        #[inline] fn available_profiles() -> PalResult<Vec<PowerProfile>> { imp::PowerProfileControl::available_profiles() }
        #[inline] fn set_profile(profile: PowerProfile) -> PalResult<()> { imp::PowerProfileControl::set_profile(profile) }
    }

    #[repr(transparent)]
    #[derive(Debug)]
    pub struct SessionInhibitor(imp::SessionInhibitor);
    impl SessionInhibitorTrait for SessionInhibitor {
        #[inline]
        fn inhibit(who: &str, why: &str, block_sleep: bool, block_idle: bool) -> PalResult<Self> {
            imp::SessionInhibitor::inhibit(who, why, block_sleep, block_idle).map(Self)
        }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct VirtualTerminalControl(imp::VirtualTerminalControl);
    impl VirtualTerminalControlTrait for VirtualTerminalControl {
        #[inline] fn activate_vt(vt: u32) -> PalResult<()> { imp::VirtualTerminalControl::activate_vt(vt) }
        #[inline] fn attach_session_tty(tty_name: &str) -> PalResult<()> { imp::VirtualTerminalControl::attach_session_tty(tty_name) }
    }
}

pub mod audio {
    use olo_pal_core_api::PalResult;
    pub use olo_pal_sys_api::audio::{
        AudioDevice, AudioDirection, AudioManager as AudioManagerTrait, VolumeState,
    };
    use crate::backend::audio as imp;

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct AudioManager(imp::AudioManager);
    impl AudioManagerTrait for AudioManager {
        #[inline] fn list_devices() -> PalResult<Vec<AudioDevice>> { imp::AudioManager::list_devices() }
        #[inline] fn default_volume(direction: AudioDirection) -> PalResult<VolumeState> { imp::AudioManager::default_volume(direction) }
        #[inline] fn set_default_volume(direction: AudioDirection, volume: VolumeState) -> PalResult<()> { imp::AudioManager::set_default_volume(direction, volume) }
        #[inline] fn set_default_device(direction: AudioDirection, device_id: &str) -> PalResult<()> { imp::AudioManager::set_default_device(direction, device_id) }
    }
}

pub mod network {
    use olo_pal_core_api::PalResult;
    pub use olo_pal_sys_api::network::{
        NetworkManager as NetworkManagerTrait, NetworkOverview, WifiNetwork,
    };
    use crate::backend::network as imp;

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct NetworkManager(imp::NetworkManager);
    impl NetworkManagerTrait for NetworkManager {
        #[inline] fn overview() -> PalResult<NetworkOverview> { imp::NetworkManager::overview() }
        #[inline] fn list_wifi() -> PalResult<Vec<WifiNetwork>> { imp::NetworkManager::list_wifi() }
        #[inline] fn set_wifi_enabled(enabled: bool) -> PalResult<()> { imp::NetworkManager::set_wifi_enabled(enabled) }
        #[inline] fn set_airplane_mode(enabled: bool) -> PalResult<()> { imp::NetworkManager::set_airplane_mode(enabled) }
    }
}

pub mod bluetooth {
    use olo_pal_core_api::PalResult;
    pub use olo_pal_sys_api::bluetooth::{
        BluetoothDevice, BluetoothManager as BluetoothManagerTrait, BluetoothStatus,
    };
    use crate::backend::bluetooth as imp;

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct BluetoothManager(imp::BluetoothManager);
    impl BluetoothManagerTrait for BluetoothManager {
        #[inline] fn status() -> PalResult<BluetoothStatus> { imp::BluetoothManager::status() }
        #[inline] fn set_powered(powered: bool) -> PalResult<()> { imp::BluetoothManager::set_powered(powered) }
        #[inline] fn connect(address: &str) -> PalResult<()> { imp::BluetoothManager::connect(address) }
        #[inline] fn disconnect(address: &str) -> PalResult<()> { imp::BluetoothManager::disconnect(address) }
    }
}

pub mod storage {
    use std::path::PathBuf;
    use olo_pal_core_api::PalResult;
    pub use olo_pal_sys_api::storage::{
        DiskDrive, DiskManager as DiskManagerTrait, VolumeInfo,
    };
    use crate::backend::storage as imp;

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct DiskManager(imp::DiskManager);
    impl DiskManagerTrait for DiskManager {
        #[inline] fn list_drives() -> PalResult<Vec<DiskDrive>> { imp::DiskManager::list_drives() }
        #[inline] fn mount(device: &str) -> PalResult<PathBuf> { imp::DiskManager::mount(device) }
        #[inline] fn unmount(device: &str) -> PalResult<()> { imp::DiskManager::unmount(device) }
        #[inline] fn eject(device: &str) -> PalResult<()> { imp::DiskManager::eject(device) }
    }
}

pub mod auth {
    use olo_pal_core_api::PalResult;
    pub use olo_pal_sys_api::auth::{
        AuthOutcome, PasswordAuth as PasswordAuthTrait,
        SessionKeyBridge as SessionKeyBridgeTrait,
    };
    use crate::backend::auth as imp;

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct PasswordAuth(imp::PasswordAuth);
    impl PasswordAuthTrait for PasswordAuth {
        #[inline] fn current_user() -> PalResult<String> { imp::PasswordAuth::current_user() }
        #[inline] fn verify_password(user: &str, password: &str) -> PalResult<AuthOutcome> { imp::PasswordAuth::verify_password(user, password) }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct SessionKeyBridge(imp::SessionKeyBridge);
    impl SessionKeyBridgeTrait for SessionKeyBridge {
        #[inline] fn store_login_key(key_name: &str, key: &[u8], ttl_secs: u32) -> PalResult<()> { imp::SessionKeyBridge::store_login_key(key_name, key, ttl_secs) }
        #[inline] fn store_login_key_for_user(key_name: &str, key: &[u8], uid: u32, gid: u32, ttl_secs: u32) -> PalResult<()> { imp::SessionKeyBridge::store_login_key_for_user(key_name, key, uid, gid, ttl_secs) }
        #[inline] fn read_login_key(key_name: &str) -> PalResult<Option<Vec<u8>>> { imp::SessionKeyBridge::read_login_key(key_name) }
        #[inline] fn take_login_key(key_name: &str) -> PalResult<Option<Vec<u8>>> { imp::SessionKeyBridge::take_login_key(key_name) }
        #[inline] fn remove_login_key(key_name: &str) -> PalResult<()> { imp::SessionKeyBridge::remove_login_key(key_name) }
        #[inline] fn join_private_session_keyring() -> PalResult<()> { imp::SessionKeyBridge::join_private_session_keyring() }
    }
}

pub mod desktop {
    use std::path::PathBuf;
    use olo_pal_core_api::PalResult;
    pub use olo_pal_sys_api::desktop::{
        PackageProvider as PackageProviderTrait, PackageUpdate,
        ServiceController as ServiceControllerTrait, ServiceStatus,
        TimeLocaleProvider as TimeLocaleProviderTrait, TimeStatus,
        UriOpener as UriOpenerTrait,
    };
    use crate::backend::desktop as imp;

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct TimeLocaleProvider(imp::TimeLocaleProvider);
    impl TimeLocaleProviderTrait for TimeLocaleProvider {
        #[inline] fn status() -> PalResult<TimeStatus> { imp::TimeLocaleProvider::status() }
        #[inline] fn list_timezones() -> PalResult<Vec<String>> { imp::TimeLocaleProvider::list_timezones() }
        #[inline] fn set_timezone(tz: &str) -> PalResult<()> { imp::TimeLocaleProvider::set_timezone(tz) }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct ServiceController(imp::ServiceController);
    impl ServiceControllerTrait for ServiceController {
        #[inline] fn status(unit: &str, user_scope: bool) -> PalResult<ServiceStatus> { imp::ServiceController::status(unit, user_scope) }
        #[inline] fn start(unit: &str, user_scope: bool) -> PalResult<()> { imp::ServiceController::start(unit, user_scope) }
        #[inline] fn stop(unit: &str, user_scope: bool) -> PalResult<()> { imp::ServiceController::stop(unit, user_scope) }
        #[inline] fn restart(unit: &str, user_scope: bool) -> PalResult<()> { imp::ServiceController::restart(unit, user_scope) }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct PackageProvider(imp::PackageProvider);
    impl PackageProviderTrait for PackageProvider {
        #[inline] fn manager_name() -> &'static str { imp::PackageProvider::manager_name() }
        #[inline] fn check_updates() -> PalResult<Vec<PackageUpdate>> { imp::PackageProvider::check_updates() }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct UriOpener(imp::UriOpener);
    impl UriOpenerTrait for UriOpener {
        #[inline] fn open_uri(uri: &str) -> PalResult<()> { imp::UriOpener::open_uri(uri) }
        #[inline] fn open_path(path: &PathBuf) -> PalResult<()> { imp::UriOpener::open_path(path) }
    }
}

pub mod devices {
    use std::path::Path;
    use olo_pal_core_api::PalResult;
    pub use olo_pal_sys_api::devices::{
        AmbientLightReading, BacklightDeviceInfo, BacklightProvider as BacklightProviderTrait,
        CameraDevice, CameraProvider as CameraProviderTrait, CameraUsbId, DiagnosticItem,
        DiagnosticProvider as DiagnosticProviderTrait, DiagnosticSeverity, FidoDevice,
        HidHotplugWatcher as HidHotplugWatcherTrait, HidProvider as HidProviderTrait, HidRawDevice,
        IioSensorProvider as IioSensorProviderTrait,
        KernelModuleDiagnostics as KernelModuleDiagnosticsTrait, PresenceReading,
        PresenceStream as PresenceStreamTrait,
        SecurityKeyProvider as SecurityKeyProviderTrait, SoundControlDev,
        SoundHardwareProvider as SoundHardwareProviderTrait,
    };
    use crate::backend::devices as imp;

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct CameraProvider(imp::CameraProvider);
    impl CameraProviderTrait for CameraProvider {
        #[inline] fn list_cameras() -> PalResult<Vec<CameraDevice>> { imp::CameraProvider::list_cameras() }
        #[inline] fn usb_interface(node: &Path) -> PalResult<Option<CameraUsbId>> { imp::CameraProvider::usb_interface(node) }
        #[inline] fn read_usb_descriptors(usb: &CameraUsbId) -> PalResult<Option<Vec<u8>>> { imp::CameraProvider::read_usb_descriptors(usb) }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct HidProvider(imp::HidProvider);
    impl HidProviderTrait for HidProvider {
        #[inline] fn list_hidraw() -> PalResult<Vec<HidRawDevice>> { imp::HidProvider::list_hidraw() }
        #[inline] fn input_device_bustype(sysname: &str) -> PalResult<Option<u32>> { imp::HidProvider::input_device_bustype(sysname) }
    }

    #[repr(transparent)]
    #[derive(Debug)]
    pub struct HidHotplugWatcher(imp::HidHotplugWatcher);
    impl HidHotplugWatcherTrait for HidHotplugWatcher {
        #[inline] fn open() -> PalResult<Self> { imp::HidHotplugWatcher::open().map(Self) }
        #[inline] fn wait_hidraw_event(&self) -> PalResult<()> { self.0.wait_hidraw_event() }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct SoundHardwareProvider(imp::SoundHardwareProvider);
    impl SoundHardwareProviderTrait for SoundHardwareProvider {
        #[inline] fn control_dev(card_index: u32) -> PalResult<Option<SoundControlDev>> { imp::SoundHardwareProvider::control_dev(card_index) }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct IioSensorProvider(imp::IioSensorProvider);
    impl IioSensorProviderTrait for IioSensorProvider {
        #[inline] fn has_ambient_light() -> bool { imp::IioSensorProvider::has_ambient_light() }
        #[inline] fn read_ambient_light() -> PalResult<Option<AmbientLightReading>> { imp::IioSensorProvider::read_ambient_light() }
        #[inline] fn has_accelerometer() -> bool { imp::IioSensorProvider::has_accelerometer() }
        #[inline] fn read_accelerometer() -> PalResult<Option<[f32; 3]>> { imp::IioSensorProvider::read_accelerometer() }
        #[inline] fn presence_sensor_name() -> PalResult<Option<String>> { imp::IioSensorProvider::presence_sensor_name() }
        #[inline] fn presence_sensor_readable() -> bool { imp::IioSensorProvider::presence_sensor_readable() }
        #[inline] fn read_presence() -> PalResult<Option<PresenceReading>> { imp::IioSensorProvider::read_presence() }
    }

    #[repr(transparent)]
    #[derive(Debug)]
    pub struct PresenceStream(imp::PresenceStream);
    impl PresenceStreamTrait for PresenceStream {
        #[inline] fn open() -> PalResult<Self> { imp::PresenceStream::open().map(Self) }
        #[inline] fn next_reading(&mut self, last: PresenceReading) -> PalResult<Option<PresenceReading>> { self.0.next_reading(last) }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct BacklightProvider(imp::BacklightProvider);
    impl BacklightProviderTrait for BacklightProvider {
        #[inline] fn list_display_backlights() -> PalResult<Vec<BacklightDeviceInfo>> { imp::BacklightProvider::list_display_backlights() }
        #[inline] fn list_keyboard_backlights() -> PalResult<Vec<BacklightDeviceInfo>> { imp::BacklightProvider::list_keyboard_backlights() }
        #[inline] fn read_brightness(subsystem: &str, name: &str) -> PalResult<Option<u32>> { imp::BacklightProvider::read_brightness(subsystem, name) }
        #[inline] fn write_brightness(subsystem: &str, name: &str, value: u32) -> PalResult<()> { imp::BacklightProvider::write_brightness(subsystem, name, value) }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct SecurityKeyProvider(imp::SecurityKeyProvider);
    impl SecurityKeyProviderTrait for SecurityKeyProvider {
        #[inline] fn list_keys() -> PalResult<Vec<FidoDevice>> { imp::SecurityKeyProvider::list_keys() }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct DiagnosticProvider(imp::DiagnosticProvider);
    impl DiagnosticProviderTrait for DiagnosticProvider {
        #[inline] fn platform_checks() -> PalResult<Vec<DiagnosticItem>> { imp::DiagnosticProvider::platform_checks() }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct KernelModuleDiagnostics(imp::KernelModuleDiagnostics);
    impl KernelModuleDiagnosticsTrait for KernelModuleDiagnostics {
        #[inline] fn module_ships(root: &Path, release: &str, subdir: &str, name: &str) -> bool { imp::KernelModuleDiagnostics::module_ships(root, release, subdir, name) }
        #[inline] fn running_build_ids(root: &Path, module: &str) -> Option<(String, String)> { imp::KernelModuleDiagnostics::running_build_ids(root, module) }
        #[inline] fn is_qualified_build(qualified_list: &str, release: &str, builds: &(String, String)) -> bool { imp::KernelModuleDiagnostics::is_qualified_build(qualified_list, release, builds) }
        #[inline] fn is_module_loaded(name: &str) -> bool { imp::KernelModuleDiagnostics::is_module_loaded(name) }
        #[inline] fn module_parameter(module: &str, param: &str) -> Option<String> { imp::KernelModuleDiagnostics::module_parameter(module, param) }
        #[inline] fn livepatch_enabled(name: &str) -> Option<bool> { imp::KernelModuleDiagnostics::livepatch_enabled(name) }
        #[inline] fn selinux_enforcing() -> Option<bool> { imp::KernelModuleDiagnostics::selinux_enforcing() }
        #[inline] fn kernel_lockdown() -> Option<String> { imp::KernelModuleDiagnostics::kernel_lockdown() }
        #[inline] fn sched_ext_state() -> Option<String> { imp::KernelModuleDiagnostics::sched_ext_state() }
        #[inline] fn notes_for_tests(build_id_hex: &str) -> Vec<u8> { imp::KernelModuleDiagnostics::notes_for_tests(build_id_hex) }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        auth::PasswordAuth,
        capabilities::{SysCapabilityProvider, SysCapabilityProviderTrait as _},
        devices::{BacklightProvider, CameraProvider, HidProvider, IioSensorProvider, SoundHardwareProvider},
        power::{PowerControl, VirtualTerminalControl},
        tuning::{KernelTuningProvider, NvmeAdminProvider},
    };

    #[test]
    fn sys_zst_wrappers_are_zero_sized() {
        assert_eq!(std::mem::size_of::<PowerControl>(), 0);
        assert_eq!(std::mem::size_of::<VirtualTerminalControl>(), 0);
        assert_eq!(std::mem::size_of::<PasswordAuth>(), 0);
        assert_eq!(std::mem::size_of::<CameraProvider>(), 0);
        assert_eq!(std::mem::size_of::<HidProvider>(), 0);
        assert_eq!(std::mem::size_of::<SoundHardwareProvider>(), 0);
        assert_eq!(std::mem::size_of::<IioSensorProvider>(), 0);
        assert_eq!(std::mem::size_of::<BacklightProvider>(), 0);
        assert_eq!(std::mem::size_of::<SysCapabilityProvider>(), 0);
        assert_eq!(std::mem::size_of::<KernelTuningProvider>(), 0);
        assert_eq!(std::mem::size_of::<NvmeAdminProvider>(), 0);
    }

    #[cfg(not(all(target_os = "linux", not(olo_pal_stub))))]
    #[test]
    fn stub_capabilities_are_none() {
        use super::capabilities::SysCapabilities;
        assert_eq!(SysCapabilityProvider::capabilities(), SysCapabilities::NONE);
    }

    #[cfg(all(target_os = "linux", not(olo_pal_stub)))]
    #[test]
    fn linux_sys_smoke() {
        use super::auth::PasswordAuthTrait as _;
        assert!(!PasswordAuth::current_user().unwrap().is_empty());
        assert!(SysCapabilityProvider::capabilities().kernel_sched_tuning);
    }
}
