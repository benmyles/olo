//! Linux `/proc` and `pidfd` implementation of `olo_pal_core_api::process`.

use std::{
    collections::HashSet,
    ffi::{CStr, CString, OsStr, OsString},
    fs, io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::OnceLock,
    time::Duration,
};

use olo_pal_core_api::{
    PalError, PalResult,
    process::{
        BlockedSyscall, ContextSwitches, DrmClientUsage, ExecutableInfo, FileLockInfo, Gid,
        MemoryMapRegion, OpenFileInfo, Pid, ProcessCapabilities,
        ProcessControl as ProcessControlTrait, ProcessExecWatcher as ProcessExecWatcherTrait,
        ProcessHandle as ProcessHandleTrait, ProcessInspector as ProcessInspectorTrait, ProcessIo,
        ProcessLimits, ProcessMemory, ProcessState, ProcessSummary, ProcessToken, Signal,
        ThreadInfo, Tid, Uid, WaitOutcome,
    },
};

use crate::{last_os_err, signal_to_raw};

fn clock_ticks_per_sec() -> u64 {
    static TICKS: OnceLock<u64> = OnceLock::new();
    *TICKS.get_or_init(|| {
        // SAFETY: sysconf(_SC_CLK_TCK) has no preconditions.
        let v = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        if v > 0 { v as u64 } else { 100 }
    })
}

fn page_size() -> u64 {
    static PAGE: OnceLock<u64> = OnceLock::new();
    *PAGE.get_or_init(|| {
        // SAFETY: sysconf(_SC_PAGESIZE) has no preconditions.
        let v = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        if v > 0 { v as u64 } else { 4096 }
    })
}

fn ticks_to_duration(ticks: u64) -> Duration {
    let hz = clock_ticks_per_sec();
    let secs = ticks / hz;
    let rem = ticks % hz;
    let nanos = (rem as u128 * 1_000_000_000u128 / hz as u128) as u32;
    Duration::new(secs, nanos)
}

fn parse_state(ch: char) -> ProcessState {
    match ch {
        'R' => ProcessState::Running,
        'S' => ProcessState::Sleeping,
        'D' => ProcessState::DiskSleep,
        'T' => ProcessState::Stopped,
        't' => ProcessState::TracingStop,
        'Z' => ProcessState::Zombie,
        'X' | 'x' => ProcessState::Dead,
        'I' => ProcessState::Idle,
        _ => ProcessState::Unknown,
    }
}

struct ParsedStat {
    comm: String,
    state: ProcessState,
    ppid: u32,
    pgrp: u32,
    session: u32,
    tty_nr: u64,
    flags: u64,
    utime: u64,
    stime: u64,
    nice: i32,
    threads: u32,
    starttime: u64,
    vsize: u64,
    rss_pages: u64,
    processor: Option<u32>,
}

fn parse_stat_bytes(stat: &[u8]) -> Option<ParsedStat> {
    let open = stat.iter().position(|&b| b == b'(')?;
    let close = stat.iter().rposition(|&b| b == b')')?;
    if close <= open || close + 2 > stat.len() {
        return None;
    }
    let comm = String::from_utf8_lossy(&stat[open + 1..close]).into_owned();
    let rest = String::from_utf8_lossy(&stat[close + 2..]);
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // Fields after ')': 0=state, 1=ppid, 2=pgrp, 3=session, 4=tty_nr, 6=flags, 11=utime, 12=stime, 16=nice, 17=threads, 19=starttime, 20=vsize, 21=rss, 36=processor
    if fields.len() < 22 {
        return None;
    }
    let state = fields[0].chars().next().map(parse_state).unwrap_or(ProcessState::Unknown);
    let ppid = fields[1].parse::<i32>().ok().unwrap_or(0).max(0) as u32;
    let pgrp = fields[2].parse::<i32>().ok().unwrap_or(0).max(0) as u32;
    let session = fields[3].parse::<i32>().ok().unwrap_or(0).max(0) as u32;
    let tty_nr = fields[4].parse::<i64>().ok().unwrap_or(0).max(0) as u64;
    let flags = fields[6].parse::<u64>().unwrap_or(0);
    let utime = fields[11].parse::<u64>().unwrap_or(0);
    let stime = fields[12].parse::<u64>().unwrap_or(0);
    let nice = fields[16].parse::<i32>().unwrap_or(0);
    let threads = fields[17].parse::<u32>().unwrap_or(1);
    let starttime = fields[19].parse::<u64>().unwrap_or(0);
    let vsize = fields[20].parse::<u64>().unwrap_or(0);
    let rss_pages = fields[21].parse::<i64>().unwrap_or(0).max(0) as u64;
    let processor = fields.get(36).and_then(|s| s.parse::<u32>().ok());
    Some(ParsedStat { comm, state, ppid, pgrp, session, tty_nr, flags, utime, stime, nice, threads, starttime, vsize, rss_pages, processor })
}

fn parse_exe_link(path: PathBuf) -> ExecutableInfo {
    let bytes = path.as_os_str().as_bytes();
    const SUFFIX: &[u8] = b" (deleted)";
    if let Some(trimmed) = bytes.strip_suffix(SUFFIX) {
        ExecutableInfo { path: PathBuf::from(OsStr::from_bytes(trimmed)), deleted: true }
    } else {
        ExecutableInfo { path, deleted: false }
    }
}

fn parse_size_bytes(val: &str) -> u64 {
    let mut parts = val.split_whitespace();
    let num = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    match parts.next() {
        Some("KiB" | "kB") => num.saturating_mul(1024),
        Some("MiB" | "MB") => num.saturating_mul(1024 * 1024),
        Some("GiB" | "GB") => num.saturating_mul(1024 * 1024 * 1024),
        _ => num,
    }
}

fn read_uids_from_status(pid: Pid) -> Option<(Uid, Uid)> {
    let text = fs::read_to_string(format!("/proc/{}/status", pid.0)).ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            let mut it = rest.split_whitespace();
            let real = it.next()?.parse::<u32>().ok()?;
            let eff = it.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(real);
            return Some((Uid(real), Uid(eff)));
        }
    }
    None
}

#[derive(Debug, Default, Clone, Copy)]
pub struct ProcessInspector;

impl ProcessInspectorTrait for ProcessInspector {
    fn current_pid() -> Pid {
        Pid(std::process::id())
    }

    fn parent_pid() -> Pid {
        // SAFETY: getppid has no preconditions.
        Pid(unsafe { libc::getppid() }.max(0) as u32)
    }

    fn current_uid() -> Uid {
        // SAFETY: getuid has no preconditions.
        Uid(unsafe { libc::getuid() })
    }

    fn effective_uid() -> Uid {
        // SAFETY: geteuid has no preconditions.
        Uid(unsafe { libc::geteuid() })
    }

    fn current_gid() -> Gid {
        // SAFETY: getgid has no preconditions.
        Gid(unsafe { libc::getgid() })
    }

    fn current_tid() -> Tid {
        // SAFETY: gettid has no preconditions.
        Tid(unsafe { libc::gettid() }.max(0) as u32)
    }

    fn is_alive(pid: Pid) -> bool {
        if pid.0 == 0 {
            return false;
        }
        Path::new(&format!("/proc/{}", pid.0)).exists()
    }

    fn token(pid: Pid) -> PalResult<ProcessToken> {
        let stat = fs::read(format!("/proc/{}/stat", pid.0)).map_err(PalError::from_io)?;
        let parsed = parse_stat_bytes(&stat).ok_or_else(|| PalError::Backend("malformed proc stat".into()))?;
        Ok(ProcessToken { pid, start_id: parsed.starttime })
    }

    fn list_pids() -> PalResult<Vec<Pid>> {
        let mut out = Vec::new();
        for entry in fs::read_dir("/proc").map_err(PalError::from_io)? {
            let Ok(entry) = entry else { continue };
            if let Some(name) = entry.file_name().to_str()
                && let Ok(pid) = name.parse::<u32>()
            {
                out.push(Pid(pid));
            }
        }
        Ok(out)
    }

    fn name(pid: Pid) -> PalResult<String> {
        let bytes = fs::read(format!("/proc/{}/comm", pid.0)).map_err(PalError::from_io)?;
        let s = String::from_utf8_lossy(&bytes);
        Ok(s.trim_end_matches('\n').to_owned())
    }

    fn summary(pid: Pid) -> PalResult<ProcessSummary> {
        let stat = fs::read(format!("/proc/{}/stat", pid.0)).map_err(PalError::from_io)?;
        let parsed = parse_stat_bytes(&stat).ok_or_else(|| PalError::Backend("malformed proc stat".into()))?;
        let (uid, effective_uid) = read_uids_from_status(pid).unwrap_or((Uid(0), Uid(0)));
        const PF_KTHREAD: u64 = 0x0020_0000;
        let is_kernel_thread = (parsed.flags & PF_KTHREAD) != 0 || parsed.vsize == 0;
        Ok(ProcessSummary {
            token: ProcessToken { pid, start_id: parsed.starttime },
            parent: (parsed.ppid != 0).then_some(Pid(parsed.ppid)),
            pgrp: Pid(parsed.pgrp),
            session: Pid(parsed.session),
            uid,
            effective_uid,
            name: parsed.comm,
            state: parsed.state,
            nice: parsed.nice,
            threads: parsed.threads,
            cpu_user: ticks_to_duration(parsed.utime),
            cpu_system: ticks_to_duration(parsed.stime),
            started_since_boot: Some(ticks_to_duration(parsed.starttime)),
            rss_bytes: parsed.rss_pages.saturating_mul(page_size()),
            is_kernel_thread,
            last_cpu: parsed.processor,
            tty_nr: parsed.tty_nr,
        })
    }

    fn executable(pid: Pid) -> PalResult<ExecutableInfo> {
        let link = fs::read_link(format!("/proc/{}/exe", pid.0)).map_err(PalError::from_io)?;
        Ok(parse_exe_link(link))
    }

    fn current_executable() -> PalResult<ExecutableInfo> {
        let link = fs::read_link("/proc/self/exe").map_err(PalError::from_io)?;
        Ok(parse_exe_link(link))
    }

    fn executable_identity(pid: Pid) -> PalResult<olo_pal_core_api::fs::FileIdentity> {
        use std::os::unix::fs::MetadataExt;
        let meta = fs::metadata(format!("/proc/{}/exe", pid.0)).map_err(PalError::from_io)?;
        Ok(olo_pal_core_api::fs::FileIdentity { device: meta.dev(), inode: meta.ino() })
    }

    fn current_executable_identity() -> PalResult<olo_pal_core_api::fs::FileIdentity> {
        use std::os::unix::fs::MetadataExt;
        let meta = fs::metadata("/proc/self/exe").map_err(PalError::from_io)?;
        Ok(olo_pal_core_api::fs::FileIdentity { device: meta.dev(), inode: meta.ino() })
    }

    fn working_dir(pid: Pid) -> PalResult<PathBuf> {
        fs::read_link(format!("/proc/{}/cwd", pid.0)).map_err(PalError::from_io)
    }

    fn command_line(pid: Pid) -> PalResult<Vec<OsString>> {
        let bytes = fs::read(format!("/proc/{}/cmdline", pid.0)).map_err(PalError::from_io)?;
        if bytes.is_empty() {
            return Ok(Vec::new());
        }
        let mut parts: Vec<OsString> = bytes
            .split(|&b| b == 0)
            .map(|slice| OsStr::from_bytes(slice).to_owned())
            .collect();
        if parts.last().is_some_and(|s| s.is_empty()) {
            parts.pop();
        }
        Ok(parts)
    }

    fn environment(pid: Pid) -> PalResult<Vec<(OsString, OsString)>> {
        let bytes = fs::read(format!("/proc/{}/environ", pid.0)).map_err(PalError::from_io)?;
        let mut out = Vec::new();
        for entry in bytes.split(|&b| b == 0) {
            if entry.is_empty() {
                continue;
            }
            if let Some(eq) = entry.iter().position(|&b| b == b'=') {
                let k = OsStr::from_bytes(&entry[..eq]).to_owned();
                let v = OsStr::from_bytes(&entry[eq + 1..]).to_owned();
                out.push((k, v));
            }
        }
        Ok(out)
    }

    fn direct_children(pid: Pid) -> PalResult<Vec<Pid>> {
        let task_dir = format!("/proc/{}/task", pid.0);
        let mut kids = Vec::new();
        let mut seen = HashSet::new();
        let mut used_children_file = true;
        // Two passes guard against proc_pid_task(5) `children` omissions when a sibling exits mid-read.
        for _ in 0..2 {
            let rd = match fs::read_dir(&task_dir) {
                Ok(rd) => rd,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(kids),
                Err(e) => return Err(PalError::from_io(e)),
            };
            for entry in rd.flatten() {
                let tid_path = entry.path();
                let children_path = tid_path.join("children");
                match fs::read_to_string(&children_path) {
                    Ok(text) => {
                        for tok in text.split_whitespace() {
                            if let Ok(cpid) = tok.parse::<u32>()
                                && seen.insert(cpid)
                            {
                                kids.push(Pid(cpid));
                            }
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        if tid_path.exists() {
                            used_children_file = false;
                            break;
                        }
                    }
                    Err(_) => {
                        used_children_file = false;
                        break;
                    }
                }
            }
            if !used_children_file {
                break;
            }
        }
        if used_children_file {
            return Ok(kids);
        }
        // Fallback when CONFIG_PROC_CHILDREN is disabled.
        let mut fallback = Vec::new();
        for other in Self::list_pids()? {
            if let Ok(s) = Self::summary(other)
                && s.parent == Some(pid)
            {
                fallback.push(other);
            }
        }
        Ok(fallback)
    }

    fn memory(pid: Pid) -> PalResult<ProcessMemory> {
        let statm = fs::read_to_string(format!("/proc/{}/statm", pid.0)).map_err(PalError::from_io)?;
        let nums: Vec<u64> = statm.split_whitespace().filter_map(|s| s.parse().ok()).collect();
        let ps = page_size();
        let virtual_bytes = nums.first().copied().unwrap_or(0).saturating_mul(ps);
        let rss_bytes = nums.get(1).copied().unwrap_or(0).saturating_mul(ps);
        let shared_bytes = nums.get(2).copied().unwrap_or(0).saturating_mul(ps);
        let mut anon_rss_bytes = None;
        let mut peak_rss_bytes = None;
        let mut swap_bytes = None;
        if let Ok(status) = fs::read_to_string(format!("/proc/{}/status", pid.0)) {
            for line in status.lines() {
                if let Some(rest) = line.strip_prefix("RssAnon:")
                    && let Some(kb) = rest.split_whitespace().next().and_then(|s| s.parse::<u64>().ok())
                {
                    anon_rss_bytes = Some(kb.saturating_mul(1024));
                } else if let Some(rest) = line.strip_prefix("VmHWM:")
                    && let Some(kb) = rest.split_whitespace().next().and_then(|s| s.parse::<u64>().ok())
                {
                    peak_rss_bytes = Some(kb.saturating_mul(1024));
                } else if let Some(rest) = line.strip_prefix("VmSwap:")
                    && let Some(kb) = rest.split_whitespace().next().and_then(|s| s.parse::<u64>().ok())
                {
                    swap_bytes = Some(kb.saturating_mul(1024));
                }
            }
        }
        let mut pss_bytes = None;
        let mut pss_anon_bytes = None;
        let mut pss_file_bytes = None;
        let mut pss_shmem_bytes = None;
        if let Ok(rollup) = fs::read_to_string(format!("/proc/{}/smaps_rollup", pid.0)) {
            for line in rollup.lines() {
                let kb = |prefix: &str| {
                    line.strip_prefix(prefix)
                        .and_then(|r| r.split_whitespace().next())
                        .and_then(|s| s.parse::<u64>().ok())
                        .map(|k| k.saturating_mul(1024))
                };
                if let Some(v) = kb("Pss:") { pss_bytes = Some(v); }
                else if let Some(v) = kb("Pss_Anon:") { pss_anon_bytes = Some(v); }
                else if let Some(v) = kb("Pss_File:") { pss_file_bytes = Some(v); }
                else if let Some(v) = kb("Pss_Shmem:") { pss_shmem_bytes = Some(v); }
            }
        }
        Ok(ProcessMemory {
            rss_bytes,
            virtual_bytes,
            shared_bytes,
            anon_rss_bytes,
            peak_rss_bytes,
            private_dirty_bytes: None,
            swap_bytes,
            pss_bytes,
            pss_anon_bytes,
            pss_file_bytes,
            pss_shmem_bytes,
        })
    }

    fn io(pid: Pid) -> PalResult<ProcessIo> {
        let text = fs::read_to_string(format!("/proc/{}/io", pid.0)).map_err(PalError::from_io)?;
        let mut out = ProcessIo::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once(':') else { continue };
            let val = v.trim().parse::<u64>().unwrap_or(0);
            match k {
                "rchar" => out.syscr_bytes = val,
                "wchar" => out.syscw_bytes = val,
                "read_bytes" => out.read_bytes = val,
                "write_bytes" => out.write_bytes = val,
                _ => {}
            }
        }
        Ok(out)
    }

    fn context_switches(pid: Pid) -> PalResult<ContextSwitches> {
        let text = fs::read_to_string(format!("/proc/{}/status", pid.0)).map_err(PalError::from_io)?;
        let mut out = ContextSwitches::default();
        for line in text.lines() {
            if let Some(v) = line.strip_prefix("voluntary_ctxt_switches:") {
                out.voluntary = v.trim().parse().unwrap_or(0);
            } else if let Some(v) = line.strip_prefix("nonvoluntary_ctxt_switches:") {
                out.nonvoluntary = v.trim().parse().unwrap_or(0);
            }
        }
        Ok(out)
    }

    fn all_thread_context_switches(pid: Pid) -> PalResult<ContextSwitches> {
        let rd = fs::read_dir(format!("/proc/{}/task", pid.0)).map_err(PalError::from_io)?;
        let mut out = ContextSwitches::default();
        for entry in rd.flatten() {
            let Ok(text) = fs::read_to_string(entry.path().join("status")) else { continue };
            for line in text.lines() {
                if let Some(v) = line.strip_prefix("voluntary_ctxt_switches:") {
                    out.voluntary = out.voluntary.saturating_add(v.trim().parse().unwrap_or(0));
                } else if let Some(v) = line.strip_prefix("nonvoluntary_ctxt_switches:") {
                    out.nonvoluntary = out.nonvoluntary.saturating_add(v.trim().parse().unwrap_or(0));
                }
            }
        }
        Ok(out)
    }

    fn process_of_thread(tid: Tid) -> PalResult<Pid> {
        let text = fs::read_to_string(format!("/proc/{}/status", tid.0)).map_err(PalError::from_io)?;
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("Tgid:")
                && let Ok(tgid) = rest.trim().parse::<u32>()
            {
                return Ok(Pid(tgid));
            }
        }
        Err(PalError::NotFound)
    }

    fn current_umask() -> PalResult<u32> {
        let text = fs::read_to_string("/proc/self/status").map_err(PalError::from_io)?;
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("Umask:")
                && let Ok(mask) = u32::from_str_radix(rest.trim(), 8)
            {
                return Ok(mask);
            }
        }
        Err(PalError::NotFound)
    }

    fn threads(pid: Pid) -> PalResult<Vec<ThreadInfo>> {
        let rd = fs::read_dir(format!("/proc/{}/task", pid.0)).map_err(PalError::from_io)?;
        let mut out = Vec::new();
        for entry in rd.flatten() {
            let Some(tid) = entry.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            let p = entry.path();
            let Ok(stat) = fs::read(p.join("stat")) else { continue };
            let Some(parsed) = parse_stat_bytes(&stat) else { continue };
            let wait_channel = fs::read_to_string(p.join("wchan"))
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty() && s != "0");
            out.push(ThreadInfo {
                tid: Tid(tid),
                name: parsed.comm,
                state: parsed.state,
                nice: parsed.nice,
                cpu_user: ticks_to_duration(parsed.utime),
                cpu_system: ticks_to_duration(parsed.stime),
                wait_channel,
                last_cpu: parsed.processor,
            });
        }
        Ok(out)
    }

    fn open_files(pid: Pid) -> PalResult<Vec<OpenFileInfo>> {
        let rd = fs::read_dir(format!("/proc/{}/fd", pid.0)).map_err(PalError::from_io)?;
        let mut out = Vec::new();
        for entry in rd.flatten() {
            let Some(fd) = entry.file_name().to_str().and_then(|s| s.parse::<i32>().ok()) else {
                continue;
            };
            let Ok(target) = fs::read_link(entry.path()) else { continue };
            let socket_id = target
                .to_str()
                .and_then(|s| s.strip_prefix("socket:[")?.strip_suffix(']')?.parse::<u64>().ok());
            let is_tty = target.starts_with("/dev/pts/") || target.starts_with("/dev/tty");
            out.push(OpenFileInfo { fd, target, socket_id, is_tty });
        }
        Ok(out)
    }

    fn open_file_count(pid: Pid) -> PalResult<usize> {
        let rd = fs::read_dir(format!("/proc/{}/fd", pid.0)).map_err(PalError::from_io)?;
        Ok(rd.filter_map(Result::ok).count())
    }

    fn service_group(pid: Pid) -> PalResult<Option<String>> {
        let text = fs::read_to_string(format!("/proc/{}/cgroup", pid.0)).map_err(PalError::from_io)?;
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("0::") {
                return Ok((!rest.is_empty()).then(|| rest.to_owned()));
            }
        }
        Ok(None)
    }

    fn username(uid: Uid) -> Option<String> {
        let mut pwd = std::mem::MaybeUninit::<libc::passwd>::uninit();
        let mut buf = vec![0u8; 4096];
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: getpwuid_r writes into our valid pwd and buf storage.
        let rc = unsafe {
            libc::getpwuid_r(
                uid.0,
                pwd.as_mut_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
                &mut result,
            )
        };
        if rc != 0 || result.is_null() {
            return None;
        }
        // SAFETY: result points to initialized pwd and pw_name is NUL-terminated.
        let name = unsafe { CStr::from_ptr((*result).pw_name) };
        Some(name.to_string_lossy().into_owned())
    }

    fn limits(pid: Pid) -> PalResult<ProcessLimits> {
        let text = fs::read_to_string(format!("/proc/{}/limits", pid.0)).map_err(PalError::from_io)?;
        let mut out = ProcessLimits::default();
        let parse_val = |s: &str| -> Option<u64> {
            if s.eq_ignore_ascii_case("unlimited") { Some(u64::MAX) } else { s.parse().ok() }
        };
        for line in text.lines().skip(1) {
            let (soft, hard) = if let Some(rest) = line.strip_prefix("Max open files") {
                let mut cols = rest.split_whitespace();
                (cols.next().and_then(parse_val), cols.next().and_then(parse_val))
            } else if let Some(rest) = line.strip_prefix("Max processes") {
                let mut cols = rest.split_whitespace();
                let (s, h) = (cols.next().and_then(parse_val), cols.next().and_then(parse_val));
                out.max_processes_soft = s;
                out.max_processes_hard = h;
                continue;
            } else if let Some(rest) = line.strip_prefix("Max locked memory") {
                let mut cols = rest.split_whitespace();
                let (s, h) = (cols.next().and_then(parse_val), cols.next().and_then(parse_val));
                out.locked_memory_soft = s;
                out.locked_memory_hard = h;
                continue;
            } else if let Some(rest) = line.strip_prefix("Max realtime timeout") {
                let mut cols = rest.split_whitespace();
                let (s, h) = (cols.next().and_then(parse_val), cols.next().and_then(parse_val));
                out.rt_time_soft_us = s;
                out.rt_time_hard_us = h;
                continue;
            } else {
                continue;
            };
            out.open_files_soft = soft;
            out.open_files_hard = hard;
        }
        Ok(out)
    }

    fn oom_score_adj(pid: Pid) -> PalResult<Option<i32>> {
        match fs::read_to_string(format!("/proc/{}/oom_score_adj", pid.0)) {
            Ok(s) => Ok(s.trim().parse::<i32>().ok()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(PalError::from_io(e)),
        }
    }

    fn no_new_privs(pid: Pid) -> PalResult<Option<bool>> {
        let text = fs::read_to_string(format!("/proc/{}/status", pid.0)).map_err(PalError::from_io)?;
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("NoNewPrivs:") {
                return Ok(Some(rest.trim() == "1"));
            }
        }
        Ok(None)
    }

    fn root_dir(pid: Pid) -> PalResult<PathBuf> {
        fs::read_link(format!("/proc/{}/root", pid.0)).map_err(PalError::from_io)
    }

    fn open_current_executable() -> PalResult<std::fs::File> {
        std::fs::File::open("/proc/self/exe").map_err(PalError::from_io)
    }

    fn open_executable(pid: Pid) -> PalResult<std::fs::File> {
        std::fs::File::open(format!("/proc/{}/exe", pid.0)).map_err(PalError::from_io)
    }

    fn file_locks() -> PalResult<Vec<FileLockInfo>> {
        let text = fs::read_to_string("/proc/locks").map_err(PalError::from_io)?;
        let mut out = Vec::new();
        for line in text.lines() {
            // Held: "1: FLOCK  ADVISORY  WRITE 1234 00:1a:56789 0 EOF"
            // Waiting: "1: -> FLOCK  ADVISORY  WRITE 1234 00:1a:56789 0 EOF"
            let cols: Vec<&str> = line.split_whitespace().collect();
            let (is_waiting, off) = if cols.get(1) == Some(&"->") { (true, 1) } else { (false, 0) };
            if cols.len() < 6 + off {
                continue;
            }
            let is_write = cols[3 + off].eq_ignore_ascii_case("WRITE");
            let pid = cols[4 + off].parse::<i32>().ok().filter(|&p| p > 0).map(|p| Pid(p as u32));
            let mut parts = cols[5 + off].split(':');
            let (Some(maj), Some(min), Some(ino)) = (parts.next(), parts.next(), parts.next()) else {
                continue;
            };
            let (Ok(dev_major), Ok(dev_minor), Ok(inode)) = (
                u32::from_str_radix(maj, 16),
                u32::from_str_radix(min, 16),
                ino.parse::<u64>(),
            ) else {
                continue;
            };
            out.push(FileLockInfo { pid, dev_major, dev_minor, inode, is_write, is_waiting });
        }
        Ok(out)
    }

    fn capabilities(pid: Pid) -> PalResult<ProcessCapabilities> {
        let text = fs::read_to_string(format!("/proc/{}/status", pid.0)).map_err(PalError::from_io)?;
        let mut out = ProcessCapabilities::default();
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("CapEff:") {
                out.effective = u64::from_str_radix(rest.trim(), 16).unwrap_or(0);
            } else if let Some(rest) = line.strip_prefix("CapPrm:") {
                out.permitted = u64::from_str_radix(rest.trim(), 16).unwrap_or(0);
            }
        }
        Ok(out)
    }

    fn memory_maps(pid: Pid) -> PalResult<Vec<MemoryMapRegion>> {
        let text = fs::read_to_string(format!("/proc/{}/maps", pid.0)).map_err(PalError::from_io)?;
        let mut out = Vec::new();
        for line in text.lines() {
            let mut parts = line.splitn(6, char::is_whitespace).filter(|s| !s.is_empty());
            let Some(range) = parts.next() else { continue };
            let Some((start_s, end_s)) = range.split_once('-') else { continue };
            let (Ok(start), Ok(end)) = (u64::from_str_radix(start_s, 16), u64::from_str_radix(end_s, 16)) else {
                continue;
            };
            let perms = parts.next().unwrap_or("").to_owned();
            // Skip offset, dev, inode
            let _ = (parts.next(), parts.next(), parts.next());
            let path = parts.next().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
            out.push(MemoryMapRegion { start, end, perms, path });
        }
        Ok(out)
    }

    fn blocked_syscall(pid: Pid) -> PalResult<Option<BlockedSyscall>> {
        let text = match fs::read_to_string(format!("/proc/{}/syscall", pid.0)) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(PalError::from_io(e)),
        };
        let t = text.trim();
        if t == "running" || t.is_empty() {
            return Ok(None);
        }
        let mut cols = t.split_whitespace();
        let Some(num) = cols.next().and_then(|s| s.parse::<i64>().ok()) else {
            return Ok(None);
        };
        let mut args = [0u64; 6];
        for slot in &mut args {
            if let Some(tok) = cols.next() {
                *slot = u64::from_str_radix(tok.trim_start_matches("0x"), 16).unwrap_or(0);
            }
        }
        Ok(Some(BlockedSyscall { number: num, args }))
    }

    fn pid_namespace_id(pid: Pid) -> PalResult<Option<String>> {
        match fs::read_link(format!("/proc/{}/ns/pid", pid.0)) {
            Ok(p) => Ok(Some(p.to_string_lossy().into_owned())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(PalError::from_io(e)),
        }
    }

    fn in_user_namespace() -> PalResult<bool> {
        let text = match fs::read_to_string("/proc/self/uid_map") {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(PalError::from_io(e)),
        };
        let lines: Vec<Vec<&str>> = text
            .lines()
            .map(|l| l.split_whitespace().collect())
            .filter(|c: &Vec<&str>| !c.is_empty())
            .collect();
        let is_init = lines.len() == 1
            && lines[0].len() >= 3
            && lines[0][0] == "0"
            && lines[0][1] == "0"
            && lines[0][2] == "4294967295";
        Ok(!is_init)
    }

    fn pidfd_target(raw_fd: i32) -> PalResult<Option<Pid>> {
        let text = fs::read_to_string(format!("/proc/self/fdinfo/{raw_fd}")).map_err(PalError::from_io)?;
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("Pid:") {
                return Ok(rest.trim().parse::<i32>().ok().filter(|&p| p > 0).map(|p| Pid(p as u32)));
            }
        }
        Ok(None)
    }

    fn service_group_pids(group_path: &str) -> PalResult<Vec<Pid>> {
        let rel = group_path.trim_start_matches('/');
        let path = Path::new("/sys/fs/cgroup").join(rel).join("cgroup.procs");
        let text = fs::read_to_string(path).map_err(PalError::from_io)?;
        Ok(text
            .lines()
            .filter_map(|l| l.trim().parse::<u32>().ok().filter(|&p| p > 0).map(Pid))
            .collect())
    }

    fn drm_clients(pid: Pid) -> PalResult<Vec<DrmClientUsage>> {
        let rd = fs::read_dir(format!("/proc/{}/fdinfo", pid.0)).map_err(PalError::from_io)?;
        let mut by_client = std::collections::BTreeMap::<(String, u64), DrmClientUsage>::new();
        for entry in rd.flatten() {
            let Ok(text) = fs::read_to_string(entry.path()) else { continue };
            if !text.contains("drm-driver:") {
                continue;
            }
            let mut driver = String::new();
            let mut client_id = 0u64;
            let mut pdev = None;
            let mut mem_resident = 0u64;
            let mut mem_total = 0u64;
            let mut engines = Vec::new();
            for line in text.lines() {
                let Some((k, v)) = line.split_once(':') else { continue };
                let k = k.trim();
                let v = v.trim();
                if k == "drm-driver" {
                    driver = v.to_owned();
                } else if k == "drm-client-id" {
                    client_id = v.parse().unwrap_or(0);
                } else if k == "drm-pdev" {
                    pdev = Some(v.to_owned());
                } else if k.starts_with("drm-resident-") || k.starts_with("drm-memory-") {
                    let bytes = parse_size_bytes(v);
                    if k.starts_with("drm-resident-") {
                        mem_resident = mem_resident.saturating_add(bytes);
                    } else {
                        mem_total = mem_total.saturating_add(bytes);
                    }
                } else if k.starts_with("drm-total-") {
                    mem_total = mem_total.saturating_add(parse_size_bytes(v));
                } else if let Some(eng) = k.strip_prefix("drm-engine-") {
                    if let Some(ns_str) = v.split_whitespace().next()
                        && let Ok(ns) = ns_str.parse::<u64>()
                    {
                        engines.push((eng.to_owned(), ns));
                    }
                }
            }
            if !driver.is_empty() {
                by_client.entry((driver.clone(), client_id)).or_insert(DrmClientUsage {
                    driver,
                    client_id,
                    pdev,
                    memory_resident_bytes: mem_resident,
                    memory_total_bytes: mem_total,
                    engine_busy_ns: engines,
                });
            }
        }
        Ok(by_client.into_values().collect())
    }

    fn command_for_current_executable() -> PalResult<std::process::Command> {
        Ok(std::process::Command::new("/proc/self/exe"))
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct ProcessControl;

impl ProcessControlTrait for ProcessControl {
    fn send_signal(pid: Pid, signal: Signal) -> PalResult<()> {
        // SAFETY: kill(2) with a valid pid and signal number.
        if unsafe { libc::kill(pid.as_i32(), signal_to_raw(signal)) } == 0 {
            Ok(())
        } else {
            Err(last_os_err())
        }
    }

    fn send_signal_group(pgid: Pid, signal: Signal) -> PalResult<()> {
        // SAFETY: negative pid targets process group pgid.
        if unsafe { libc::kill(-(pgid.as_i32()), signal_to_raw(signal)) } == 0 {
            Ok(())
        } else {
            Err(last_os_err())
        }
    }

    fn set_current_thread_name(name: &str) -> PalResult<()> {
        let truncated: String = name.chars().take(15).collect();
        let c = CString::new(truncated).map_err(|_| PalError::InvalidInput("NUL in thread name".into()))?;
        // SAFETY: PR_SET_NAME reads a NUL-terminated string up to 16 bytes.
        if unsafe { libc::prctl(libc::PR_SET_NAME, c.as_ptr(), 0, 0, 0) } == 0 {
            Ok(())
        } else {
            Err(last_os_err())
        }
    }

    fn set_oom_score_adj(pid: Pid, score: i32) -> PalResult<()> {
        let clamped = score.clamp(-1000, 1000);
        fs::write(format!("/proc/{}/oom_score_adj", pid.0), format!("{clamped}\n")).map_err(PalError::from_io)
    }

    fn realtime_signal(offset: u32) -> Option<i32> {
        let sig = libc::SIGRTMIN() + offset as libc::c_int;
        (sig <= libc::SIGRTMAX()).then_some(sig)
    }

    fn unshare_fd_table() -> PalResult<()> {
        // SAFETY: unshare(CLONE_FILES) isolates this thread's fd table.
        if unsafe { libc::unshare(libc::CLONE_FILES) } == 0 {
            Ok(())
        } else {
            Err(last_os_err())
        }
    }

    fn get_process_rlimit(pid: Pid, resource: &str) -> PalResult<(u64, u64)> {
        let res = named_rlimit_resource(resource)?;
        let mut lim = libc::rlimit64 { rlim_cur: 0, rlim_max: 0 };
        // SAFETY: prlimit64 reads limit into `lim`.
        if unsafe { libc::prlimit64(pid.as_i32(), res, std::ptr::null(), &mut lim) } == 0 {
            let cur = if lim.rlim_cur == libc::RLIM64_INFINITY { u64::MAX } else { lim.rlim_cur };
            let max = if lim.rlim_max == libc::RLIM64_INFINITY { u64::MAX } else { lim.rlim_max };
            Ok((cur, max))
        } else {
            Err(last_os_err())
        }
    }

    fn set_process_rlimit(pid: Pid, resource: &str, soft: Option<u64>, hard: Option<u64>) -> PalResult<()> {
        let res = named_rlimit_resource(resource)?;
        let lim = libc::rlimit64 {
            rlim_cur: soft.filter(|&v| v != u64::MAX).unwrap_or(libc::RLIM64_INFINITY),
            rlim_max: hard.filter(|&v| v != u64::MAX).unwrap_or(libc::RLIM64_INFINITY),
        };
        // SAFETY: prlimit64 reads `lim`.
        if unsafe { libc::prlimit64(pid.as_i32(), res, &lim, std::ptr::null_mut()) } == 0 {
            Ok(())
        } else {
            Err(last_os_err())
        }
    }
}

#[cfg(target_env = "gnu")]
type NamedRlimit = libc::__rlimit_resource_t;
#[cfg(not(target_env = "gnu"))]
type NamedRlimit = libc::c_int;

fn named_rlimit_resource(name: &str) -> PalResult<NamedRlimit> {
    Ok(match name {
        "cpu" => libc::RLIMIT_CPU,
        "fsize" => libc::RLIMIT_FSIZE,
        "data" => libc::RLIMIT_DATA,
        "stack" => libc::RLIMIT_STACK,
        "core" => libc::RLIMIT_CORE,
        "rss" => libc::RLIMIT_RSS,
        "nproc" => libc::RLIMIT_NPROC,
        "nofile" => libc::RLIMIT_NOFILE,
        "memlock" => libc::RLIMIT_MEMLOCK,
        "as" => libc::RLIMIT_AS,
        "locks" => libc::RLIMIT_LOCKS,
        "sigpending" => libc::RLIMIT_SIGPENDING,
        "msgqueue" => libc::RLIMIT_MSGQUEUE,
        "nice" => libc::RLIMIT_NICE,
        "rtprio" => libc::RLIMIT_RTPRIO,
        "rttime" => libc::RLIMIT_RTTIME,
        _ => return Err(PalError::InvalidInput(format!("unknown rlimit resource: {name}"))),
    })
}

#[derive(Debug)]
pub struct ProcessHandle {
    fd: OwnedFd,
    pid: Pid,
}

impl ProcessHandleTrait for ProcessHandle {
    fn open(pid: Pid) -> PalResult<Self> {
        // SAFETY: pidfd_open returns a new owned fd (CLOEXEC by default) or -1.
        let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, pid.as_i32(), 0u32) } as libc::c_int;
        if raw < 0 {
            return Err(last_os_err());
        }
        // SAFETY: raw is a freshly created valid file descriptor.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        Ok(Self { fd, pid })
    }

    fn open_nonblocking(pid: Pid) -> PalResult<Self> {
        // SAFETY: pidfd_open with PIDFD_NONBLOCK.
        let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, pid.as_i32(), libc::PIDFD_NONBLOCK as libc::c_uint) } as libc::c_int;
        if raw < 0 {
            return Err(last_os_err());
        }
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        Ok(Self { fd, pid })
    }

    fn pid(&self) -> Pid {
        self.pid
    }

    fn send_signal(&self, signal: Signal) -> PalResult<()> {
        self.send_raw_signal(signal_to_raw(signal))
    }

    fn send_raw_signal(&self, sig: i32) -> PalResult<()> {
        // SAFETY: pidfd_send_signal on a live owned pidfd with null siginfo.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                self.fd.as_raw_fd(),
                sig as libc::c_int,
                std::ptr::null::<libc::siginfo_t>(),
                0u32,
            )
        };
        if rc == 0 { Ok(()) } else { Err(last_os_err()) }
    }

    fn raw_fd(&self) -> Option<i32> {
        Some(self.fd.as_raw_fd())
    }

    fn into_owned_fd(self) -> PalResult<OwnedFd> {
        Ok(self.fd)
    }

    fn wait_exit(&self, timeout: Option<Duration>) -> PalResult<WaitOutcome> {
        let ms = match timeout {
            None => -1,
            Some(d) => d.as_millis().min(libc::c_int::MAX as u128) as libc::c_int,
        };
        let mut pfd = libc::pollfd { fd: self.fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        loop {
            // SAFETY: pfd points to one valid pollfd struct for the duration of poll.
            let n = unsafe { libc::poll(&mut pfd, 1, ms) };
            if n > 0 {
                return Ok(WaitOutcome::Exited);
            }
            if n == 0 {
                return Ok(WaitOutcome::TimedOut);
            }
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(PalError::from_io(err));
        }
    }
}

#[derive(Debug)]
pub struct ProcessExecWatcher {
    socket: OwnedFd,
}

impl ProcessExecWatcher {
    const NLMSG_HEADER: usize = 16;
    const CN_HEADER: usize = 20;
    const ACKNOWLEDGED: usize = Self::NLMSG_HEADER + 12;
    const EVENT: usize = Self::NLMSG_HEADER + Self::CN_HEADER;
    const CN_IDX_PROC: u32 = 1;
    const PROC_CN_MCAST_LISTEN: u32 = 1;
    const PROC_EVENT_NONE: u32 = 0;
    const PROC_EVENT_EXEC: u32 = 2;

    fn ask(socket: &OwnedFd, events: u32, number: u32) -> io::Result<()> {
        let mut message = Vec::new();
        let length = (Self::EVENT + 8) as u32;
        for word in [length, libc::NLMSG_DONE as u32, 0, 0] {
            message.extend(word.to_ne_bytes());
        }
        for word in [Self::CN_IDX_PROC, 1, 0, number] {
            message.extend(word.to_ne_bytes());
        }
        message.extend(8u16.to_ne_bytes());
        message.extend(0u16.to_ne_bytes());
        for word in [Self::PROC_CN_MCAST_LISTEN, events] {
            message.extend(word.to_ne_bytes());
        }
        // SAFETY: valid message buffer on open netlink socket.
        if unsafe { libc::send(socket.as_raw_fd(), message.as_ptr().cast(), message.len(), 0) } < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn receive<'a>(socket: &OwnedFd, buffer: &'a mut [u8]) -> io::Result<Option<&'a [u8]>> {
        unsafe {
            let mut from: libc::sockaddr_nl = std::mem::zeroed();
            let mut size = std::mem::size_of::<libc::sockaddr_nl>() as u32;
            let read = libc::recvfrom(
                socket.as_raw_fd(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                libc::MSG_DONTWAIT,
                (&raw mut from).cast(),
                &mut size,
            );
            if read < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok((from.nl_pid == 0).then_some(&buffer[..read as usize]))
        }
    }

    fn word(message: &[u8], at: usize) -> Option<u32> {
        message.get(at..)?.first_chunk::<4>().map(|b| u32::from_ne_bytes(*b))
    }
}

impl ProcessExecWatcherTrait for ProcessExecWatcher {
    fn open() -> PalResult<Self> {
        use std::sync::atomic::{AtomicU32, Ordering};
        let of = |r: libc::c_int| if r < 0 { Err(io::Error::last_os_error()) } else { Ok(r) };
        let socket = unsafe {
            let fd = of(libc::socket(libc::AF_NETLINK, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, libc::NETLINK_CONNECTOR))
                .map_err(PalError::from_io)?;
            let socket = OwnedFd::from_raw_fd(fd);
            let mut address: libc::sockaddr_nl = std::mem::zeroed();
            address.nl_family = libc::AF_NETLINK as u16;
            address.nl_groups = Self::CN_IDX_PROC;
            of(libc::bind(socket.as_raw_fd(), (&raw const address).cast(), std::mem::size_of::<libc::sockaddr_nl>() as u32))
                .map_err(PalError::from_io)?;
            socket
        };
        static ASKED: AtomicU32 = AtomicU32::new(0);
        let number = std::process::id().wrapping_mul(1024).wrapping_add(ASKED.fetch_add(1, Ordering::Relaxed));
        Self::ask(&socket, Self::PROC_EVENT_NONE, number).map_err(PalError::from_io)?;
        let mut buffer = vec![0u8; 4096];
        loop {
            match Self::receive(&socket, &mut buffer) {
                Ok(Some(msg))
                    if Self::word(msg, Self::EVENT) == Some(Self::PROC_EVENT_NONE)
                        && Self::word(msg, Self::ACKNOWLEDGED) == Some(number.wrapping_add(1)) =>
                {
                    match Self::word(msg, Self::EVENT + 16) {
                        Some(0) => break,
                        error => return Err(PalError::from_io(io::Error::from_raw_os_error(error.unwrap_or_default() as i32))),
                    }
                }
                Ok(_) => {}
                Err(e) if matches!(e.raw_os_error(), Some(libc::ENOBUFS | libc::EINTR)) => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Err(PalError::Unsupported("process::ProcessExecWatcher")),
                Err(e) => return Err(PalError::from_io(e)),
            }
        }
        Self::ask(&socket, Self::PROC_EVENT_EXEC, 0).map_err(PalError::from_io)?;
        Ok(Self { socket })
    }

    fn raw_fd(&self) -> Option<i32> {
        Some(self.socket.as_raw_fd())
    }

    fn next_exec_pid(&self) -> PalResult<Option<Pid>> {
        let mut buffer = [0u8; 4096];
        match Self::receive(&self.socket, &mut buffer) {
            Ok(Some(msg)) if Self::word(msg, Self::EVENT) == Some(Self::PROC_EVENT_EXEC) => {
                // `process_tgid` sits at EVENT + 20 in `struct proc_event::exec`.
                Ok(Self::word(msg, Self::EVENT + 20).filter(|&p| p > 0).map(Pid))
            }
            Ok(_) => Ok(None),
            Err(e) if matches!(e.raw_os_error(), Some(libc::EAGAIN | libc::EINTR | libc::ENOBUFS)) => Ok(None),
            Err(e) => Err(PalError::from_io(e)),
        }
    }
}
