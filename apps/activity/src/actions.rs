//! What Activity Monitor can do to processes and the system: send a
//! signal, change a process's priority, the cores it may use, its limits
//! and how readily the kernel kills it when memory runs out; set a kernel
//! tunable or a CPU cluster's frequency governor. Done here when this
//! account may, else by the privileged helper (helper.rs), which runs
//! these same functions as root and only for the tunables Olo lists.

use olo_pal_core::{
    PalError,
    capabilities::{CapabilityProvider, CapabilityProviderTrait},
    process::{Pid, ProcessControl, ProcessControlTrait, ProcessInspector, ProcessInspectorTrait},
    telemetry::{SystemTelemetry, SystemTelemetryTrait},
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Action {
    Signal {
        pid: i32,
        signal: i32,
    },
    /// Every thread's nice value.
    Nice {
        pid: i32,
        nice: i32,
    },
    Affinity {
        pid: i32,
        cores: Vec<usize>,
    },
    /// A limit (`details::resource`'s name); None is unlimited.
    Limit {
        pid: i32,
        resource: String,
        soft: Option<u64>,
        hard: Option<u64>,
    },
    OomAdjust {
        pid: i32,
        value: i32,
    },
    /// One of `sample::TUNABLES`.
    Sysctl {
        name: String,
        value: String,
    },
    /// A cpufreq policy's governor (one it offers).
    Governor {
        policy: usize,
        governor: String,
    },
}

/// Why an action failed, and whether full access would do it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Refusal {
    pub message: String,
    pub needs_access: bool,
}

/// The signals the Signal menu offers: (number, name, what it asks).
pub const SIGNALS: &[(i32, &str, &str)] = &[
    (libc::SIGHUP, "SIGHUP", "Hang Up (reload)"),
    (libc::SIGINT, "SIGINT", "Interrupt"),
    (libc::SIGQUIT, "SIGQUIT", "Quit and Dump Core"),
    (libc::SIGTERM, "SIGTERM", "Terminate"),
    (libc::SIGKILL, "SIGKILL", "Kill"),
    (libc::SIGSTOP, "SIGSTOP", "Pause"),
    (libc::SIGCONT, "SIGCONT", "Continue"),
    (libc::SIGUSR1, "SIGUSR1", "User Signal 1"),
    (libc::SIGUSR2, "SIGUSR2", "User Signal 2"),
];

fn os_error(what: &str) -> Refusal {
    let err = std::io::Error::last_os_error();
    let needs_access = matches!(err.raw_os_error(), Some(libc::EPERM) | Some(libc::EACCES));
    let message = match err.raw_os_error() {
        Some(libc::ESRCH) => olo_kit::words::tr("The process has quit.").to_owned(),
        Some(libc::EPERM) | Some(libc::EACCES) => olo_kit::tr!("{} needs full access.", what),
        _ => format!("{what} failed: {err}."),
    };
    Refusal { message, needs_access }
}

/// The threads of `pid` (a priority or affinity is per thread).
fn threads(pid: i32) -> Vec<i32> {
    let mut v: Vec<i32> = u32::try_from(pid)
        .ok()
        .and_then(|p| ProcessInspector::threads(Pid(p)).ok())
        .map(|ts| ts.into_iter().map(|t| t.tid.0 as i32).collect())
        .unwrap_or_default();
    if v.is_empty() {
        v.push(pid);
    }
    v
}

impl Action {
    /// What it does, for an error ("Changing the priority of 1234").
    pub fn describe(&self) -> String {
        match self {
            Action::Signal { pid, signal } => {
                let name = SIGNALS.iter().find(|(n, ..)| n == signal).map_or("a signal", |(_, n, _)| *n);
                olo_kit::tr!("Sending {} to process {}", name, pid)
            }
            Action::Nice { pid, .. } => olo_kit::tr!("Changing the priority of process {}", pid),
            Action::Affinity { pid, .. } => olo_kit::tr!("Changing the cores process {} may use", pid),
            Action::Limit { pid, .. } => olo_kit::tr!("Changing a limit of process {}", pid),
            Action::OomAdjust { pid, .. } => olo_kit::tr!("Changing how process {} fares when memory runs out", pid),
            Action::Sysctl { name, .. } => format!("Setting {name}"),
            Action::Governor { .. } => olo_kit::words::tr("Changing the CPU governor").into(),
        }
    }

    pub fn run(&self) -> Result<(), Refusal> {
        let what = self.describe();
        match self {
            Action::Signal { pid, signal } => {
                // SAFETY: kill(2) with a pid and a signal number.
                if unsafe { libc::kill(*pid, *signal) } != 0 {
                    return Err(os_error(&what));
                }
            }
            Action::Nice { pid, nice } => {
                for tid in threads(*pid) {
                    // SAFETY: setpriority on a thread id.
                    if unsafe { libc::setpriority(libc::PRIO_PROCESS, tid as libc::id_t, (*nice).clamp(-20, 19)) } != 0 {
                        return Err(os_error(&what));
                    }
                }
            }
            Action::Affinity { pid, cores } => {
                if cores.is_empty() {
                    return Err(Refusal { message: olo_kit::words::tr("A process needs at least one core.").into(), needs_access: false });
                }
                // SAFETY: a zeroed cpu_set_t is empty; CPU_SET writes within it.
                let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
                for &c in cores.iter().filter(|&&c| c < libc::CPU_SETSIZE as usize) {
                    unsafe { libc::CPU_SET(c, &mut set) };
                }
                for tid in threads(*pid) {
                    // SAFETY: the set is ours, its size given.
                    if unsafe { libc::sched_setaffinity(tid, std::mem::size_of::<libc::cpu_set_t>(), &set) } != 0 {
                        return Err(os_error(&what));
                    }
                }
            }
            Action::Limit { pid, resource, soft, hard } => {
                let Some(r) = crate::details::resource(resource) else {
                    return Err(Refusal { message: olo_kit::tr!("There is no limit “{}”.", resource), needs_access: false });
                };
                let Ok(raw) = u32::try_from(*pid) else {
                    return Err(Refusal { message: olo_kit::words::tr("The process has quit.").into(), needs_access: false });
                };
                ProcessControl::set_process_rlimit(Pid(raw), r, *soft, *hard).map_err(|e| pal_refusal(&what, &e))?;
            }
            Action::OomAdjust { pid, value } => {
                if !CapabilityProvider::capabilities().process_oom_score {
                    return Err(Refusal { message: olo_kit::words::tr("Out-of-memory adjustment is not supported on this platform.").into(), needs_access: false });
                }
                let Ok(raw) = u32::try_from(*pid) else {
                    return Err(Refusal { message: olo_kit::words::tr("The process has quit.").into(), needs_access: false });
                };
                ProcessControl::set_oom_score_adj(Pid(raw), *value).map_err(|e| pal_refusal(&what, &e))?;
            }
            Action::Sysctl { name, value } => {
                if !CapabilityProvider::capabilities().sysctl_tuning {
                    return Err(Refusal { message: olo_kit::words::tr("Kernel tuning is not supported on this platform.").into(), needs_access: false });
                }
                if !crate::sample::TUNABLES.iter().any(|(n, _)| n == name) {
                    return Err(Refusal { message: olo_kit::tr!("Activity Monitor doesn't change {}.", name), needs_access: false });
                }
                if value.contains(['\n', '\0']) {
                    return Err(Refusal { message: olo_kit::words::tr("That isn't a value.").into(), needs_access: false });
                }
                SystemTelemetry::write_sysctl(name, value.trim()).map_err(|e| pal_refusal(&what, &e))?;
            }
            Action::Governor { policy, governor } => {
                if !CapabilityProvider::capabilities().cpu_freq_scaling {
                    return Err(Refusal { message: olo_kit::words::tr("CPU frequency scaling is not supported on this platform.").into(), needs_access: false });
                }
                let Ok(policy_u32) = u32::try_from(*policy) else {
                    return Err(Refusal { message: olo_kit::tr!("The CPU doesn't offer “{}”.", governor), needs_access: false });
                };
                let offered = SystemTelemetry::cpu_snapshot()
                    .ok()
                    .and_then(|snap| {
                        snap.cores
                            .iter()
                            .find(|c| c.index == policy_u32)
                            .or_else(|| snap.cores.first())
                            .map(|c| c.available_governors.clone())
                    })
                    .unwrap_or_default();
                if !offered.iter().any(|g| g == governor) {
                    return Err(Refusal { message: olo_kit::tr!("The CPU doesn't offer “{}”.", governor), needs_access: false });
                }
                SystemTelemetry::set_cpu_policy_governor(policy_u32, governor).map_err(|e| pal_refusal(&what, &e))?;
            }
        }
        Ok(())
    }
}

fn pal_refusal(what: &str, e: &PalError) -> Refusal {
    match e {
        PalError::PermissionDenied => Refusal { message: olo_kit::tr!("{} needs full access.", what), needs_access: true },
        PalError::NotFound => Refusal { message: olo_kit::words::tr("The process has quit.").into(), needs_access: false },
        PalError::Io(io) => refusal(what, io),
        other => Refusal { message: format!("{what} failed: {other}."), needs_access: false },
    }
}

fn refusal(what: &str, e: &std::io::Error) -> Refusal {
    if e.raw_os_error() == Some(libc::ESRCH) {
        return Refusal { message: olo_kit::words::tr("The process has quit.").into(), needs_access: false };
    }
    match e.kind() {
        std::io::ErrorKind::PermissionDenied => Refusal { message: olo_kit::tr!("{} needs full access.", what), needs_access: true },
        std::io::ErrorKind::NotFound => Refusal { message: olo_kit::words::tr("The process has quit.").into(), needs_access: false },
        _ => Refusal { message: format!("{what} failed: {e}."), needs_access: false },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acts_on_a_child() {
        let mut child = std::process::Command::new("/bin/sleep").arg("30").spawn().unwrap();
        let pid = child.id() as i32;
        // Lowered from where it starts (ours: cargo, kept long busy, may run
        // niced by Olo's supervisor, and its tests with it).
        // SAFETY: getpriority of ourselves.
        let base = unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) };
        let low = (base + 5).min(19);
        Action::Nice { pid, nice: low }.run().unwrap();
        let summary = ProcessInspector::summary(Pid(pid as u32)).unwrap();
        assert_eq!(summary.nice, low);
        Action::Affinity { pid, cores: vec![0] }.run().unwrap();
        assert_eq!(crate::details::affinity(pid), Some(vec![0]));
        Action::Limit { pid, resource: "nofile".into(), soft: Some(64), hard: Some(128) }.run().unwrap();
        // A lower priority can't be raised back without full access.
        let back = Action::Nice { pid, nice: base - 5 }.run();
        assert!(back.is_err_and(|r| r.needs_access));
        Action::Signal { pid, signal: libc::SIGKILL }.run().unwrap();
        child.wait().unwrap();
        assert!(Action::Signal { pid, signal: libc::SIGTERM }.run().is_err_and(|r| !r.needs_access));
    }

    #[test]
    fn only_listed_tunables() {
        let r = Action::Sysctl { name: "kernel.core_pattern".into(), value: "|/tmp/x".into() }.run();
        assert!(r.is_err_and(|r| !r.needs_access));
        let r = Action::Governor { policy: 0, governor: "made-up".into() }.run();
        assert!(r.is_err());
    }
}
