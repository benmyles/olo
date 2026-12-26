//! Platform-independent traits and structured types for OS desktop services
//! and hardware devices: power/session, audio, network manager, bluetooth,
//! storage, authentication, secrets, desktop integration, cameras, security
//! keys, printers, and diagnostics.
//!
//! Zero OS, D-Bus, PulseAudio, V4L2, PAM, or kernel-module dependencies.

pub use olo_pal_core_api::{PalError, PalResult};

pub mod capabilities;
pub mod tuning;

pub mod power {
    use serde::{Deserialize, Serialize};
    use crate::PalResult;

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub enum PowerAction {
        Suspend,
        Hibernate,
        Reboot,
        PowerOff,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub enum PowerProfile {
        PowerSaver,
        Balanced,
        Performance,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub enum LidState {
        Open,
        Closed,
        Unknown,
    }

    pub trait PowerControl {
        fn can_perform(action: PowerAction) -> PalResult<bool>;
        fn perform(action: PowerAction) -> PalResult<()>;
        fn lid_state() -> PalResult<LidState>;
        fn set_backlight_percent(device_id: &str, percent: f32) -> PalResult<()>;
    }

    pub trait PowerProfileControl {
        fn current_profile() -> PalResult<Option<PowerProfile>>;
        fn available_profiles() -> PalResult<Vec<PowerProfile>>;
        fn set_profile(profile: PowerProfile) -> PalResult<()>;
    }

    pub trait SessionInhibitor: Sized + Send {
        fn inhibit(who: &str, why: &str, block_sleep: bool, block_idle: bool) -> PalResult<Self>;
    }

    /// Virtual terminal switching and session controlling-TTY attachment (ZST).
    pub trait VirtualTerminalControl {
        /// Activate virtual terminal `vt` (1-indexed) and wait for it to become active.
        fn activate_vt(vt: u32) -> PalResult<()>;
        /// Detach into a new session, open the named terminal (e.g. `"tty2"`), acquire it
        /// as the controlling terminal, and redirect stdin/stdout/stderr to it.
        fn attach_session_tty(tty_name: &str) -> PalResult<()>;
    }
}

pub mod audio {
    use serde::{Deserialize, Serialize};
    use crate::PalResult;

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub enum AudioDirection {
        Output,
        Input,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct VolumeState {
        pub level: f32,
        pub muted: bool,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct AudioDevice {
        pub id: String,
        pub description: String,
        pub direction: AudioDirection,
        pub is_default: bool,
        pub volume: VolumeState,
    }

    pub trait AudioManager {
        fn list_devices() -> PalResult<Vec<AudioDevice>>;
        fn default_volume(direction: AudioDirection) -> PalResult<VolumeState>;
        fn set_default_volume(direction: AudioDirection, volume: VolumeState) -> PalResult<()>;
        fn set_default_device(direction: AudioDirection, device_id: &str) -> PalResult<()>;
    }
}

pub mod network {
    use serde::{Deserialize, Serialize};
    use crate::PalResult;

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct WifiNetwork {
        pub ssid: String,
        pub strength_percent: u8,
        pub secured: bool,
        pub active: bool,
    }

    #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
    pub struct NetworkOverview {
        pub online: bool,
        pub wifi_enabled: bool,
        pub active_ssid: Option<String>,
        pub active_interface: Option<String>,
    }

    pub trait NetworkManager {
        fn overview() -> PalResult<NetworkOverview>;
        fn list_wifi() -> PalResult<Vec<WifiNetwork>>;
        fn set_wifi_enabled(enabled: bool) -> PalResult<()>;
        fn set_airplane_mode(enabled: bool) -> PalResult<()>;
    }
}

pub mod bluetooth {
    use serde::{Deserialize, Serialize};
    use crate::PalResult;

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct BluetoothDevice {
        pub address: String,
        pub name: String,
        pub paired: bool,
        pub connected: bool,
        pub battery_percent: Option<u8>,
    }

    #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
    pub struct BluetoothStatus {
        pub available: bool,
        pub powered: bool,
        pub devices: Vec<BluetoothDevice>,
    }

    pub trait BluetoothManager {
        fn status() -> PalResult<BluetoothStatus>;
        fn set_powered(powered: bool) -> PalResult<()>;
        fn connect(address: &str) -> PalResult<()>;
        fn disconnect(address: &str) -> PalResult<()>;
    }
}

pub mod storage {
    use std::path::PathBuf;
    use serde::{Deserialize, Serialize};
    use crate::PalResult;

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct VolumeInfo {
        pub device: String,
        pub label: String,
        pub fs_type: String,
        pub size_bytes: u64,
        pub mount_point: Option<PathBuf>,
        pub removable: bool,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct DiskDrive {
        pub id: String,
        pub model: String,
        pub size_bytes: u64,
        pub removable: bool,
        pub volumes: Vec<VolumeInfo>,
    }

    pub trait DiskManager {
        fn list_drives() -> PalResult<Vec<DiskDrive>>;
        fn mount(device: &str) -> PalResult<PathBuf>;
        fn unmount(device: &str) -> PalResult<()>;
        fn eject(device: &str) -> PalResult<()>;
    }
}

pub mod auth {
    use serde::{Deserialize, Serialize};
    use crate::PalResult;

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub enum AuthOutcome {
        Authenticated,
        Denied,
        Unavailable,
    }

    pub trait PasswordAuth {
        fn current_user() -> PalResult<String>;
        fn verify_password(user: &str, password: &str) -> PalResult<AuthOutcome>;
    }

    pub trait SessionKeyBridge {
        fn store_login_key(key_name: &str, key: &[u8], ttl_secs: u32) -> PalResult<()>;
        fn store_login_key_for_user(key_name: &str, key: &[u8], uid: u32, gid: u32, ttl_secs: u32) -> PalResult<()>;
        fn read_login_key(key_name: &str) -> PalResult<Option<Vec<u8>>>;
        fn take_login_key(key_name: &str) -> PalResult<Option<Vec<u8>>>;
        fn remove_login_key(key_name: &str) -> PalResult<()>;
        fn join_private_session_keyring() -> PalResult<()>;
    }
}

pub mod desktop {
    use std::path::PathBuf;
    use serde::{Deserialize, Serialize};
    use crate::PalResult;

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct TimeStatus {
        pub timezone: String,
        pub ntp_enabled: bool,
        pub ntp_synchronized: bool,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ServiceStatus {
        pub name: String,
        pub active: bool,
        pub enabled: bool,
        pub description: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct PackageUpdate {
        pub name: String,
        pub current_version: String,
        pub available_version: String,
        pub download_bytes: Option<u64>,
    }

    pub trait TimeLocaleProvider {
        fn status() -> PalResult<TimeStatus>;
        fn list_timezones() -> PalResult<Vec<String>>;
        fn set_timezone(tz: &str) -> PalResult<()>;
    }

    pub trait ServiceController {
        fn status(unit: &str, user_scope: bool) -> PalResult<ServiceStatus>;
        fn start(unit: &str, user_scope: bool) -> PalResult<()>;
        fn stop(unit: &str, user_scope: bool) -> PalResult<()>;
        fn restart(unit: &str, user_scope: bool) -> PalResult<()>;
    }

    pub trait PackageProvider {
        fn manager_name() -> &'static str;
        fn check_updates() -> PalResult<Vec<PackageUpdate>>;
    }

    pub trait UriOpener {
        fn open_uri(uri: &str) -> PalResult<()>;
        fn open_path(path: &PathBuf) -> PalResult<()>;
    }
}

pub mod devices {
    use std::path::PathBuf;
    use serde::{Deserialize, Serialize};
    use crate::PalResult;

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct CameraDevice {
        pub id: String,
        pub name: String,
        pub node: PathBuf,
        pub is_infrared: bool,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct FidoDevice {
        pub id: String,
        pub device_path: PathBuf,
        pub product: String,
        pub vendor_id: u16,
        pub product_id: u16,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub enum DiagnosticSeverity {
        Ok,
        Info,
        Warning,
        Error,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct DiagnosticItem {
        pub id: String,
        pub title: String,
        pub summary: String,
        pub severity: DiagnosticSeverity,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct CameraUsbId {
        pub vendor_id: u16,
        pub product_id: u16,
        pub interface_number: u8,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct HidRawDevice {
        pub node_name: String,
        pub device_path: PathBuf,
        pub name: String,
        pub vendor_id: u16,
        pub product_id: u16,
        pub report_descriptor: Vec<u8>,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub struct SoundControlDev {
        pub major: u32,
        pub minor: u32,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
    pub struct AmbientLightReading {
        pub raw: f32,
        pub offset: f32,
        pub scale: f32,
        /// True when the sensor reports whole lux regardless of its scale attribute.
        pub whole_lux_quirk: bool,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
    pub struct PresenceReading {
        pub present: bool,
        pub attentive: Option<bool>,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct BacklightDeviceInfo {
        pub name: String,
        pub subsystem: String,
        pub max_brightness: u32,
        pub brightness: Option<u32>,
        pub connector: Option<String>,
        pub mapped: bool,
        pub marked_internal: bool,
        pub rank: u8,
    }

    pub trait CameraProvider {
        fn list_cameras() -> PalResult<Vec<CameraDevice>>;
        fn usb_interface(node: &std::path::Path) -> PalResult<Option<CameraUsbId>>;
        fn read_usb_descriptors(usb: &CameraUsbId) -> PalResult<Option<Vec<u8>>>;
    }

    pub trait HidProvider {
        fn list_hidraw() -> PalResult<Vec<HidRawDevice>>;
        fn input_device_bustype(sysname: &str) -> PalResult<Option<u32>>;
    }

    /// Event-driven watcher for HID/FIDO device hotplug changes (`NETLINK_KOBJECT_UEVENT` on Linux).
    pub trait HidHotplugWatcher: Sized + Send {
        fn open() -> PalResult<Self>;
        /// Block until a `hidraw` add/remove/change event arrives.
        fn wait_hidraw_event(&self) -> PalResult<()>;
    }

    pub trait SoundHardwareProvider {
        fn control_dev(card_index: u32) -> PalResult<Option<SoundControlDev>>;
    }

    pub trait IioSensorProvider {
        fn has_ambient_light() -> bool;
        fn read_ambient_light() -> PalResult<Option<AmbientLightReading>>;
        fn has_accelerometer() -> bool;
        fn read_accelerometer() -> PalResult<Option<[f32; 3]>>;
        fn presence_sensor_name() -> PalResult<Option<String>>;
        fn presence_sensor_readable() -> bool;
        fn read_presence() -> PalResult<Option<PresenceReading>>;
    }

    /// Blocking event stream for human presence and attention changes.
    pub trait PresenceStream: Sized + Send {
        fn open() -> PalResult<Self>;
        /// Block until the next buffered presence update arrives. Returns `Ok(None)` on EOF.
        fn next_reading(&mut self, last: PresenceReading) -> PalResult<Option<PresenceReading>>;
    }

    pub trait BacklightProvider {
        fn list_display_backlights() -> PalResult<Vec<BacklightDeviceInfo>>;
        fn list_keyboard_backlights() -> PalResult<Vec<BacklightDeviceInfo>>;
        fn read_brightness(subsystem: &str, name: &str) -> PalResult<Option<u32>>;
        fn write_brightness(subsystem: &str, name: &str, value: u32) -> PalResult<()>;
    }

    pub trait SecurityKeyProvider {
        fn list_keys() -> PalResult<Vec<FidoDevice>>;
    }

    pub trait DiagnosticProvider {
        fn platform_checks() -> PalResult<Vec<DiagnosticItem>>;
    }

    /// Stateless kernel-module and security-posture inspection (ZST).
    /// Replaces direct `olo-kmod` / `/sys/module` / `/sys/kernel` reads in platform-independent crates.
    pub trait KernelModuleDiagnostics {
        fn module_ships(root: &std::path::Path, release: &str, subdir: &str, name: &str) -> bool;
        fn running_build_ids(root: &std::path::Path, module: &str) -> Option<(String, String)>;
        fn is_qualified_build(qualified_list: &str, release: &str, builds: &(String, String)) -> bool;
        fn is_module_loaded(name: &str) -> bool;
        fn module_parameter(module: &str, param: &str) -> Option<String>;
        fn livepatch_enabled(name: &str) -> Option<bool>;
        fn selinux_enforcing() -> Option<bool>;
        fn kernel_lockdown() -> Option<String>;
        fn sched_ext_state() -> Option<String>;
        fn notes_for_tests(build_id_hex: &str) -> Vec<u8>;
    }
}
