//! What a process the daemon starts takes of its descriptors: nothing but what it is given.

/// A program for the daemon to start, `program` run with `args` and whatever else its caller
/// sets, made to take nothing of the daemon's but what it is given (its input, output and
/// errors): every descriptor from 3 up is marked close-on-exec in its child, before its
/// exec ([`cloexec_from`]). Every program the daemon starts is made here (a job's, a pin's
/// script, Agent Screens' `olo-screen`, `op`, Codex's probe), and each crate of the daemon's reads its own sources for
/// one made otherwise (`starts_read`): the two that aren't are an agent's run, forked by
/// `olo_armada_pty::SpawnedPty::spawn` with the same close in its child, and the daemon's
/// own exec of its next build. While the daemon hands itself to that build, its descriptors
/// are open across exec for it: every terminal's (each build's), each agent's two sockets
/// (since v2026.12.07) and the people's socket (since 2026-12-09, to a build that says it
/// takes it); a program another thread starts meanwhile would have kept them all, an agent's
/// terminal untold of its end and the people's socket answering, or taking, what was a
/// person's after the daemon had gone. Closed in the child, they are a program's at no
/// moment, and so is a descriptor another thread opens and marks only after (a library's).
pub fn command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    use std::os::unix::process::CommandExt as _;
    let mut cmd = std::process::Command::new(program);
    // SAFETY: between fork and exec, system calls alone (`cloexec_from`).
    unsafe { cmd.pre_exec(|| cloexec_from(3)) };
    cmd
}

/// Every descriptor from `first` up closed but `keep` (which is above `first`): for a child
/// held before its exec (a job's at its gate), which holds nothing of its parent's
/// meanwhile. System calls alone, nothing allocated. Where the kernel can't close them at
/// once (`close_range` is Linux 5.9's, and a host's seccomp profile may refuse it), each is
/// closed by itself.
pub fn close_from_but(first: u32, keep: u32) -> std::io::Result<()> {
    // SAFETY: system calls on this process's descriptor table, with integers of ours.
    unsafe {
        #[cfg(target_os = "linux")]
        if libc::syscall(libc::SYS_close_range, first as libc::c_uint, keep.saturating_sub(1) as libc::c_uint, 0 as libc::c_uint) == 0
            && libc::syscall(libc::SYS_close_range, keep.saturating_add(1) as libc::c_uint, libc::c_uint::MAX, 0 as libc::c_uint) == 0
        {
            return Ok(());
        }
        let mut lim = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        let top = if libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) == 0 && lim.rlim_max != libc::RLIM_INFINITY { lim.rlim_max.max(lim.rlim_cur).min(1 << 20) } else { 1 << 20 };
        for fd in first as libc::c_int..top as libc::c_int {
            if fd as u32 != keep {
                libc::close(fd);
            }
        }
    }
    Ok(())
}

/// Every descriptor from `first` up marked to close as the process executes its program. For
/// between fork and exec: system calls alone, nothing allocated. Where the kernel can't
/// mark them at once (`close_range`'s flag is Linux 5.11's, and a host's seccomp profile may
/// refuse the call), each open one is marked by itself; an error only where one can't be.
/// (Its result unread, a refused call let every terminal's and socket's descriptor of the
/// daemon's into what it started while it handed itself to its next build.)
pub fn cloexec_from(first: u32) -> std::io::Result<()> {
    // SAFETY: system calls on this process's descriptor table, with integers of ours.
    unsafe {
        // (Linux's alone: the crate is the macOS app's too, where each is marked by itself.)
        #[cfg(target_os = "linux")]
        if libc::syscall(libc::SYS_close_range, first as libc::c_uint, libc::c_uint::MAX, libc::CLOSE_RANGE_CLOEXEC as libc::c_uint) == 0 {
            return Ok(());
        }
        let mut lim = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        // (Above the limit as it is now too, to the kernel's own most: one opened before it
        // was lowered keeps its number.)
        let top = if libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) == 0 && lim.rlim_max != libc::RLIM_INFINITY { lim.rlim_max.max(lim.rlim_cur).min(1 << 20) } else { 1 << 20 };
        for fd in first as libc::c_int..top as libc::c_int {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags >= 0 && flags & libc::FD_CLOEXEC == 0 && libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) != 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
    }
    Ok(())
}
