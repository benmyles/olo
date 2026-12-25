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
    use olo_pal_core::sched::{ProcessHardening, ProcessHardeningTrait as _};
    ProcessHardening::close_fds_from_except(first, keep).map_err(|e| std::io::Error::other(e.to_string()))
}

/// Every descriptor from `first` up marked to close as the process executes its program. For
/// between fork and exec: system calls alone, nothing allocated.
pub fn cloexec_from(first: u32) -> std::io::Result<()> {
    use olo_pal_core::sched::{ProcessHardening, ProcessHardeningTrait as _};
    ProcessHardening::mark_fds_cloexec_from(first).map_err(|e| std::io::Error::other(e.to_string()))
}
