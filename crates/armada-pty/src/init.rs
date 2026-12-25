//! `olo-armadad agent-init`: the first program of each run the daemon starts (an agent's
//! terminal, a person's, an agent's job). It is the run's child subreaper
//! (`PR_SET_CHILD_SUBREAPER`): whatever a process of the run leaves running as it ends (a
//! program that forks twice, or calls `setsid`: Codex's app-server does) comes back to the
//! init, so every process of the run stays below it ([`crate::tree`]). That is how a stop
//! ends all of a run, and how the daemon knows whose a process asking on a socket is.
//!
//! When the workload ends, whatever of the run is left is sent `SIGTERM`, and `SIGKILL`
//! [`LEFT_GRACE`] later; asked to end (`SIGTERM`, `SIGHUP`, or the daemon gone: the init's
//! parent-death signal), every process of the run is sent `SIGTERM` (the workload a
//! `SIGHUP` too, as a terminal closing would), and `SIGKILL` [`STOP_GRACE`] later. It ends
//! once nothing of the run is left, with the workload's exit code.
//!
//! What it can't do: outlive being killed itself. An init ended by `SIGKILL` (`kill -9`, or
//! a script's `pkill olo-armadad`: the daemon and every run's init answer to that name)
//! leaves what its run started to the subreaper above it, which is no run's (pid 1, or the
//! session's): no later stop finds it, and the daemon takes it for a person's. A run is no
//! sandbox; a cgroup of its own each would be where that ends.
//!
//! For an agent (`--supervise FD`) a second process of the run, its supervisor, runs what the
//! daemon runs for that agent (its screens: `olo-screen start`, `run`, `type`, `stop`), so a
//! screen the daemon starts for an agent is the agent's run's, and ends with it. (A process of
//! its own: the init waits for every process of the run, and a supervisor's thread in it had
//! its programs' ends taken from it.) What it is asked comes a line a request on its channel to
//! the daemon; a request to attach a program to a connection (a person watching an agent's
//! screen: the helper's `screen stream`, run here so it sees the screen as the agent does)
//! comes with that connection passed along it (`SCM_RIGHTS`), as the program's input and
//! output.
//!
//! Its arguments: `[--supervise FD] -- PROGRAM ARGS...`. (Taken too: the name `sandbox-init`
//! and its options `--limit-writes` and `--write PATH`, the limits not kept: what a daemon of a
//! build from before ARMADA-HOST-15 (2026-12-08) gives the init it starts in its sandbox,
//! which, while the host is updated in place, can be this build's.)

use std::collections::VecDeque;
use std::ffi::CString;
use std::io::{Read as _, Write as _};
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// The descriptor an agent's init is given its channel to the daemon on.
pub const SUPERVISE_FD: i32 = 3;

/// How long what is left of a run when its workload ends has, after `SIGTERM`, to end.
pub const LEFT_GRACE: Duration = Duration::from_secs(2);
/// How long a run asked to end has, after `SIGTERM`, to end (the daemon's own stop gives as
/// long: [`crate::PtySession::terminate`]).
pub const STOP_GRACE: Duration = Duration::from_secs(10);

/// A program the daemon asks a supervisor to run in its run.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SuperviseAsk {
    pub id: u64,
    pub argv: Vec<String>,
    #[serde(default)]
    pub env: Vec<(String, String)>,
    /// Given to it on its input (a password typed into a screen), then closed.
    #[serde(default)]
    pub stdin: Option<String>,
    /// Ended after this long.
    pub timeout_ms: u64,
    /// Started on the connection passed with this request (its input and output), and
    /// answered at once: it runs till that connection ends.
    #[serde(default)]
    pub attach: bool,
    /// With `attach`: run to its end (or `timeout_ms`), and how it went written on the
    /// connection as one [`SuperviseAnswer`] line, in place of what it says as it says it:
    /// a command whose exit and errors matter (a screen stopped, deleted), not a stream.
    #[serde(default)]
    pub once: bool,
}

/// How it went: its exit code (-1: it couldn't be run, or ran out of time), and what it said.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SuperviseAnswer {
    pub id: u64,
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// The longest request a supervisor reads, and the most it keeps of what a program says.
const MAX_ASK: usize = 1024 * 1024;
const MAX_SAID: usize = 4 * 1024 * 1024;

/// What a terminal's keys send to its foreground: the init (whose process group the workload
/// may share) and the supervisor take none of them.
const TERMINALS_SIGNALS: [libc::c_int; 6] = [libc::SIGINT, libc::SIGQUIT, libc::SIGTSTP, libc::SIGTTIN, libc::SIGTTOU, libc::SIGPIPE];

/// Runs `agent-init` with `args` (after its own name); returns only when the run has ended,
/// with the exit code to end with.
pub fn main(args: &[String]) -> i32 {
    let mut supervise: Option<i32> = None;
    let mut at = 0;
    while at < args.len() {
        match args[at].as_str() {
            "--supervise" => {
                at += 1;
                supervise = args.get(at).and_then(|fd| fd.parse().ok());
            }
            // (An older daemon's: see above.)
            "--limit-writes" => {}
            "--write" => at += 1,
            "--" => {
                at += 1;
                break;
            }
            other => {
                eprintln!("olo-armada: unknown option {other}");
                return 126;
            }
        }
        at += 1;
    }
    let argv = &args[at.min(args.len())..];
    if argv.is_empty() {
        eprintln!("olo-armada: nothing to run");
        return 126;
    }
    // (Its channel close-on-exec from here: what the workload, and what the supervisor
    // starts, run with nothing of the daemon's.)
    if let Some(fd) = supervise {
        crate::set_cloexec(fd, true);
    }
    // (The signals it waits for held from the first: one come before it waits is waiting
    // for it, never its death. Its children have them back as a program expects them.)
    let waited = signal_set(&[libc::SIGTERM, libc::SIGHUP, libc::SIGCHLD]);
    // SAFETY: plain prctl and signal calls, in a process with one thread.
    unsafe {
        libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0);
        libc::sigprocmask(libc::SIG_BLOCK, &waited, std::ptr::null_mut());
        for sig in TERMINALS_SIGNALS {
            libc::signal(sig, libc::SIG_IGN);
        }
    }
    if let Some(fd) = supervise {
        // SAFETY: fork with this process single-threaded.
        let supervisor = unsafe { libc::fork() };
        if supervisor < 0 {
            eprintln!("olo-armada: fork: {}", std::io::Error::last_os_error());
            return 126;
        }
        if supervisor == 0 {
            // (Nothing of the run reads its memory, nor its descriptor to the daemon. The
            // terminal's signals stay ignored, as they are by what it runs.)
            // SAFETY: plain prctl and signal mask of this process.
            unsafe {
                libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
                libc::sigprocmask(libc::SIG_SETMASK, &signal_set(&[]), std::ptr::null_mut());
            }
            // SAFETY: the descriptor the daemon gave this run, owned from here.
            serve(unsafe { UnixStream::from_raw_fd(fd) });
            std::process::exit(0);
        }
        // SAFETY: the supervisor's alone now.
        unsafe { libc::close(fd) };
    }
    // SAFETY: fork with this process single-threaded.
    let workload = unsafe { libc::fork() };
    if workload < 0 {
        eprintln!("olo-armada: fork: {}", std::io::Error::last_os_error());
        return 126;
    }
    if workload == 0 {
        // SAFETY: the workload's own process: every signal as a program expects it.
        unsafe {
            for sig in TERMINALS_SIGNALS {
                libc::signal(sig, libc::SIG_DFL);
            }
            libc::sigprocmask(libc::SIG_SETMASK, &signal_set(&[]), std::ptr::null_mut());
        }
        std::process::exit(exec(argv));
    }
    wait_for_run(workload, &waited)
}

/// A signal set of `signals`.
fn signal_set(signals: &[libc::c_int]) -> libc::sigset_t {
    // SAFETY: a zeroed sigset_t, made empty and filled by libc.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for &sig in signals {
            libc::sigaddset(&mut set, sig);
        }
        set
    }
}

/// Waits for every process of the run, `workload` first, ending the rest as the module says;
/// the workload's exit code.
fn wait_for_run(workload: libc::pid_t, waited: &libc::sigset_t) -> i32 {
    let me = std::process::id() as i32;
    let mut code: Option<i32> = None;
    let mut killed = false;
    // (By when what is left is killed: set as the workload ends, or the run is asked to.)
    let mut ending: Option<Instant> = None;
    loop {
        let left = reap(workload, &mut code, &mut killed);
        if code.is_some() && !left {
            break;
        }
        if code.is_some() {
            let by = Instant::now() + LEFT_GRACE;
            if ending.is_none_or(|was| by < was) {
                crate::tree::signal_descendants(me, libc::SIGTERM);
                ending = Some(by);
            }
        }
        if let Some(by) = ending
            && Instant::now() >= by
        {
            // (What forks as it is killed comes back here, and is killed the next time
            // round; what is killed is waited for, here, till nothing is left. Not for
            // ever: one the kernel holds (a read of a file system that is gone) is left.)
            for _ in 0..10 {
                crate::tree::kill_descendants(me);
                if !reap(workload, &mut code, &mut killed) {
                    break;
                }
            }
            break;
        }
        let timeout = ending.map(|by| {
            let left = by.saturating_duration_since(Instant::now());
            libc::timespec { tv_sec: left.as_secs() as libc::time_t, tv_nsec: left.subsec_nanos() as libc::c_long }
        });
        // SAFETY: waits for a signal of the set this thread holds; a timeout of ours, or none.
        let sig = unsafe { libc::sigtimedwait(waited, std::ptr::null_mut(), timeout.as_ref().map_or(std::ptr::null(), |t| t as *const libc::timespec)) };
        if (sig == libc::SIGTERM || sig == libc::SIGHUP) && ending.is_none() {
            // SAFETY: signals to processes of this run.
            unsafe { libc::kill(workload, libc::SIGHUP) };
            crate::tree::signal_descendants(me, libc::SIGTERM);
            ending = Some(Instant::now() + STOP_GRACE);
        }
    }
    if let Some(code) = code
        && code > 128
        && killed
    {
        ended_by(code - 128);
    }
    code.unwrap_or(128 + libc::SIGTERM)
}

/// This run's end as its workload's was: by signal `sig`, so that whoever waits for the run
/// is told the signal, not a code (a job's "ended by signal 15", where it said "exit 143").
/// Its default restored and let through; no core of this process for one that dumps. Back
/// only where it didn't end it.
fn ended_by(sig: libc::c_int) {
    let core = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: this process's own limit, disposition and mask, as it ends.
    unsafe {
        libc::setrlimit(libc::RLIMIT_CORE, &core);
        libc::signal(sig, libc::SIG_DFL);
        let only = signal_set(&[sig]);
        libc::sigprocmask(libc::SIG_UNBLOCK, &only, std::ptr::null_mut());
        libc::raise(sig);
    }
}

/// Every process of the run that has ended waited for (`code`: the workload's, once it has,
/// `killed` whether a signal ended it); whether any is left.
fn reap(workload: libc::pid_t, code: &mut Option<i32>, killed: &mut bool) -> bool {
    loop {
        let mut status = 0;
        // SAFETY: waits for any child of this process, without blocking.
        let r = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
        if r == workload {
            *code = Some(if libc::WIFEXITED(status) {
                libc::WEXITSTATUS(status)
            } else if libc::WIFSIGNALED(status) {
                *killed = true;
                128 + libc::WTERMSIG(status)
            } else {
                1
            });
        } else if r == 0 {
            return true;
        } else if r < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return false;
        }
    }
}

/// Replaces this process with `argv` (found on PATH); the exit code to end with if it can't.
fn exec(argv: &[String]) -> i32 {
    let Ok(c_argv) = argv.iter().map(|a| CString::new(a.as_str())).collect::<Result<Vec<_>, _>>() else {
        eprintln!("olo-armada: a NUL in what was to run");
        return 126;
    };
    let mut ptrs: Vec<*const libc::c_char> = c_argv.iter().map(|a| a.as_ptr()).collect();
    ptrs.push(std::ptr::null());
    // SAFETY: argv NUL-terminated; on success this doesn't return.
    unsafe { libc::execvp(ptrs[0], ptrs.as_ptr()) };
    eprintln!("olo-armada: {}: {}", argv[0], std::io::Error::last_os_error());
    127
}

/// The daemon's channel as read here: its lines, and the descriptors passed with them.
struct Channel {
    stream: UnixStream,
    buf: Vec<u8>,
    fds: VecDeque<OwnedFd>,
}

impl Channel {
    /// More of what the daemon sent; false at its end.
    fn recv(&mut self) -> bool {
        let mut data = vec![0u8; 16 * 1024];
        // (Room for a few descriptors: one comes with a request, never more.)
        let mut control = [0u64; 8];
        let mut iov = libc::iovec { iov_base: data.as_mut_ptr().cast(), iov_len: data.len() };
        // SAFETY: a zeroed msghdr is a valid empty one; it is filled in below.
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = std::mem::size_of_val(&control) as _;
        let n = loop {
            // SAFETY: msg points at buffers of ours that outlive the call.
            let n = unsafe { libc::recvmsg(self.stream.as_raw_fd(), &mut msg, libc::MSG_CMSG_CLOEXEC) };
            if n < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break n;
        };
        // SAFETY: the control messages the kernel wrote into `control`, walked by its own macros.
        unsafe {
            let mut c = libc::CMSG_FIRSTHDR(&msg);
            while !c.is_null() {
                if (*c).cmsg_level == libc::SOL_SOCKET && (*c).cmsg_type == libc::SCM_RIGHTS {
                    let count = ((*c).cmsg_len as usize - libc::CMSG_LEN(0) as usize) / std::mem::size_of::<libc::c_int>();
                    let first = libc::CMSG_DATA(c) as *const libc::c_int;
                    for i in 0..count {
                        self.fds.push_back(OwnedFd::from_raw_fd(first.add(i).read_unaligned()));
                    }
                }
                c = libc::CMSG_NXTHDR(&msg, c);
            }
        }
        if n <= 0 {
            return false;
        }
        self.buf.extend_from_slice(&data[..n as usize]);
        true
    }

    /// The next request's line; none at the channel's end, or past the longest one.
    fn line(&mut self) -> Option<Vec<u8>> {
        loop {
            if let Some(end) = self.buf.iter().position(|b| *b == b'\n') {
                return Some(self.buf.drain(..=end).collect());
            }
            if self.buf.len() > MAX_ASK || !self.recv() {
                return None;
            }
        }
    }
}

/// Answers the daemon's requests, one after another, till it hangs up.
fn serve(channel: UnixStream) {
    let Ok(mut out) = channel.try_clone() else { return };
    let mut channel = Channel { stream: channel, buf: Vec::new(), fds: VecDeque::new() };
    while let Some(line) = channel.line() {
        let Ok(ask) = serde_json::from_slice::<SuperviseAsk>(&line) else { return };
        let answer = if ask.attach {
            match channel.fds.pop_front() {
                Some(io) => attach(&ask, io),
                None => SuperviseAnswer { id: ask.id, code: -1, stdout: String::new(), stderr: "no connection came with it".into() },
            }
        } else {
            run(&ask)
        };
        // (One request, one descriptor at most: any other is no one's.)
        channel.fds.clear();
        let Ok(mut said) = serde_json::to_vec(&answer) else { return };
        said.push(b'\n');
        if out.write_all(&said).is_err() {
            return;
        }
    }
}

/// `ask`'s program started on the connection `io` (its input and output), and left to run:
/// waited for on a thread of its own.
fn attach(ask: &SuperviseAsk, io: OwnedFd) -> SuperviseAnswer {
    let failed = |why: String| SuperviseAnswer { id: ask.id, code: -1, stdout: String::new(), stderr: why };
    let Some((program, args)) = ask.argv.split_first() else { return failed("nothing to run".into()) };
    if ask.once {
        // (Run on a thread of its own, as an attached one is waited for: the supervisor
        // answers the daemon's next request meanwhile.)
        let (id, ask) = (ask.id, ask.clone());
        let mut io = std::fs::File::from(io);
        std::thread::spawn(move || {
            if let Ok(mut said) = serde_json::to_vec(&run(&ask)) {
                said.push(b'\n');
                let _ = io.write_all(&said);
            }
        });
        return SuperviseAnswer { id, code: 0, stdout: String::new(), stderr: String::new() };
    }
    let out = match io.try_clone() {
        Ok(out) => out,
        Err(e) => return failed(e.to_string()),
    };
    let mut cmd = Command::new(program);
    cmd.args(args).envs(ask.env.iter().cloned()).stdin(Stdio::from(io)).stdout(Stdio::from(out)).stderr(Stdio::null());
    match cmd.spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || child.wait());
            SuperviseAnswer { id: ask.id, code: 0, stdout: String::new(), stderr: String::new() }
        }
        Err(e) => failed(format!("{program}: {e}")),
    }
}

/// `ask`'s program run to its end, within the time it is given from its start: its input
/// written, its output read and its end waited for all at once, under that one deadline.
/// Past it, its whole process group is ended and what it had said is answered; and so is
/// what it started that still holds its output when it is answered (it and its readers were
/// left running, one more each time). Its leader is reaped only after, so the group's number
/// is no one else's while it is signalled.
fn run(ask: &SuperviseAsk) -> SuperviseAnswer {
    use std::os::unix::process::CommandExt as _;
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Instant;
    let failed = |why: String| SuperviseAnswer { id: ask.id, code: -1, stdout: String::new(), stderr: why };
    let Some((program, args)) = ask.argv.split_first() else { return failed("nothing to run".into()) };
    let deadline = Instant::now() + Duration::from_millis(ask.timeout_ms.max(1));
    let mut cmd = Command::new(program);
    // (A group of its own: what it starts is ended with it when its time is up.)
    cmd.args(args).envs(ask.env.iter().cloned()).process_group(0).stdin(if ask.stdin.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => return failed(format!("{program}: {e}")),
    };
    let group = child.id() as libc::pid_t;
    // (Its input on a thread of its own: a program that reads none of it held this one
    // in the write, its time never counted.)
    if let (Some(text), Some(mut input)) = (ask.stdin.clone(), child.stdin.take()) {
        std::thread::spawn(move || {
            let _ = input.write_all(text.as_bytes());
        });
    }
    // (What each pipe says, kept as it comes: at the deadline what has come is answered,
    // though something it started keeps the pipe open.)
    let (read, reads) = mpsc::channel::<()>();
    let read_all = |pipe: Option<Box<dyn std::io::Read + Send>>| {
        let said = Arc::new(Mutex::new(Vec::new()));
        let (kept, read) = (said.clone(), read.clone());
        std::thread::spawn(move || {
            if let Some(mut pipe) = pipe {
                let mut buf = [0u8; 16 * 1024];
                while let Ok(n @ 1..) = pipe.read(&mut buf) {
                    let mut kept = kept.lock().unwrap_or_else(|e| e.into_inner());
                    let room = MAX_SAID.saturating_sub(kept.len());
                    kept.extend_from_slice(&buf[..n.min(room)]);
                }
            }
            let _ = read.send(());
        });
        said
    };
    let stdout = read_all(child.stdout.take().map(|p| Box::new(p) as Box<dyn std::io::Read + Send>));
    let stderr = read_all(child.stderr.take().map(|p| Box::new(p) as Box<dyn std::io::Read + Send>));
    drop(read);
    let (ended, ends) = mpsc::channel();
    std::thread::spawn(move || {
        // (Its end, with it left unreaped: see above.)
        // SAFETY: a siginfo of ours, filled by waitid for a child of this process.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let code = loop {
            if unsafe { libc::waitid(libc::P_PID, group as libc::id_t, &mut info, libc::WEXITED | libc::WNOWAIT) } == 0 {
                // SAFETY: as waitid filled it for an exited child.
                break if info.si_code == libc::CLD_EXITED { unsafe { info.si_status() } } else { -1 };
            }
            if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                break -1;
            }
        };
        let _ = ended.send(code);
    });
    let left = || deadline.saturating_duration_since(Instant::now());
    let code = match ends.recv_timeout(left()) {
        Ok(code) => code,
        Err(_) => {
            // SAFETY: a signal to the group it leads, which holds while any of it is left
            // (the kernel gives no process that number meanwhile).
            unsafe { libc::kill(-group, libc::SIGKILL) };
            let _ = ends.recv_timeout(Duration::from_secs(1));
            -1
        }
    };
    // (Both pipes to their end, or till the deadline: a second more where it ran out.)
    let reading_until = deadline.max(Instant::now() + Duration::from_millis(if code == -1 { 1000 } else { 0 }));
    let mut both_read = true;
    for _ in 0..2 {
        if reads.recv_timeout(reading_until.saturating_duration_since(Instant::now())).is_err() {
            both_read = false;
            break;
        }
    }
    if !both_read {
        // SAFETY: as above: its leader isn't reaped yet, so the group is still its own.
        unsafe { libc::kill(-group, libc::SIGKILL) };
    }
    // (Reaped now, on a thread: a leader killed this moment is gone in a moment.)
    std::thread::spawn(move || child.wait());
    let text = |said: &Arc<Mutex<Vec<u8>>>| String::from_utf8_lossy(&said.lock().unwrap_or_else(|e| e.into_inner())).into_owned();
    SuperviseAnswer { id: ask.id, code, stdout: text(&stdout), stderr: text(&stderr) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A command run by the supervisor keeps to its time whatever it does: one that leaves
    /// something holding its output, or reads none of its input, held the supervisor (and
    /// every request of the agent's after it) till that ended.
    #[test]
    fn a_supervised_command_keeps_to_its_time() {
        let ask =
            |argv: &[&str], stdin: Option<String>| SuperviseAsk { id: 7, argv: argv.iter().map(|a| (*a).to_owned()).collect(), env: Vec::new(), stdin, timeout_ms: 1500, attach: false, once: false };
        let started = std::time::Instant::now();
        let said = run(&ask(&["/bin/sh", "-c", "sleep 8 & echo started $!; exit 3"], None));
        assert!(started.elapsed() < Duration::from_secs(5), "an ended command's leftover held it {:?}", started.elapsed());
        assert_eq!((said.id, said.code), (7, 3));
        // (And what it left holding its output is ended with it: it was left running.)
        let left: u32 = said.stdout.trim().strip_prefix("started ").and_then(|pid| pid.parse().ok()).expect("its leftover's pid");
        let running = || {
            use olo_pal_core::process::{Pid, ProcessInspector, ProcessInspectorTrait, ProcessState};
            ProcessInspector::summary(Pid(left)).is_ok_and(|s| s.state != ProcessState::Zombie)
        };
        let by = std::time::Instant::now() + Duration::from_secs(3);
        while running() && std::time::Instant::now() < by {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!running(), "what the command left, holding its output, is still running");
        let started = std::time::Instant::now();
        let said = run(&ask(&["/bin/sleep", "8"], Some("x".repeat(1 << 20))));
        assert!(started.elapsed() < Duration::from_secs(5), "input no one read held it {:?}", started.elapsed());
        assert_eq!(said.code, -1);
    }
}
