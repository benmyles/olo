//! `olo-armadad sandbox-init`: the first program in a sandbox after bubblewrap's own. It
//! sets Landlock's rules from inside the sandbox, where the paths are the sandbox's own,
//! then starts the workload. For an agent (`--supervise FD`) it stays, as the workload's
//! supervisor: what the daemon runs for that agent (its screens: `olo-screen start`, `run`,
//! `type`, `stop`) it runs here, in the same namespaces and Landlock domain, so a screen the
//! daemon starts for an agent is held to what the agent itself is.
//!
//! Its arguments: `[--supervise FD] [--limit-writes] [--write PATH]... -- PROGRAM ARGS...`.
//!
//! What it is asked comes a line a request on its channel to the daemon; a request to
//! attach a program to a connection (a person watching an agent's screen: the helper's
//! `screen stream`, run here so it sees the screen as the agent does) comes with that
//! connection passed along it (`SCM_RIGHTS`), as the program's input and output.

use std::collections::VecDeque;
use std::ffi::CString;
use std::io::{Read as _, Write as _};
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::sandbox::landlock_restrict;

/// A program the daemon asks a supervisor to run in its sandbox.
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

/// Runs `sandbox-init` with `args` (after its own name); returns only when it can't go on,
/// with the exit code to end with.
pub fn main(args: &[String]) -> i32 {
    let mut supervise: Option<i32> = None;
    let mut limit = false;
    let mut writable: Vec<String> = Vec::new();
    let mut at = 0;
    while at < args.len() {
        match args[at].as_str() {
            "--supervise" => {
                at += 1;
                supervise = args.get(at).and_then(|fd| fd.parse().ok());
            }
            "--limit-writes" => limit = true,
            "--write" => {
                at += 1;
                if let Some(path) = args.get(at) {
                    writable.push(path.clone());
                }
            }
            "--" => {
                at += 1;
                break;
            }
            other => {
                eprintln!("olo-armada sandbox: unknown option {other}");
                return 126;
            }
        }
        at += 1;
    }
    let argv = &args[at.min(args.len())..];
    if argv.is_empty() {
        eprintln!("olo-armada sandbox: nothing to run");
        return 126;
    }
    if let Err(why) = landlock_restrict(&writable, limit) {
        eprintln!("olo-armada sandbox: it could not be made, so nothing was started: {why}");
        return 126;
    }
    let Some(fd) = supervise else {
        return exec(argv);
    };
    // (Close-on-exec from here: it was kept open across bwrap's exec for this process to
    // take it, and every helper the supervisor starts later, and what they start, had it,
    // able to answer for the supervisor or keep its channel open.)
    crate::set_cloexec(fd, true);

    // SAFETY: fork with this process single-threaded (nothing has started a thread yet).
    let child = unsafe { libc::fork() };
    if child < 0 {
        eprintln!("olo-armada sandbox: fork: {}", std::io::Error::last_os_error());
        return 126;
    }
    if child == 0 {
        // SAFETY: the workload's own process: the supervisor's descriptor closed, and every
        // signal as a program expects it.
        unsafe {
            libc::close(fd);
            for sig in [libc::SIGINT, libc::SIGQUIT, libc::SIGTSTP, libc::SIGTTIN, libc::SIGTTOU, libc::SIGPIPE, libc::SIGHUP, libc::SIGTERM, libc::SIGCHLD] {
                libc::signal(sig, libc::SIG_DFL);
            }
        }
        std::process::exit(exec(argv));
    }
    // (The supervisor: nothing typed at the terminal is for it, and nothing in the sandbox
    // reads its memory or its descriptor to the daemon.)
    // SAFETY: plain prctl and signal dispositions of this process.
    unsafe {
        libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
        for sig in [libc::SIGINT, libc::SIGQUIT, libc::SIGTSTP, libc::SIGTTIN, libc::SIGTTOU, libc::SIGPIPE] {
            libc::signal(sig, libc::SIG_IGN);
        }
    }
    // SAFETY: the descriptor the daemon gave this sandbox, owned from here.
    let channel = unsafe { UnixStream::from_raw_fd(fd) };
    let _ = std::thread::Builder::new().name("supervise".into()).spawn(move || serve(channel));
    loop {
        let mut status = 0;
        // SAFETY: waits for the workload, a child of this process.
        let r = unsafe { libc::waitpid(child, &mut status, 0) };
        if r == child {
            return if libc::WIFEXITED(status) {
                libc::WEXITSTATUS(status)
            } else if libc::WIFSIGNALED(status) {
                128 + libc::WTERMSIG(status)
            } else {
                1
            };
        }
        if r < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return 1;
        }
    }
}

/// Replaces this process with `argv` (found on PATH); the exit code to end with if it can't.
fn exec(argv: &[String]) -> i32 {
    let Ok(c_argv) = argv.iter().map(|a| CString::new(a.as_str())).collect::<Result<Vec<_>, _>>() else {
        eprintln!("olo-armada sandbox: a NUL in what was to run");
        return 126;
    };
    let mut ptrs: Vec<*const libc::c_char> = c_argv.iter().map(|a| a.as_ptr()).collect();
    ptrs.push(std::ptr::null());
    // SAFETY: argv NUL-terminated; on success this doesn't return.
    unsafe { libc::execvp(ptrs[0], ptrs.as_ptr()) };
    eprintln!("olo-armada sandbox: {}: {}", argv[0], std::io::Error::last_os_error());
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
        let running = || std::fs::read_to_string(format!("/proc/{left}/stat")).is_ok_and(|stat| stat.rsplit_once(')').is_some_and(|(_, rest)| !rest.trim_start().starts_with('Z')));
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
