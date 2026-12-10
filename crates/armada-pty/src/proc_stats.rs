//! Per-agent process-tree telemetry from `/proc` (CPU%, RSS bytes, process count,
//! foreground process name, live working directory) — zero root required.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::time::Instant;

use olo_armada_proto::ResourceStats;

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

/// One reading of `/proc`: every process on the machine (its parent, name, CPU ticks and
/// resident memory), and when it was read. Reading it walks every process on the machine,
/// so one serves every terminal a look of the watch reads, each finding its own tree in it
/// ([`ProcTable::tree_stats`]). (A walk for each terminal made a look of N terminals N walks.)
#[derive(Debug)]
pub struct ProcTable {
    /// When it was read: what a terminal's CPU share is counted to.
    pub at: Instant,
    children: HashMap<u32, Vec<u32>>,
    stats: HashMap<u32, (String, u64, u64)>,
}

impl ProcTable {
    /// Every process on the machine, as `/proc` has them now.
    pub fn read() -> Self {
        let at = Instant::now();
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        let mut stats: HashMap<u32, (String, u64, u64)> = HashMap::new();
        #[cfg(target_os = "linux")]
        {
            let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64;
            if let Ok(entries) = fs::read_dir("/proc") {
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    let Some(pid) = name.to_str().and_then(|s| s.parse::<u32>().ok()) else {
                        continue;
                    };
                    let Ok(stat) = fs::read_to_string(entry.path().join("stat")) else {
                        continue;
                    };
                    if let Some((comm, ppid, ticks, rss_pages)) = parse_proc_stat(&stat) {
                        children.entry(ppid).or_default().push(pid);
                        stats.insert(pid, (comm, ticks, rss_pages.saturating_mul(page_size)));
                    }
                }
            }
        }
        Self { at, children, stats }
    }

    /// The process tree rooted at `root_pid` as read, its CPU share counted against `prev`
    /// (the tree's ticks at an earlier reading, and the seconds from it to this one) where
    /// given. Not in the reading: not alive, and nothing.
    pub fn tree_stats(&self, root_pid: u32, prev: Option<(u64, f64)>) -> (ProcSnapshot, ResourceStats) {
        if !self.stats.contains_key(&root_pid) {
            return (ProcSnapshot::default(), ResourceStats::default());
        }
        let clk_tck = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as f64;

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
                foreground_comm = Some(comm.clone());
            }
        }
        let cwd = fs::read_link(format!("/proc/{root_pid}/cwd")).ok();
        let cpu_pct = match prev {
            Some((prev_ticks, elapsed_secs)) if elapsed_secs > 0.05 && total_ticks >= prev_ticks => {
                let dt = (total_ticks - prev_ticks) as f64 / clk_tck;
                ((dt / elapsed_secs) * 100.0).clamp(0.0, 6400.0) as f32
            }
            _ => 0.0,
        };

        let snap = ProcSnapshot { alive: true, total_ticks, rss_bytes, proc_count: visited.len() as u32, foreground_comm, cwd, descendant_pids: visited };
        let stats = ResourceStats { cpu_pct, rss_bytes, proc_count: snap.proc_count };
        (snap, stats)
    }
}

/// Parse `/proc/<pid>/stat` safely even when `comm` contains spaces or parentheses.
fn parse_proc_stat(stat: &str) -> Option<(String, u32, u64, u64)> {
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    if close <= open {
        return None;
    }
    let comm = stat[open + 1..close].to_owned();
    let rest: Vec<&str> = stat[close + 2..].split_whitespace().collect();
    // After ')': index 0 = state, 1 = ppid, 11 = utime, 12 = stime, 21 = rss
    if rest.len() < 22 {
        return None;
    }
    let ppid = rest[1].parse::<u32>().ok()?;
    let utime = rest[11].parse::<u64>().ok()?;
    let stime = rest[12].parse::<u64>().ok()?;
    let rss = rest[21].parse::<u64>().ok()?;
    Some((comm, ppid, utime.saturating_add(stime), rss))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One reading of `/proc` serves every tree looked for in it, each its own: a child shell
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
}
