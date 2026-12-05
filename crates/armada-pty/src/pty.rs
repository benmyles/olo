//! Low-level Linux PTY spawning, privilege separation, environment hygiene,
//! and `SIGURG` hot-upgrade FD handoff.

use std::collections::BTreeMap;
use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};

use olo_armada_proto::PathAcl;
use serde::{Deserialize, Serialize};

use crate::sandbox::{PreparedLandlock, apply_prepared_landlock, enable_no_new_privs, wrap_bwrap_args};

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
    /// A folder of the account's where a sandbox keeps the account's own copies of what
    /// its programs would refuse in it (ssh's configuration: `sandbox::ssh_configs_for_sandbox`).
    pub sandbox_dir: Option<PathBuf>,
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
}

/// Live PTY master fd + child PID.
pub struct SpawnedPty {
    pub master: OwnedFd,
    pub pid: libc::pid_t,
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

fn env_key_allowed(k: &str) -> bool {
    k.starts_with("LC_") || BASE_ENV_ALLOWLIST.contains(&k)
}

impl SpawnedPty {
    /// Spawn a process inside a new Linux PTY with optional `PR_SET_NO_NEW_PRIVS`
    /// and Landlock / bwrap path ACLs.
    pub fn spawn(cfg: &PtySpawnConfig) -> Result<Self, PtyError> {
        if cfg.argv.is_empty() {
            return Err(PtyError::EmptyArgv);
        }

        // Apply bwrap wrapper when closed paths need mount hiding (fails CLOSED if bwrap missing!).
        let home = cfg.env.get("HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(PathBuf::from));
        let effective_argv = match wrap_bwrap_args(&cfg.path_acl, &cfg.argv, cfg.sandbox_dir.as_deref(), home.as_deref()) {
            Ok(Some(wrapped)) => wrapped,
            Ok(None) => cfg.argv.clone(),
            Err(why) => return Err(PtyError::Sandbox(why)),
        };

        // Pre-build Landlock ruleset BEFORE fork() so child does zero heap allocations after fork!
        let prepared_landlock = PreparedLandlock::prepare(&cfg.path_acl, &cfg.cwd);
        let landlock_fd = prepared_landlock.as_ref().map(|p| p.raw_fd()).unwrap_or(-1);

        let c_argv: Vec<CString> = effective_argv.iter().map(|a| CString::new(a.as_str()).map_err(|_| PtyError::InvalidString)).collect::<Result<_, _>>()?;
        let mut c_argv_ptrs: Vec<*const libc::c_char> = c_argv.iter().map(|s| s.as_ptr()).collect();
        c_argv_ptrs.push(std::ptr::null());

        let c_cwd = CString::new(cfg.cwd.to_string_lossy().as_ref()).map_err(|_| PtyError::InvalidString)?;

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
        let c_env: Vec<CString> = merged_env.iter().map(|(k, v)| CString::new(format!("{k}={v}")).map_err(|_| PtyError::InvalidString)).collect::<Result<_, _>>()?;
        let mut c_env_ptrs: Vec<*const libc::c_char> = c_env.iter().map(|s| s.as_ptr()).collect();
        c_env_ptrs.push(std::ptr::null());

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
            }
            if !allow_sudo {
                let _ = enable_no_new_privs();
            }
            if landlock_fd >= 0 {
                let _ = apply_prepared_landlock(landlock_fd);
            }

            unsafe {
                libc::execvpe(c_argv_ptrs[0], c_argv_ptrs.as_ptr(), c_env_ptrs.as_ptr());
                libc::_exit(127);
            }
        }
        drop(prepared_landlock);
        drop(slave);
        Ok(Self { master, pid })
    }

    /// Adopt a master fd + pid inherited across a `SIGURG` hot-upgrade `exec`.
    ///
    /// # Safety
    /// `master_fd` must be a valid open PTY master file descriptor inherited from the previous daemon.
    pub unsafe fn adopt(master_fd: RawFd, pid: libc::pid_t) -> Self {
        set_cloexec(master_fd, true);
        let master = unsafe { OwnedFd::from_raw_fd(master_fd) };
        Self { master, pid }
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

/// Load and remove a hot-upgrade handoff manifest after `exec`.
pub fn take_handoff_file(path: &Path) -> io::Result<Vec<HandoffEntry>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let bytes = std::fs::read(path)?;
    let _ = std::fs::remove_file(path);
    serde_json::from_slice(&bytes).map_err(io::Error::other)
}
