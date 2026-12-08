//! Low-level Linux PTY spawning, privilege separation, environment hygiene,
//! and `SIGURG` hot-upgrade FD handoff.

use std::collections::BTreeMap;
use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};

use olo_armada_proto::PathAcl;
use serde::{Deserialize, Serialize};

use crate::sandbox::{ARGS_FD, SUPERVISE_FD, Sandbox, enable_no_new_privs, sandboxed};

#[derive(Debug, thiserror::Error)]
pub enum PtyError {
    #[error("pty syscall failed: {0}")]
    Io(#[from] io::Error),
    #[error("empty command argv")]
    EmptyArgv,
    #[error("invalid NUL byte in spawn argument")]
    InvalidString,
    #[error("sandbox configuration failed closed: {0}")]
    Sandbox(String),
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
    /// False by default: child sets `PR_SET_NO_NEW_PRIVS=1`.
    pub allow_sudo: bool,
    /// False strips Token Pool & proxy overrides (e.g. for Antigravity).
    pub allow_token_pool: bool,
    pub path_acl: PathAcl,
    /// The sandbox it runs in. None runs it as it is: for tests alone (the daemon starts
    /// nothing outside one).
    pub sandbox: Option<Sandbox>,
    /// The sandbox's end of the socket pair its supervisor talks to the daemon on (an
    /// agent's), given to the sandbox's init as [`SUPERVISE_FD`].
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
    /// A person's terminal (`PtySpawnConfig::personal`): false from a build that didn't say.
    #[serde(default)]
    pub personal: bool,
    /// When its program started, on the boot's monotonic clock (`CLOCK_MONOTONIC`, which an
    /// exec keeps), in nanoseconds: 0 from a build that didn't say.
    #[serde(default)]
    pub started_ns: u64,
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
];

/// The providers' keys the daemon may be given: each harness is given its own provider's
/// alone (`provider_keys_for`), a command none.
pub const PROVIDER_KEYS: &[&str] = &["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "GEMINI_API_KEY"];

fn env_key_allowed(k: &str) -> bool {
    k.starts_with("LC_") || BASE_ENV_ALLOWLIST.contains(&k)
}

impl SpawnedPty {
    /// Spawn a process inside a new Linux PTY, in its sandbox.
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

        // In its sandbox: bwrap, its arguments (the workload's environment among them) in a
        // memory file it reads, and an environment of its own with nothing of the
        // workload's (bwrap itself runs outside every sandbox: nothing an agent's manifest
        // says, a library to preload least of all, reaches it).
        let (program, argv, env, args_file) = match &cfg.sandbox {
            Some(sb) => {
                let launch = sandboxed(sb, &cfg.path_acl, &cfg.argv, &merged_env, &cfg.cwd, &cfg.cwd, cfg.supervise.is_some()).map_err(PtyError::Sandbox)?;
                let file = launch.args_file().map_err(PtyError::Io)?;
                (launch.bwrap.clone(), launch.argv(), launch.env.into_iter().collect::<BTreeMap<_, _>>(), Some(file))
            }
            None => (cfg.argv[0].clone(), cfg.argv.clone(), merged_env, None),
        };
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
        let args_fd = args_file.as_ref().map(|f| high(f.as_raw_fd())).transpose()?;
        let supervise_fd = cfg.supervise.as_ref().map(|f| high(f.as_raw_fd())).transpose()?;
        let args_raw = args_fd.as_ref().map_or(-1, |f| f.as_raw_fd());
        let supervise_raw = supervise_fd.as_ref().map_or(-1, |f| f.as_raw_fd());
        let sandboxed = cfg.sandbox.is_some();

        let ws = libc::winsize { ws_row: cfg.rows, ws_col: cfg.cols, ws_xpixel: 0, ws_ypixel: 0 };
        let mut master: RawFd = -1;
        let mut slave: RawFd = -1;
        // SAFETY: openpty populates master and slave fds.
        if unsafe { libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null(), &ws) } != 0 {
            return Err(PtyError::Io(io::Error::last_os_error()));
        }
        // SAFETY: openpty returned valid owned fds.
        let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
        set_cloexec(master.as_raw_fd(), true);
        set_cloexec(slave.as_raw_fd(), true);

        // Enable UTF-8 input processing on the PTY.
        unsafe {
            let mut tio: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(master.as_raw_fd(), &mut tio) == 0 {
                tio.c_iflag |= libc::IUTF8;
                libc::tcsetattr(master.as_raw_fd(), libc::TCSANOW, &tio);
            }
        }

        let slave_fd = slave.as_raw_fd();
        let allow_sudo = cfg.allow_sudo;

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
                // bwrap's arguments and the supervisor's channel where they are looked for,
                // and nothing else of the daemon's: every other descriptor closes as it
                // starts (another agent's terminal, a socket of the daemon's).
                if args_raw >= 0 {
                    libc::dup2(args_raw, ARGS_FD);
                }
                if supervise_raw >= 0 {
                    libc::dup2(supervise_raw, SUPERVISE_FD);
                }
                // (From the first one not given: with no supervisor, whatever had its number
                // went in, a terminal of another run's while the daemon was handing over.)
                let first_closed = if supervise_raw >= 0 {
                    SUPERVISE_FD + 1
                } else if args_raw >= 0 {
                    ARGS_FD + 1
                } else {
                    3
                };
                if olo_armada_proto::fds::cloexec_from(first_closed as u32).is_err() {
                    libc::_exit(126);
                }
            }
            if !sandboxed && !allow_sudo {
                let _ = enable_no_new_privs();
            }

            unsafe {
                libc::execvpe(c_program.as_ptr(), c_argv_ptrs.as_ptr(), c_env_ptrs.as_ptr());
                libc::_exit(127);
            }
        }
        drop(args_fd);
        drop(supervise_fd);
        drop(args_file);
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
