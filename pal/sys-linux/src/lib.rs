//! Linux implementation of `olo-pal-sys-api`.
//!
//! Encapsulates Linux device nodes (`/dev/rfkill`, `/sys/class/video4linux`,
//! `/sys/class/hidraw`, `SYS_keyctl`, `/etc/timezone`, `/etc/localtime`,
//! Linux kernel module/livepatch status diagnostics) behind structured PAL traits.

#![cfg(target_os = "linux")]

use olo_pal_core_api::PalError;

fn unsupported<T>(feature: &'static str) -> olo_pal_core_api::PalResult<T> {
    Err(PalError::Unsupported(feature))
}

pub mod power {
    use std::fs;
    use olo_pal_core_api::PalResult;
    use olo_pal_sys_api::power::{
        LidState, PowerAction, PowerControl as PowerControlTrait, PowerProfile,
        PowerProfileControl as PowerProfileControlTrait,
        SessionInhibitor as SessionInhibitorTrait,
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
    use std::{fs, path::{Path, PathBuf}};
    use olo_pal_core_api::PalResult;
    use olo_pal_sys_api::devices::{
        CameraDevice, CameraProvider as CameraProviderTrait, DiagnosticItem,
        DiagnosticProvider as DiagnosticProviderTrait, DiagnosticSeverity, FidoDevice,
        KernelModuleDiagnostics as KernelModuleDiagnosticsTrait,
        SecurityKeyProvider as SecurityKeyProviderTrait,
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
                out.push(FidoDevice { id, product, vendor_id: vid, product_id: pid });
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
