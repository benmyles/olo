//! What the helper reads of this host's processes and the account's
//! places: for the agents service (whose child a process is, which
//! agent runs where) and for moving an account (what to stop).

use std::path::PathBuf;

use olo_pal_core::process::{Pid, ProcessInspector, ProcessInspectorTrait};

pub(crate) fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

#[cfg_attr(not(feature = "move"), allow(dead_code))]
pub(crate) fn unhex(s: &str) -> Option<Vec<u8>> {
    (s.len().is_multiple_of(2)).then_some(())?;
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

/// A process of this host: its parent, its name, its state.
#[derive(Clone, Debug)]
pub(crate) struct Proc {
    pub pid: i32,
    pub ppid: i32,
    #[cfg_attr(not(feature = "move"), allow(dead_code))]
    pub(crate) uid: u32,
    pub comm: String,
    #[cfg_attr(not(feature = "move"), allow(dead_code))]
    pub(crate) state: char,
    #[cfg_attr(not(feature = "move"), allow(dead_code))]
    pub(crate) user_manager: bool,
}

pub(crate) fn proc_stat_of(pid: i32) -> Option<Proc> {
    let raw = u32::try_from(pid).ok()?;
    let summary = ProcessInspector::summary(Pid(raw)).ok()?;
    Some(Proc {
        pid,
        ppid: summary.parent.map_or(0, Pid::as_i32),
        uid: summary.uid.as_raw(),
        comm: summary.name,
        state: summary.state.code(),
        user_manager: false,
    })
}

pub(crate) fn proc_of(pid: i32) -> Option<Proc> {
    let mut p = proc_stat_of(pid)?;
    let raw = u32::try_from(pid).ok()?;
    // (The account's own systemd: `systemd --user`.)
    p.user_manager = p.comm == "systemd" && ProcessInspector::command_line(Pid(raw)).is_ok_and(|c| c.iter().any(|w| w == "--user"));
    Some(p)
}

pub(crate) fn all_procs() -> Vec<Proc> {
    ProcessInspector::list_pids().unwrap_or_default().into_iter().filter_map(|p| proc_of(p.as_i32())).collect()
}

pub(crate) fn all_procs_stat() -> Vec<Proc> {
    ProcessInspector::list_pids().unwrap_or_default().into_iter().filter_map(|p| proc_stat_of(p.as_i32())).collect()
}

/// Direct children of `pid` via `olo-pal-core`.
fn direct_children(pid: i32) -> Option<Vec<i32>> {
    let raw = u32::try_from(pid).ok()?;
    ProcessInspector::direct_children(Pid(raw)).ok().map(|kids| kids.into_iter().map(Pid::as_i32).collect())
}

/// Reads `root_pid` and all of its descendants via `ProcessInspector::direct_children`
/// and `ProcessInspector::summary`, without scanning unrelated processes on the host.
pub(crate) fn subtree_procs(root_pid: i32) -> Option<Vec<Proc>> {
    use std::collections::HashSet;
    if root_pid <= 0 {
        return Some(Vec::new());
    }
    let Some(root) = proc_stat_of(root_pid) else {
        return Some(Vec::new());
    };
    let mut out = vec![root];
    let mut stack = vec![root_pid];
    let mut seen = HashSet::new();
    seen.insert(root_pid);
    while let Some(p) = stack.pop() {
        let kids = direct_children(p)?;
        for cpid in kids {
            if seen.insert(cpid)
                && let Some(proc) = proc_stat_of(cpid)
                && proc.ppid == p
            {
                out.push(proc);
                stack.push(cpid);
            }
        }
    }
    Some(out)
}

/// Codex's home (`CODEX_HOME`, else `~/.codex`).
pub(crate) fn codex_home() -> PathBuf {
    std::env::var_os("CODEX_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".codex"))
}
