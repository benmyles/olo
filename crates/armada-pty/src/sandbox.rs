//! Kernel-enforced privilege separation (`PR_SET_NO_NEW_PRIVS=1`) and
//! Linux Landlock / optional `bwrap` path ACL enforcement for spawned agents.

use std::ffi::CString;
use std::path::{Path, PathBuf};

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
/// `own`: a folder of the account's where the sandbox keeps the account's own copies
/// of what its programs would refuse in it ([`ssh_configs_for_sandbox`]), and `home`
/// the account's home, whose SSH configuration is read for them.
///
/// Fails CLOSED: returns `Err` if `acl.closed` is non-empty and `bwrap` is unavailable,
/// or if a closed path cannot be safely masked inside the mount namespace.
pub fn wrap_bwrap_args(acl: &PathAcl, argv: &[String], own: Option<&Path>, home: Option<&Path>) -> Result<Option<Vec<String>>, String> {
    if acl.closed.is_empty() || argv.is_empty() {
        return Ok(None);
    }
    let bwrap = find_bwrap().ok_or_else(|| "path_acl.closed is configured, but `bwrap` (bubblewrap) was not found; refusing to start agent without closed-path isolation".to_owned())?;
    let mut out = vec![bwrap, "--dev-bind".into(), "/".into(), "/".into(), "--die-with-parent".into()];
    if let Some(own) = own {
        for (copy, path) in ssh_configs_for_sandbox(own, home) {
            if !acl.closed.iter().any(|closed| path.starts_with(closed)) {
                out.extend(["--ro-bind".into(), copy.to_string_lossy().into_owned(), path.to_string_lossy().into_owned()]);
            }
        }
    }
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

/// ssh's own configuration, which names what else it reads (`Include`).
const SSH_SYSTEM_CONFIG: &str = "/etc/ssh/ssh_config";
/// How deep ssh lets its configuration include (OpenSSH's `READCONF_MAX_DEPTH`).
const SSH_INCLUDE_DEPTH: usize = 16;

/// The files ssh reads beside its own configuration (what `Include` names: Fedora's
/// `/etc/ssh/ssh_config.d/*.conf`, and the crypto policy's file one of them includes)
/// that are root's, each with the account's own copy of it, made or brought up to
/// date in `own`: (the copy, the file). The sandbox's user namespace has no root, so a
/// file of root's is nobody's in it, and ssh refuses a configuration file that isn't
/// root's or its own ("Bad owner or permissions on
/// /etc/ssh/ssh_config.d/20-systemd-ssh-proxy.conf"): every `ssh`, and `git` over it,
/// failed in a terminal of Olo Agent Armada's on a Fedora host (Ben, 2026-12-05). The
/// account's own copy, put over the file in the sandbox, says the same and is the
/// account's. (Read again for each sandbox: what changed in /etc since is in the
/// next.) None for an account that is root, whose namespace has root.
pub fn ssh_configs_for_sandbox(own: &Path, home: Option<&Path>) -> Vec<(PathBuf, PathBuf)> {
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        return Vec::new();
    }
    let mut included = Vec::new();
    ssh_included(Path::new(SSH_SYSTEM_CONFIG), false, home, 0, &mut included);
    if let Some(home) = home {
        ssh_included(&home.join(".ssh/config"), true, Some(home), 0, &mut included);
    }
    let dir = own.join("ssh");
    let mut out: Vec<(PathBuf, PathBuf)> = Vec::new();
    for path in included {
        // (Where it leads: a crypto policy's file is a link.)
        let Ok(real) = std::fs::canonicalize(&path) else { continue };
        let Ok(meta) = std::fs::metadata(&real) else { continue };
        if !meta.is_file() || std::os::unix::fs::MetadataExt::uid(&meta) != 0 || out.iter().any(|(_, p)| *p == real) {
            continue;
        }
        let Ok(bytes) = std::fs::read(&real) else { continue };
        let copy = dir.join(real.to_string_lossy().trim_start_matches('/').replace('/', "%"));
        if std::fs::read(&copy).ok().as_deref() != Some(bytes.as_slice()) && write_copy(&dir, &copy, &bytes).is_err() {
            continue;
        }
        out.push((copy, real));
    }
    out
}

/// `bytes` put at `copy` whole (written beside it and renamed over it: a sandbox
/// starting meanwhile reads the old or the new), readable by all and written by the
/// account alone, as ssh wants a configuration file.
fn write_copy(dir: &Path, copy: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    std::fs::create_dir_all(dir)?;
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!(".new-{}-{n}", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644))?;
    std::fs::rename(&tmp, copy).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// The files `config` includes (`Include`), and what those include, as ssh finds them:
/// a relative name in `~/.ssh` for the account's configuration (`user`), in `/etc/ssh`
/// for the system's; `~/` the home; `*` and `?` in a pattern's last part.
fn ssh_included(config: &Path, user: bool, home: Option<&Path>, depth: usize, out: &mut Vec<PathBuf>) {
    if depth >= SSH_INCLUDE_DEPTH {
        return;
    }
    let Ok(text) = std::fs::read_to_string(config) else { return };
    for line in text.lines() {
        let line = line.trim_start();
        let end = line.find(|c: char| c.is_whitespace() || c == '=').unwrap_or(line.len());
        if !line[..end].eq_ignore_ascii_case("include") {
            continue;
        }
        let rest = line[end..].trim_start();
        let rest = rest.strip_prefix('=').unwrap_or(rest);
        for arg in ssh_words(rest) {
            let path = if arg.starts_with('/') {
                PathBuf::from(&arg)
            } else if let Some(under) = arg.strip_prefix("~/") {
                let Some(home) = home else { continue };
                home.join(under)
            } else if arg.starts_with('~') {
                // (Another account's home: not this one's to read.)
                continue;
            } else if user {
                let Some(home) = home else { continue };
                home.join(".ssh").join(&arg)
            } else {
                Path::new("/etc/ssh").join(&arg)
            };
            for found in matching(&path) {
                if !out.contains(&found) {
                    out.push(found.clone());
                    ssh_included(&found, user, home, depth + 1, out);
                }
            }
        }
    }
}

/// A line's words as ssh splits them: by spaces, a word in quotes whole, and nothing
/// from a `#` that begins a word on.
fn ssh_words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut chars = line.chars().peekable();
    loop {
        while chars.next_if(|c| c.is_whitespace()).is_some() {}
        let Some(&first) = chars.peek() else { break };
        if first == '#' {
            break;
        }
        let mut word = String::new();
        let mut quote = None;
        while let Some(&c) = chars.peek() {
            match quote {
                Some(q) if c == q => quote = None,
                Some(_) => word.push(c),
                None if c == '"' || c == '\'' => quote = Some(c),
                None if c.is_whitespace() => break,
                None => word.push(c),
            }
            chars.next();
        }
        words.push(word);
    }
    words
}

/// The files a pattern names, as ssh's `glob` finds them: itself without `*` or `?`;
/// with them in its last part, the files in its folder whose names match (those
/// beginning with a dot only where the pattern does), in order.
fn matching(pattern: &Path) -> Vec<PathBuf> {
    let wild = |s: &str| s.contains(['*', '?']);
    let (Some(parent), Some(name)) = (pattern.parent(), pattern.file_name().and_then(|n| n.to_str())) else { return Vec::new() };
    if !wild(name) {
        return if pattern.is_file() { vec![pattern.to_owned()] } else { Vec::new() };
    }
    if wild(&parent.to_string_lossy()) {
        return Vec::new();
    }
    let mut found: Vec<PathBuf> = std::fs::read_dir(parent)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(|n| (!n.starts_with('.') || name.starts_with('.')) && wildcard(name.as_bytes(), n.as_bytes())))
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect();
    found.sort();
    found
}

/// Whether `name` matches `pattern`, `*` any run of characters and `?` one.
fn wildcard(pattern: &[u8], name: &[u8]) -> bool {
    let (mut p, mut n) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        match pattern.get(p) {
            Some(b'*') => {
                star = Some((p, n));
                p += 1;
            }
            Some(&c) if c == b'?' || c == name[n] => {
                p += 1;
                n += 1;
            }
            _ => match star {
                Some((sp, sn)) => {
                    p = sp + 1;
                    n = sn + 1;
                    star = Some((sp, sn + 1));
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|&c| c == b'*')
}
