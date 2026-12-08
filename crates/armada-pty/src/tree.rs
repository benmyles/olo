//! Processes as the kernel has them in `/proc`: a process's parent, the processes below one,
//! and which of a daemon's children a process is under. A run's init is its child subreaper
//! ([`crate::init`]), so whatever a process of the run leaves when it ends comes back to the
//! init: every process of a run is below it while it lives, and that is how a stop finds all
//! of a run, and the daemon who is asking on a socket.

/// The parent of process `pid`, as `/proc/PID/stat` has it (None: it is gone).
pub fn parent_of(pid: i32) -> Option<i32> {
    stat_of(pid).map(|(parent, _)| parent)
}

/// Process `pid`'s parent, and whether it has ended (a zombie, not yet waited for).
fn stat_of(pid: i32) -> Option<(i32, bool)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // (After the program's name, which is in parentheses and may hold anything, a `)` too.)
    let mut fields = stat.rsplit_once(')')?.1.split_whitespace();
    let ended = fields.next()? == "Z";
    Some((fields.next()?.parse().ok()?, ended))
}

/// The process at or above `pid` whose parent is `top` (None: `pid` isn't below `top`, or
/// is gone). How the daemon knows which of its runs, or its jobs, a process asking is of.
pub fn below(pid: i32, top: i32) -> Option<i32> {
    let mut at = pid;
    // (A chain is never this long: a bound all the same.)
    for _ in 0..4096 {
        if at <= 1 {
            return None;
        }
        let parent = parent_of(at)?;
        if parent == top {
            return Some(at);
        }
        at = parent;
    }
    None
}

/// Every process below `root` (not `root` itself), read once, each with whether its first
/// thread has ended (its `stat` says `Z`). That is a zombie waiting to be waited for, which
/// has no children (its own went to the subreaper above it as it ended), or a process whose
/// main thread ended (`pthread_exit`) while its others run on, which can: each is followed.
pub fn descendants(root: i32) -> Vec<(i32, bool)> {
    let mut children: std::collections::HashMap<i32, Vec<(i32, bool)>> = std::collections::HashMap::new();
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<i32>().ok()) else { continue };
        if let Some((parent, first_ended)) = stat_of(pid) {
            children.entry(parent).or_default().push((pid, first_ended));
        }
    }
    let mut found = Vec::new();
    let mut seen = std::collections::HashSet::from([root]);
    let mut next = vec![root];
    while let Some(pid) = next.pop() {
        for &(child, first_ended) in children.get(&pid).map(Vec::as_slice).unwrap_or_default() {
            // (A pid seen twice is a loop in what was read as it changed: never followed.)
            if seen.insert(child) {
                found.push((child, first_ended));
                next.push(child);
            }
        }
    }
    found
}

/// `sig` sent to every process below `root`, those whose first thread has ended too (to a
/// true zombie it does nothing); how many of the others there were, which are surely still
/// there.
pub fn signal_descendants(root: i32, sig: libc::c_int) -> usize {
    let below = descendants(root);
    for &(pid, _) in &below {
        // SAFETY: a signal to a process of the account's.
        unsafe { libc::kill(pid, sig) };
    }
    below.iter().filter(|(_, first_ended)| !first_ended).count()
}

/// Every process below `root` killed, again and again till none is left running (or a second
/// has gone): what one of them forks as it is killed comes back to `root`, a subreaper, and
/// is found the next time round. `root` itself is left: the caller's to end, last.
pub fn kill_descendants(root: i32) {
    let by = std::time::Instant::now() + std::time::Duration::from_secs(1);
    while signal_descendants(root, libc::SIGKILL) > 0 && std::time::Instant::now() < by {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// The program's name of process `pid` (`comm`), for words about it.
pub fn name_of(pid: i32) -> String {
    std::fs::read_to_string(format!("/proc/{pid}/comm")).map(|n| n.trim().to_owned()).unwrap_or_else(|_| "a process".into())
}
