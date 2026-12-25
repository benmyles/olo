//! The person's processes, read on a thread of their own every two
//! seconds while Rescue is up (it's up only while something's wrong),
//! the busiest first, for ending one.

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use olo_kit::Proxy;
use olo_pal_core::process::{Pid, ProcessControl, ProcessControlTrait, ProcessInspector, ProcessInspectorTrait, Signal};

const EVERY: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq)]
pub struct Proc {
    pub pid: i32,
    pub name: String,
    /// Of one CPU, since the last look (100 is one CPU all the time).
    pub cpu: f32,
    /// Resident memory, bytes.
    pub memory: u64,
}

/// What the thread found: every process of ours, busiest first.
pub struct Found(pub Vec<Proc>);

/// Look every two seconds, from now on.
pub fn watch(proxy: Proxy) {
    let spawned = std::thread::Builder::new().name("rescue processes".into()).spawn(move || {
        let mut last: HashMap<i32, Duration> = HashMap::new();
        let mut at = Instant::now();
        loop {
            let now = Instant::now();
            let secs = now.duration_since(at).as_secs_f32().max(0.001);
            at = now;
            let mut times = HashMap::new();
            let mut found = Vec::new();
            for (pid, name, t, memory) in read_all() {
                let cpu = last.get(&pid).map_or(0.0, |&before| t.saturating_sub(before).as_secs_f32() / secs * 100.0);
                times.insert(pid, t);
                found.push(Proc { pid, name, cpu, memory });
            }
            last = times;
            found.sort_by(|a, b| b.cpu.total_cmp(&a.cpu).then(b.memory.cmp(&a.memory)));
            proxy.send(Found(found));
            std::thread::sleep(EVERY);
        }
    });
    if let Err(e) = spawned {
        tracing::warn!("Rescue's process list: {e}");
    }
}

/// Every process of this user: pid, name, CPU time so far, resident bytes.
fn read_all() -> Vec<(i32, String, Duration, u64)> {
    let me = ProcessInspector::current_uid();
    let mine = ProcessInspector::current_pid();
    let Ok(pids) = ProcessInspector::list_pids() else { return Vec::new() };
    pids.into_iter()
        .filter_map(|pid| {
            if pid == mine {
                return None;
            }
            let summary = ProcessInspector::summary(pid).ok()?;
            // A kernel thread or a zombie has no memory: nothing to end.
            if summary.effective_uid != me || summary.is_kernel_thread || summary.rss_bytes == 0 {
                return None;
            }
            let cpu_time = summary.cpu_user.saturating_add(summary.cpu_system);
            Some((pid.as_i32(), summary.name, cpu_time, summary.rss_bytes))
        })
        .collect()
}

/// End `pid`: asked (SIGTERM), or at once (`force`: SIGKILL).
pub fn end(pid: i32, force: bool) -> Result<(), String> {
    let Ok(raw) = u32::try_from(pid) else {
        return Err("invalid process id".into());
    };
    let signal = if force { Signal::Kill } else { Signal::Term };
    ProcessControl::send_signal(Pid(raw), signal).map_err(|e| e.to_string())
}

pub fn memory(bytes: u64) -> String {
    let mb = bytes as f64 / (1024.0 * 1024.0);
    if mb >= 1024.0 { format!("{:.1} GB", mb / 1024.0) } else { format!("{mb:.0} MB") }
}

#[cfg(test)]
mod tests {
    #[test]
    fn this_users_processes_are_found() {
        // (Ourselves left out, our parent, the test harness, not.)
        assert!(!super::read_all().is_empty());
    }
}
