//! What a process the daemon starts takes of its descriptors: nothing but what it is given.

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
