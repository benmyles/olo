//! Linux `/proc` and `/sys` system telemetry implementation.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write as _},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::Path,
    sync::OnceLock,
    time::Duration,
};

use olo_pal_core_api::{
    PalError, PalResult,
    telemetry::{
        CpuCoreSnapshot, CpuIdleState, CpuSnapshot, CpuTimes, DiskIoCounter, HostIdentity,
        LoadAverage, MemorySnapshot, NetDevCounter, OpenSocket, OpenUnixSocket, PressureAverages,
        PressureResource, PressureSnapshot, PressureWatcher as PressureWatcherTrait, SocketProto,
        SwapDeviceInfo, SystemLimits, SystemTelemetry as SystemTelemetryTrait, VmWritebackStats,
        ZramDevice,
    },
};

fn read_trimmed(path: impl AsRef<Path>) -> Option<String> {
    let s = fs::read_to_string(path).ok()?;
    let t = s.trim().trim_end_matches('\0').trim();
    (!t.is_empty()).then(|| t.to_owned())
}

fn parse_cpu_list(text: &str) -> Vec<u32> {
    let mut out = Vec::new();
    for part in text.trim().split([',', ' ']).filter(|p| !p.is_empty()) {
        if let Some((a, b)) = part.split_once('-') {
            if let (Ok(a), Ok(b)) = (a.parse::<u32>(), b.parse::<u32>())
                && a <= b
            {
                out.extend(a..=b);
            }
        } else if let Ok(v) = part.parse::<u32>() {
            out.push(v);
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

fn clean_dmi(path: &str) -> Option<String> {
    let s = read_trimmed(path)?;
    if s.eq_ignore_ascii_case("none")
        || s.contains("O.E.M")
        || s.eq_ignore_ascii_case("default string")
        || s.eq_ignore_ascii_case("to be filled by o.e.m.")
    {
        return None;
    }
    Some(s)
}

fn ticks_to_ns(ticks: u64) -> u64 {
    static NS_PER_TICK: OnceLock<u64> = OnceLock::new();
    let ns = *NS_PER_TICK.get_or_init(|| {
        // SAFETY: sysconf(_SC_CLK_TCK) has no preconditions.
        let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        if hz > 0 { 1_000_000_000 / hz as u64 } else { 10_000_000 }
    });
    ticks.saturating_mul(ns)
}

fn parse_cpu_times(fields: &[&str]) -> CpuTimes {
    let g = |i: usize| fields.get(i).and_then(|s| s.parse::<u64>().ok()).map(ticks_to_ns).unwrap_or(0);
    CpuTimes {
        user_ns: g(0),
        nice_ns: g(1),
        system_ns: g(2),
        idle_ns: g(3),
        iowait_ns: g(4),
        irq_ns: g(5),
        softirq_ns: g(6),
        steal_ns: g(7),
    }
}

fn parse_psi_line(line: &str) -> Option<PressureAverages> {
    let mut out = PressureAverages::default();
    for tok in line.split_whitespace().skip(1) {
        let Some((k, v)) = tok.split_once('=') else { continue };
        match k {
            "avg10" => out.avg10 = v.parse().unwrap_or(0.0),
            "avg60" => out.avg60 = v.parse().unwrap_or(0.0),
            "avg300" => out.avg300 = v.parse().unwrap_or(0.0),
            "total" => out.total_us = v.parse().unwrap_or(0),
            _ => {}
        }
    }
    Some(out)
}

fn parse_hex_ipv4(hex: &str) -> Option<IpAddr> {
    let v = u32::from_str_radix(hex, 16).ok()?;
    Some(IpAddr::V4(Ipv4Addr::from(v.to_le_bytes())))
}

fn parse_hex_ipv6(hex: &str) -> Option<IpAddr> {
    if hex.len() != 32 {
        return None;
    }
    let mut bytes = [0u8; 16];
    for i in 0..4 {
        let word = u32::from_str_radix(&hex[i * 8..(i + 1) * 8], 16).ok()?;
        bytes[i * 4..(i + 1) * 4].copy_from_slice(&word.to_le_bytes());
    }
    Some(IpAddr::V6(Ipv6Addr::from(bytes)))
}

fn tcp_state_name(hex: &str) -> String {
    match hex {
        "01" => "ESTABLISHED",
        "02" => "SYN_SENT",
        "03" => "SYN_RECV",
        "04" => "FIN_WAIT1",
        "05" => "FIN_WAIT2",
        "06" => "TIME_WAIT",
        "07" => "CLOSE",
        "08" => "CLOSE_WAIT",
        "09" => "LAST_ACK",
        "0A" => "LISTEN",
        "0B" => "CLOSING",
        _ => "UNKNOWN",
    }
    .to_owned()
}

fn parse_proc_net(path: &str, proto: SocketProto, v6: bool, out: &mut Vec<OpenSocket>) {
    let Ok(text) = fs::read_to_string(path) else { return };
    for line in text.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 10 {
            continue;
        }
        let parse_ep = |s: &str| -> Option<SocketAddr> {
            let (ip_hex, port_hex) = s.split_once(':')?;
            let ip = if v6 { parse_hex_ipv6(ip_hex)? } else { parse_hex_ipv4(ip_hex)? };
            let port = u16::from_str_radix(port_hex, 16).ok()?;
            Some(SocketAddr::new(ip, port))
        };
        let (Some(local), Some(remote)) = (parse_ep(cols[1]), parse_ep(cols[2])) else { continue };
        let state = tcp_state_name(cols[3]);
        let owner_uid = cols[7].parse::<u32>().ok().map(olo_pal_core_api::process::Uid);
        let socket_id = cols[9].parse::<u64>().unwrap_or(0);
        out.push(OpenSocket { proto, local, remote, state, socket_id, owner_uid, owner_pid: None });
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemTelemetry;

impl SystemTelemetryTrait for SystemTelemetry {
    fn host_identity() -> PalResult<HostIdentity> {
        let hostname = read_trimmed("/proc/sys/kernel/hostname").unwrap_or_default();
        let os_release = read_trimmed("/proc/sys/kernel/osrelease").unwrap_or_default();
        let boot_id = read_trimmed("/proc/sys/kernel/random/boot_id");
        let machine_vendor = clean_dmi("/sys/class/dmi/id/sys_vendor");
        let machine_model = clean_dmi("/sys/class/dmi/id/product_version")
            .filter(|s| s.contains(' '))
            .or_else(|| clean_dmi("/sys/class/dmi/id/product_family").filter(|s| s.contains(' ')))
            .or_else(|| clean_dmi("/sys/class/dmi/id/product_name"))
            .or_else(|| read_trimmed("/sys/firmware/devicetree/base/model"));
        Ok(HostIdentity {
            hostname,
            os_name: "Linux".into(),
            os_release,
            boot_id,
            machine_vendor,
            machine_model,
        })
    }

    fn boot_time() -> PalResult<std::time::SystemTime> {
        let stat = fs::read_to_string("/proc/stat").map_err(PalError::from_io)?;
        for line in stat.lines() {
            if let Some(rest) = line.strip_prefix("btime ")
                && let Ok(secs) = rest.trim().parse::<u64>()
            {
                return Ok(std::time::UNIX_EPOCH + Duration::from_secs(secs));
            }
        }
        Err(PalError::NotFound)
    }

    fn uptime() -> PalResult<Duration> {
        let text = fs::read_to_string("/proc/uptime").map_err(PalError::from_io)?;
        let secs = text
            .split_whitespace()
            .next()
            .and_then(|s| s.parse::<f64>().ok())
            .ok_or_else(|| PalError::Backend("malformed /proc/uptime".into()))?;
        Ok(Duration::from_secs_f64(secs.max(0.0)))
    }

    fn load_average() -> PalResult<LoadAverage> {
        let text = fs::read_to_string("/proc/loadavg").map_err(PalError::from_io)?;
        let mut parts = text.split_whitespace();
        let one = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0.0);
        let five = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0.0);
        let fifteen = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0.0);
        let (running_threads, total_threads) = parts
            .next()
            .and_then(|s| s.split_once('/'))
            .map(|(r, t)| (r.parse::<u32>().ok(), t.parse::<u32>().ok()))
            .unwrap_or((None, None));
        Ok(LoadAverage { one, five, fifteen, running_threads, total_threads })
    }

    fn cpu_snapshot() -> PalResult<CpuSnapshot> {
        let stat = fs::read_to_string("/proc/stat").map_err(PalError::from_io)?;
        let mut total = CpuTimes::default();
        let mut cores = Vec::new();
        let mut context_switches = None;
        let mut interrupts = None;
        for line in stat.lines() {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let Some(&tag) = fields.first() else { continue };
            if tag == "cpu" {
                total = parse_cpu_times(&fields[1..]);
            } else if tag == "ctxt" {
                context_switches = fields.get(1).and_then(|s| s.parse().ok());
            } else if tag == "intr" {
                interrupts = fields.get(1).and_then(|s| s.parse().ok());
            } else if let Some(rest) = tag.strip_prefix("cpu")
                && let Ok(index) = rest.parse::<u32>()
            {
                let base = format!("/sys/devices/system/cpu/cpu{index}");
                let frequency_khz = read_trimmed(format!("{base}/cpufreq/scaling_cur_freq")).and_then(|s| s.parse().ok());
                let min_frequency_khz = read_trimmed(format!("{base}/cpufreq/cpuinfo_min_freq")).and_then(|s| s.parse().ok());
                let max_frequency_khz = read_trimmed(format!("{base}/cpufreq/cpuinfo_max_freq")).and_then(|s| s.parse().ok());
                let highest_perf = read_trimmed(format!("{base}/acpi_cppc/highest_perf")).and_then(|s| s.parse().ok());
                let package_id = read_trimmed(format!("{base}/topology/physical_package_id")).and_then(|s| s.parse().ok());
                let core_siblings = read_trimmed(format!("{base}/topology/thread_siblings_list"))
                    .map(|s| parse_cpu_list(&s))
                    .unwrap_or_default();
                let scaling_driver = read_trimmed(format!("{base}/cpufreq/scaling_driver"));
                let governor = read_trimmed(format!("{base}/cpufreq/scaling_governor"));
                let available_governors = read_trimmed(format!("{base}/cpufreq/scaling_available_governors"))
                    .map(|s| s.split_whitespace().map(str::to_owned).collect())
                    .unwrap_or_default();
                let energy_performance_preference = read_trimmed(format!("{base}/cpufreq/energy_performance_preference"));
                let thermal_throttle_count = read_trimmed(format!("{base}/thermal_throttle/core_throttle_count")).and_then(|s| s.parse().ok());
                let mut idle_states = Vec::new();
                if let Ok(rd) = fs::read_dir(format!("{base}/cpuidle")) {
                    let mut state_dirs: Vec<_> = rd.flatten().map(|e| e.path()).collect();
                    state_dirs.sort();
                    for sd in state_dirs {
                        if let Some(name) = read_trimmed(sd.join("name")) {
                            let time_us = read_trimmed(sd.join("time")).and_then(|s| s.parse().ok()).unwrap_or(0);
                            let usage = read_trimmed(sd.join("usage")).and_then(|s| s.parse().ok()).unwrap_or(0);
                            idle_states.push(CpuIdleState { name, time_us, usage });
                        }
                    }
                }
                cores.push(CpuCoreSnapshot {
                    index,
                    online: true,
                    times: parse_cpu_times(&fields[1..]),
                    frequency_khz,
                    min_frequency_khz,
                    max_frequency_khz,
                    highest_perf,
                    package_id,
                    core_siblings,
                    scaling_driver,
                    governor,
                    available_governors,
                    energy_performance_preference,
                    thermal_throttle_count,
                    idle_states,
                });
            }
        }
        let model_name = fs::read_to_string("/proc/cpuinfo").ok().and_then(|text| {
            text.lines().find_map(|l| {
                let (k, v) = l.split_once(':')?;
                matches!(k.trim(), "model name" | "Model" | "Hardware").then(|| v.trim().to_owned())
            })
        });
        Ok(CpuSnapshot { model_name, total, cores, context_switches, interrupts })
    }

    fn memory_snapshot() -> PalResult<MemorySnapshot> {
        let text = fs::read_to_string("/proc/meminfo").map_err(PalError::from_io)?;
        let mut snap = MemorySnapshot::default();
        for line in text.lines() {
            let Some((k, rest)) = line.split_once(':') else { continue };
            let kb = rest.split_whitespace().next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
            let bytes = kb.saturating_mul(1024);
            match k {
                "MemTotal" => snap.total_bytes = bytes,
                "MemAvailable" => snap.available_bytes = bytes,
                "MemFree" => snap.free_bytes = bytes,
                "Cached" => snap.cached_bytes = bytes,
                "Buffers" => snap.buffers_bytes = bytes,
                "Active" => snap.active_bytes = bytes,
                "Inactive" => snap.inactive_bytes = bytes,
                "Dirty" => snap.dirty_bytes = bytes,
                "Shmem" => snap.shmem_bytes = bytes,
                "SReclaimable" => snap.slab_reclaimable_bytes = bytes,
                "SUnreclaim" => snap.slab_unreclaimable_bytes = bytes,
                "SwapTotal" => snap.swap_total_bytes = bytes,
                "SwapFree" => snap.swap_free_bytes = bytes,
                "SwapCached" => snap.swap_cached_bytes = bytes,
                "Inactive(file)" => snap.inactive_file_bytes = Some(bytes),
                "Mapped" => snap.mapped_bytes = Some(bytes),
                _ => {}
            }
            snap.raw_counters_kb.push((k.to_owned(), kb));
        }
        if let Ok(vmstat) = fs::read_to_string("/proc/vmstat") {
            for line in vmstat.lines() {
                let Some((k, v)) = line.split_once(' ') else { continue };
                let val = v.trim().parse::<u64>().ok();
                match k {
                    "pgfault" => snap.page_faults_total = val,
                    "pgmajfault" => snap.page_faults_major = val,
                    "pswpin" => snap.swap_in_pages = val,
                    "pswpout" => snap.swap_out_pages = val,
                    _ => {}
                }
            }
            if let (Some(total), Some(major)) = (snap.page_faults_total, snap.page_faults_major) {
                snap.page_faults_minor = Some(total.saturating_sub(major));
            }
        }
        if let Ok(rd) = fs::read_dir("/sys/block") {
            for entry in rd.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !name.starts_with("zram") {
                    continue;
                }
                let dir = entry.path();
                let disk_size_bytes = read_trimmed(dir.join("disksize")).and_then(|s| s.parse().ok()).unwrap_or(0);
                if disk_size_bytes == 0 {
                    continue;
                }
                let algorithm = read_trimmed(dir.join("comp_algorithm"))
                    .and_then(|s| s.split_whitespace().find_map(|w| w.strip_prefix('[')?.strip_suffix(']').map(str::to_owned)))
                    .unwrap_or_default();
                let mm = read_trimmed(dir.join("mm_stat")).unwrap_or_default();
                let nums: Vec<u64> = mm.split_whitespace().filter_map(|s| s.parse().ok()).collect();
                snap.zram.push(ZramDevice {
                    name,
                    algorithm,
                    original_bytes: nums.first().copied().unwrap_or(0),
                    compressed_bytes: nums.get(1).copied().unwrap_or(0),
                    mem_used_bytes: nums.get(2).copied().unwrap_or(0),
                    disk_size_bytes,
                });
            }
        }
        Ok(snap)
    }

    fn pressure(resource: PressureResource) -> PalResult<Option<PressureSnapshot>> {
        let name = match resource {
            PressureResource::Cpu => "cpu",
            PressureResource::Memory => "memory",
            PressureResource::Io => "io",
            PressureResource::Irq => "irq",
        };
        let text = match fs::read_to_string(format!("/proc/pressure/{name}")) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(PalError::from_io(e)),
        };
        let mut some = None;
        let mut full = None;
        for line in text.lines() {
            if line.starts_with("some ") {
                some = parse_psi_line(line);
            } else if line.starts_with("full ") {
                full = parse_psi_line(line);
            }
        }
        // Linux /proc/pressure/irq reports only `full` (no `some` line).
        let effective_some = some.or(full);
        Ok(effective_some.map(|some| PressureSnapshot { resource, some, full }))
    }

    fn disk_io_counters() -> PalResult<Vec<DiskIoCounter>> {
        let text = fs::read_to_string("/proc/diskstats").map_err(PalError::from_io)?;
        let mut out = Vec::new();
        for line in text.lines() {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() < 13 {
                continue;
            }
            let num = |i: usize| cols[i].parse::<u64>().unwrap_or(0);
            out.push(DiskIoCounter {
                device: cols[2].to_owned(),
                reads_completed: num(3),
                read_bytes: num(5).saturating_mul(512),
                read_time_ms: num(6),
                writes_completed: num(7),
                write_bytes: num(9).saturating_mul(512),
                write_time_ms: num(10),
                io_in_progress: num(11),
                io_time_ms: num(12),
            });
        }
        Ok(out)
    }

    fn net_dev_counters() -> PalResult<Vec<NetDevCounter>> {
        let text = fs::read_to_string("/proc/net/dev").map_err(PalError::from_io)?;
        let mut out = Vec::new();
        for line in text.lines().skip(2) {
            let Some((iface, rest)) = line.split_once(':') else { continue };
            let cols: Vec<u64> = rest.split_whitespace().filter_map(|s| s.parse().ok()).collect();
            if cols.len() < 12 {
                continue;
            }
            out.push(NetDevCounter {
                interface: iface.trim().to_owned(),
                rx_bytes: cols[0],
                rx_packets: cols[1],
                rx_errors: cols[2],
                rx_drops: cols[3],
                tx_bytes: cols[8],
                tx_packets: cols[9],
                tx_errors: cols[10],
                tx_drops: cols[11],
            });
        }
        Ok(out)
    }

    fn open_sockets() -> PalResult<Vec<OpenSocket>> {
        let mut out = Vec::new();
        parse_proc_net("/proc/net/tcp", SocketProto::Tcp4, false, &mut out);
        parse_proc_net("/proc/net/tcp6", SocketProto::Tcp6, true, &mut out);
        parse_proc_net("/proc/net/udp", SocketProto::Udp4, false, &mut out);
        parse_proc_net("/proc/net/udp6", SocketProto::Udp6, true, &mut out);
        Ok(out)
    }

    fn open_unix_sockets() -> PalResult<Vec<OpenUnixSocket>> {
        let text = fs::read_to_string("/proc/net/unix").map_err(PalError::from_io)?;
        let mut out = Vec::new();
        for line in text.lines().skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() < 7 {
                continue;
            }
            let flags = u32::from_str_radix(cols[3], 16).unwrap_or(0);
            let state = u32::from_str_radix(cols[5], 16).unwrap_or(0);
            let socket_id = cols[6].parse::<u64>().unwrap_or(0);
            let path = cols.get(7).map(|s| (*s).to_owned());
            let is_listening = (flags & 0x10000) != 0 && state == 1;
            out.push(OpenUnixSocket { socket_id, path, is_listening });
        }
        Ok(out)
    }

    fn kernel_cmdline() -> PalResult<String> {
        fs::read_to_string("/proc/cmdline").map(|s| s.trim().to_owned()).map_err(PalError::from_io)
    }

    fn system_limits() -> PalResult<SystemLimits> {
        let file_nr = read_trimmed("/proc/sys/fs/file-nr");
        let (open_files_allocated, open_files_max) = file_nr
            .as_deref()
            .map(|s| {
                let mut parts = s.split_whitespace();
                let alloc = parts.next().and_then(|v| v.parse().ok());
                let _free = parts.next();
                let max = parts.next().and_then(|v| v.parse().ok());
                (alloc, max)
            })
            .unwrap_or((None, None));
        let max_user_watches = read_trimmed("/proc/sys/fs/inotify/max_user_watches").and_then(|s| s.parse().ok());
        let max_user_instances = read_trimmed("/proc/sys/fs/inotify/max_user_instances").and_then(|s| s.parse().ok());
        let overflow_uid = read_trimmed("/proc/sys/kernel/overflowuid").and_then(|s| s.parse().ok());
        Ok(SystemLimits { open_files_allocated, open_files_max, max_user_watches, max_user_instances, overflow_uid })
    }

    fn vm_writeback_stats() -> PalResult<VmWritebackStats> {
        let text = fs::read_to_string("/proc/vmstat").map_err(PalError::from_io)?;
        let mut out = VmWritebackStats::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once(' ') else { continue };
            let val = v.trim().parse::<u64>().unwrap_or(0);
            match k {
                "nr_dirty" => out.dirty_pages = val,
                "nr_writeback" => out.writeback_pages = val,
                "nr_dirty_threshold" => out.dirty_threshold_pages = val,
                "nr_dirty_background_threshold" => out.dirty_background_threshold_pages = val,
                _ => {}
            }
        }
        Ok(out)
    }

    fn irq_count(name: &str) -> PalResult<Option<u64>> {
        let text = fs::read_to_string("/proc/interrupts").map_err(PalError::from_io)?;
        let mut total = 0u64;
        let mut found = false;
        for line in text.lines().skip(1) {
            if !line.split_whitespace().any(|tok| tok == name) {
                continue;
            }
            let Some((_, rest)) = line.split_once(':') else { continue };
            let sum: u64 = rest
                .split_whitespace()
                .take_while(|t| t.bytes().all(|b| b.is_ascii_digit()))
                .filter_map(|t| t.parse::<u64>().ok())
                .sum();
            total = total.saturating_add(sum);
            found = true;
        }
        Ok(found.then_some(total))
    }

    fn package_thermal_throttle() -> PalResult<Option<(u64, u64)>> {
        let count = read_trimmed("/sys/devices/system/cpu/cpu0/thermal_throttle/package_throttle_count")
            .and_then(|s| s.parse::<u64>().ok());
        let ms = read_trimmed("/sys/devices/system/cpu/cpu0/thermal_throttle/package_throttle_total_time_ms")
            .and_then(|s| s.parse::<u64>().ok());
        Ok(match (count, ms) {
            (Some(c), Some(t)) => Some((c, t)),
            (Some(c), None) => Some((c, 0)),
            _ => None,
        })
    }

    fn read_sysctl(key: &str) -> PalResult<Option<String>> {
        if key.is_empty() || key.contains("..") || key.starts_with('/') {
            return Err(PalError::InvalidInput("invalid sysctl key".into()));
        }
        let rel = key.replace('.', "/");
        let path = Path::new("/proc/sys").join(rel);
        match fs::read_to_string(path) {
            Ok(s) => Ok(Some(s.trim().to_owned())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(PalError::from_io(e)),
        }
    }

    fn write_sysctl(key: &str, value: &str) -> PalResult<()> {
        if key.is_empty() || key.contains("..") || key.starts_with('/') {
            return Err(PalError::InvalidInput("invalid sysctl key".into()));
        }
        let rel = key.replace('.', "/");
        let path = Path::new("/proc/sys").join(rel);
        fs::write(path, value.as_bytes()).map_err(PalError::from_io)
    }

    fn set_cpu_policy_governor(policy: u32, governor: &str) -> PalResult<()> {
        let path = format!("/sys/devices/system/cpu/cpufreq/policy{policy}/scaling_governor");
        fs::write(path, governor.as_bytes()).map_err(PalError::from_io)
    }

    fn swap_devices() -> PalResult<Vec<SwapDeviceInfo>> {
        let text = fs::read_to_string("/proc/swaps").map_err(PalError::from_io)?;
        let mut out = Vec::new();
        for line in text.lines().skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() < 5 {
                continue;
            }
            let path = cols[0].to_owned();
            let device_name = path.strip_prefix("/dev/").unwrap_or(&path).to_owned();
            let is_zram = device_name.starts_with("zram");
            out.push(SwapDeviceInfo {
                path,
                device_name,
                is_zram,
                kind: cols[1].to_owned(),
                size_bytes: cols[2].parse::<u64>().unwrap_or(0).saturating_mul(1024),
                used_bytes: cols[3].parse::<u64>().unwrap_or(0).saturating_mul(1024),
                priority: cols[4].parse::<i32>().unwrap_or(0),
            });
        }
        Ok(out)
    }
}

#[derive(Debug)]
pub struct PressureWatcher {
    file: File,
}

impl PressureWatcherTrait for PressureWatcher {
    fn watch_memory(stall: Duration, window: Duration) -> PalResult<Self> {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open("/proc/pressure/memory")
            .map_err(PalError::from_io)?;
        file.write_all(format!("some {} {}\0", stall.as_micros(), window.as_micros()).as_bytes())
            .map_err(PalError::from_io)?;
        Ok(Self { file })
    }

    fn wait_trigger(&self, timeout: Option<Duration>) -> PalResult<bool> {
        let ms = match timeout {
            None => -1,
            Some(d) => d.as_millis().min(libc::c_int::MAX as u128) as libc::c_int,
        };
        let mut pfd = libc::pollfd { fd: self.file.as_raw_fd(), events: libc::POLLPRI, revents: 0 };
        loop {
            // SAFETY: pfd points to a valid pollfd struct.
            let n = unsafe { libc::poll(&mut pfd, 1, ms) };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(PalError::from_io(err));
            }
            if n == 0 {
                return Ok(false);
            }
            if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                return Err(PalError::Backend("memory pressure trigger closed".into()));
            }
            return Ok(pfd.revents & libc::POLLPRI != 0);
        }
    }

    fn into_file(self) -> PalResult<File> {
        Ok(self.file)
    }
}
