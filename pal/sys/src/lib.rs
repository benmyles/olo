//! Platform-independent export layer for Olo's OS desktop services PAL.
//!
//! Selects the active OS backend via `#[cfg(target_os)]` and wraps every
//! backend type in `#[repr(transparent)]` with private inner storage.

#[cfg(all(target_os = "linux", not(olo_pal_stub)))]
use olo_pal_sys_linux as backend;
#[cfg(not(all(target_os = "linux", not(olo_pal_stub))))]
use olo_pal_sys_stub as backend;

pub use olo_pal_core_api::{PalError, PalResult};

pub mod power {
    use olo_pal_core_api::PalResult;
    pub use olo_pal_sys_api::power::{
        LidState, PowerAction, PowerControl as PowerControlTrait, PowerProfile,
        PowerProfileControl as PowerProfileControlTrait,
        SessionInhibitor as SessionInhibitorTrait,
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
        CameraDevice, CameraProvider as CameraProviderTrait, DiagnosticItem,
        DiagnosticProvider as DiagnosticProviderTrait, DiagnosticSeverity, FidoDevice,
        KernelModuleDiagnostics as KernelModuleDiagnosticsTrait,
        SecurityKeyProvider as SecurityKeyProviderTrait,
    };
    use crate::backend::devices as imp;

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct CameraProvider(imp::CameraProvider);
    impl CameraProviderTrait for CameraProvider {
        #[inline] fn list_cameras() -> PalResult<Vec<CameraDevice>> { imp::CameraProvider::list_cameras() }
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
    use super::{auth::PasswordAuth, devices::CameraProvider, power::PowerControl};

    #[test]
    fn sys_zst_wrappers_are_zero_sized() {
        assert_eq!(std::mem::size_of::<PowerControl>(), 0);
        assert_eq!(std::mem::size_of::<PasswordAuth>(), 0);
        assert_eq!(std::mem::size_of::<CameraProvider>(), 0);
    }

    #[cfg(all(target_os = "linux", not(olo_pal_stub)))]
    #[test]
    fn linux_sys_smoke() {
        use super::auth::PasswordAuthTrait as _;
        assert!(!PasswordAuth::current_user().unwrap().is_empty());
    }
}
