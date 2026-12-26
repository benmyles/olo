//! Linux implementation of `olo_pal_sys_api::tuning`.

use std::{
    fs,
    path::{Path, PathBuf},
};

use olo_pal_core_api::{PalError, PalResult};
use olo_pal_sys_api::tuning::{
    BlockDeviceInfo, CpuTuningSnapshot, FanHardwareInfo,
    KernelTuningProvider as KernelTuningProviderTrait, NvmeAdminProvider as NvmeAdminProviderTrait,
    NvmeControllerInfo, SchedExtInfo, ThunderboltDeviceInfo,
};

fn read_trim(path: impl AsRef<Path>) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

fn sanitize_single_segment(seg: &str, what: &str) -> PalResult<()> {
    if seg.is_empty() || seg.contains('/') || seg.contains('\0') || seg == "." || seg == ".." {
        return Err(PalError::InvalidInput(format!("invalid {what}: {seg}")));
    }
    Ok(())
}

fn sanitize_rel_path(rel: &str, what: &str) -> PalResult<PathBuf> {
    if rel.is_empty() || rel.starts_with('/') || rel.contains('\0') {
        return Err(PalError::InvalidInput(format!("invalid {what}: {rel}")));
    }
    let mut out = PathBuf::new();
    for comp in Path::new(rel).components() {
        match comp {
            std::path::Component::Normal(p) => out.push(p),
            _ => return Err(PalError::InvalidInput(format!("invalid {what}: {rel}"))),
        }
    }
    if out.as_os_str().is_empty() {
        return Err(PalError::InvalidInput(format!("empty {what}")));
    }
    Ok(out)
}

fn parse_cpu_list(text: &str) -> Vec<usize> {
    let mut out = Vec::new();
    for part in text.trim().split([',', ' ']).filter(|p| !p.is_empty()) {
        match part.split_once('-') {
            Some((a, b)) => {
                if let (Ok(a), Ok(b)) = (a.parse::<usize>(), b.parse::<usize>())
                    && a <= b
                {
                    out.extend(a..=b);
                }
            }
            None => {
                if let Ok(v) = part.parse::<usize>() {
                    out.push(v);
                }
            }
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

#[derive(Debug, Default, Clone, Copy)]
pub struct KernelTuningProvider;

impl KernelTuningProviderTrait for KernelTuningProvider {
    fn read_debug_preempt() -> PalResult<Option<String>> {
        Ok(read_trim("/sys/kernel/debug/sched/preempt"))
    }

    fn read_debug_base_slice_ns() -> PalResult<Option<u64>> {
        Ok(read_trim("/sys/kernel/debug/sched/base_slice_ns").and_then(|s| s.parse().ok()))
    }

    fn sched_ext_info() -> PalResult<Option<SchedExtInfo>> {
        let dir = Path::new("/sys/kernel/sched_ext");
        if !dir.is_dir() {
            return Ok(None);
        }
        let state = read_trim(dir.join("state")).unwrap_or_default();
        let ops = if state == "enabled" { read_trim(dir.join("root/ops")) } else { None };
        Ok(Some(SchedExtInfo { state, ops }))
    }

    fn list_block_devices() -> PalResult<Vec<BlockDeviceInfo>> {
        let Ok(rd) = fs::read_dir("/sys/block") else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let p = entry.path();
            let rotational = read_trim(p.join("queue/rotational")).as_deref() == Some("1");
            let size_bytes = read_trim(p.join("size"))
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0)
                .saturating_mul(512);
            let mut scheduler = None;
            let mut available_schedulers = Vec::new();
            if let Some(sched_text) = read_trim(p.join("queue/scheduler")) {
                for tok in sched_text.split_whitespace() {
                    if let Some(active) = tok.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                        scheduler = Some(active.to_owned());
                        available_schedulers.push(active.to_owned());
                    } else {
                        available_schedulers.push(tok.to_owned());
                    }
                }
            }
            let bdi_strict_limit = read_trim(p.join("bdi/strict_limit")).and_then(|s| s.parse().ok());
            let bdi_max_bytes = read_trim(p.join("bdi/max_bytes")).and_then(|s| s.parse().ok());
            let bdi_max_ratio = read_trim(p.join("bdi/max_ratio")).and_then(|s| s.parse().ok());

            let device = p.join("device");
            let mut ata_host = None;
            if let Ok(place) = fs::canonicalize(&device) {
                let parts: Vec<String> = place
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect();
                let is_ata = parts.iter().any(|c| {
                    c.starts_with("ata") && c.len() > 3 && c[3..].chars().all(|d| d.is_ascii_digit())
                });
                if is_ata {
                    ata_host = parts
                        .iter()
                        .find(|c| {
                            c.strip_prefix("host")
                                .is_some_and(|n| !n.is_empty() && n.chars().all(|d| d.is_ascii_digit()))
                        })
                        .cloned();
                }
            }
            let model = read_trim(device.join("model")).unwrap_or_default();
            let serial = fs::read(device.join("vpd_pg80"))
                .ok()
                .filter(|b| b.len() > 4)
                .map(|b| {
                    String::from_utf8_lossy(&b[4..])
                        .trim_matches(|c: char| c.is_whitespace() || c == '\0')
                        .to_owned()
                })
                .filter(|s| !s.is_empty())
                .or_else(|| read_trim(device.join("wwid")))
                .unwrap_or_else(|| name.clone());

            out.push(BlockDeviceInfo {
                name,
                rotational,
                size_bytes,
                scheduler,
                available_schedulers,
                bdi_strict_limit,
                bdi_max_bytes,
                bdi_max_ratio,
                ata_host,
                model,
                serial,
            });
        }
        out.sort_by(|a, b| a.name.len().cmp(&b.name.len()).then(a.name.cmp(&b.name)));
        Ok(out)
    }

    fn list_nvme_controllers() -> PalResult<Vec<NvmeControllerInfo>> {
        let Ok(rd) = fs::read_dir("/sys/class/nvme") else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let p = entry.path();
            if !name.starts_with("nvme") || read_trim(p.join("transport")).as_deref() != Some("pcie") {
                continue;
            }
            let size_bytes = fs::read_dir(&p)
                .into_iter()
                .flatten()
                .flatten()
                .filter(|n| {
                    n.file_name()
                        .to_string_lossy()
                        .strip_prefix(&name)
                        .is_some_and(|rest| rest.starts_with('n') && rest[1..].chars().all(|c| c.is_ascii_digit()))
                })
                .filter_map(|n| read_trim(n.path().join("size")).and_then(|s| s.parse::<u64>().ok()))
                .sum::<u64>()
                .saturating_mul(512);
            out.push(NvmeControllerInfo {
                model: read_trim(p.join("model")).unwrap_or_default(),
                serial: read_trim(p.join("serial")).unwrap_or_default(),
                size_bytes,
                name,
            });
        }
        out.sort_by(|a, b| a.name.len().cmp(&b.name.len()).then(a.name.cmp(&b.name)));
        Ok(out)
    }

    fn sata_link_policy(host: &str) -> PalResult<Option<String>> {
        sanitize_single_segment(host, "sata host")?;
        let p = Path::new("/sys/class/scsi_host").join(host).join("link_power_management_policy");
        Ok(read_trim(p))
    }

    fn set_sata_link_policy(host: &str, policy: &str) -> PalResult<()> {
        sanitize_single_segment(host, "sata host")?;
        let p = Path::new("/sys/class/scsi_host").join(host).join("link_power_management_policy");
        fs::write(p, policy).map_err(PalError::from_io)
    }

    fn list_thunderbolt_devices() -> PalResult<Vec<ThunderboltDeviceInfo>> {
        let Ok(rd) = fs::read_dir("/sys/bus/thunderbolt/devices") else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for entry in rd.flatten() {
            let d = entry.path();
            let id = entry.file_name().to_string_lossy().into_owned();
            if id.starts_with("domain") || id.ends_with("-0") || id.contains(':') || !d.join("authorized").exists() {
                continue;
            }
            let authorized = read_trim(d.join("authorized")).as_deref() != Some("0");
            out.push(ThunderboltDeviceInfo {
                id,
                vendor_name: read_trim(d.join("vendor_name")).unwrap_or_default(),
                device_name: read_trim(d.join("device_name")).unwrap_or_default(),
                unique_id: read_trim(d.join("unique_id")).unwrap_or_default(),
                authorized,
            });
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(out)
    }

    fn authorize_thunderbolt_device(id: &str) -> PalResult<()> {
        sanitize_single_segment(id, "thunderbolt device")?;
        let p = Path::new("/sys/bus/thunderbolt/devices").join(id).join("authorized");
        fs::write(p, "1").map_err(PalError::from_io)
    }

    fn set_usb_power_control(port: &str, mode: &str) -> PalResult<()> {
        sanitize_single_segment(port, "usb port")?;
        let p = Path::new("/sys/bus/usb/devices").join(port).join("power/control");
        fs::write(p, mode).map_err(PalError::from_io)
    }

    fn set_pci_power_control(slot: &str, mode: &str) -> PalResult<()> {
        sanitize_single_segment(slot, "pci slot")?;
        let p = Path::new("/sys/bus/pci/devices").join(slot).join("power/control");
        fs::write(p, mode).map_err(PalError::from_io)
    }

    fn trigger_device_uevent(subsystem: &str, device: &str, action: &str) -> PalResult<()> {
        sanitize_single_segment(subsystem, "subsystem")?;
        sanitize_single_segment(device, "device")?;
        let p = match subsystem {
            "iio" => Path::new("/sys/bus/iio/devices").join(device).join("uevent"),
            "hidraw" => Path::new("/sys/class/hidraw").join(device).join("uevent"),
            "usb" => Path::new("/sys/bus/usb/devices").join(device).join("uevent"),
            "pci" => Path::new("/sys/bus/pci/devices").join(device).join("uevent"),
            other => return Err(PalError::InvalidInput(format!("unsupported uevent subsystem: {other}"))),
        };
        fs::write(p, action).map_err(PalError::from_io)
    }

    fn read_cgroup_v2(rel_path: &str) -> PalResult<Option<String>> {
        let rel = sanitize_rel_path(rel_path, "cgroup path")?;
        Ok(read_trim(Path::new("/sys/fs/cgroup").join(rel)))
    }

    fn write_cgroup_v2(rel_path: &str, value: &str) -> PalResult<()> {
        let rel = sanitize_rel_path(rel_path, "cgroup path")?;
        fs::write(Path::new("/sys/fs/cgroup").join(rel), value).map_err(PalError::from_io)
    }

    fn write_module_parameter(module: &str, param: &str, value: &str) -> PalResult<()> {
        sanitize_single_segment(module, "kernel module")?;
        sanitize_single_segment(param, "module parameter")?;
        let p = Path::new("/sys/module").join(module).join("parameters").join(param);
        fs::write(p, value).map_err(PalError::from_io)
    }

    fn write_livepatch_enabled(name: &str, enabled: bool) -> PalResult<()> {
        sanitize_single_segment(name, "livepatch")?;
        let p = Path::new("/sys/kernel/livepatch").join(name).join("enabled");
        fs::write(p, if enabled { "1" } else { "0" }).map_err(PalError::from_io)
    }

    fn cpu_tuning_snapshot() -> PalResult<Option<CpuTuningSnapshot>> {
        let cpu = Path::new("/sys/devices/system/cpu");
        let mut policies: Vec<PathBuf> = fs::read_dir(cpu.join("cpufreq"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("policy")))
            .collect();
        policies.sort();
        let Some(first) = policies.first() else {
            return Ok(None);
        };
        let (turbo_supported, turbo_enabled) = if cpu.join("intel_pstate/no_turbo").exists() {
            (true, read_trim(cpu.join("intel_pstate/no_turbo")).as_deref() != Some("1"))
        } else if cpu.join("cpufreq/boost").exists() {
            (true, read_trim(cpu.join("cpufreq/boost")).as_deref() == Some("1"))
        } else {
            (false, false)
        };
        let top_percent = if let Some(pct) = read_trim(cpu.join("intel_pstate/max_perf_pct")).and_then(|s| s.parse::<u8>().ok()) {
            Some(pct)
        } else if let (Some(now), Some(max)) = (
            read_trim(first.join("scaling_max_freq")).and_then(|s| s.parse::<u64>().ok()),
            read_trim(first.join("cpuinfo_max_freq")).and_then(|s| s.parse::<u64>().ok()),
        ) && max > 0
        {
            Some(((now * 100 + max / 2) / max).min(100) as u8)
        } else {
            None
        };
        let hwp_floor_percent = read_trim(cpu.join("intel_pstate/min_perf_pct")).and_then(|s| s.parse::<u8>().ok());
        let fw = Path::new("/sys/firmware/acpi");
        Ok(Some(CpuTuningSnapshot {
            policy_count: policies.len(),
            governors: read_trim(first.join("scaling_available_governors"))
                .map(|s| s.split_whitespace().map(str::to_owned).collect())
                .unwrap_or_default(),
            governor: read_trim(first.join("scaling_governor")).unwrap_or_default(),
            epp_choices: read_trim(first.join("energy_performance_available_preferences"))
                .map(|s| s.split_whitespace().map(str::to_owned).collect())
                .unwrap_or_default(),
            epp: read_trim(first.join("energy_performance_preference")).unwrap_or_default(),
            turbo_supported,
            turbo_enabled,
            platform_profiles: read_trim(fw.join("platform_profile_choices"))
                .map(|s| s.split_whitespace().map(str::to_owned).collect())
                .unwrap_or_default(),
            platform_profile: read_trim(fw.join("platform_profile")).unwrap_or_default(),
            top_percent,
            hwp_floor_percent,
        }))
    }

    fn cpu_hybrid_performance_cpus() -> PalResult<Option<Vec<usize>>> {
        let p = Path::new("/sys/devices/cpu_core/cpus");
        let Some(text) = read_trim(p) else {
            return Ok(None);
        };
        let cpus = parse_cpu_list(&text);
        Ok((!cpus.is_empty()).then_some(cpus))
    }

    fn cpu_shared_cache_key(cpu: usize) -> PalResult<Option<String>> {
        let dir = Path::new("/sys/devices/system/cpu").join(format!("cpu{cpu}/cache"));
        let Ok(rd) = fs::read_dir(&dir) else {
            return Ok(None);
        };
        let mut best: Option<(u32, String)> = None;
        for entry in rd.flatten() {
            let p = entry.path();
            let Some(level) = read_trim(p.join("level")).and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            let Some(list) = read_trim(p.join("shared_cpu_list")) else {
                continue;
            };
            if best.as_ref().is_none_or(|(b, _)| level > *b) {
                best = Some((level, list));
            }
        }
        Ok(best.map(|(_, l)| l))
    }

    fn fan_hardware_info() -> PalResult<FanHardwareInfo> {
        let has_thinkpad_fan = Path::new("/proc/acpi/ibm/fan").exists();
        let thinkpad_fan_control_enabled =
            read_trim("/sys/module/thinkpad_acpi/parameters/fan_control").as_deref() == Some("Y");
        let has_asus_custom_curves = fs::read_dir("/sys/class/hwmon")
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| read_trim(e.path().join("name")).as_deref() == Some("asus_custom_fan_curve"));
        let platform_profile = read_trim("/sys/firmware/acpi/platform_profile");
        Ok(FanHardwareInfo {
            has_thinkpad_fan,
            thinkpad_fan_control_enabled,
            has_asus_custom_curves,
            platform_profile,
        })
    }

    fn swap_off(device_path: &str) -> PalResult<()> {
        let c = std::ffi::CString::new(device_path.as_bytes())
            .map_err(|_| PalError::InvalidInput("NUL in swap path".into()))?;
        // SAFETY: swapoff(2) with NUL-terminated path.
        if unsafe { libc::swapoff(c.as_ptr()) } == 0 {
            Ok(())
        } else {
            Err(PalError::from_io(std::io::Error::last_os_error()))
        }
    }

    fn open_route_control_fd() -> PalResult<std::os::fd::OwnedFd> {
        use std::os::fd::FromRawFd as _;
        unsafe {
            let fd = libc::socket(libc::AF_NETLINK, libc::SOCK_RAW | libc::SOCK_CLOEXEC, libc::NETLINK_ROUTE);
            if fd < 0 {
                return Err(PalError::from_io(std::io::Error::last_os_error()));
            }
            let mut addr: libc::sockaddr_nl = std::mem::zeroed();
            addr.nl_family = libc::AF_NETLINK as u16;
            if libc::bind(fd, (&addr as *const libc::sockaddr_nl).cast(), std::mem::size_of::<libc::sockaddr_nl>() as u32) < 0 {
                let e = std::io::Error::last_os_error();
                libc::close(fd);
                return Err(PalError::from_io(e));
            }
            Ok(std::os::fd::OwnedFd::from_raw_fd(fd))
        }
    }

    fn dump_sock_diag(request_kind: u16, body: &[u8]) -> PalResult<Vec<(u16, Vec<u8>)>> {
        use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
        const NLMSG_ERROR: u16 = 2;
        const NLMSG_DONE: u16 = 3;
        const NLM_F_REQUEST: u16 = 0x001;
        const NLM_F_DUMP: u16 = 0x300;
        let fd = unsafe {
            let raw = libc::socket(libc::AF_NETLINK, libc::SOCK_RAW | libc::SOCK_CLOEXEC, libc::NETLINK_SOCK_DIAG);
            if raw < 0 {
                return Err(PalError::from_io(std::io::Error::last_os_error()));
            }
            OwnedFd::from_raw_fd(raw)
        };
        let len = 16 + body.len();
        let mut msg = Vec::with_capacity(len);
        msg.extend_from_slice(&(len as u32).to_ne_bytes());
        msg.extend_from_slice(&request_kind.to_ne_bytes());
        msg.extend_from_slice(&(NLM_F_REQUEST | NLM_F_DUMP).to_ne_bytes());
        msg.extend_from_slice(&1u32.to_ne_bytes());
        msg.extend_from_slice(&0u32.to_ne_bytes());
        msg.extend_from_slice(body);
        let mut to: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        to.nl_family = libc::AF_NETLINK as u16;
        let sent = unsafe {
            libc::sendto(
                fd.as_raw_fd(),
                msg.as_ptr().cast(),
                msg.len(),
                0,
                (&to as *const libc::sockaddr_nl).cast(),
                std::mem::size_of::<libc::sockaddr_nl>() as u32,
            )
        };
        if sent < 0 {
            return Err(PalError::from_io(std::io::Error::last_os_error()));
        }
        let mut out = Vec::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = unsafe { libc::recv(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
            if n < 0 {
                let e = std::io::Error::last_os_error();
                if e.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(PalError::from_io(e));
            }
            if n == 0 {
                break;
            }
            let mut off = 0usize;
            let got = n as usize;
            while off + 16 <= got {
                let mlen = u32::from_ne_bytes(buf[off..off + 4].try_into().unwrap()) as usize;
                let mkind = u16::from_ne_bytes(buf[off + 4..off + 6].try_into().unwrap());
                if mlen < 16 || off + mlen > got {
                    break;
                }
                let payload = &buf[off + 16..off + mlen];
                if mkind == NLMSG_DONE {
                    return Ok(out);
                }
                if mkind == NLMSG_ERROR {
                    let code = payload.get(..4).map_or(0, |b| i32::from_ne_bytes(b.try_into().unwrap()));
                    if code != 0 {
                        return Err(PalError::from_io(std::io::Error::from_raw_os_error(-code)));
                    }
                    return Ok(out);
                }
                out.push((mkind, payload.to_vec()));
                off += (mlen + 3) & !3;
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct ProcessPrivilegeControl;

const CAP_VERSION_3: u32 = 0x2008_0522;

#[repr(C)]
struct CapHeader {
    version: u32,
    pid: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct CapData {
    effective: u32,
    permitted: u32,
    inheritable: u32,
}

fn read_cap_sets() -> Option<[CapData; 2]> {
    let mut header = CapHeader { version: CAP_VERSION_3, pid: 0 };
    let mut data = [CapData::default(); 2];
    (unsafe { libc::syscall(libc::SYS_capget, &mut header as *mut CapHeader, data.as_mut_ptr()) } == 0).then_some(data)
}

impl olo_pal_sys_api::tuning::ProcessPrivilegeControl for ProcessPrivilegeControl {
    fn cap_held(cap: u32) -> bool {
        let Some(data) = read_cap_sets() else { return false };
        let Some(word) = data.get((cap / 32) as usize) else { return false };
        word.effective & (1 << (cap % 32)) != 0
    }

    fn keep_caps() -> PalResult<()> {
        if unsafe { libc::prctl(libc::PR_SET_KEEPCAPS, 1 as libc::c_ulong, 0 as libc::c_ulong, 0 as libc::c_ulong, 0 as libc::c_ulong) } == 0 {
            Ok(())
        } else {
            Err(PalError::from_io(std::io::Error::last_os_error()))
        }
    }

    fn set_exact_cap(cap: Option<u32>, inheritable: bool) -> PalResult<()> {
        let mut data = [CapData::default(); 2];
        if let Some(cap) = cap {
            let bit = 1 << (cap % 32);
            if let Some(slot) = data.get_mut((cap / 32) as usize) {
                *slot = CapData { effective: bit, permitted: bit, inheritable: if inheritable { bit } else { 0 } };
            }
        }
        let mut header = CapHeader { version: CAP_VERSION_3, pid: 0 };
        if unsafe { libc::syscall(libc::SYS_capset, &mut header as *mut CapHeader, data.as_ptr()) } == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if read_cap_sets() == Some(data) { Ok(()) } else { Err(PalError::from_io(err)) }
    }

    fn ambient_cap_is_set(cap: u32) -> bool {
        unsafe { libc::prctl(libc::PR_CAP_AMBIENT, libc::PR_CAP_AMBIENT_IS_SET as libc::c_ulong, libc::c_ulong::from(cap), 0, 0) == 1 }
    }

    fn raise_ambient_cap(cap: u32) -> PalResult<()> {
        if unsafe { libc::prctl(libc::PR_CAP_AMBIENT, libc::PR_CAP_AMBIENT_RAISE as libc::c_ulong, libc::c_ulong::from(cap), 0, 0) } == 0 {
            Ok(())
        } else {
            Err(PalError::from_io(std::io::Error::last_os_error()))
        }
    }

    fn restrict_tcp_connect_port(port: u16) -> PalResult<()> {
        const ACCESS_NET_CONNECT_TCP: u64 = 1 << 1;
        const RULE_NET_PORT: u32 = 2;
        #[repr(C)]
        struct RulesetAttr {
            handled_access_fs: u64,
            handled_access_net: u64,
        }
        #[repr(C)]
        struct NetPortAttr {
            allowed_access: u64,
            port: u64,
        }
        let attr = RulesetAttr { handled_access_fs: 0, handled_access_net: ACCESS_NET_CONNECT_TCP };
        unsafe {
            let fd = libc::syscall(libc::SYS_landlock_create_ruleset, &attr as *const RulesetAttr, std::mem::size_of::<RulesetAttr>(), 0u32) as libc::c_int;
            if fd < 0 {
                return Err(PalError::from_io(std::io::Error::last_os_error()));
            }
            let rule = NetPortAttr { allowed_access: ACCESS_NET_CONNECT_TCP, port: u64::from(port) };
            let added = libc::syscall(libc::SYS_landlock_add_rule, fd, RULE_NET_PORT, &rule as *const NetPortAttr, 0u32);
            let no_privs = if added == 0 { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } else { -1 };
            let restricted = if no_privs == 0 { libc::syscall(libc::SYS_landlock_restrict_self, fd, 0u32) } else { -1 };
            libc::close(fd);
            if restricted != 0 {
                return Err(PalError::Backend("Landlock refused TCP connect confinement rule".into()));
            }
        }
        Ok(())
    }
}

#[repr(C)]
#[derive(Default)]
struct NvmePassthruCmd {
    opcode: u8,
    flags: u8,
    rsvd1: u16,
    nsid: u32,
    cdw2: u32,
    cdw3: u32,
    metadata: u64,
    addr: u64,
    metadata_len: u32,
    data_len: u32,
    cdw10: u32,
    cdw11: u32,
    cdw12: u32,
    cdw13: u32,
    cdw14: u32,
    cdw15: u32,
    timeout_ms: u32,
    result: u32,
}

const NVME_IOCTL_ADMIN_CMD: libc::c_ulong =
    (3 << 30) | ((std::mem::size_of::<NvmePassthruCmd>() as libc::c_ulong) << 16) | ((b'N' as libc::c_ulong) << 8) | 0x41;
const NVME_ADMIN_GET_LOG_PAGE: u8 = 0x02;
const NVME_ADMIN_IDENTIFY: u8 = 0x06;
const NVME_ADMIN_SET_FEATURES: u8 = 0x09;
const NVME_ADMIN_GET_FEATURES: u8 = 0x0a;
const NVME_FEAT_POWER_MGMT: u32 = 0x02;
const NVME_LOG_SMART_HEALTH: u32 = 0x02;

fn nvme_admin(dev: &fs::File, cmd: &mut NvmePassthruCmd) -> PalResult<u32> {
    use std::os::fd::AsRawFd as _;
    cmd.timeout_ms = 5_000;
    // SAFETY: `cmd` matches Linux `struct nvme_passthru_cmd`, and `addr` points
    // to a live buffer of `data_len` bytes for the duration of the ioctl.
    let rc = unsafe { libc::ioctl(dev.as_raw_fd(), NVME_IOCTL_ADMIN_CMD as _, cmd as *mut NvmePassthruCmd) };
    match rc {
        0 => Ok(cmd.result),
        r if r < 0 => Err(PalError::from_io(std::io::Error::last_os_error())),
        status => Err(PalError::Backend(format!("the drive refused (status {status:#x})"))),
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct NvmeAdminProvider;

impl NvmeAdminProviderTrait for NvmeAdminProvider {
    fn identify_controller(controller: &str) -> PalResult<Vec<u8>> {
        sanitize_single_segment(controller, "nvme controller")?;
        let dev = fs::File::open(Path::new("/dev").join(controller)).map_err(PalError::from_io)?;
        let mut data = vec![0u8; 4096];
        let mut cmd = NvmePassthruCmd {
            opcode: NVME_ADMIN_IDENTIFY,
            cdw10: 1,
            addr: data.as_mut_ptr() as u64,
            data_len: data.len() as u32,
            ..Default::default()
        };
        nvme_admin(&dev, &mut cmd)?;
        Ok(data)
    }

    fn get_power_state(controller: &str) -> PalResult<u8> {
        sanitize_single_segment(controller, "nvme controller")?;
        let dev = fs::File::open(Path::new("/dev").join(controller)).map_err(PalError::from_io)?;
        let mut cmd = NvmePassthruCmd {
            opcode: NVME_ADMIN_GET_FEATURES,
            cdw10: NVME_FEAT_POWER_MGMT,
            ..Default::default()
        };
        Ok((nvme_admin(&dev, &mut cmd)? & 0x1f) as u8)
    }

    fn set_power_state(controller: &str, state: u8) -> PalResult<()> {
        sanitize_single_segment(controller, "nvme controller")?;
        let dev = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(Path::new("/dev").join(controller))
            .map_err(PalError::from_io)?;
        let mut cmd = NvmePassthruCmd {
            opcode: NVME_ADMIN_SET_FEATURES,
            cdw10: NVME_FEAT_POWER_MGMT,
            cdw11: u32::from(state & 0x1f),
            ..Default::default()
        };
        nvme_admin(&dev, &mut cmd).map(|_| ())
    }

    fn smart_health_log(controller: &str) -> PalResult<[u8; 512]> {
        sanitize_single_segment(controller, "nvme controller")?;
        let dev = fs::File::open(Path::new("/dev").join(controller)).map_err(PalError::from_io)?;
        let mut log = [0u8; 512];
        let mut cmd = NvmePassthruCmd {
            opcode: NVME_ADMIN_GET_LOG_PAGE,
            nsid: 0xFFFF_FFFF,
            addr: log.as_mut_ptr() as u64,
            data_len: log.len() as u32,
            cdw10: ((log.len() as u32 / 4 - 1) << 16) | NVME_LOG_SMART_HEALTH,
            ..Default::default()
        };
        nvme_admin(&dev, &mut cmd)?;
        Ok(log)
    }
}

#[cfg(test)]
mod tests {
    use super::{NVME_IOCTL_ADMIN_CMD, NvmePassthruCmd};

    #[test]
    fn nvme_admin_ioctl_layout_matches_kernel() {
        assert_eq!(std::mem::size_of::<NvmePassthruCmd>(), 72);
        assert_eq!(NVME_IOCTL_ADMIN_CMD, 0xC048_4E41);
    }
}
