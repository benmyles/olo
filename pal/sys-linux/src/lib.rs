//! Linux implementation of `olo-pal-sys-api`.
//!
//! Encapsulates Linux device nodes (`/dev/rfkill`, `/sys/class/video4linux`,
//! `/sys/class/hidraw`, `SYS_keyctl`, `/etc/timezone`, `/etc/localtime`,
//! Linux kernel module/livepatch status diagnostics) behind structured PAL traits.

#![cfg(target_os = "linux")]

use olo_pal_core_api::PalError;

pub mod capabilities;
pub mod tuning;

fn unsupported<T>(feature: &'static str) -> olo_pal_core_api::PalResult<T> {
    Err(PalError::Unsupported(feature))
}

pub mod power {
    use std::{ffi::CString, fs};
    use olo_pal_core_api::{PalError, PalResult};
    use olo_pal_sys_api::power::{
        LidState, PowerAction, PowerControl as PowerControlTrait, PowerProfile,
        PowerProfileControl as PowerProfileControlTrait,
        SessionInhibitor as SessionInhibitorTrait,
        VirtualTerminalControl as VirtualTerminalControlTrait,
    };
    use crate::unsupported;

    #[derive(Debug, Default, Clone, Copy)]
    pub struct PowerControl;

    impl PowerControlTrait for PowerControl {
        fn can_perform(_action: PowerAction) -> PalResult<bool> { Ok(true) }
        fn perform(_action: PowerAction) -> PalResult<()> { unsupported("sys::power::perform (wire logind)") }
        fn lid_state() -> PalResult<LidState> {
            let Ok(rd) = fs::read_dir("/proc/acpi/button/lid") else { return Ok(LidState::Unknown) };
            for entry in rd.flatten() {
                if let Ok(text) = fs::read_to_string(entry.path().join("state")) {
                    if text.contains("closed") { return Ok(LidState::Closed); }
                    if text.contains("open") { return Ok(LidState::Open); }
                }
            }
            Ok(LidState::Unknown)
        }
        fn set_backlight_percent(_device_id: &str, _percent: f32) -> PalResult<()> {
            unsupported("sys::power::set_backlight_percent (wire logind)")
        }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct PowerProfileControl;

    impl PowerProfileControlTrait for PowerProfileControl {
        fn current_profile() -> PalResult<Option<PowerProfile>> {
            let Ok(text) = fs::read_to_string("/sys/firmware/acpi/platform_profile") else {
                return Ok(None);
            };
            Ok(match text.trim() {
                "low-power" | "quiet" => Some(PowerProfile::PowerSaver),
                "balanced" => Some(PowerProfile::Balanced),
                "performance" => Some(PowerProfile::Performance),
                _ => None,
            })
        }
        fn available_profiles() -> PalResult<Vec<PowerProfile>> {
            let Ok(text) = fs::read_to_string("/sys/firmware/acpi/platform_profile_choices") else {
                return Ok(Vec::new());
            };
            let mut out = Vec::new();
            for tok in text.split_whitespace() {
                let p = match tok {
                    "low-power" | "quiet" => Some(PowerProfile::PowerSaver),
                    "balanced" => Some(PowerProfile::Balanced),
                    "performance" => Some(PowerProfile::Performance),
                    _ => None,
                };
                if let Some(p) = p && !out.contains(&p) {
                    out.push(p);
                }
            }
            Ok(out)
        }
        fn set_profile(_profile: PowerProfile) -> PalResult<()> {
            unsupported("sys::power::set_profile")
        }
    }

    #[derive(Debug)]
    pub struct SessionInhibitor(());

    impl SessionInhibitorTrait for SessionInhibitor {
        fn inhibit(_who: &str, _why: &str, _block_sleep: bool, _block_idle: bool) -> PalResult<Self> {
            unsupported("sys::power::SessionInhibitor::inhibit")
        }
    }

    const VT_ACTIVATE: libc::c_ulong = 0x5606;
    const VT_WAITACTIVE: libc::c_ulong = 0x5607;

    #[derive(Debug, Default, Clone, Copy)]
    pub struct VirtualTerminalControl;

    impl VirtualTerminalControlTrait for VirtualTerminalControl {
        fn activate_vt(vt: u32) -> PalResult<()> {
            // SAFETY: open /dev/tty0 and invoke Linux VT_ACTIVATE / VT_WAITACTIVE ioctls.
            unsafe {
                let fd = libc::open(c"/dev/tty0".as_ptr(), libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC);
                if fd < 0 {
                    return Err(PalError::from_io(std::io::Error::last_os_error()));
                }
                let r1 = libc::ioctl(fd, VT_ACTIVATE as _, vt as libc::c_ulong);
                let r2 = if r1 == 0 {
                    libc::ioctl(fd, VT_WAITACTIVE as _, vt as libc::c_ulong)
                } else {
                    0
                };
                let err = if r1 < 0 || r2 < 0 {
                    Some(std::io::Error::last_os_error())
                } else {
                    None
                };
                libc::close(fd);
                match err {
                    Some(e) => Err(PalError::from_io(e)),
                    None => Ok(()),
                }
            }
        }

        fn attach_session_tty(tty_name: &str) -> PalResult<()> {
            if tty_name.is_empty() || tty_name.contains('/') || tty_name.contains('\0') || tty_name == "." || tty_name == ".." {
                return Err(PalError::InvalidInput(format!("invalid tty name: {tty_name}")));
            }
            let path = CString::new(format!("/dev/{tty_name}"))
                .map_err(|_| PalError::InvalidInput("NUL in tty name".into()))?;
            // SAFETY: setsid + open controlling tty + TIOCSCTTY + dup2 onto stdio.
            unsafe {
                libc::setsid();
                let fd = libc::open(path.as_ptr(), libc::O_RDWR | libc::O_NOCTTY);
                if fd < 0 {
                    return Err(PalError::from_io(std::io::Error::last_os_error()));
                }
                libc::ioctl(fd, libc::TIOCSCTTY as _, 1);
                for to in 0..3 {
                    libc::dup2(fd, to);
                }
                if fd > 2 {
                    libc::close(fd);
                }
            }
            Ok(())
        }
    }
}

pub mod audio {
    use olo_pal_core_api::PalResult;
    use olo_pal_sys_api::audio::{AudioDevice, AudioDirection, AudioManager as AudioManagerTrait, VolumeState};
    use crate::unsupported;

    #[derive(Debug, Default, Clone, Copy)]
    pub struct AudioManager;

    impl AudioManagerTrait for AudioManager {
        fn list_devices() -> PalResult<Vec<AudioDevice>> { unsupported("sys::audio::list_devices") }
        fn default_volume(_direction: AudioDirection) -> PalResult<VolumeState> { unsupported("sys::audio::default_volume") }
        fn set_default_volume(_direction: AudioDirection, _volume: VolumeState) -> PalResult<()> { unsupported("sys::audio::set_default_volume") }
        fn set_default_device(_direction: AudioDirection, _device_id: &str) -> PalResult<()> { unsupported("sys::audio::set_default_device") }
    }
}

pub mod network {
    use std::io::Write as _;
    use olo_pal_core_api::{PalError, PalResult};
    use olo_pal_sys_api::network::{NetworkManager as NetworkManagerTrait, NetworkOverview, WifiNetwork};
    use crate::unsupported;

    #[derive(Debug, Default, Clone, Copy)]
    pub struct NetworkManager;

    impl NetworkManagerTrait for NetworkManager {
        fn overview() -> PalResult<NetworkOverview> { unsupported("sys::network::overview") }
        fn list_wifi() -> PalResult<Vec<WifiNetwork>> { unsupported("sys::network::list_wifi") }
        fn set_wifi_enabled(_enabled: bool) -> PalResult<()> { unsupported("sys::network::set_wifi_enabled") }
        fn set_airplane_mode(enabled: bool) -> PalResult<()> {
            let mut event = [0u8; 8];
            event[4] = 0; // RFKILL_TYPE_ALL
            event[5] = 3; // RFKILL_OP_CHANGE_ALL
            event[6] = u8::from(enabled);
            std::fs::OpenOptions::new()
                .write(true)
                .open("/dev/rfkill")
                .map_err(PalError::from_io)?
                .write_all(&event)
                .map_err(PalError::from_io)
        }
    }
}

pub mod bluetooth {
    use olo_pal_core_api::PalResult;
    use olo_pal_sys_api::bluetooth::{BluetoothManager as BluetoothManagerTrait, BluetoothStatus};
    use crate::unsupported;

    #[derive(Debug, Default, Clone, Copy)]
    pub struct BluetoothManager;

    impl BluetoothManagerTrait for BluetoothManager {
        fn status() -> PalResult<BluetoothStatus> { unsupported("sys::bluetooth::status") }
        fn set_powered(_powered: bool) -> PalResult<()> { unsupported("sys::bluetooth::set_powered") }
        fn connect(_address: &str) -> PalResult<()> { unsupported("sys::bluetooth::connect") }
        fn disconnect(_address: &str) -> PalResult<()> { unsupported("sys::bluetooth::disconnect") }
    }
}

pub mod storage {
    use std::path::PathBuf;
    use olo_pal_core_api::PalResult;
    use olo_pal_sys_api::storage::{DiskDrive, DiskManager as DiskManagerTrait};
    use crate::unsupported;

    #[derive(Debug, Default, Clone, Copy)]
    pub struct DiskManager;

    impl DiskManagerTrait for DiskManager {
        fn list_drives() -> PalResult<Vec<DiskDrive>> { unsupported("sys::storage::list_drives") }
        fn mount(_device: &str) -> PalResult<PathBuf> { unsupported("sys::storage::mount") }
        fn unmount(_device: &str) -> PalResult<()> { unsupported("sys::storage::unmount") }
        fn eject(_device: &str) -> PalResult<()> { unsupported("sys::storage::eject") }
    }
}

pub mod auth {
    use std::ffi::{CStr, CString};
    use olo_pal_core_api::{PalError, PalResult};
    use olo_pal_sys_api::auth::{
        AuthOutcome, PasswordAuth as PasswordAuthTrait,
        SessionKeyBridge as SessionKeyBridgeTrait,
    };
    use crate::unsupported;

    #[derive(Debug, Default, Clone, Copy)]
    pub struct PasswordAuth;

    impl PasswordAuthTrait for PasswordAuth {
        fn current_user() -> PalResult<String> {
            // SAFETY: geteuid and getpwuid_r with valid buffer.
            let uid = unsafe { libc::geteuid() };
            let mut pwd = std::mem::MaybeUninit::<libc::passwd>::uninit();
            let mut buf = vec![0u8; 4096];
            let mut res = std::ptr::null_mut();
            let rc = unsafe { libc::getpwuid_r(uid, pwd.as_mut_ptr(), buf.as_mut_ptr().cast(), buf.len(), &mut res) };
            if rc != 0 || res.is_null() {
                return Err(PalError::NotFound);
            }
            let name = unsafe { CStr::from_ptr((*res).pw_name) };
            Ok(name.to_string_lossy().into_owned())
        }

        fn verify_password(_user: &str, _password: &str) -> PalResult<AuthOutcome> {
            unsupported("sys::auth::verify_password")
        }
    }

    const KEY_SPEC_SESSION_KEYRING: libc::c_long = -3;
    const KEYCTL_CHOWN: libc::c_long = 4;
    const KEYCTL_SETPERM: libc::c_long = 5;
    const KEYCTL_SEARCH: libc::c_long = 10;
    const KEYCTL_READ: libc::c_long = 11;
    const KEYCTL_UNLINK: libc::c_long = 9;
    const KEYCTL_SET_TIMEOUT: libc::c_long = 15;
    const USER_KEY_PERM: u32 = 0x3f00_0000 | 0x0001_0000 | 0x0002_0000 | 0x0008_0000 | 0x0020_0000;

    #[derive(Debug, Default, Clone, Copy)]
    pub struct SessionKeyBridge;

    impl SessionKeyBridgeTrait for SessionKeyBridge {
        fn store_login_key(key_name: &str, key: &[u8], ttl_secs: u32) -> PalResult<()> {
            let desc = CString::new(key_name).map_err(|_| PalError::InvalidInput("NUL in key name".into()))?;
            // SAFETY: add_key syscall into the caller's Linux session keyring.
            let serial = unsafe {
                libc::syscall(
                    libc::SYS_add_key,
                    c"user".as_ptr(),
                    desc.as_ptr(),
                    key.as_ptr(),
                    key.len(),
                    KEY_SPEC_SESSION_KEYRING,
                )
            };
            if serial < 0 {
                return Err(PalError::from_io(std::io::Error::last_os_error()));
            }
            if ttl_secs > 0 {
                // SAFETY: set expiry on the key we just created.
                let _ = unsafe { libc::syscall(libc::SYS_keyctl, KEYCTL_SET_TIMEOUT, serial, ttl_secs as libc::c_ulong) };
            }
            Ok(())
        }

        fn store_login_key_for_user(key_name: &str, key: &[u8], uid: u32, gid: u32, ttl_secs: u32) -> PalResult<()> {
            let desc = CString::new(key_name).map_err(|_| PalError::InvalidInput("NUL in key name".into()))?;
            // SAFETY: add_key + keyctl chown/setperm/set_timeout on the freshly created key.
            let serial = unsafe {
                libc::syscall(
                    libc::SYS_add_key,
                    c"user".as_ptr(),
                    desc.as_ptr(),
                    key.as_ptr(),
                    key.len(),
                    KEY_SPEC_SESSION_KEYRING,
                )
            };
            if serial <= 0 {
                return Err(PalError::from_io(std::io::Error::last_os_error()));
            }
            unsafe {
                libc::syscall(libc::SYS_keyctl, KEYCTL_CHOWN, serial, uid as libc::c_long, gid as libc::c_long);
                libc::syscall(libc::SYS_keyctl, KEYCTL_SETPERM, serial, USER_KEY_PERM as libc::c_long);
                if ttl_secs > 0 {
                    libc::syscall(libc::SYS_keyctl, KEYCTL_SET_TIMEOUT, serial, ttl_secs as libc::c_long);
                }
            }
            Ok(())
        }

        fn read_login_key(key_name: &str) -> PalResult<Option<Vec<u8>>> {
            let desc = CString::new(key_name).map_err(|_| PalError::InvalidInput("NUL in key name".into()))?;
            let serial = unsafe {
                libc::syscall(libc::SYS_keyctl, KEYCTL_SEARCH, KEY_SPEC_SESSION_KEYRING, c"user".as_ptr(), desc.as_ptr(), 0 as libc::c_long)
            };
            if serial < 0 {
                let err = std::io::Error::last_os_error();
                if matches!(err.raw_os_error(), Some(libc::ENOKEY | libc::ENOENT | libc::EKEYEXPIRED | libc::EKEYREVOKED)) {
                    return Ok(None);
                }
                return Err(PalError::from_io(err));
            }
            let len = unsafe { libc::syscall(libc::SYS_keyctl, KEYCTL_READ, serial, std::ptr::null_mut::<u8>(), 0usize) };
            if len < 0 {
                return Err(PalError::from_io(std::io::Error::last_os_error()));
            }
            let mut buf = vec![0u8; len as usize];
            let got = unsafe { libc::syscall(libc::SYS_keyctl, KEYCTL_READ, serial, buf.as_mut_ptr(), buf.len()) };
            if got < 0 {
                return Err(PalError::from_io(std::io::Error::last_os_error()));
            }
            buf.truncate(got as usize);
            Ok(Some(buf))
        }

        fn take_login_key(key_name: &str) -> PalResult<Option<Vec<u8>>> {
            let desc = CString::new(key_name).map_err(|_| PalError::InvalidInput("NUL in key name".into()))?;
            // SAFETY: search Linux session keyring for a "user" key.
            let serial = unsafe {
                libc::syscall(libc::SYS_keyctl, KEYCTL_SEARCH, KEY_SPEC_SESSION_KEYRING, c"user".as_ptr(), desc.as_ptr(), 0 as libc::c_long)
            };
            if serial < 0 {
                let err = std::io::Error::last_os_error();
                if matches!(err.raw_os_error(), Some(libc::ENOKEY | libc::ENOENT | libc::EKEYEXPIRED | libc::EKEYREVOKED)) {
                    return Ok(None);
                }
                return Err(PalError::from_io(err));
            }
            // SAFETY: query payload length.
            let len = unsafe { libc::syscall(libc::SYS_keyctl, KEYCTL_READ, serial, std::ptr::null_mut::<u8>(), 0usize) };
            if len < 0 {
                return Err(PalError::from_io(std::io::Error::last_os_error()));
            }
            let mut buf = vec![0u8; len as usize];
            // SAFETY: read payload into buf, then invalidate.
            let got = unsafe { libc::syscall(libc::SYS_keyctl, KEYCTL_READ, serial, buf.as_mut_ptr(), buf.len()) };
            let _ = unsafe { libc::syscall(libc::SYS_keyctl, 21 as libc::c_long, serial) }; // KEYCTL_INVALIDATE
            let _ = unsafe { libc::syscall(libc::SYS_keyctl, KEYCTL_UNLINK, serial, KEY_SPEC_SESSION_KEYRING) };
            if got < 0 {
                return Err(PalError::from_io(std::io::Error::last_os_error()));
            }
            buf.truncate(got as usize);
            Ok(Some(buf))
        }

        fn remove_login_key(key_name: &str) -> PalResult<()> {
            let desc = CString::new(key_name).map_err(|_| PalError::InvalidInput("NUL in key name".into()))?;
            let serial = unsafe {
                libc::syscall(libc::SYS_keyctl, KEYCTL_SEARCH, KEY_SPEC_SESSION_KEYRING, c"user".as_ptr(), desc.as_ptr(), 0 as libc::c_long)
            };
            if serial > 0 {
                let _ = unsafe { libc::syscall(libc::SYS_keyctl, 21 as libc::c_long, serial) };
            }
            Ok(())
        }

        fn join_private_session_keyring() -> PalResult<()> {
            let ring = unsafe { libc::syscall(libc::SYS_keyctl, 1 as libc::c_long, std::ptr::null::<libc::c_char>()) };
            if ring > 0 {
                Ok(())
            } else {
                Err(PalError::from_io(std::io::Error::last_os_error()))
            }
        }
    }
}

pub mod desktop {
    use std::{fs, path::{Path, PathBuf}};
    use olo_pal_core_api::PalResult;
    use olo_pal_sys_api::desktop::{
        PackageProvider as PackageProviderTrait, PackageUpdate,
        ServiceController as ServiceControllerTrait, ServiceStatus,
        TimeLocaleProvider as TimeLocaleProviderTrait, TimeStatus,
        UriOpener as UriOpenerTrait,
    };
    use crate::unsupported;

    #[derive(Debug, Default, Clone, Copy)]
    pub struct TimeLocaleProvider;

    impl TimeLocaleProviderTrait for TimeLocaleProvider {
        fn status() -> PalResult<TimeStatus> {
            let timezone = fs::read_link("/etc/localtime")
                .ok()
                .and_then(|p| p.to_str()?.split("zoneinfo/").nth(1).map(str::to_owned))
                .or_else(|| fs::read_to_string("/etc/timezone").ok().map(|s| s.trim().to_owned()))
                .unwrap_or_else(|| "UTC".into());
            Ok(TimeStatus { timezone, ntp_enabled: true, ntp_synchronized: true })
        }
        fn list_timezones() -> PalResult<Vec<String>> {
            let mut out = Vec::new();
            let base = Path::new("/usr/share/zoneinfo");
            if let Ok(text) = fs::read_to_string(base.join("zone1970.tab")) {
                for line in text.lines() {
                    if line.starts_with('#') || line.trim().is_empty() { continue; }
                    if let Some(tz) = line.split('\t').nth(2) {
                        out.push(tz.trim().to_owned());
                    }
                }
                out.sort();
                out.dedup();
            }
            Ok(out)
        }
        fn set_timezone(_tz: &str) -> PalResult<()> { unsupported("sys::desktop::set_timezone") }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct ServiceController;

    impl ServiceControllerTrait for ServiceController {
        fn status(_unit: &str, _user_scope: bool) -> PalResult<ServiceStatus> { unsupported("sys::desktop::ServiceController::status") }
        fn start(_unit: &str, _user_scope: bool) -> PalResult<()> { unsupported("sys::desktop::ServiceController::start") }
        fn stop(_unit: &str, _user_scope: bool) -> PalResult<()> { unsupported("sys::desktop::ServiceController::stop") }
        fn restart(_unit: &str, _user_scope: bool) -> PalResult<()> { unsupported("sys::desktop::ServiceController::restart") }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct PackageProvider;

    impl PackageProviderTrait for PackageProvider {
        fn manager_name() -> &'static str {
            if Path::new("/etc/pacman.conf").exists() { "pacman" } else { "dnf" }
        }
        fn check_updates() -> PalResult<Vec<PackageUpdate>> { unsupported("sys::desktop::PackageProvider::check_updates") }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct UriOpener;

    impl UriOpenerTrait for UriOpener {
        fn open_uri(_uri: &str) -> PalResult<()> { unsupported("sys::desktop::UriOpener::open_uri") }
        fn open_path(_path: &PathBuf) -> PalResult<()> { unsupported("sys::desktop::UriOpener::open_path") }
    }
}

pub mod devices {
    use std::{fs, io::Read as _, path::{Path, PathBuf}};
    use olo_pal_core_api::{PalError, PalResult};
    use olo_pal_sys_api::devices::{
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

    #[derive(Debug, Default, Clone, Copy)]
    pub struct CameraProvider;

    impl CameraProviderTrait for CameraProvider {
        fn list_cameras() -> PalResult<Vec<CameraDevice>> {
            let mut out = Vec::new();
            let Ok(rd) = fs::read_dir("/sys/class/video4linux") else { return Ok(out) };
            for entry in rd.flatten() {
                let id = entry.file_name().to_string_lossy().into_owned();
                let name = fs::read_to_string(entry.path().join("name"))
                    .map(|s| s.trim().to_owned())
                    .unwrap_or_else(|_| id.clone());
                let lower = name.to_ascii_lowercase();
                let is_infrared = lower.contains("ir ") || lower.ends_with(" ir") || lower.contains("infrared");
                out.push(CameraDevice {
                    node: PathBuf::from(format!("/dev/{id}")),
                    id,
                    name,
                    is_infrared,
                });
            }
            out.sort_by(|a, b| a.id.cmp(&b.id));
            Ok(out)
        }

        fn usb_interface(node: &Path) -> PalResult<Option<CameraUsbId>> {
            let Some(name) = node.file_name() else { return Ok(None) };
            let iface = Path::new("/sys/class/video4linux").join(name).join("device");
            let read_hex = |p: PathBuf| {
                fs::read_to_string(p).ok().and_then(|s| u16::from_str_radix(s.trim(), 16).ok())
            };
            let Some(interface_number) = read_hex(iface.join("bInterfaceNumber")).map(|v| v as u8) else {
                return Ok(None);
            };
            let Ok(canon) = fs::canonicalize(&iface) else { return Ok(None) };
            let Some(parent) = canon.parent() else { return Ok(None) };
            let (Some(vendor_id), Some(product_id)) = (read_hex(parent.join("idVendor")), read_hex(parent.join("idProduct"))) else {
                return Ok(None);
            };
            Ok(Some(CameraUsbId { vendor_id, product_id, interface_number }))
        }

        fn read_usb_descriptors(usb: &CameraUsbId) -> PalResult<Option<Vec<u8>>> {
            let Ok(buses) = fs::read_dir("/dev/bus/usb") else {
                return Ok(None);
            };
            for bus in buses.flatten() {
                for dev in fs::read_dir(bus.path()).into_iter().flatten().flatten() {
                    let Ok(bytes) = fs::read(dev.path()) else { continue };
                    if bytes.len() >= 18
                        && bytes[0] == 18
                        && bytes[1] == 1
                        && u16::from_le_bytes([bytes[8], bytes[9]]) == usb.vendor_id
                        && u16::from_le_bytes([bytes[10], bytes[11]]) == usb.product_id
                    {
                        return Ok(Some(bytes));
                    }
                }
            }
            Ok(None)
        }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct HidProvider;

    impl HidProviderTrait for HidProvider {
        fn list_hidraw() -> PalResult<Vec<HidRawDevice>> {
            let mut out = Vec::new();
            let Ok(rd) = fs::read_dir("/sys/class/hidraw") else { return Ok(out) };
            for entry in rd.flatten() {
                let node_name = entry.file_name().to_string_lossy().into_owned();
                let dev = entry.path().join("device");
                let Ok(report_descriptor) = fs::read(dev.join("report_descriptor")) else { continue };
                let uevent = fs::read_to_string(dev.join("uevent")).unwrap_or_default();
                let mut name = String::new();
                let mut vendor_id = 0u16;
                let mut product_id = 0u16;
                for line in uevent.lines() {
                    if let Some(n) = line.strip_prefix("HID_NAME=") {
                        name = n.trim().to_owned();
                    } else if let Some(hid_id) = line.strip_prefix("HID_ID=") {
                        let parts: Vec<&str> = hid_id.split(':').collect();
                        if parts.len() == 3 {
                            vendor_id = u16::from_str_radix(parts[1].trim_start_matches('0'), 16).unwrap_or(0);
                            product_id = u16::from_str_radix(parts[2].trim_start_matches('0'), 16).unwrap_or(0);
                        }
                    }
                }
                if name.is_empty() {
                    name = node_name.clone();
                }
                out.push(HidRawDevice {
                    device_path: Path::new("/dev").join(&node_name),
                    node_name,
                    name,
                    vendor_id,
                    product_id,
                    report_descriptor,
                });
            }
            out.sort_by(|a, b| a.device_path.cmp(&b.device_path));
            Ok(out)
        }

        fn input_device_bustype(sysname: &str) -> PalResult<Option<u32>> {
            if sysname.is_empty() || sysname.contains('/') || sysname == "." || sysname == ".." {
                return Err(PalError::InvalidInput(format!("invalid input device name: {sysname}")));
            }
            let p = Path::new("/sys/class/input").join(sysname).join("device/id/bustype");
            Ok(fs::read_to_string(p).ok().and_then(|b| u32::from_str_radix(b.trim(), 16).ok()))
        }
    }

    #[derive(Debug)]
    pub struct HidHotplugWatcher {
        fd: std::os::fd::OwnedFd,
    }

    impl HidHotplugWatcherTrait for HidHotplugWatcher {
        fn open() -> PalResult<Self> {
            use std::os::fd::FromRawFd as _;
            let raw = unsafe { libc::socket(libc::AF_NETLINK, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, libc::NETLINK_KOBJECT_UEVENT) };
            if raw < 0 {
                return Err(PalError::from_io(std::io::Error::last_os_error()));
            }
            let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
            addr.nl_family = libc::AF_NETLINK as u16;
            addr.nl_groups = 2; // udev group: delivered after rules run.
            if unsafe { libc::bind(raw, (&addr as *const libc::sockaddr_nl).cast(), std::mem::size_of::<libc::sockaddr_nl>() as u32) } < 0 {
                let e = std::io::Error::last_os_error();
                unsafe { libc::close(raw) };
                return Err(PalError::from_io(e));
            }
            Ok(Self { fd: unsafe { std::os::fd::OwnedFd::from_raw_fd(raw) } })
        }

        fn wait_hidraw_event(&self) -> PalResult<()> {
            use std::os::fd::AsRawFd as _;
            let mut buf = [0u8; 8192];
            loop {
                let n = unsafe { libc::recv(self.fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
                if n < 0 {
                    let e = std::io::Error::last_os_error();
                    if e.kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(PalError::from_io(e));
                }
                let pkt = &buf[..n as usize];
                let mut is_hidraw = false;
                let mut relevant = false;
                for field in pkt.split(|&b| b == 0) {
                    if field == b"SUBSYSTEM=hidraw" {
                        is_hidraw = true;
                    } else if matches!(field, b"ACTION=add" | b"ACTION=remove" | b"ACTION=change") {
                        relevant = true;
                    }
                }
                if is_hidraw && relevant {
                    return Ok(());
                }
            }
        }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct SoundHardwareProvider;

    impl SoundHardwareProviderTrait for SoundHardwareProvider {
        fn control_dev(card_index: u32) -> PalResult<Option<SoundControlDev>> {
            let path = format!("/sys/class/sound/controlC{card_index}/dev");
            let Ok(text) = fs::read_to_string(path) else { return Ok(None) };
            let Some((maj, min)) = text.trim().split_once(':') else { return Ok(None) };
            let (Ok(major), Ok(minor)) = (maj.parse::<u32>(), min.parse::<u32>()) else { return Ok(None) };
            Ok(Some(SoundControlDev { major, minor }))
        }
    }

    fn find_iio_als() -> Option<PathBuf> {
        fs::read_dir("/sys/bus/iio/devices")
            .ok()?
            .flatten()
            .map(|e| e.path())
            .find(|p| fs::read_to_string(p.join("name")).is_ok_and(|n| n.trim() == "als") && p.join("in_illuminance_raw").exists())
    }

    fn find_iio_accel() -> Option<PathBuf> {
        let says = |p: &Path, file: &str| fs::read_to_string(p.join(file)).map(|t| t.trim().to_owned()).unwrap_or_default();
        let accels: Vec<PathBuf> = fs::read_dir("/sys/bus/iio/devices")
            .ok()?
            .flatten()
            .map(|e| e.path())
            .filter(|p| says(p, "name") == "accel_3d" && p.join("in_accel_x_raw").exists())
            .filter(|p| says(p, "label") != "accel-base" && says(p, "location") != "base")
            .collect();
        let display: Vec<&PathBuf> = accels
            .iter()
            .filter(|&p| says(p, "label") == "accel-display" || matches!(says(p, "location").as_str(), "lid" | "display"))
            .collect();
        match (display.as_slice(), accels.as_slice()) {
            ([one], _) => Some((*one).clone()),
            ([], [one]) => Some(one.clone()),
            _ => None,
        }
    }

    fn find_iio_presence() -> Option<PathBuf> {
        fs::read_dir("/sys/bus/iio/devices")
            .ok()?
            .flatten()
            .map(|e| e.path())
            .find(|p| fs::read_to_string(p.join("name")).is_ok_and(|n| n.trim() == "prox") && p.join("in_proximity0_raw").exists())
    }

    fn parse_mount_matrix(text: &str) -> Option<[[f32; 3]; 3]> {
        let rows: Vec<Vec<f32>> = text
            .trim()
            .split(';')
            .map(|r| r.split(',').map(|v| v.trim().parse::<f32>()).collect::<Result<_, _>>())
            .collect::<Result<_, _>>()
            .ok()?;
        if rows.len() != 3 || rows.iter().any(|r| r.len() != 3) {
            return None;
        }
        Some([
            [rows[0][0], rows[0][1], rows[0][2]],
            [rows[1][0], rows[1][1], rows[1][2]],
            [rows[2][0], rows[2][1], rows[2][2]],
        ])
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct IioSensorProvider;

    impl IioSensorProviderTrait for IioSensorProvider {
        fn has_ambient_light() -> bool {
            find_iio_als().is_some()
        }

        fn read_ambient_light() -> PalResult<Option<AmbientLightReading>> {
            let Some(sensor) = find_iio_als() else { return Ok(None) };
            let num = |f: &str| fs::read_to_string(sensor.join(f)).ok().and_then(|v| v.trim().parse::<f32>().ok());
            let Some(raw) = num("in_illuminance_raw") else { return Ok(None) };
            let offset = num("in_illuminance_offset").unwrap_or(0.0);
            let whole_lux_quirk = fs::canonicalize(&sensor).is_ok_and(|p| {
                p.components()
                    .any(|c| c.as_os_str().to_str().is_some_and(|s| s.starts_with("0020:1022:")))
            });
            let scale = if whole_lux_quirk {
                1.0
            } else {
                num("in_illuminance_scale").filter(|s| *s > 0.0).unwrap_or(1.0)
            };
            Ok(Some(AmbientLightReading { raw, offset, scale, whole_lux_quirk }))
        }

        fn has_accelerometer() -> bool {
            find_iio_accel().is_some()
        }

        fn read_accelerometer() -> PalResult<Option<[f32; 3]>> {
            let Some(sensor) = find_iio_accel() else { return Ok(None) };
            let num = |a: char| {
                fs::read_to_string(sensor.join(format!("in_accel_{a}_raw")))
                    .ok()?
                    .trim()
                    .parse::<f32>()
                    .ok()
            };
            let (Some(x), Some(y), Some(z)) = (num('x'), num('y'), num('z')) else {
                return Ok(None);
            };
            let g = [x, y, z];
            let matrix = ["in_accel_mount_matrix", "mount_matrix"]
                .iter()
                .find_map(|f| fs::read_to_string(sensor.join(f)).ok().and_then(|m| parse_mount_matrix(&m)));
            Ok(Some(matrix.map_or(g, |m| m.map(|row| row[0] * g[0] + row[1] * g[1] + row[2] * g[2]))))
        }

        fn presence_sensor_name() -> PalResult<Option<String>> {
            Ok(find_iio_presence().and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())))
        }

        fn presence_sensor_readable() -> bool {
            let Some(sensor) = find_iio_presence() else { return false };
            let Some(name) = sensor.file_name() else { return false };
            fs::File::open(Path::new("/dev").join(name)).is_ok()
        }

        fn read_presence() -> PalResult<Option<PresenceReading>> {
            let Some(sensor) = find_iio_presence() else { return Ok(None) };
            let num = |f: &str| fs::read_to_string(sensor.join(f)).ok().and_then(|v| v.trim().parse::<f64>().ok());
            Ok(Some(PresenceReading {
                present: num("in_proximity0_raw").is_some_and(|v| v > 0.0),
                attentive: num("in_attention_input").map(|v| v > 0.0),
            }))
        }
    }

    #[derive(Debug, Clone)]
    struct IioScanElement {
        name: String,
        offset: usize,
        bytes: usize,
        signed: bool,
        bits: u32,
        shift: u32,
        big_endian: bool,
    }

    fn parse_iio_scan_type(name: &str, ty: &str) -> Option<IioScanElement> {
        let (endian, rest) = ty.split_once(':')?;
        let signed = rest.starts_with('s');
        let rest = &rest[1..];
        let (bits, rest) = rest.split_once('/')?;
        let (storage, shift) = rest.split_once(">>").unwrap_or((rest, "0"));
        let storage: usize = storage.split('X').next()?.parse().ok()?;
        Some(IioScanElement {
            name: name.to_owned(),
            offset: 0,
            bytes: storage / 8,
            signed,
            bits: bits.parse().ok()?,
            shift: shift.parse().ok()?,
            big_endian: endian == "be",
        })
    }

    fn iio_scan_layout(sensor: &Path) -> (Vec<IioScanElement>, usize) {
        let dir = sensor.join("scan_elements");
        let read_t = |p: PathBuf| fs::read_to_string(p).ok().map(|s| s.trim().to_owned());
        let mut found: Vec<(u32, String, String)> = fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let f = e.file_name().to_string_lossy().into_owned();
                let name = f.strip_suffix("_en")?.to_owned();
                (read_t(dir.join(&f))? == "1").then_some(())?;
                Some((
                    read_t(dir.join(format!("{name}_index")))?.parse().ok()?,
                    name.clone(),
                    read_t(dir.join(format!("{name}_type")))?,
                ))
            })
            .collect();
        found.sort();
        let mut offset: usize = 0;
        let mut out = Vec::new();
        for (_, name, ty) in found {
            let Some(e) = parse_iio_scan_type(&name, &ty) else { continue };
            offset = offset.div_ceil(e.bytes) * e.bytes;
            out.push(IioScanElement { offset, ..e });
            offset += out.last().map_or(0, |e| e.bytes);
        }
        let largest = out.iter().map(|e| e.bytes).max().unwrap_or(1);
        (out, offset.div_ceil(largest) * largest)
    }

    fn iio_element_value(e: &IioScanElement, sample: &[u8]) -> Option<i64> {
        let b = sample.get(e.offset..e.offset + e.bytes)?;
        let mut raw: u64 = 0;
        for (i, byte) in b.iter().enumerate() {
            let at = if e.big_endian { e.bytes - 1 - i } else { i };
            raw |= u64::from(*byte) << (8 * at);
        }
        raw >>= e.shift;
        let mask = if e.bits >= 64 { u64::MAX } else { (1u64 << e.bits) - 1 };
        raw &= mask;
        Some(if e.signed && e.bits < 64 && (raw >> (e.bits - 1)) & 1 == 1 {
            (raw | !mask) as i64
        } else {
            raw as i64
        })
    }

    #[derive(Debug)]
    pub struct PresenceStream {
        file: fs::File,
        elements: Vec<IioScanElement>,
        sample_size: usize,
        buf: Vec<u8>,
        pending: std::collections::VecDeque<PresenceReading>,
    }

    impl PresenceStreamTrait for PresenceStream {
        fn open() -> PalResult<Self> {
            let sensor = find_iio_presence().ok_or(PalError::NotFound)?;
            let name = sensor.file_name().ok_or(PalError::NotFound)?;
            let file = fs::File::open(Path::new("/dev").join(name)).map_err(PalError::from_io)?;
            let (elements, sample_size) = iio_scan_layout(&sensor);
            if sample_size == 0 {
                return Err(PalError::NotFound);
            }
            Ok(Self {
                file,
                elements,
                sample_size,
                buf: vec![0u8; sample_size * 16],
                pending: std::collections::VecDeque::new(),
            })
        }

        fn next_reading(&mut self, last: PresenceReading) -> PalResult<Option<PresenceReading>> {
            if let Some(next) = self.pending.pop_front() {
                return Ok(Some(next));
            }
            let n = self.file.read(&mut self.buf).map_err(PalError::from_io)?;
            if n == 0 {
                return Ok(None);
            }
            let mut cur = last;
            for sample in self.buf[..n].chunks_exact(self.sample_size) {
                let get = |name: &str| {
                    self.elements
                        .iter()
                        .find(|e| e.name == name)
                        .and_then(|e| iio_element_value(e, sample))
                };
                cur = PresenceReading {
                    present: get("in_proximity0").map_or(cur.present, |v| v > 0),
                    attentive: get("in_attention").map(|v| v != 0).or(cur.attentive),
                };
                self.pending.push_back(cur);
            }
            Ok(self.pending.pop_front())
        }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct BacklightProvider;

    impl BacklightProviderTrait for BacklightProvider {
        fn list_display_backlights() -> PalResult<Vec<BacklightDeviceInfo>> {
            let Ok(rd) = fs::read_dir("/sys/class/backlight") else { return Ok(Vec::new()) };
            let udev_data = Path::new("/run/udev/data");
            let mut out = Vec::new();
            for entry in rd.flatten() {
                let dir = entry.path();
                let name = entry.file_name().to_string_lossy().into_owned();
                let Some(max_brightness) = fs::read_to_string(dir.join("max_brightness"))
                    .ok()
                    .and_then(|s| s.trim().parse::<u32>().ok())
                    .filter(|&m| m > 0)
                else {
                    continue;
                };
                let brightness = fs::read_to_string(dir.join("brightness"))
                    .ok()
                    .and_then(|s| s.trim().parse::<u32>().ok());
                let rank = match fs::read_to_string(dir.join("type")).ok().as_deref().map(str::trim) {
                    Some("firmware") => 0,
                    Some("platform") => 1,
                    _ => 2,
                };
                let mut connector = fs::read_link(dir.join("device"))
                    .ok()
                    .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                    .and_then(|n| n.strip_prefix("card").and_then(|r| r.split_once('-')).map(|(_, c)| c.to_owned()));
                let mut mapped = false;
                let mut marked_internal = false;
                if let Ok(record) = fs::read_to_string(udev_data.join(format!("+backlight:{name}"))) {
                    for line in record.lines() {
                        if let Some(value) = line.strip_prefix("E:OLO_CONNECTOR=")
                            && connector.is_none()
                            && let Some((kind, number)) = value.rsplit_once('-')
                            && matches!(kind, "DSI" | "LVDS" | "eDP")
                            && !number.is_empty()
                            && number.bytes().all(|c| c.is_ascii_digit())
                        {
                            connector = Some(value.to_owned());
                            mapped = true;
                        }
                        marked_internal |= line == "E:OLO_INTERNAL=1";
                    }
                }
                out.push(BacklightDeviceInfo {
                    name,
                    subsystem: "backlight".into(),
                    max_brightness,
                    brightness,
                    connector,
                    mapped,
                    marked_internal,
                    rank,
                });
            }
            out.sort_by(|a, b| (a.rank, &a.name).cmp(&(b.rank, &b.name)));
            Ok(out)
        }

        fn list_keyboard_backlights() -> PalResult<Vec<BacklightDeviceInfo>> {
            let Ok(rd) = fs::read_dir("/sys/class/leds") else { return Ok(Vec::new()) };
            let mut out = Vec::new();
            for entry in rd.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !name.ends_with("kbd_backlight") {
                    continue;
                }
                let dir = entry.path();
                let Some(max_brightness) = fs::read_to_string(dir.join("max_brightness"))
                    .ok()
                    .and_then(|s| s.trim().parse::<u32>().ok())
                    .filter(|&m| m > 0)
                else {
                    continue;
                };
                let brightness = fs::read_to_string(dir.join("brightness"))
                    .ok()
                    .and_then(|s| s.trim().parse::<u32>().ok());
                out.push(BacklightDeviceInfo {
                    name,
                    subsystem: "leds".into(),
                    max_brightness,
                    brightness,
                    connector: None,
                    mapped: false,
                    marked_internal: false,
                    rank: 0,
                });
            }
            out.sort_by(|a, b| a.name.cmp(&b.name));
            Ok(out)
        }

        fn read_brightness(subsystem: &str, name: &str) -> PalResult<Option<u32>> {
            if !matches!(subsystem, "backlight" | "leds") || name.contains('/') || name.is_empty() {
                return Err(PalError::InvalidInput(format!("invalid backlight {subsystem}/{name}")));
            }
            let p = Path::new("/sys/class").join(subsystem).join(name).join("brightness");
            Ok(fs::read_to_string(p).ok().and_then(|s| s.trim().parse().ok()))
        }

        fn write_brightness(subsystem: &str, name: &str, value: u32) -> PalResult<()> {
            if !matches!(subsystem, "backlight" | "leds") || name.contains('/') || name.is_empty() {
                return Err(PalError::InvalidInput(format!("invalid backlight {subsystem}/{name}")));
            }
            let p = Path::new("/sys/class").join(subsystem).join(name).join("brightness");
            fs::write(p, value.to_string()).map_err(PalError::from_io)
        }
    }

    fn is_fido_report_descriptor(rd: &[u8]) -> bool {
        let mut i = 0;
        let mut page = 0u32;
        while i < rd.len() {
            let b = rd[i];
            if b == 0xFE {
                i += 3 + *rd.get(i + 1).unwrap_or(&0) as usize;
                continue;
            }
            let size = match b & 3 {
                3 => 4,
                s => s as usize,
            };
            let v = (0..size).fold(0u32, |v, k| v | (*rd.get(i + 1 + k).unwrap_or(&0) as u32) << (8 * k));
            match b & 0xFC {
                0x04 => page = v,
                0x08 if (size == 4 && v == 0xF1D0_0001) || (page == 0xF1D0 && v == 1) => return true,
                _ => {}
            }
            i += 1 + size;
        }
        false
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct SecurityKeyProvider;

    impl SecurityKeyProviderTrait for SecurityKeyProvider {
        fn list_keys() -> PalResult<Vec<FidoDevice>> {
            let mut out = Vec::new();
            let Ok(rd) = fs::read_dir("/sys/class/hidraw") else { return Ok(out) };
            for entry in rd.flatten() {
                let id = entry.file_name().to_string_lossy().into_owned();
                let dev = entry.path().join("device");
                let Ok(report) = fs::read(dev.join("report_descriptor")) else { continue };
                if !is_fido_report_descriptor(&report) {
                    continue;
                }
                let Ok(uevent) = fs::read_to_string(dev.join("uevent")) else { continue };
                let mut product = String::new();
                let mut vid = 0u16;
                let mut pid = 0u16;
                for line in uevent.lines() {
                    if let Some(name) = line.strip_prefix("HID_NAME=") {
                        product = name.trim().to_owned();
                    } else if let Some(hid_id) = line.strip_prefix("HID_ID=") {
                        let parts: Vec<&str> = hid_id.split(':').collect();
                        if parts.len() == 3 {
                            vid = u16::from_str_radix(parts[1].trim_start_matches('0'), 16).unwrap_or(0);
                            pid = u16::from_str_radix(parts[2].trim_start_matches('0'), 16).unwrap_or(0);
                        }
                    }
                }
                out.push(FidoDevice {
                    device_path: PathBuf::from("/dev").join(&id),
                    id,
                    product,
                    vendor_id: vid,
                    product_id: pid,
                });
            }
            out.sort_by(|a, b| a.id.cmp(&b.id));
            Ok(out)
        }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct DiagnosticProvider;

    impl DiagnosticProviderTrait for DiagnosticProvider {
        fn platform_checks() -> PalResult<Vec<DiagnosticItem>> {
            let mut items = Vec::new();
            if let Ok(enforce) = fs::read_to_string("/sys/fs/selinux/enforce") {
                items.push(DiagnosticItem {
                    id: "selinux".into(),
                    title: "SELinux".into(),
                    summary: if enforce.trim() == "1" { "Enforcing".into() } else { "Permissive".into() },
                    severity: DiagnosticSeverity::Info,
                });
            }
            if let Ok(lockdown) = fs::read_to_string("/sys/kernel/security/lockdown") {
                items.push(DiagnosticItem {
                    id: "kernel-lockdown".into(),
                    title: "Kernel Lockdown".into(),
                    summary: lockdown.trim().to_owned(),
                    severity: DiagnosticSeverity::Info,
                });
            }
            Ok(items)
        }
    }

    fn elf_gnu_build_id(notes: &[u8]) -> Option<String> {
        fn field(notes: &[u8], n: usize) -> Option<(&[u8], &[u8])> {
            let padded = n.checked_next_multiple_of(4)?;
            Some((notes.get(..n)?, notes.get(padded..)?))
        }
        let mut rest = notes;
        let mut id = None;
        while !rest.is_empty() {
            let word = |bytes: &[u8]| u32::from_le_bytes(bytes.try_into().expect("four bytes"));
            let header = rest.get(..12)?;
            let (owner, tail) = field(&rest[12..], word(&header[..4]) as usize)?;
            let (value, tail) = field(tail, word(&header[4..8]) as usize)?;
            if word(&header[8..]) == 3 && owner == b"GNU\0" {
                if id.is_some() || value.is_empty() {
                    return None;
                }
                id = Some(value.iter().map(|b| format!("{b:02x}")).collect());
            }
            rest = tail;
        }
        id
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct KernelModuleDiagnostics;

    impl KernelModuleDiagnosticsTrait for KernelModuleDiagnostics {
        fn module_ships(root: &Path, release: &str, subdir: &str, name: &str) -> bool {
            let dir = root.join("lib/modules").join(release).join(subdir);
            ["", ".zst", ".xz", ".gz"].iter().any(|ext| dir.join(format!("{name}.ko{ext}")).is_file())
        }

        fn running_build_ids(root: &Path, module: &str) -> Option<(String, String)> {
            let id = |path: &Path| fs::read(path).ok().and_then(|notes| elf_gnu_build_id(&notes));
            Some((
                id(&root.join("sys/kernel/notes"))?,
                id(&root.join("sys/module").join(module).join("notes/.note.gnu.build-id"))?,
            ))
        }

        fn is_qualified_build(qualified_list: &str, release: &str, builds: &(String, String)) -> bool {
            qualified_list
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .any(|l| {
                    let mut words = l.split_whitespace();
                    (words.next(), words.next(), words.next()) == (Some(release), Some(builds.0.as_str()), Some(builds.1.as_str()))
                })
        }

        fn is_module_loaded(name: &str) -> bool {
            Path::new("/sys/module").join(name).exists()
        }

        fn module_parameter(module: &str, param: &str) -> Option<String> {
            fs::read_to_string(Path::new("/sys/module").join(module).join("parameters").join(param))
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        }

        fn livepatch_enabled(name: &str) -> Option<bool> {
            fs::read_to_string(Path::new("/sys/kernel/livepatch").join(name).join("enabled"))
                .ok()
                .map(|s| s.trim() == "1")
        }

        fn selinux_enforcing() -> Option<bool> {
            fs::read_to_string("/sys/fs/selinux/enforce").ok().map(|s| s.trim() == "1")
        }

        fn kernel_lockdown() -> Option<String> {
            fs::read_to_string("/sys/kernel/security/lockdown")
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        }

        fn sched_ext_state() -> Option<String> {
            fs::read_to_string("/sys/kernel/sched_ext/state")
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        }

        fn notes_for_tests(build_id_hex: &str) -> Vec<u8> {
            let id: Vec<u8> = (0..build_id_hex.len() / 2)
                .filter_map(|i| u8::from_str_radix(&build_id_hex[2 * i..2 * i + 2], 16).ok())
                .collect();
            let mut out = Vec::new();
            for (owner, kind, value) in [(&b"Linux\0"[..], 0x101u32, &[1u8, 2, 3, 4, 5][..]), (&b"GNU\0"[..], 3, &id[..])] {
                for n in [owner.len() as u32, value.len() as u32, kind] {
                    out.extend(n.to_le_bytes());
                }
                for part in [owner, value] {
                    out.extend(part);
                    out.resize(out.len().next_multiple_of(4), 0);
                }
            }
            out
        }
    }
}
