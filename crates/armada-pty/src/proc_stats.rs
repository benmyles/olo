//! Per-agent process-tree telemetry via `olo-pal-core` (CPU%, RSS bytes, process count,
//! foreground process name, live working directory) — zero root required.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Instant;

use olo_armada_proto::ResourceStats;
use olo_pal_core::process::{Pid, ProcessInspector, ProcessInspectorTrait};

/// Snapshot of one agent's live process tree rooted at `root_pid`.
#[derive(Clone, Debug, Default)]
pub struct ProcSnapshot {
    pub alive: bool,
    pub total_ticks: u64,
    pub rss_bytes: u64,
    pub proc_count: u32,
    pub foreground_comm: Option<String>,
    pub cwd: Option<PathBuf>,
    pub descendant_pids: Vec<u32>,
}

/// One reading of the host's processes (each process's parent, name, CPU time and
/// resident memory), and when it was read. Reading it walks every process on the machine,
/// so one serves every terminal a look of the watch reads, each finding its own tree in it
/// ([`ProcTable::tree_stats`]). (A walk for each terminal made a look of N terminals N walks.)
#[derive(Debug)]
pub struct ProcTable {
    /// When it was read: what a terminal's CPU share is counted to.
    pub at: Instant,
    children: HashMap<u32, Vec<u32>>,
    stats: HashMap<u32, (Option<String>, u64, u64)>,
}

impl ProcTable {
    /// Every process on the machine, as the OS has them now.
    pub fn read() -> Self {
        Self::read_inner(true)
    }

    /// Lightweight process table reading for daemon monitor telemetry: skips keeping each
    /// process's `comm` string and skips working-directory lookups when queried via
    /// [`Self::tree_resources`].
    pub fn read_light() -> Self {
        Self::read_inner(false)
    }

    fn read_inner(with_comm: bool) -> Self {
        let at = Instant::now();
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        let mut stats: HashMap<u32, (Option<String>, u64, u64)> = HashMap::new();
        if let Ok(pids) = ProcessInspector::list_pids() {
            for pid in pids {
                let Ok(summary) = ProcessInspector::summary(pid) else {
                    continue;
                };
                let ppid = summary.parent.map_or(0, Pid::as_raw);
                let cpu_ns = summary.cpu_user.saturating_add(summary.cpu_system).as_nanos().min(u64::MAX as u128) as u64;
                let comm = with_comm.then_some(summary.name);
                children.entry(ppid).or_default().push(pid.as_raw());
                stats.insert(pid.as_raw(), (comm, cpu_ns, summary.rss_bytes));
            }
        }
        Self { at, children, stats }
    }

    /// Lightweight resource sampling for the monitor loop: computes `(alive, total_cpu_ns,
    /// ResourceStats)` without reading working directories or cloning `comm` names.
    pub fn tree_resources(&self, root_pid: u32, prev: Option<(u64, f64)>) -> (bool, u64, ResourceStats) {
        if !self.stats.contains_key(&root_pid) {
            return (false, 0, ResourceStats::default());
        }
        let mut queue = vec![root_pid];
        let mut proc_count = 0u32;
        let mut total_ticks = 0u64;
        let mut rss_bytes = 0u64;
        while let Some(p) = queue.pop() {
            proc_count = proc_count.saturating_add(1);
            if let Some((_, ticks, rss)) = self.stats.get(&p) {
                total_ticks = total_ticks.saturating_add(*ticks);
                rss_bytes = rss_bytes.saturating_add(*rss);
            }
            if let Some(kids) = self.children.get(&p) {
                queue.extend(kids.iter().copied());
            }
        }
        let cpu_pct = match prev {
            Some((prev_ticks, elapsed_secs)) if elapsed_secs > 0.05 && total_ticks >= prev_ticks => {
                let dt = (total_ticks - prev_ticks) as f64 / 1e9;
                ((dt / elapsed_secs) * 100.0).clamp(0.0, 6400.0) as f32
            }
            _ => 0.0,
        };
        (true, total_ticks, ResourceStats { cpu_pct, rss_bytes, proc_count })
    }

    /// All PIDs in the process tree rooted at `root_pid` (empty if `root_pid` is absent).
    pub fn descendants(&self, root_pid: u32) -> Vec<u32> {
        if !self.stats.contains_key(&root_pid) {
            return Vec::new();
        }
        let mut queue = vec![root_pid];
        let mut visited = Vec::new();
        while let Some(p) = queue.pop() {
            visited.push(p);
            if let Some(kids) = self.children.get(&p) {
                queue.extend(kids.iter().copied());
            }
        }
        visited
    }

    /// The process tree rooted at `root_pid` as read, its CPU share counted against `prev`
    /// (the tree's ticks at an earlier reading, and the seconds from it to this one) where
    /// given. Not in the reading: not alive, and nothing.
    pub fn tree_stats(&self, root_pid: u32, prev: Option<(u64, f64)>) -> (ProcSnapshot, ResourceStats) {
        if !self.stats.contains_key(&root_pid) {
            return (ProcSnapshot::default(), ResourceStats::default());
        }

        // BFS from root_pid.
        let mut queue = vec![root_pid];
        let mut visited = Vec::new();
        while let Some(p) = queue.pop() {
            visited.push(p);
            if let Some(kids) = self.children.get(&p) {
                queue.extend(kids.iter().copied());
            }
        }

        let mut total_ticks = 0u64;
        let mut rss_bytes = 0u64;
        let mut foreground_comm = None;
        for &p in &visited {
            if let Some((comm, ticks, rss)) = self.stats.get(&p) {
                total_ticks = total_ticks.saturating_add(*ticks);
                rss_bytes = rss_bytes.saturating_add(*rss);
                // Deepest non-shell child is a reliable indicator of the active foreground program.
                if let Some(comm) = comm {
                    foreground_comm = Some(comm.clone());
                }
            }
        }
        let cwd = ProcessInspector::working_dir(Pid(root_pid)).ok();
        let cpu_pct = match prev {
            Some((prev_ticks, elapsed_secs)) if elapsed_secs > 0.05 && total_ticks >= prev_ticks => {
                let dt = (total_ticks - prev_ticks) as f64 / 1e9;
                ((dt / elapsed_secs) * 100.0).clamp(0.0, 6400.0) as f32
            }
            _ => 0.0,
        };

        let snap = ProcSnapshot { alive: true, total_ticks, rss_bytes, proc_count: visited.len() as u32, foreground_comm, cwd, descendant_pids: visited };
        let stats = ResourceStats { cpu_pct, rss_bytes, proc_count: snap.proc_count };
        (snap, stats)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One reading of the process table serves every tree looked for in it, each its own: a child shell
    /// with two sleeps is those three processes and nothing else, and this process's tree is
    /// its own and holds them (the shell is its child).
    #[test]
    fn one_reading_gives_each_tree_its_own() {
        use std::os::unix::process::CommandExt;
        let mut child = std::process::Command::new("/bin/sh").args(["-c", "sleep 30 & sleep 30 & wait"]).process_group(0).spawn().unwrap();
        let shell = child.id();
        let end = Instant::now() + std::time::Duration::from_secs(10);
        let procs = loop {
            let procs = ProcTable::read();
            if procs.tree_stats(shell, None).1.proc_count == 3 {
                break procs;
            }
            assert!(Instant::now() < end, "the shell's two sleeps never ran");
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        let (theirs, their_stats) = procs.tree_stats(shell, None);
        let (ours, our_stats) = procs.tree_stats(std::process::id(), None);
        // SAFETY: the group the test made, ended whole.
        unsafe { libc::kill(-(shell as i32), libc::SIGKILL) };
        let _ = child.wait();
        assert!(theirs.alive && their_stats.rss_bytes > 0 && theirs.cwd.is_some(), "{theirs:?}");
        assert_eq!(theirs.descendant_pids[0], shell, "{theirs:?}");
        assert!(!theirs.descendant_pids.contains(&std::process::id()), "its parent counted as its own: {theirs:?}");
        assert!(ours.alive && our_stats.rss_bytes >= their_stats.rss_bytes && our_stats.proc_count > 3, "{ours:?}");
        assert!(theirs.descendant_pids.iter().all(|pid| ours.descendant_pids.contains(pid)), "a child's tree not in its parent's: {ours:?}");
    }

    #[test]
    fn read_light_and_tree_resources_reports_live_process() {
        let light = ProcTable::read_light();
        let (alive, ticks, stats) = light.tree_resources(std::process::id(), None);
        assert!(alive);
        assert!(stats.proc_count >= 1);
        assert!(stats.rss_bytes > 0);
        let _ = ticks;
    }
}
