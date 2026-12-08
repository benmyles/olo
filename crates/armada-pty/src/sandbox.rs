//! The sandbox everything an agent runs is in (bubblewrap's namespaces and mounts, then
//! Linux Landlock from inside), and the init that starts it there.

use std::collections::BTreeMap;
use std::ffi::CString;
use std::path::{Path, PathBuf};

use olo_armada_proto::PathAcl;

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

// Linux Landlock's system calls and constants (the same numbers on x86_64 and aarch64).
#[cfg(target_os = "linux")]
mod landlock_sys {
    pub const SYS_LANDLOCK_CREATE_RULESET: libc::c_long = 444;
    pub const SYS_LANDLOCK_ADD_RULE: libc::c_long = 445;
    pub const SYS_LANDLOCK_RESTRICT_SELF: libc::c_long = 446;

    pub const LANDLOCK_CREATE_RULESET_VERSION: u32 = 1;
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

    /// Landlock ABI 3: a file's truncation (by its path, `truncate`, `O_TRUNC`).
    pub const ACCESS_FS_TRUNCATE: u64 = 1 << 14;

    /// Landlock ABI 6: abstract Unix sockets and signals scoped to the domain.
    pub const SCOPE_ABSTRACT_UNIX_SOCKET: u64 = 1 << 0;
    pub const SCOPE_SIGNAL: u64 = 1 << 1;

    #[repr(C)]
    pub struct RulesetAttr {
        pub handled_access_fs: u64,
        pub handled_access_net: u64,
        pub scoped: u64,
    }

    #[repr(C, packed)]
    pub struct PathBeneathAttr {
        pub allowed_access: u64,
        pub parent_fd: i32,
    }
}

/// What Landlock did in a sandbox: its ABI (0: the kernel has none), whether writes were
/// limited to the policy's places, and whether abstract sockets and signals were kept to
/// the sandbox (ABI 6 and later).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LandlockReport {
    pub abi: i64,
    pub writes_limited: bool,
    pub scoped: bool,
}

/// Puts the calling process (and all it starts) in a Landlock domain of its own: writes
/// only beneath `writable` when `limit_writes`, and on ABI 6 and later abstract Unix sockets
/// and signals kept inside the domain (another agent's processes, the daemon's, the
/// person's: none can be reached). A limit asked for that the kernel can't make is an
/// error; one only an older kernel lacks is said in the report. Called in the sandbox, after
/// its mounts, so the paths are the sandbox's own.
#[cfg(target_os = "linux")]
pub fn landlock_restrict(writable: &[String], limit_writes: bool) -> Result<LandlockReport, String> {
    use landlock_sys::*;
    // SAFETY: the version query takes no attribute.
    let abi = unsafe { libc::syscall(SYS_LANDLOCK_CREATE_RULESET, std::ptr::null::<RulesetAttr>(), 0usize, LANDLOCK_CREATE_RULESET_VERSION) };
    if abi < 1 {
        return if limit_writes { Err("the policy limits where this agent writes, and this kernel has no Landlock to do it with".into()) } else { Ok(LandlockReport::default()) };
    }
    let scoped = if abi >= 6 { SCOPE_ABSTRACT_UNIX_SOCKET | SCOPE_SIGNAL } else { 0 };
    // (A file's truncation is a write too, where the kernel can limit it (ABI 3): unhandled,
    // a file it may not write to beneath a folder it may read was emptied by its path.)
    let writes = ACCESS_FS_WRITE_ALL | if abi >= 3 { ACCESS_FS_TRUNCATE } else { 0 };
    let handled_access_fs = if limit_writes { writes } else { 0 };
    if handled_access_fs == 0 && scoped == 0 {
        return Ok(LandlockReport { abi, ..Default::default() });
    }
    let attr = RulesetAttr { handled_access_fs, handled_access_net: 0, scoped };
    // (ABI 1 to 3 know the first field only; 4 and 5 the first two.)
    let size = if abi >= 6 {
        std::mem::size_of::<RulesetAttr>()
    } else if abi >= 4 {
        16
    } else {
        8
    };
    // SAFETY: a ruleset of the size this kernel knows.
    let ruleset = unsafe { libc::syscall(SYS_LANDLOCK_CREATE_RULESET, &attr as *const RulesetAttr, size, 0u32) } as i32;
    if ruleset < 0 {
        return Err(format!("Landlock: {}", std::io::Error::last_os_error()));
    }
    let close = |fd: i32| unsafe {
        libc::close(fd);
    };
    if limit_writes {
        for path in writable {
            let Ok(cpath) = CString::new(path.as_str()) else { continue };
            // SAFETY: O_PATH opens a reference to the path for the rule.
            let fd = unsafe { libc::open(cpath.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
            if fd < 0 {
                continue;
            }
            let rule = PathBeneathAttr { allowed_access: writes, parent_fd: fd };
            // SAFETY: a path-beneath rule on our ruleset.
            let added = unsafe { libc::syscall(SYS_LANDLOCK_ADD_RULE, ruleset, LANDLOCK_RULE_PATH_BENEATH, &rule as *const PathBeneathAttr, 0u32) };
            close(fd);
            if added != 0 {
                let why = std::io::Error::last_os_error();
                close(ruleset);
                return Err(format!("Landlock: a rule for {path}: {why}"));
            }
        }
    }
    if !enable_no_new_privs() {
        close(ruleset);
        return Err("no_new_privs could not be set".into());
    }
    // SAFETY: restricts this thread's (and its children's) domain.
    let restricted = unsafe { libc::syscall(SYS_LANDLOCK_RESTRICT_SELF, ruleset, 0u32) };
    let why = std::io::Error::last_os_error();
    close(ruleset);
    if restricted != 0 {
        return Err(format!("Landlock: {why}"));
    }
    Ok(LandlockReport { abi, writes_limited: limit_writes, scoped: scoped != 0 })
}

#[cfg(not(target_os = "linux"))]
pub fn landlock_restrict(_writable: &[String], limit_writes: bool) -> Result<LandlockReport, String> {
    if limit_writes { Err("no Landlock here".into()) } else { Ok(LandlockReport::default()) }
}

pub(crate) fn find_bwrap() -> Option<String> {
    use std::os::unix::fs::MetadataExt as _;
    // (Root's own places alone: one found on PATH could be anybody's, and it runs outside
    // every sandbox.)
    // (Unread, root is taken as mapped: the rule as it always was.)
    let uid_map = std::fs::read_to_string("/proc/self/uid_map").ok();
    let overflow = std::fs::read_to_string("/proc/sys/kernel/overflowuid").ok().and_then(|v| v.trim().parse::<u32>().ok());
    let owned = |path: &Path| -> Option<Owned> {
        let m = std::fs::metadata(path).ok()?;
        let c = CString::new(path.as_os_str().as_encoded_bytes()).ok()?;
        // SAFETY: a NUL-terminated path, asked of with this process's effective ids.
        let writable = unsafe { libc::faccessat(libc::AT_FDCWD, c.as_ptr(), libc::W_OK, libc::AT_EACCESS) } == 0;
        Some(Owned { owner: m.uid(), writable, file: m.is_file() })
    };
    ["/usr/bin/bwrap", "/bin/bwrap", "/usr/local/bin/bwrap"]
        .into_iter()
        .find(|candidate| {
            let file = Path::new(candidate);
            let (Some(file), Some(folder)) = (owned(file), file.parent().and_then(owned)) else { return false };
            file.file && bwrap_to_run(uid_map.as_deref(), overflow, file, folder)
        })
        .map(str::to_owned)
}

/// Who owns a file (or a folder), and whether this process can write it.
#[derive(Clone, Copy, Debug)]
struct Owned {
    owner: u32,
    writable: bool,
    /// A file, not a folder (or anything else).
    file: bool,
}

/// Whether a `bwrap` at one of root's own places, owned as `file` says, in a folder owned
/// as `folder` says, is one to run, given this process's user namespace's `uid_map` (none:
/// unread) and the kernel's overflow uid.
///
/// Where root is mapped in this process's user namespace (the service's daemon, and every
/// daemon outside a sandbox), only root's own file is run: one of anybody else's would
/// run outside every sandbox.
///
/// Where no uid 0 is mapped, nothing can be root's: every file of root's (and of any
/// other account this namespace doesn't map) is the overflow uid's, so the rule as written
/// never holds there, and every sandbox started inside a sandbox failed ("bubblewrap
/// (bwrap) isn't installed on this host": a daemon a builder starts inside Armada, for its
/// tests). There a `bwrap` is taken whose file and folder are both the overflow uid's and
/// which this process can write neither of: put there by none of this namespace's own.
/// That is no weaker for the process inside: it is already within somebody's walls, and
/// what it runs this way, it could already run itself (the file is on its PATH, and every
/// sandbox it starts is inside its own).
fn bwrap_to_run(uid_map: Option<&str>, overflow: Option<u32>, file: Owned, folder: Owned) -> bool {
    if uid_map.is_none_or(maps_root) {
        return file.owner == 0;
    }
    overflow.is_some_and(|nobody| file.owner == nobody && folder.owner == nobody && !file.writable && !folder.writable)
}

/// Whether `uid_map` (a `/proc/PID/uid_map`'s text) maps uid 0 of its namespace. Text that
/// can't be read as a map is taken as mapping it.
fn maps_root(uid_map: &str) -> bool {
    let mut lines = uid_map.lines().map(str::split_whitespace).peekable();
    if lines.peek().is_none() {
        return true;
    }
    lines.any(|mut words| match (words.next().map(str::parse::<u64>), words.next().map(str::parse::<u64>), words.next().map(str::parse::<u64>)) {
        (Some(Ok(inside)), Some(Ok(_)), Some(Ok(count))) => inside == 0 && count > 0,
        _ => true,
    })
}

/// The walls the daemon puts around everything an agent runs (its terminal or harness, its
/// jobs, its screens) and around a provider's sign-in: chosen by the daemon from its own
/// records, never by the agent. Each sandbox has a user, PID and IPC namespace of its own,
/// its own `/proc`, `/dev` and `/tmp`, and none of the account's runtime folder (other
/// agents' sockets, the person's SSH agent, systemd's) or the daemon's state (its socket,
/// the vault's key): only its own endpoints and runtime folder, shown again.
#[derive(Clone, Debug, Default)]
pub struct Sandbox {
    /// The account's home.
    pub home: PathBuf,
    /// The account's runtime folder: hidden whole.
    pub runtime_root: PathBuf,
    /// The daemon's state folder: hidden whole.
    pub state: PathBuf,
    /// The agent's sockets (the daemon's for it, its SSH agent): shown read-only, so it can
    /// connect to them but not take their place.
    pub endpoints: Option<PathBuf>,
    /// The agent's own runtime folder, shown writable: its `XDG_RUNTIME_DIR`.
    pub runtime: Option<PathBuf>,
    /// Folders the daemon chose to show again writable after hiding what holds them (an
    /// agent's screens' data, a sign-in's staging folder): (the folder, where it is shown).
    pub shown: Vec<(PathBuf, PathBuf)>,
    /// Folders the daemon shows again to be read and not changed (the files a person put
    /// in an agent's own folder: the daemon's to write, and nothing of the agent's can be
    /// put between the daemon and what it writes there): (the folder, where it is shown).
    pub shown_read_only: Vec<(PathBuf, PathBuf)>,
    /// What the sandbox's `~/.ssh` is: the agent's own folder (its configuration and the
    /// hosts it knows), never the account's keys.
    pub ssh: Option<PathBuf>,
    /// Files and folders that something outside every sandbox runs or reads (the account's
    /// systemd units, its shells' start files, the daemon itself, Olo's programs): shown
    /// read-only, and each folder above them in the home held where it is.
    pub protected: Vec<PathBuf>,
    /// More to hide (other programs' SSH agents' sockets in the home, another runtime folder).
    pub hidden: Vec<PathBuf>,
    /// The daemon's executable, run first in the sandbox (`olo-armadad sandbox-init`): it
    /// sets Landlock's rules from inside, then starts the workload (and, with `supervise`,
    /// stays as its supervisor). None: the workload is run directly (tests).
    pub init: Option<PathBuf>,
    /// Folders kept from the system's SSH configuration as the account's own copies
    /// ([`ssh_configs_for_sandbox`]), made in this folder.
    pub ssh_copies: Option<PathBuf>,
}

/// Where the sandbox's init is put, inside the hidden runtime folder.
pub const INIT_NAME: &str = "olo-armada-init";
/// The descriptor bwrap reads its arguments from (so nothing in them, the workload's
/// environment least of all, is on a command line another process can read).
pub const ARGS_FD: i32 = 3;
/// The descriptor a supervised sandbox's init talks to the daemon on.
pub const SUPERVISE_FD: i32 = 4;

/// How to start a program in a [`Sandbox`]: bwrap, with its options read from
/// [`ARGS_FD`] and the command after them on its command line (bwrap takes only options
/// from `--args`: a command there is not run, and it said only its usage).
#[derive(Clone, Debug)]
pub struct Launch {
    pub bwrap: String,
    /// bwrap's options, given on [`ARGS_FD`]: NUL-separated, as `--args` reads them (the
    /// workload's environment among them, so it is on no command line).
    pub args: Vec<u8>,
    /// What comes after them on the command line: `--`, the sandbox's init and its
    /// options, and the workload's own command line.
    pub tail: Vec<String>,
    /// bwrap's own environment: only what a loader needs (the workload's is set inside).
    pub env: Vec<(String, String)>,
}

impl Launch {
    /// bwrap's command line.
    pub fn argv(&self) -> Vec<String> {
        let mut argv = vec![self.bwrap.clone(), "--args".into(), ARGS_FD.to_string()];
        argv.extend(self.tail.iter().cloned());
        argv
    }

    /// The arguments as a list, to look at: the options, then the command.
    pub fn arg_list(&self) -> Vec<String> {
        self.args.split(|b| *b == 0).filter(|a| !a.is_empty()).map(|a| String::from_utf8_lossy(a).into_owned()).chain(self.tail.iter().cloned()).collect()
    }

    /// bwrap as a command to spawn (a job's): its arguments given it on [`ARGS_FD`], and
    /// nothing else of this process's environment.
    #[cfg(target_os = "linux")]
    pub fn command(&self) -> std::io::Result<std::process::Command> {
        use std::os::fd::AsRawFd as _;
        use std::os::unix::process::CommandExt as _;
        let file = self.args_file()?;
        let mut cmd = std::process::Command::new(&self.bwrap);
        cmd.args(["--args", &ARGS_FD.to_string()]).args(&self.tail).env_clear().envs(self.env.iter().cloned());
        // SAFETY: only async-signal-safe calls between fork and exec.
        unsafe {
            cmd.pre_exec(move || {
                let raw = file.as_raw_fd();
                if raw == ARGS_FD {
                    libc::fcntl(raw, libc::F_SETFD, 0);
                } else if libc::dup2(raw, ARGS_FD) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                // (Nothing else of the daemon's goes in: while it hands itself to its next
                // build, its terminals and sockets are open across exec, and a job started
                // then took every other run's with it.)
                olo_armada_proto::fds::cloexec_from((ARGS_FD + 1) as u32)
            });
        }
        Ok(cmd)
    }

    /// A memory file holding [`Launch::args`], for [`ARGS_FD`].
    #[cfg(target_os = "linux")]
    pub fn args_file(&self) -> std::io::Result<std::os::fd::OwnedFd> {
        use std::io::{Seek as _, Write as _};
        use std::os::fd::FromRawFd as _;
        // SAFETY: memfd_create with a constant name; the descriptor is owned from here.
        let fd = unsafe { libc::memfd_create(c"olo-armada-args".as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let owned = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) };
        let mut file = std::fs::File::from(owned);
        file.write_all(&self.args)?;
        file.seek(std::io::SeekFrom::Start(0))?;
        Ok(file.into())
    }
}

/// Devices a sandbox keeps of the host's beside its own `/dev` (graphics and compute,
/// virtual machines, FUSE): what builds and tests use. Never `/dev/pts`: each sandbox has
/// its own, so no agent can open another's terminal.
fn shared_devices() -> Vec<String> {
    let mut out: Vec<String> = ["/dev/dri", "/dev/kfd", "/dev/kvm", "/dev/fuse"].iter().filter(|p| Path::new(p).exists()).map(|p| (*p).to_owned()).collect();
    if let Ok(dir) = std::fs::read_dir("/dev") {
        let mut nvidia: Vec<String> = dir.flatten().filter_map(|e| e.file_name().into_string().ok()).filter(|n| n.starts_with("nvidia")).map(|n| format!("/dev/{n}")).collect();
        nvidia.sort();
        out.extend(nvidia);
    }
    out
}

/// Where a mount onto `path` goes: `path`, or where it leads where it is a link, or
/// passes through one (bwrap mounts onto no link: "Can't mount on symlink destination",
/// and nothing started: `~/.local/bin/oa` is one on every host set up, `~/.config` in a
/// home kept in a dotfiles folder). None where nothing is there. (A link is followed,
/// not held: what it leads to is protected or hidden, and the link itself stays the
/// account's to change.)
fn mount_point(path: &Path) -> Option<PathBuf> {
    std::fs::symlink_metadata(path).ok()?;
    std::fs::canonicalize(path).ok()
}

/// Each path of an exact policy (one an agent gave an agent it made, checked against its
/// own where each really was) still where it was found, and the agent's folder `own` too:
/// none of the folders on the way to it, nor it, turned into a link since. (Followed, a link
/// put in a folder its maker may write, after it was checked, had its child given what
/// the link led to.)
fn still_where_found(acl: &PathAcl, own: &Path) -> Result<(), String> {
    let paths = acl.closed.iter().chain(&acl.read_only).chain(&acl.allow_read).chain(&acl.allow_write).map(Path::new).chain(std::iter::once(own));
    for p in paths {
        // (Of what is there of it: the folder a path not made yet would be made in.)
        let Some(there) = p.ancestors().find(|a| std::fs::symlink_metadata(a).is_ok()) else { continue };
        if std::fs::canonicalize(there).ok().as_deref() != Some(there) {
            return Err(format!("`{}` leads elsewhere now than when it was given to this agent, so it isn’t started: give it again", p.display()));
        }
    }
    Ok(())
}

/// The folders between `home` and `path` (not `home`, not `path`), outermost first.
fn ancestors_under(home: &Path, path: &Path) -> Vec<PathBuf> {
    let Ok(rest) = path.strip_prefix(home) else { return Vec::new() };
    let mut out = Vec::new();
    let mut at = home.to_path_buf();
    let parts: Vec<_> = rest.components().collect();
    for part in parts.iter().take(parts.len().saturating_sub(1)) {
        at.push(part);
        out.push(at.clone());
    }
    out
}

/// How a folder is mounted in a sandbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mount {
    Write,
    Read,
    Hide,
}

/// The folders above what `sb` protects or hides (the daemon's state among them), held,
/// each as `acl` has it, with what `acl` says
/// of anything under them after them: the mounts to make once the policy's own are made,
/// outermost first. Under a held folder the most specific of the policy's paths wins (a
/// fresh bind of a folder lays the host's over whatever was mounted under it before).
fn holds(sb: &Sandbox, acl: &PathAcl) -> Vec<(PathBuf, Mount)> {
    let mut held: Vec<PathBuf> = Vec::new();
    // (What is hidden too: `~/.local/state` above the daemon's state, left movable, was
    // renamed by one sandbox, and the next, hiding the state where it had been, saw it where
    // it had gone, the vault's key with it.)
    for p in sb.protected.iter().chain(&sb.hidden).chain([&sb.state, &sb.runtime_root]) {
        for anc in ancestors_under(&sb.home, p).iter().filter_map(|a| mount_point(a)) {
            if !held.contains(&anc) && anc.is_dir() {
                held.push(anc);
            }
        }
    }
    if held.is_empty() {
        return Vec::new();
    }
    // (The policy's paths in the order they are mounted: a later one at the same path wins.)
    let mut policy: Vec<(PathBuf, Mount)> = Vec::new();
    policy.extend(acl.read_only.iter().filter_map(|p| mount_point(Path::new(p))).map(|p| (p, Mount::Read)));
    policy.extend(acl.closed.iter().filter_map(|p| mount_point(Path::new(p)).or_else(|| std::fs::symlink_metadata(p).is_err().then(|| PathBuf::from(p)))).map(|p| (p, Mount::Hide)));
    policy.extend(acl.allow_read.iter().filter_map(|p| mount_point(Path::new(p))).map(|p| (p, Mount::Read)));
    policy.extend(acl.allow_write.iter().filter_map(|p| mount_point(Path::new(p))).map(|p| (p, Mount::Write)));
    // (As the policy has `at`: its most specific path at or above it, else the host's
    // own, writable.)
    let as_policy_has = |at: &Path| -> Mount {
        let mut best: Option<(usize, Mount)> = None;
        for (p, m) in &policy {
            if at.starts_with(p) && best.is_none_or(|(depth, _)| p.components().count() >= depth) {
                best = Some((p.components().count(), *m));
            }
        }
        best.map_or(Mount::Write, |(_, m)| m)
    };
    let outermost: Vec<PathBuf> = held.iter().filter(|h| !h.parent().is_some_and(|parent| held.iter().any(|o| o == parent))).cloned().collect();
    let mut redo: Vec<(PathBuf, Mount)> = held.iter().map(|h| (h.clone(), as_policy_has(h))).collect();
    for (p, m) in &policy {
        if outermost.iter().any(|o| p.starts_with(o)) && !held.contains(p) {
            match redo.iter_mut().find(|(at, _)| at == p) {
                Some(kept) => kept.1 = *m,
                None => redo.push((p.clone(), *m)),
            }
        }
    }
    redo.sort_by_key(|(p, _)| p.components().count());
    redo
}

/// What starts `argv` in `sb`, with environment `env` and working folder `cwd` (written to
/// only if it is beneath `own`, the agent's own folder, or what its policy lets it write: a
/// job's folder is the agent's to choose, and it made that folder writable), under
/// `acl`. The order matters, and is the point: the agent's policy is applied first, and
/// then what every sandbox holds, hides and shows again, last, so that nothing in a policy
/// (a folder bound over one that holds the daemon's state, a link to it, a folder above a
/// protected file made writable) undoes it. `supervise`: the init stays as the workload's
/// supervisor, taking the daemon's requests on [`SUPERVISE_FD`].
pub fn sandboxed(sb: &Sandbox, acl: &PathAcl, argv: &[String], env: &BTreeMap<String, String>, cwd: &Path, own: &Path, supervise: bool) -> Result<Launch, String> {
    if argv.is_empty() {
        return Err("nothing to run".into());
    }
    if acl.exact {
        still_where_found(acl, own)?;
    }
    let bwrap = find_bwrap().ok_or_else(|| "bubblewrap (bwrap) isn't installed on this host, and nothing is started without its sandbox: set the host up again to install it".to_owned())?;
    let mut a: Vec<String> = Vec::new();
    let mut push = |items: &[&str]| a.extend(items.iter().map(|s| (*s).to_owned()));
    let s = |p: &Path| p.to_string_lossy().into_owned();
    // (Its own `/proc` and `/dev` are mounted after its policy, below: a policy that binds
    // `/`, or `/proc`, put the host's back over them, and with it every other sandbox's
    // processes and environments.)
    for p in acl.read_only.iter().chain(&acl.allow_read).chain(&acl.allow_write) {
        let at = mount_point(Path::new(p)).unwrap_or_else(|| PathBuf::from(p));
        if at.starts_with("/proc") || at.starts_with("/dev") || at.starts_with("/sys") {
            return Err(format!("an agent's policy can't name `{p}`: every sandbox has a `/proc` and a `/dev` of its own, and no `/sys` of the host's to change"));
        }
    }
    push(&["--unshare-user", "--unshare-pid", "--unshare-ipc", "--die-with-parent", "--dev-bind", "/", "/"]);

    // 1. The agent's own policy, outermost first, so that of two paths one within the other
    // the inner one's word is the last (a folder bound afresh lays the host's over whatever
    // was mounted under it: a folder shown read whole, above one its maker hid, showed what
    // was hidden). At one depth: read-only, hidden, shown, writable.
    let mut policy: Vec<(usize, [String; 3])> = Vec::new();
    let mut put = |at: &Path, how: [String; 3]| policy.push((at.components().count(), how));
    for ro in acl.read_only.iter().filter_map(|p| mount_point(Path::new(p))) {
        put(&ro, ["--ro-bind".into(), s(&ro), s(&ro)]);
    }
    for closed in &acl.closed {
        let p = Path::new(closed);
        if let Some(at) = mount_point(p) {
            if at.is_dir() {
                put(&at, ["--tmpfs".into(), s(&at), String::new()]);
            } else {
                put(&at, ["--ro-bind".into(), "/dev/null".into(), s(&at)]);
            }
        } else if std::fs::symlink_metadata(p).is_ok() {
            // (A link that leads nowhere: nothing to hide, and nothing to mount onto.)
        } else if p.parent().is_some_and(Path::exists) {
            // (Not there yet: an empty folder in its place, so what is made there later
            // isn't seen here.)
            put(p, ["--tmpfs".into(), closed.clone(), String::new()]);
        } else {
            return Err(format!("cannot hide `{closed}`: neither it nor the folder it would be in is there"));
        }
    }
    for allow in acl.allow_read.iter().filter_map(|p| mount_point(Path::new(p))) {
        put(&allow, ["--ro-bind".into(), s(&allow), s(&allow)]);
    }
    for allow in acl.allow_write.iter().filter_map(|p| mount_point(Path::new(p))) {
        put(&allow, ["--bind".into(), s(&allow), s(&allow)]);
    }
    policy.sort_by_key(|(depth, _)| *depth);
    for (_, how) in &policy {
        push(&how.iter().filter(|w| !w.is_empty()).map(String::as_str).collect::<Vec<_>>());
    }
    // (ssh's configuration of root's, as the account's own copies: ssh refuses a file that
    // is nobody's, as root's are in the sandbox's user namespace.)
    if let Some(dir) = &sb.ssh_copies {
        for (copy, path) in ssh_configs_for_sandbox(dir, Some(&sb.home)) {
            push(&["--ro-bind", &s(&copy), &s(&path)]);
        }
    }

    // 2. What every sandbox hides, last; its own processes and devices first.
    push(&["--proc", "/proc", "--dev", "/dev"]);
    for dev in shared_devices() {
        push(&["--dev-bind-try", &dev, &dev]);
    }
    push(&["--tmpfs", "/tmp"]);
    // Held where they are: every folder in the home above what is protected, so none can
    // be renamed away and another put in its place (a mount point can't be). After the
    // policy, which binds afresh from the host and laid a folder it names over the holds
    // under it: `~/.local` made writable let `~/.local/bin` be moved, and an `olo-armadad`
    // of the agent's put where the app runs it, outside every sandbox.
    for (at, mount) in holds(sb, acl) {
        match mount {
            Mount::Write => push(&["--bind", &s(&at), &s(&at)]),
            Mount::Read => push(&["--ro-bind", &s(&at), &s(&at)]),
            Mount::Hide if at.is_dir() || std::fs::symlink_metadata(&at).is_err() => push(&["--tmpfs", &s(&at)]),
            Mount::Hide => push(&["--ro-bind", "/dev/null", &s(&at)]),
        }
    }
    // (The account's login runtime folders whole, whatever the daemon's own is: its systemd
    // and D-Bus there run what they are asked outside every sandbox, and one made after the
    // sandbox started, as the account signs in, comes in under what is hidden here.)
    let mut hidden: Vec<PathBuf> = vec![PathBuf::from("/run/user"), sb.runtime_root.clone(), sb.state.clone()];
    hidden.extend(sb.hidden.iter().cloned());
    for h in hidden.iter().filter(|h| !h.as_os_str().is_empty()).filter_map(|h| mount_point(h)) {
        if h.is_dir() {
            push(&["--tmpfs", &s(&h)]);
        } else {
            push(&["--ro-bind", "/dev/null", &s(&h)]);
        }
    }
    for p in sb.protected.iter().filter_map(|p| mount_point(p)) {
        push(&["--ro-bind", &s(&p), &s(&p)]);
    }
    if let Some(ssh) = &sb.ssh {
        let own = sb.home.join(".ssh");
        push(&["--bind", &s(ssh), &s(&mount_point(&own).unwrap_or(own))]);
    }

    // 3. And what the daemon shows again in what was hidden.
    if let Some(e) = &sb.endpoints {
        push(&["--ro-bind", &s(e), &s(e)]);
    }
    if let Some(r) = &sb.runtime {
        push(&["--bind", &s(r), &s(r)]);
    }
    for (from, to) in &sb.shown {
        push(&["--bind", &s(from), &s(&mount_point(to).unwrap_or_else(|| to.clone()))]);
    }
    for (from, to) in &sb.shown_read_only {
        push(&["--ro-bind", &s(from), &s(&mount_point(to).unwrap_or_else(|| to.clone()))]);
    }
    // (In the sandbox's own `/tmp`, made for it above: beneath the account's screens'
    // runtime folder, a file put where that folder was to be kept every agent from starting.)
    let init_at = Path::new("/tmp").join(INIT_NAME);
    if let Some(init) = &sb.init {
        push(&["--ro-bind", &s(init), &s(&init_at)]);
    }

    push(&["--clearenv"]);
    for (k, v) in env {
        if k.is_empty() || k.contains('=') {
            continue;
        }
        push(&["--setenv", k, v]);
    }
    push(&["--chdir", &s(cwd)]);
    // (What follows is the command line's: bwrap reads only options from `--args`.)
    let options = a.len();
    let mut push = |items: &[&str]| a.extend(items.iter().map(|s| (*s).to_owned()));
    push(&["--"]);
    if sb.init.is_some() {
        push(&[&s(&init_at), "sandbox-init"]);
        if supervise {
            push(&["--supervise", &SUPERVISE_FD.to_string()]);
        }
        let limits = !acl.read_only.is_empty() || !acl.allow_write.is_empty();
        if limits {
            push(&["--limit-writes"]);
            let mut writable: Vec<String> = vec!["/dev".into(), "/var/tmp".into(), "/tmp".into(), s(own), s(&sb.home.join(".ssh"))];
            writable.extend(acl.allow_write.iter().cloned());
            writable.extend(sb.runtime.iter().map(|p| s(p)));
            writable.extend(sb.shown.iter().map(|(_, to)| s(to)));
            for w in writable {
                if !acl.read_only.contains(&w) && !acl.closed.contains(&w) {
                    push(&["--write", &w]);
                }
            }
        }
        push(&["--"]);
    }
    for arg in argv {
        a.push(arg.clone());
    }
    if a.iter().any(|x| x.contains('\0')) {
        return Err("a NUL in what would be run".into());
    }
    let tail = a.split_off(options);
    let mut args = Vec::new();
    for x in &a {
        args.extend_from_slice(x.as_bytes());
        args.push(0);
    }
    Ok(Launch { bwrap, args, tail, env: vec![("PATH".into(), "/usr/bin:/bin".into())] })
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Root's own file is run wherever root is mapped (the service's daemon, every daemon
    /// outside a sandbox) and nothing else is; inside a namespace that maps no root, a
    /// `bwrap` none of its own could have put there is run, and one in a folder it can write
    /// is not.
    #[test]
    fn a_sandbox_inside_a_sandbox_finds_bubblewrap_and_nothing_else_changes() {
        let host = Some("         0          0 4294967295\n");
        let inside = Some("      1002          0          1\n");
        let nobody = Some(65534);
        let roots = Owned { owner: 0, writable: false, file: true };
        let a_users = Owned { owner: 1002, writable: true, file: true };
        let overflows = Owned { owner: 65534, writable: false, file: true };
        let overflows_open = Owned { owner: 65534, writable: true, file: false };
        let overflows_dir = Owned { file: false, ..overflows };
        // (Root mapped: root's own file, as always.)
        assert!(bwrap_to_run(host, nobody, roots, Owned { file: false, ..roots }));
        assert!(!bwrap_to_run(host, nobody, a_users, Owned { file: false, ..roots }), "a user's bwrap run where root is mapped");
        assert!(!bwrap_to_run(host, nobody, overflows, overflows_dir), "the overflow uid's bwrap run where root is mapped");
        assert!(!bwrap_to_run(None, nobody, overflows, overflows_dir), "an unread map taken as mapping no root");
        for unreadable in ["", "garbage", "1002 x 1"] {
            assert!(!bwrap_to_run(Some(unreadable), nobody, overflows, overflows_dir), "a map of {unreadable:?} taken as mapping no root");
        }
        // (No root mapped: the overflow uid's, in a folder of the same that can't be written.)
        assert!(bwrap_to_run(inside, nobody, overflows, overflows_dir), "a sandbox inside a sandbox found no bubblewrap");
        assert!(!bwrap_to_run(inside, nobody, overflows, overflows_open), "a bwrap in a folder this process can write was run");
        assert!(!bwrap_to_run(inside, nobody, Owned { writable: true, ..overflows }, overflows_dir), "a bwrap this process can write was run");
        assert!(!bwrap_to_run(inside, nobody, a_users, overflows_dir), "this namespace's own bwrap was run");
        assert!(!bwrap_to_run(inside, None, overflows, overflows_dir), "run with the overflow uid unknown");
    }
}
