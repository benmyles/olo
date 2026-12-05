//! Kernel-enforced privilege separation (`PR_SET_NO_NEW_PRIVS=1`) and
//! Linux Landlock / optional `bwrap` path ACL enforcement for spawned agents.

use std::ffi::CString;
use std::path::Path;

use olo_armada_proto::PathAcl;

/// Result of applying path ACL rules in a spawned agent process.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AclReport {
    pub no_new_privs: bool,
    pub landlock_applied: bool,
    pub bwrap_used: bool,
    pub note: Option<String>,
}

/// Apply `PR_SET_NO_NEW_PRIVS=1` in the current (child) process so `sudo` and
/// setuid binaries can never elevate privileges.
#[cfg(target_os = "linux")]
pub fn enable_no_new_privs() -> bool {
    // SAFETY: prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) is async-signal-safe and standard on Linux >= 3.5.
    unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0 }
}

#[cfg(not(target_os = "linux"))]
pub fn enable_no_new_privs() -> bool {
    false
}

// Linux Landlock ABI v1/v2 syscall numbers & constants (x86_64 & aarch64).
#[cfg(target_os = "linux")]
mod landlock_sys {
    #[cfg(target_arch = "x86_64")]
    pub const SYS_LANDLOCK_CREATE_RULESET: libc::c_long = 444;
    #[cfg(target_arch = "x86_64")]
    pub const SYS_LANDLOCK_ADD_RULE: libc::c_long = 445;
    #[cfg(target_arch = "x86_64")]
    pub const SYS_LANDLOCK_RESTRICT_SELF: libc::c_long = 446;

    #[cfg(target_arch = "aarch64")]
    pub const SYS_LANDLOCK_CREATE_RULESET: libc::c_long = 444;
    #[cfg(target_arch = "aarch64")]
    pub const SYS_LANDLOCK_ADD_RULE: libc::c_long = 445;
    #[cfg(target_arch = "aarch64")]
    pub const SYS_LANDLOCK_RESTRICT_SELF: libc::c_long = 446;

    pub const LANDLOCK_RULE_PATH_BENEATH: u32 = 1;

    pub const ACCESS_FS_WRITE_FILE: u64 = 1 << 1;
    pub const ACCESS_FS_REMOVE_DIR: u64 = 1 << 4;
    pub const ACCESS_FS_REMOVE_FILE: u64 = 1 << 5;
    pub const ACCESS_FS_MAKE_CHAR: u64 = 1 << 6;
    pub const ACCESS_FS_MAKE_DIR: u64 = 1 << 7;
    pub const ACCESS_FS_MAKE_REG: u64 = 1 << 8;
    pub const ACCESS_FS_MAKE_SOCK: u64 = 1 << 9;
    pub const ACCESS_FS_MAKE_FIFO: u64 = 1 << 10;
    pub const ACCESS_FS_MAKE_BLOCK: u64 = 1 << 11;
    pub const ACCESS_FS_MAKE_SYM: u64 = 1 << 12;

    pub const ACCESS_FS_WRITE_ALL: u64 = ACCESS_FS_WRITE_FILE
        | ACCESS_FS_REMOVE_DIR
        | ACCESS_FS_REMOVE_FILE
        | ACCESS_FS_MAKE_CHAR
        | ACCESS_FS_MAKE_DIR
        | ACCESS_FS_MAKE_REG
        | ACCESS_FS_MAKE_SOCK
        | ACCESS_FS_MAKE_FIFO
        | ACCESS_FS_MAKE_BLOCK
        | ACCESS_FS_MAKE_SYM;

    #[repr(C)]
    pub struct RulesetAttr {
        pub handled_access_fs: u64,
    }

    #[repr(C, packed)]
    pub struct PathBeneathAttr {
        pub allowed_access: u64,
        pub parent_fd: i32,
    }
}

/// Pre-built Linux Landlock ruleset fd created BEFORE `fork()` so the child
/// process performs ZERO heap allocations between `fork()` and `exec()`.
#[cfg(target_os = "linux")]
pub struct PreparedLandlock {
    ruleset_fd: i32,
}

#[cfg(target_os = "linux")]
impl PreparedLandlock {
    pub fn prepare(acl: &PathAcl, cwd: &Path) -> Option<Self> {
        use landlock_sys::*;
        if acl.read_only.is_empty() && acl.allow_write.is_empty() {
            return None;
        }
        let attr = RulesetAttr { handled_access_fs: ACCESS_FS_WRITE_ALL };
        // SAFETY: direct Linux Landlock ABI v1 syscall; returns -1/ENOSYS on unsupported kernels.
        let ruleset_fd = unsafe { libc::syscall(SYS_LANDLOCK_CREATE_RULESET, &attr as *const RulesetAttr, std::mem::size_of::<RulesetAttr>(), 0u32) } as i32;
        if ruleset_fd < 0 {
            return None;
        }
        // Keep FD_CLOEXEC so the ruleset fd never leaks into exec'd child binaries.
        unsafe {
            let flags = libc::fcntl(ruleset_fd, libc::F_GETFD);
            if flags >= 0 {
                libc::fcntl(ruleset_fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
            }
        }

        let add_path = |path: &str, access: u64| {
            if let Ok(cpath) = CString::new(path) {
                // SAFETY: O_PATH | O_CLOEXEC opens only a path reference fd for Landlock.
                let fd = unsafe { libc::open(cpath.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
                if fd >= 0 {
                    let rule = PathBeneathAttr { allowed_access: access, parent_fd: fd };
                    unsafe {
                        libc::syscall(SYS_LANDLOCK_ADD_RULE, ruleset_fd, LANDLOCK_RULE_PATH_BENEATH, &rule as *const PathBeneathAttr, 0u32);
                        libc::close(fd);
                    }
                }
            }
        };

        let mut writable: Vec<String> = vec!["/dev".into(), "/var/tmp".into(), "/tmp".into()];
        if let Some(s) = cwd.to_str() {
            writable.push(s.to_owned());
        }
        writable.extend(acl.allow_write.iter().cloned());
        for p in writable {
            if !acl.read_only.iter().any(|ro| ro == &p) && !acl.closed.iter().any(|cl| cl == &p) {
                add_path(&p, ACCESS_FS_WRITE_ALL);
            }
        }
        Some(Self { ruleset_fd })
    }

    pub fn raw_fd(&self) -> i32 {
        self.ruleset_fd
    }
}

#[cfg(target_os = "linux")]
impl Drop for PreparedLandlock {
    fn drop(&mut self) {
        if self.ruleset_fd >= 0 {
            unsafe {
                libc::close(self.ruleset_fd);
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub struct PreparedLandlock;

#[cfg(not(target_os = "linux"))]
impl PreparedLandlock {
    pub fn prepare(_acl: &PathAcl, _cwd: &Path) -> Option<Self> {
        None
    }

    pub fn raw_fd(&self) -> i32 {
        -1
    }
}

/// Apply a pre-built Landlock ruleset fd inside the forked child process.
/// Async-signal-safe: performs ZERO heap allocations and ZERO lock acquisitions.
#[cfg(target_os = "linux")]
pub fn apply_prepared_landlock(ruleset_fd: i32) -> bool {
    if ruleset_fd < 0 {
        return false;
    }
    if !enable_no_new_privs() {
        return false;
    }
    // SAFETY: async-signal-safe direct syscalls after fork().
    let restricted = unsafe { libc::syscall(landlock_sys::SYS_LANDLOCK_RESTRICT_SELF, ruleset_fd, 0u32) == 0 };
    unsafe {
        libc::close(ruleset_fd);
    }
    restricted
}

#[cfg(not(target_os = "linux"))]
pub fn apply_prepared_landlock(_ruleset_fd: i32) -> bool {
    false
}

/// Apply Landlock filesystem write restrictions in the current process.
pub fn apply_landlock_acl(acl: &PathAcl, cwd: &Path) -> bool {
    match PreparedLandlock::prepare(acl, cwd) {
        Some(prep) => {
            let fd = prep.raw_fd();
            std::mem::forget(prep);
            apply_prepared_landlock(fd)
        }
        None => false,
    }
}

pub(crate) fn find_bwrap() -> Option<String> {
    for candidate in ["/usr/bin/bwrap", "/bin/bwrap", "/usr/local/bin/bwrap"] {
        if Path::new(candidate).is_file() {
            return Some(candidate.to_owned());
        }
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in path_var.split(':') {
            let p = Path::new(dir).join("bwrap");
            if p.is_file() {
                return Some(p.to_string_lossy().to_string());
            }
        }
    }
    None
}

/// If `acl.closed` paths are declared, wrap `argv` with `bwrap` so closed subtrees
/// are masked with an empty tmpfs (or `/dev/null` for files) while keeping explicit
/// `acl.allow_read` files bind-mounted read-only.
///
/// Fails CLOSED: returns `Err` if `acl.closed` is non-empty and `bwrap` is unavailable,
/// or if a closed path cannot be safely masked inside the mount namespace.
pub fn wrap_bwrap_args(acl: &PathAcl, argv: &[String]) -> Result<Option<Vec<String>>, String> {
    if acl.closed.is_empty() || argv.is_empty() {
        return Ok(None);
    }
    let bwrap = find_bwrap().ok_or_else(|| "path_acl.closed is configured, but `bwrap` (bubblewrap) was not found; refusing to start agent without closed-path isolation".to_owned())?;
    let mut out = vec![bwrap, "--dev-bind".into(), "/".into(), "/".into(), "--die-with-parent".into()];
    for ro in &acl.read_only {
        if Path::new(ro).exists() {
            out.extend(["--ro-bind".into(), ro.clone(), ro.clone()]);
        }
    }
    for closed in &acl.closed {
        let p = Path::new(closed);
        if p.is_dir() {
            out.extend(["--tmpfs".into(), closed.clone()]);
        } else if p.is_file() {
            out.extend(["--ro-bind".into(), "/dev/null".into(), closed.clone()]);
        } else if p.parent().is_some_and(Path::exists) {
            // Non-existent path whose parent exists: mask it with an empty tmpfs so
            // even if created later on the host, this agent can never read it.
            out.extend(["--tmpfs".into(), closed.clone()]);
        } else {
            return Err(format!("cannot mask non-existent closed path `{closed}` whose parent does not exist"));
        }
    }
    for allow in &acl.allow_read {
        if Path::new(allow).exists() {
            out.extend(["--ro-bind".into(), allow.clone(), allow.clone()]);
        }
    }
    for allow in &acl.allow_write {
        if Path::new(allow).exists() {
            out.extend(["--bind".into(), allow.clone(), allow.clone()]);
        }
    }
    out.push("--".into());
    out.extend(argv.iter().cloned());
    Ok(Some(out))
}
