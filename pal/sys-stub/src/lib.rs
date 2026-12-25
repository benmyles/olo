//! Fallback `Unsupported` backend for `olo-pal-sys-api`. Zero OS dependencies.

use olo_pal_core_api::{PalError, PalResult};

fn unsupported<T>(feature: &'static str) -> PalResult<T> {
    Err(PalError::Unsupported(feature))
}

pub mod power {
    use olo_pal_core_api::PalResult;
    use olo_pal_sys_api::power::*;
    use crate::unsupported;

    #[derive(Debug, Default, Clone, Copy)]
    pub struct PowerControl;
    impl olo_pal_sys_api::power::PowerControl for PowerControl {
        fn can_perform(_action: PowerAction) -> PalResult<bool> { Ok(false) }
        fn perform(_action: PowerAction) -> PalResult<()> { unsupported("sys::power::perform") }
        fn lid_state() -> PalResult<LidState> { Ok(LidState::Unknown) }
        fn set_backlight_percent(_device_id: &str, _percent: f32) -> PalResult<()> { unsupported("sys::power::set_backlight_percent") }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct PowerProfileControl;
    impl olo_pal_sys_api::power::PowerProfileControl for PowerProfileControl {
        fn current_profile() -> PalResult<Option<PowerProfile>> { Ok(None) }
        fn available_profiles() -> PalResult<Vec<PowerProfile>> { Ok(Vec::new()) }
        fn set_profile(_profile: PowerProfile) -> PalResult<()> { unsupported("sys::power::set_profile") }
    }

    #[derive(Debug)]
    pub struct SessionInhibitor(());
    impl olo_pal_sys_api::power::SessionInhibitor for SessionInhibitor {
        fn inhibit(_who: &str, _why: &str, _block_sleep: bool, _block_idle: bool) -> PalResult<Self> {
            unsupported("sys::power::SessionInhibitor::inhibit")
        }
    }
}

pub mod audio {
    use olo_pal_core_api::PalResult;
    use olo_pal_sys_api::audio::{AudioDevice, AudioDirection, VolumeState};
    use crate::unsupported;

    #[derive(Debug, Default, Clone, Copy)]
    pub struct AudioManager;
    impl olo_pal_sys_api::audio::AudioManager for AudioManager {
        fn list_devices() -> PalResult<Vec<AudioDevice>> { unsupported("sys::audio::list_devices") }
        fn default_volume(_direction: AudioDirection) -> PalResult<VolumeState> { unsupported("sys::audio::default_volume") }
        fn set_default_volume(_direction: AudioDirection, _volume: VolumeState) -> PalResult<()> { unsupported("sys::audio::set_default_volume") }
        fn set_default_device(_direction: AudioDirection, _device_id: &str) -> PalResult<()> { unsupported("sys::audio::set_default_device") }
    }
}

pub mod network {
    use olo_pal_core_api::PalResult;
    use olo_pal_sys_api::network::{NetworkOverview, WifiNetwork};
    use crate::unsupported;

    #[derive(Debug, Default, Clone, Copy)]
    pub struct NetworkManager;
    impl olo_pal_sys_api::network::NetworkManager for NetworkManager {
        fn overview() -> PalResult<NetworkOverview> { unsupported("sys::network::overview") }
        fn list_wifi() -> PalResult<Vec<WifiNetwork>> { unsupported("sys::network::list_wifi") }
        fn set_wifi_enabled(_enabled: bool) -> PalResult<()> { unsupported("sys::network::set_wifi_enabled") }
        fn set_airplane_mode(_enabled: bool) -> PalResult<()> { unsupported("sys::network::set_airplane_mode") }
    }
}

pub mod bluetooth {
    use olo_pal_core_api::PalResult;
    use olo_pal_sys_api::bluetooth::BluetoothStatus;
    use crate::unsupported;

    #[derive(Debug, Default, Clone, Copy)]
    pub struct BluetoothManager;
    impl olo_pal_sys_api::bluetooth::BluetoothManager for BluetoothManager {
        fn status() -> PalResult<BluetoothStatus> { unsupported("sys::bluetooth::status") }
        fn set_powered(_powered: bool) -> PalResult<()> { unsupported("sys::bluetooth::set_powered") }
        fn connect(_address: &str) -> PalResult<()> { unsupported("sys::bluetooth::connect") }
        fn disconnect(_address: &str) -> PalResult<()> { unsupported("sys::bluetooth::disconnect") }
    }
}

pub mod storage {
    use std::path::PathBuf;
    use olo_pal_core_api::PalResult;
    use olo_pal_sys_api::storage::DiskDrive;
    use crate::unsupported;

    #[derive(Debug, Default, Clone, Copy)]
    pub struct DiskManager;
    impl olo_pal_sys_api::storage::DiskManager for DiskManager {
        fn list_drives() -> PalResult<Vec<DiskDrive>> { unsupported("sys::storage::list_drives") }
        fn mount(_device: &str) -> PalResult<PathBuf> { unsupported("sys::storage::mount") }
        fn unmount(_device: &str) -> PalResult<()> { unsupported("sys::storage::unmount") }
        fn eject(_device: &str) -> PalResult<()> { unsupported("sys::storage::eject") }
    }
}

pub mod auth {
    use olo_pal_core_api::PalResult;
    use olo_pal_sys_api::auth::AuthOutcome;
    use crate::unsupported;

    #[derive(Debug, Default, Clone, Copy)]
    pub struct PasswordAuth;
    impl olo_pal_sys_api::auth::PasswordAuth for PasswordAuth {
        fn current_user() -> PalResult<String> { unsupported("sys::auth::current_user") }
        fn verify_password(_user: &str, _password: &str) -> PalResult<AuthOutcome> { Ok(AuthOutcome::Unavailable) }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct SessionKeyBridge;
    impl olo_pal_sys_api::auth::SessionKeyBridge for SessionKeyBridge {
        fn store_login_key(_key_name: &str, _key: &[u8], _ttl_secs: u32) -> PalResult<()> { unsupported("sys::auth::store_login_key") }
        fn store_login_key_for_user(_key_name: &str, _key: &[u8], _uid: u32, _gid: u32, _ttl_secs: u32) -> PalResult<()> { unsupported("sys::auth::store_login_key_for_user") }
        fn read_login_key(_key_name: &str) -> PalResult<Option<Vec<u8>>> { Ok(None) }
        fn take_login_key(_key_name: &str) -> PalResult<Option<Vec<u8>>> { Ok(None) }
        fn remove_login_key(_key_name: &str) -> PalResult<()> { Ok(()) }
        fn join_private_session_keyring() -> PalResult<()> { unsupported("sys::auth::join_private_session_keyring") }
    }
}

pub mod desktop {
    use std::path::PathBuf;
    use olo_pal_core_api::PalResult;
    use olo_pal_sys_api::desktop::{PackageUpdate, ServiceStatus, TimeStatus};
    use crate::unsupported;

    #[derive(Debug, Default, Clone, Copy)]
    pub struct TimeLocaleProvider;
    impl olo_pal_sys_api::desktop::TimeLocaleProvider for TimeLocaleProvider {
        fn status() -> PalResult<TimeStatus> { unsupported("sys::desktop::TimeLocaleProvider::status") }
        fn list_timezones() -> PalResult<Vec<String>> { Ok(Vec::new()) }
        fn set_timezone(_tz: &str) -> PalResult<()> { unsupported("sys::desktop::TimeLocaleProvider::set_timezone") }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct ServiceController;
    impl olo_pal_sys_api::desktop::ServiceController for ServiceController {
        fn status(_unit: &str, _user_scope: bool) -> PalResult<ServiceStatus> { unsupported("sys::desktop::ServiceController::status") }
        fn start(_unit: &str, _user_scope: bool) -> PalResult<()> { unsupported("sys::desktop::ServiceController::start") }
        fn stop(_unit: &str, _user_scope: bool) -> PalResult<()> { unsupported("sys::desktop::ServiceController::stop") }
        fn restart(_unit: &str, _user_scope: bool) -> PalResult<()> { unsupported("sys::desktop::ServiceController::restart") }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct PackageProvider;
    impl olo_pal_sys_api::desktop::PackageProvider for PackageProvider {
        fn manager_name() -> &'static str { "none" }
        fn check_updates() -> PalResult<Vec<PackageUpdate>> { Ok(Vec::new()) }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct UriOpener;
    impl olo_pal_sys_api::desktop::UriOpener for UriOpener {
        fn open_uri(_uri: &str) -> PalResult<()> { unsupported("sys::desktop::UriOpener::open_uri") }
        fn open_path(_path: &PathBuf) -> PalResult<()> { unsupported("sys::desktop::UriOpener::open_path") }
    }
}

pub mod devices {
    use olo_pal_core_api::PalResult;
    use olo_pal_sys_api::devices::{CameraDevice, DiagnosticItem, FidoDevice};

    #[derive(Debug, Default, Clone, Copy)]
    pub struct CameraProvider;
    impl olo_pal_sys_api::devices::CameraProvider for CameraProvider {
        fn list_cameras() -> PalResult<Vec<CameraDevice>> { Ok(Vec::new()) }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct SecurityKeyProvider;
    impl olo_pal_sys_api::devices::SecurityKeyProvider for SecurityKeyProvider {
        fn list_keys() -> PalResult<Vec<FidoDevice>> { Ok(Vec::new()) }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct DiagnosticProvider;
    impl olo_pal_sys_api::devices::DiagnosticProvider for DiagnosticProvider {
        fn platform_checks() -> PalResult<Vec<DiagnosticItem>> { Ok(Vec::new()) }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct KernelModuleDiagnostics;
    impl olo_pal_sys_api::devices::KernelModuleDiagnostics for KernelModuleDiagnostics {
        fn module_ships(_root: &std::path::Path, _release: &str, _subdir: &str, _name: &str) -> bool { false }
        fn running_build_ids(_root: &std::path::Path, _module: &str) -> Option<(String, String)> { None }
        fn is_qualified_build(_qualified_list: &str, _release: &str, _builds: &(String, String)) -> bool { false }
        fn is_module_loaded(_name: &str) -> bool { false }
        fn module_parameter(_module: &str, _param: &str) -> Option<String> { None }
        fn livepatch_enabled(_name: &str) -> Option<bool> { None }
        fn selinux_enforcing() -> Option<bool> { None }
        fn kernel_lockdown() -> Option<String> { None }
        fn sched_ext_state() -> Option<String> { None }
        fn notes_for_tests(_build_id_hex: &str) -> Vec<u8> { Vec::new() }
    }
}
