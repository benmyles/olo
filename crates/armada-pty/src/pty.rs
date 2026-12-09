//! Low-level Linux PTY spawning, privilege separation, environment hygiene,
//! and `SIGURG` hot-upgrade FD handoff.

use std::collections::BTreeMap;
use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::init::SUPERVISE_FD;

#[derive(Debug, thiserror::Error)]
pub enum PtyError {
    #[error("pty syscall failed: {0}")]
    Io(#[from] io::Error),
    #[error("empty command argv")]
    EmptyArgv,
    #[error("invalid NUL byte in spawn argument")]
    InvalidString,
    #[error("a run of it is going already (pid {0})")]
    Running(u32),
}


/// Configuration for spawning one persistent agent PTY.
#[derive(Clone, Debug)]
pub struct PtySpawnConfig {
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub cols: u16,
    pub rows: u16,
    pub env: BTreeMap<String, String>,
    pub env_strip: Vec<String>,
    /// False strips Token Pool & proxy overrides (e.g. for Antigravity).
    pub allow_token_pool: bool,
    /// The daemon's own program, run first as the run's init (`agent-init`: [`crate::init`]),
    /// which starts the workload and ends everything of the run with it. None runs the
    /// workload as it is: a sign-in's, and tests'.
    pub init: Option<PathBuf>,
    /// The run's end of the socket pair its supervisor talks to the daemon on (an agent's),
    /// given to its init as [`SUPERVISE_FD`].
    pub supervise: Option<std::sync::Arc<OwnedFd>>,
    /// The run of its agent's sockets it is started with (the endpoint's `spawn`): what
    /// asks on those sockets is this terminal's only while it is that run's (0: none). Two
    /// starts at once left a run's process asking for the other terminal's typist.
    pub run: u64,
    /// A person's terminal, as it was started (a shell a person opened): its SSH agent asks
    /// the desktop of whoever typed in it last. Decided at its start and kept for this run
    /// alone: a record changed since into a harness, started again, is no person's.
    pub personal: bool,
}

/// Serialized record for `SIGURG` hot-upgrade FD handoff across `exec`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HandoffEntry {
    pub pty_id: String,
    pub tree_id: String,
    pub handle: String,
    pub master_fd: RawFd,
    pub pid: u32,
    pub cols: u16,
    pub rows: u16,
    /// The terminal's screen and scrollback as they stood when its reading stopped (a
    /// `GHOSTSNP` snapshot, in a file of the state folder): the build that takes over
    /// starts from it and reads on from where this one stopped, so nothing the program
    /// wrote is lost and the screen isn't blank until the program draws again.
    #[serde(default)]
    pub screen: Option<PathBuf>,
    /// The last write taken from each client that numbers its writes
    /// (`PtySession::write_input_once`): one sent again after the hand-over is known.
    #[serde(default)]
    pub input_seen: Vec<(String, u64)>,
    /// Its run (`PtySpawnConfig::run`): 0 from a build that didn't say.
    #[serde(default)]
    pub run: u64,
    /// A person's terminal (`PtySpawnConfig::personal`): false from a build that didn't say
    /// (before v2026.12.07), whose runs the start's sweep ends (`handoff::sweep_legacy`),
    /// none of them taken up as an agent's that was a person's.
    #[serde(default)]
    pub personal: bool,
    /// When its program started, on the boot's monotonic clock (`CLOCK_MONOTONIC`, which an
    /// exec keeps), in nanoseconds: 0 from a build that didn't say.
    #[serde(default)]
    pub started_ns: u64,
    /// The number of the last change of its screen the saved screen holds
    /// ([`crate::Snapshot`]): the next build numbers on from it. 0 from a build that didn't
    /// say (its clients attach again after the update all the same).
    #[serde(default)]
    pub seq: u64,
}

/// Whether a terminal of run `run` is the one of an agent's sockets of run `spawn`: the same
/// run, or one handed over by a build that didn't say its run ([`HandoffEntry::run`] 0: a
/// build before v2026.12.07, the first to say it), which is its agent's by tree and handle.
/// (Taken for another run, every agent running through an update from such a build would be
/// refused on its own socket.) Today the start's sweep (`handoff::sweep_legacy`) ends such a
/// build's agents before any of them asks, for the commit that began saying a run also raised
/// the runs' version (`handoff::RUNS_VERSION`) to 3: this is what holds if that sweep goes.
pub fn same_run(run: u64, spawn: u64) -> bool {
    run == spawn || run == 0
}

/// Now, on the boot's monotonic clock, in nanoseconds ([`HandoffEntry::started_ns`]).
pub fn monotonic_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime into a timespec of ours.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    (ts.tv_sec as u64).saturating_mul(1_000_000_000).saturating_add(ts.tv_nsec as u64)
}

/// Live PTY master fd + child PID.
pub struct SpawnedPty {
    pub master: OwnedFd,
    pub pid: libc::pid_t,
    /// When its program was forked ([`monotonic_ns`]): none for one adopted whose start
    /// wasn't said.
    pub started_ns: Option<u64>,
}

/// A new terminal: its two ends, each close-on-exec from the moment it exists, and its
/// size. (Opened by `openpty` and then marked, a program another thread started between the
/// two was given the terminal where it didn't close what it wasn't given, as each one the
/// daemon starts does (`fds::cloexec_from`) and a test's beside it in the same process need
/// not: held open after its own program had ended, the agent's end would go untold.)
fn open_pty(ws: &libc::winsize) -> io::Result<(OwnedFd, OwnedFd)> {
    // SAFETY: opens a new master; the descriptor is ours.
    let master = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC) };
    if master < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: just opened, and owned from here.
    let master = unsafe { OwnedFd::from_raw_fd(master) };
    // SAFETY: plain calls on a master we hold.
    if unsafe { libc::grantpt(master.as_raw_fd()) } != 0 || unsafe { libc::unlockpt(master.as_raw_fd()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // (Its other end, opened from the master itself: no path looked up again.)
    // SAFETY: TIOCGPTPEER on a master we hold opens its slave, with the flags given.
    let slave = unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCGPTPEER, libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC) };
    if slave < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: just opened, and owned from here.
    let slave = unsafe { OwnedFd::from_raw_fd(slave) };
    // SAFETY: TIOCSWINSZ with a winsize of ours.
    if unsafe { libc::ioctl(slave.as_raw_fd(), libc::TIOCSWINSZ, ws) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((master, slave))
}

pub fn set_cloexec(fd: RawFd, on: bool) {
    // SAFETY: fcntl on an owned fd.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags >= 0 {
            let new_flags = if on { flags | libc::FD_CLOEXEC } else { flags & !libc::FD_CLOEXEC };
            libc::fcntl(fd, libc::F_SETFD, new_flags);
        }
    }
}

/// Token Pool & proxy env vars stripped automatically whenever `allow_token_pool == false`.
const TOKEN_POOL_ENV_VARS: &[&str] = &[
    "OLO_POOL_URL",
    "OLO_POOL_HOST",
    "OLO_POOL_PORT",
    "OLO_POOL_TOKEN",
    "ANTHROPIC_BASE_URL",
    "OPENAI_BASE_URL",
    "GOOGLE_GEMINI_BASE_URL",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "https_proxy",
    "http_proxy",
    "all_proxy",
    "no_proxy",
    "AGY_CA_CERT",
    "NODE_EXTRA_CA_CERTS",
];

/// Safe baseline environment keys inherited from the daemon when starting a child agent.
/// Prevents leaking unrelated daemon secrets or session variables into subagents.
const BASE_ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "TZ",
    "TERM",
    "COLORTERM",
    "EDITOR",
    "VISUAL",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_STATE_HOME",
    "XDG_RUNTIME_DIR",
    "RUSTUP_HOME",
    "CARGO_HOME",
    "GOPATH",
    "NODE_PATH",
    "SSH_AUTH_SOCK",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_BASE_URL",
    "OPENAI_API_KEY",
    "OPENAI_BASE_URL",
    "GEMINI_API_KEY",
    "GOOGLE_GEMINI_BASE_URL",
    "OLO_POOL_URL",
    "OLO_POOL_HOST",
    "OLO_POOL_PORT",
    "OLO_POOL_TOKEN",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "NO_PROXY",
    "https_proxy",
    "http_proxy",
    "no_proxy",
    "PI_CODING_AGENT_DIR",
    "PI_CODING_AGENT_SESSION_DIR",
    // (The account's temporary folder, `~/tmp`, which the daemon sets as its own as it
    // starts: a run's own folder in it is given in its configuration.)
    "TMPDIR",
    "TMP",
    "TEMP",
    "TEMPDIR",
    "CLAUDE_CODE_TMPDIR",
];

/// The providers' keys the daemon may be given: each harness is given its own provider's
/// alone (`provider_keys_for`), a command none.
pub const PROVIDER_KEYS: &[&str] = &["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "GEMINI_API_KEY"];

fn env_key_allowed(k: &str) -> bool {
    k.starts_with("LC_") || BASE_ENV_ALLOWLIST.contains(&k)
}

impl SpawnedPty {
    /// Spawn a process inside a new Linux PTY, under its init.
    pub fn spawn(cfg: &PtySpawnConfig) -> Result<Self, PtyError> {
        if cfg.argv.is_empty() {
            return Err(PtyError::EmptyArgv);
        }

        // Construct clean child environment from an explicit allowlist before fork (no heap allocs after fork).
        let mut merged_env: BTreeMap<String, String> = std::env::vars().filter(|(k, _)| env_key_allowed(k)).collect();
        for k in &cfg.env_strip {
            merged_env.remove(k);
        }
        if !cfg.allow_token_pool {
            for &k in TOKEN_POOL_ENV_VARS {
                merged_env.remove(k);
            }
        }
        // Standard terminal identity for rich TUIs (Claude Code, Codex, Antigravity, Pi).
        merged_env.entry("TERM".into()).or_insert_with(|| "xterm-256color".into());
        merged_env.entry("COLORTERM".into()).or_insert_with(|| "truecolor".into());
        for (k, v) in &cfg.env {
            merged_env.insert(k.clone(), v.clone());
        }

        // (Under its init, which runs the workload with the environment it is given.)
        let (program, argv) = match &cfg.init {
            Some(init) => {
                let init = init.to_string_lossy().into_owned();
                let mut argv = vec![init.clone(), "agent-init".into()];
                if cfg.supervise.is_some() {
                    argv.extend(["--supervise".into(), SUPERVISE_FD.to_string()]);
                }
                argv.push("--".into());
                argv.extend(cfg.argv.iter().cloned());
                (init, argv)
            }
            None => (cfg.argv[0].clone(), cfg.argv.clone()),
        };
        let env = merged_env;
        let c_program = CString::new(program).map_err(|_| PtyError::InvalidString)?;
        let c_argv: Vec<CString> = argv.iter().map(|a| CString::new(a.as_str()).map_err(|_| PtyError::InvalidString)).collect::<Result<_, _>>()?;
        let mut c_argv_ptrs: Vec<*const libc::c_char> = c_argv.iter().map(|s| s.as_ptr()).collect();
        c_argv_ptrs.push(std::ptr::null());
        let c_cwd = CString::new(cfg.cwd.to_string_lossy().as_ref()).map_err(|_| PtyError::InvalidString)?;
        let c_env: Vec<CString> = env.iter().map(|(k, v)| CString::new(format!("{k}={v}")).map_err(|_| PtyError::InvalidString)).collect::<Result<_, _>>()?;
        let mut c_env_ptrs: Vec<*const libc::c_char> = c_env.iter().map(|s| s.as_ptr()).collect();
        c_env_ptrs.push(std::ptr::null());
        // (Above the numbers they are given in the child, so putting one there can't close
        // the other.)
        let high = |fd: RawFd| -> Result<OwnedFd, PtyError> {
            // SAFETY: F_DUPFD_CLOEXEC of a descriptor we hold.
            let dup = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 10) };
            if dup < 0 {
                return Err(PtyError::Io(io::Error::last_os_error()));
            }
            Ok(unsafe { OwnedFd::from_raw_fd(dup) })
        };
        let supervise_fd = cfg.supervise.as_ref().map(|f| high(f.as_raw_fd())).transpose()?;
        let supervise_raw = supervise_fd.as_ref().map_or(-1, |f| f.as_raw_fd());
        let under_init = cfg.init.is_some();
        // SAFETY: getpid has no preconditions.
        let parent = unsafe { libc::getpid() };

        let ws = libc::winsize { ws_row: cfg.rows, ws_col: cfg.cols, ws_xpixel: 0, ws_ypixel: 0 };
        let (master, slave) = open_pty(&ws).map_err(PtyError::Io)?;

        // Enable UTF-8 input processing on the PTY.
        unsafe {
            let mut tio: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(master.as_raw_fd(), &mut tio) == 0 {
                tio.c_iflag |= libc::IUTF8;
                libc::tcsetattr(master.as_raw_fd(), libc::TCSANOW, &tio);
            }
        }

        let slave_fd = slave.as_raw_fd();

        // SAFETY: fork + strictly async-signal-safe child setup (ZERO heap allocations!) + execvpe.
        let pid = unsafe { libc::fork() };
        if pid < 0 {
            return Err(PtyError::Io(io::Error::last_os_error()));
        }
        if pid == 0 {
            // Child process — strictly async-signal-safe calls only!
            unsafe {
                libc::setsid();
                libc::ioctl(slave_fd, libc::TIOCSCTTY as _, 0);
                libc::dup2(slave_fd, 0);
                libc::dup2(slave_fd, 1);
                libc::dup2(slave_fd, 2);
                // Reset signal dispositions inherited from daemon.
                for sig in [libc::SIGINT, libc::SIGQUIT, libc::SIGPIPE, libc::SIGTERM, libc::SIGHUP, libc::SIGCHLD] {
                    libc::signal(sig, libc::SIG_DFL);
                }
                let _ = libc::chdir(c_cwd.as_ptr());
                // The supervisor's channel where it is looked for, and nothing else of the
                // daemon's: every other descriptor closes as it starts (another agent's
                // terminal, a socket of the daemon's).
                if supervise_raw >= 0 {
                    libc::dup2(supervise_raw, SUPERVISE_FD);
                }
                // (From the first one not given: with no supervisor, whatever had its number
                // went in, a terminal of another run's while the daemon was handing over.)
                let first_closed = if supervise_raw >= 0 { SUPERVISE_FD + 1 } else { 3 };
                if olo_armada_proto::fds::cloexec_from(first_closed as u32).is_err() {
                    libc::_exit(126);
                }
                // (Its init ends the run if the daemon ends: as `SIGTERM` would. Asked of the
                // forking thread, which is the daemon's main one ([`crate::PtyManager::
                // fork_on_this_thread`]): the one that executes the next build at an update,
                // so the run is the next build's, not ended.)
                if under_init {
                    libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM, 0, 0, 0);
                    if libc::getppid() != parent {
                        libc::_exit(126);
                    }
                }
            }

            unsafe {
                libc::execvpe(c_program.as_ptr(), c_argv_ptrs.as_ptr(), c_env_ptrs.as_ptr());
                libc::_exit(127);
            }
        }
        drop(supervise_fd);
        drop(slave);
        Ok(Self { master, pid, started_ns: Some(monotonic_ns()) })
    }

    /// Adopt a master fd + pid inherited across a `SIGURG` hot-upgrade `exec`.
    ///
    /// # Safety
    /// `master_fd` must be a valid open PTY master file descriptor inherited from the previous daemon.
    pub unsafe fn adopt(master_fd: RawFd, pid: libc::pid_t, started_ns: Option<u64>) -> Self {
        set_cloexec(master_fd, true);
        let master = unsafe { OwnedFd::from_raw_fd(master_fd) };
        Self { master, pid, started_ns }
    }

    /// Update the PTY kernel window size (`TIOCSWINSZ`).
    pub fn resize(&self, cols: u16, rows: u16, cell_w: u16, cell_h: u16) -> io::Result<()> {
        let ws = libc::winsize { ws_row: rows.max(1), ws_col: cols.max(1), ws_xpixel: cols.saturating_mul(cell_w), ws_ypixel: rows.saturating_mul(cell_h) };
        // SAFETY: TIOCSWINSZ on valid master fd.
        if unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ as _, &ws) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Send a POSIX signal to the PTY's foreground process group (fallback to child pid).
    pub fn signal(&self, sig: libc::c_int) {
        unsafe {
            if libc::kill(-self.pid, sig) != 0 {
                let _ = libc::kill(self.pid, sig);
            }
        }
    }

    /// Non-blocking check whether the child has exited.
    pub fn try_wait(&self) -> Option<i32> {
        let mut status: libc::c_int = 0;
        // SAFETY: waitpid WNOHANG on our direct child.
        let r = unsafe { libc::waitpid(self.pid, &mut status, libc::WNOHANG) };
        if r == self.pid {
            if libc::WIFEXITED(status) {
                Some(libc::WEXITSTATUS(status))
            } else if libc::WIFSIGNALED(status) {
                Some(128 + libc::WTERMSIG(status))
            } else {
                Some(-1)
            }
        } else {
            None
        }
    }

    /// Keep master fd open across an imminent `exec` hot-upgrade.
    pub fn prepare_for_exec(&self) -> RawFd {
        let fd = self.master.as_raw_fd();
        set_cloexec(fd, false);
        fd
    }
}

/// Write a `SIGURG` hot-upgrade handoff manifest with `0600` permissions.
pub fn write_handoff_file(path: &Path, entries: &[HandoffEntry]) -> io::Result<()> {
    let data = serde_json::to_vec_pretty(entries).map_err(io::Error::other)?;
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, data)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    /// A terminal opened as another thread starts a program is never that program's: both
    /// ends are close-on-exec from the moment they exist. Opened by `openpty` and marked
    /// after, a program forked between the two kept the terminal open after its own had
    /// ended (its end never told). Here another thread forks in a loop as terminals are
    /// opened, and each child looks for a terminal it would keep across an exec.
    #[test]
    fn a_terminal_opened_as_another_thread_forks_is_never_inherited() {
        const ALONE: &str = "OLO_ARMADA_PTY_TEST_ALONE";
        if std::env::var_os(ALONE).is_none() {
            // (Run again in a process of its own, one test at a time: no terminal another
            // test opens, or hands over, is counted.)
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "pty::tests::a_terminal_opened_as_another_thread_forks_is_never_inherited", "--nocapture", "--test-threads=1"])
                .env(ALONE, "1")
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && said.contains("1 passed"), "{said}{}", String::from_utf8_lossy(&out.stderr));
            return;
        }
        // (What this process was given open is not its own: marked, so it isn't counted.)
        olo_armada_proto::fds::cloexec_from(3).unwrap();
        let opening = Arc::new(AtomicBool::new(true));
        let forker = {
            let opening = opening.clone();
            std::thread::spawn(move || {
                let (mut forks, mut kept) = (0u32, 0u32);
                while opening.load(Ordering::Relaxed) {
                    // SAFETY: the child calls only fcntl, isatty and _exit.
                    let pid = unsafe { libc::fork() };
                    if pid == 0 {
                        // A terminal's end open here and not close-on-exec: what an exec keeps.
                        let kept = (3..1024).any(|fd| {
                            // SAFETY: plain calls on a descriptor number, open or not.
                            let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
                            flags >= 0 && flags & libc::FD_CLOEXEC == 0 && unsafe { libc::isatty(fd) } == 1
                        });
                        // SAFETY: ends the child at once.
                        unsafe { libc::_exit(i32::from(kept)) };
                    }
                    assert!(pid > 0, "fork: {}", io::Error::last_os_error());
                    let mut status = 0;
                    // SAFETY: waits for the child just forked.
                    unsafe { libc::waitpid(pid, &mut status, 0) };
                    forks += 1;
                    kept += u32::from(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 1);
                }
                (forks, kept)
            })
        };
        let ws = libc::winsize { ws_row: 24, ws_col: 80, ws_xpixel: 0, ws_ypixel: 0 };
        for _ in 0..OPENS {
            let (master, slave) = open_pty(&ws).unwrap();
            drop((master, slave));
        }
        opening.store(false, Ordering::Relaxed);
        let (forks, kept) = forker.join().unwrap();
        assert!(forks > 0, "nothing forked while the terminals were opened");
        assert_eq!(kept, 0, "{kept} of {forks} programs started as terminals were opened were given one");
    }

    /// How many terminals the test opens.
    const OPENS: u32 = 3000;
}
