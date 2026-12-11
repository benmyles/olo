//! An update carried out by libalpm, pacman's own library, in one
//! transaction: the lists fetched, what the update comes to worked out
//! ([`Transaction::prepare`]: libalpm's plan, replacements and conflicts
//! included), and then that same plan carried out ([`Transaction::commit`])
//! or dropped. What the person reviews is exactly what is committed.
//!
//! libalpm is opened with `dlopen` when a transaction is first made, never
//! linked: Olo's releases are built on Fedora, which has no libalpm, and
//! the same program runs on both. Only libalpm 16 (pacman 7.1) is taken,
//! since its structures are read as that version lays them out.
//!
//! A transaction holds pacman's lock from the moment it's worked out until
//! it is committed or dropped, as pacman does while it asks to proceed. A
//! preview ([`Transaction::preview`]) takes no lock and can't be
//! committed: what the person sees when this session can't change the
//! system, worked out against Olo's copy of the lists.
//!
//! [`Stop`] stops a commit until packages begin to change: a download is
//! ended (its process, libalpm's sandbox, is stopped), and a transaction
//! that reaches its first change is interrupted there, before it.

use std::{
    collections::{BTreeMap, HashMap},
    ffi::{CStr, CString, c_char, c_int, c_uint, c_ushort, c_void},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

use serde::{Deserialize, Serialize};

use crate::Config;

/// What a change does to one package.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Action {
    Install,
    Upgrade,
    Reinstall,
    Downgrade,
    Remove,
}

/// Why a package is in the plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reason {
    /// Asked for: an update, a package removed or a file installed.
    Chosen,
    /// Another package in the plan needs it.
    Needed,
    /// Taken away because this package replaces it.
    ReplacedBy(String),
    /// Taken away because this package conflicts with it.
    ConflictsWith(String),
    /// Taken away because nothing needs it once the chosen ones go.
    Unneeded,
}

/// One package in the plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub action: Action,
    pub name: String,
    /// The version installed afterwards, or the one removed.
    pub version: String,
    /// The version installed before, where one is replaced by this one.
    pub old: Option<String>,
    /// The repository it comes from ("local" for a file).
    pub repo: String,
    /// Bytes to download (0 where pacman's cache has it).
    pub download: u64,
    /// Its installed size, and the size of the version it replaces.
    pub size: u64,
    pub old_size: u64,
    pub reason: Reason,
}

/// What a transaction comes to.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Planned {
    pub changes: Vec<Change>,
    /// libalpm's warnings, and its errors where it can't be done.
    pub problems: Vec<String>,
    /// Whether it can be carried out.
    pub ok: bool,
}

/// A step of a transaction as it goes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Step {
    /// Fetching a repository's list.
    Syncing(String),
    /// Downloading a file (a package, or a list).
    Downloading(String),
    /// Checking the packages before anything changes (keys, signatures,
    /// conflicts between files, disk space).
    Checking,
    /// From here the system changes.
    Committing,
    Package {
        action: Action,
        name: String,
    },
    /// A hook after the change: its place, of how many, and what it does.
    Hook {
        done: u32,
        total: u32,
        what: String,
    },
    /// A line a package's install script says.
    Said(String),
    /// A settings file kept as it was, the package's own written beside it.
    Pacnew(String),
    Warning(String),
}

/// A question libalpm asks that only the person can answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Question {
    /// A packager's key to import into pacman's keyring.
    Key { fingerprint: String, owner: String },
}

/// What a transaction says as it goes. The answer to `Asked` is what the
/// callback returns (`false` to anything else).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Heard {
    Step(Step),
    /// Bytes downloaded of the packages, of how many.
    Downloaded { done: u64, total: u64 },
    Asked(Question),
}

/// The failures a person can act on, said plainly (OS Updates translates
/// them: each is in its catalogs).
pub const LOCKED: &str = "Another program is changing packages (pacman, perhaps in a terminal). Try again once it’s done.";
pub const NOT_DOWNLOADED: &str = "Some packages couldn’t be downloaded: the mirrors couldn’t be reached, or are behind. Try again later.";
pub const UNTRUSTED: &str = "A package’s signing key wasn’t trusted, so nothing was changed.";
pub const NO_SPACE: &str = "There isn’t enough free disk space for the update. Clean the package cache (Maintenance), then try again.";
pub const STOPPED: &str = "Stopped before anything was changed.";

// libalpm 16's numbers (alpm.h).
const SIG_PACKAGE: c_int = 1;
const SIG_DATABASE: c_int = 1 << 10;
const FLAG_NOSAVE: c_int = 1 << 2;
const FLAG_RECURSE: c_int = 1 << 5;
const FLAG_NOLOCK: c_int = 1 << 17;
const ERR_DISK_SPACE: c_int = 7;
const ERR_HANDLE_LOCK: c_int = 10;
const ERR_DB_INVALID_SIG: c_int = 17;
const ERR_PKG_INVALID_SIG: c_int = 37;
const ERR_PKG_MISSING_SIG: c_int = 38;
const ERR_SIG_MISSING: c_int = 43;
const ERR_SIG_INVALID: c_int = 44;
const ERR_UNSATISFIED_DEPS: c_int = 45;
const ERR_CONFLICTING_DEPS: c_int = 46;
const ERR_FILE_CONFLICTS: c_int = 47;
const ERR_RETRIEVE_PREPARE: c_int = 48;
const ERR_RETRIEVE: c_int = 49;
const ERR_LIBCURL: c_int = 52;
const LOG_ERROR: c_int = 1;
const LOG_WARNING: c_int = 2;

/// The signature levels pacman.conf asks for, as libalpm takes them: the
/// default's, a file installed from the disk's, one downloaded's, and
/// each repository's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SigLevels {
    pub default: i32,
    pub local_file: i32,
    pub remote_file: i32,
    pub repos: BTreeMap<String, i32>,
}

/// pacman.conf's `SigLevel` words read as pacman reads them. Where none
/// are said, pacman's own default: packages and lists checked where
/// they're signed, untrusted keys refused. A file's and a repository's own
/// words change only what they name.
pub fn sig_levels(config: &Config) -> SigLevels {
    let optional = |check: c_int| check | (check << 1);
    let base = merge(optional(SIG_PACKAGE) | optional(SIG_DATABASE), &config.sig_level);
    SigLevels {
        default: base,
        local_file: merge(base, &config.local_file_sig_level),
        remote_file: merge(base, &config.remote_file_sig_level),
        repos: config.repos.iter().map(|r| (r.name.clone(), merge(base, &r.sig_level))).collect(),
    }
}

/// `base` with what `words` set (pacman's `process_siglevel` and
/// `merge_siglevel`): each word for packages and lists, or for one where
/// it starts `Package` or `Database`.
fn merge(base: c_int, words: &[String]) -> c_int {
    let (mut level, mut mask) = (0, 0);
    for w in words {
        let (package, database, w) = match (w.strip_prefix("Package"), w.strip_prefix("Database")) {
            (Some(rest), _) => (true, false, rest),
            (_, Some(rest)) => (false, true, rest),
            _ => (true, true, w.as_str()),
        };
        for (on, shift) in [(package, 0), (database, 10)] {
            if !on {
                continue;
            }
            let (check, optional, marginal, unknown) = (1 << shift, 2 << shift, 4 << shift, 8 << shift);
            match w {
                "Never" => {
                    level &= !check;
                    mask |= check;
                }
                "Optional" => {
                    level |= check | optional;
                    mask |= check | optional;
                }
                "Required" => {
                    level |= check;
                    level &= !optional;
                    mask |= check | optional;
                }
                "TrustedOnly" => {
                    level &= !(marginal | unknown);
                    mask |= marginal | unknown;
                }
                "TrustAll" => {
                    level |= marginal | unknown;
                    mask |= marginal | unknown;
                }
                _ => {}
            }
        }
    }
    (level & mask) | (base & !mask)
}

// The library, opened once.

type Cb = *mut c_void;

macro_rules! alpm {
    ($( fn $name:ident($($arg:ty),*) $(-> $ret:ty)?; )*) => {
        #[allow(non_snake_case)]
        struct Lib { $( $name: unsafe extern "C" fn($($arg),*) $(-> $ret)?, )* }
        fn load() -> Result<Lib, String> {
            // SAFETY: a library name, NUL-terminated; the handle is kept for
            // good.
            let lib = unsafe { libc::dlopen(c"libalpm.so.16".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            if lib.is_null() {
                return Err("pacman’s library (libalpm.so.16, pacman 7.1) couldn’t be opened.".into());
            }
            Ok(Lib { $( $name: {
                // SAFETY: the handle dlopen gave; a NUL-terminated name.
                let f = unsafe { libc::dlsym(lib, concat!(stringify!($name), "\0").as_ptr().cast()) };
                if f.is_null() {
                    return Err(format!("pacman’s library has no {}.", stringify!($name)));
                }
                // SAFETY: libalpm 16's function of that name, whose C type
                // the field's is (alpm.h).
                unsafe { std::mem::transmute::<*mut c_void, unsafe extern "C" fn($($arg),*) $(-> $ret)?>(f) }
            }, )* })
        }
    };
}

alpm! {
    fn alpm_initialize(*const c_char, *const c_char, *mut c_int) -> *mut c_void;
    fn alpm_release(*mut c_void) -> c_int;
    fn alpm_errno(*mut c_void) -> c_int;
    fn alpm_strerror(c_int) -> *const c_char;
    fn alpm_option_add_cachedir(*mut c_void, *const c_char) -> c_int;
    fn alpm_option_add_hookdir(*mut c_void, *const c_char) -> c_int;
    fn alpm_option_set_gpgdir(*mut c_void, *const c_char) -> c_int;
    fn alpm_option_set_logfile(*mut c_void, *const c_char) -> c_int;
    fn alpm_option_set_sandboxuser(*mut c_void, *const c_char) -> c_int;
    fn alpm_option_set_disable_sandbox_filesystem(*mut c_void, c_ushort) -> c_int;
    fn alpm_option_set_disable_sandbox_syscalls(*mut c_void, c_ushort) -> c_int;
    fn alpm_option_add_noupgrade(*mut c_void, *const c_char) -> c_int;
    fn alpm_option_add_noextract(*mut c_void, *const c_char) -> c_int;
    fn alpm_option_add_ignorepkg(*mut c_void, *const c_char) -> c_int;
    fn alpm_option_add_ignoregroup(*mut c_void, *const c_char) -> c_int;
    fn alpm_option_add_architecture(*mut c_void, *const c_char) -> c_int;
    fn alpm_option_set_checkspace(*mut c_void, c_int) -> c_int;
    fn alpm_option_set_disable_dl_timeout(*mut c_void, c_ushort) -> c_int;
    fn alpm_option_set_parallel_downloads(*mut c_void, c_uint) -> c_int;
    fn alpm_option_set_default_siglevel(*mut c_void, c_int) -> c_int;
    fn alpm_option_set_local_file_siglevel(*mut c_void, c_int) -> c_int;
    fn alpm_option_set_remote_file_siglevel(*mut c_void, c_int) -> c_int;
    fn alpm_option_set_eventcb(*mut c_void, Cb, *mut c_void) -> c_int;
    fn alpm_option_set_questioncb(*mut c_void, Cb, *mut c_void) -> c_int;
    fn alpm_option_set_dlcb(*mut c_void, Cb, *mut c_void) -> c_int;
    fn alpm_option_set_logcb(*mut c_void, Cb, *mut c_void) -> c_int;
    fn alpm_register_syncdb(*mut c_void, *const c_char, c_int) -> *mut c_void;
    fn alpm_db_add_server(*mut c_void, *const c_char) -> c_int;
    fn alpm_db_set_usage(*mut c_void, c_int) -> c_int;
    fn alpm_get_syncdbs(*mut c_void) -> *mut List;
    fn alpm_get_localdb(*mut c_void) -> *mut c_void;
    fn alpm_db_update(*mut c_void, *mut List, c_int) -> c_int;
    fn alpm_db_get_pkg(*mut c_void, *const c_char) -> *mut c_void;
    fn alpm_db_get_name(*const c_void) -> *const c_char;
    fn alpm_trans_init(*mut c_void, c_int) -> c_int;
    fn alpm_trans_prepare(*mut c_void, *mut *mut List) -> c_int;
    fn alpm_trans_commit(*mut c_void, *mut *mut List) -> c_int;
    fn alpm_trans_release(*mut c_void) -> c_int;
    fn alpm_trans_interrupt(*mut c_void) -> c_int;
    fn alpm_trans_get_add(*mut c_void) -> *mut List;
    fn alpm_trans_get_remove(*mut c_void) -> *mut List;
    fn alpm_sync_sysupgrade(*mut c_void, c_int) -> c_int;
    fn alpm_add_pkg(*mut c_void, *mut c_void) -> c_int;
    fn alpm_remove_pkg(*mut c_void, *mut c_void) -> c_int;
    fn alpm_pkg_load(*mut c_void, *const c_char, c_int, c_int, *mut *mut c_void) -> c_int;
    fn alpm_pkg_free(*mut c_void) -> c_int;
    fn alpm_pkg_get_name(*mut c_void) -> *const c_char;
    fn alpm_pkg_get_version(*mut c_void) -> *const c_char;
    fn alpm_pkg_get_db(*mut c_void) -> *mut c_void;
    fn alpm_pkg_get_isize(*mut c_void) -> i64;
    fn alpm_pkg_download_size(*mut c_void) -> i64;
    fn alpm_pkg_get_replaces(*mut c_void) -> *mut List;
    fn alpm_dep_compute_string(*const Depend) -> *mut c_char;
    fn alpm_list_free(*mut List);
    fn alpm_depmissing_free(*mut c_void);
    fn alpm_conflict_free(*mut c_void);
    fn alpm_fileconflict_free(*mut c_void);
}

fn lib() -> Result<&'static Lib, String> {
    static LIB: OnceLock<Result<Lib, String>> = OnceLock::new();
    LIB.get_or_init(load).as_ref().map_err(Clone::clone)
}

/// Whether libalpm 16 can be opened here.
pub fn available() -> bool {
    lib().is_ok()
}

// libalpm 16's structures (alpm.h, alpm_list.h), as far as they're read.

#[repr(C)]
struct List {
    data: *mut c_void,
    prev: *mut List,
    next: *mut List,
}

#[repr(C)]
struct Depend {
    name: *mut c_char,
    version: *mut c_char,
    desc: *mut c_char,
    name_hash: libc::c_ulong,
    modifier: c_int,
}

#[repr(C)]
struct DepMissing {
    target: *mut c_char,
    depend: *mut Depend,
    causing: *mut c_char,
}

#[repr(C)]
struct Conflict {
    package1: *mut c_void,
    package2: *mut c_void,
    reason: *mut Depend,
}

#[repr(C)]
struct FileConflict {
    target: *mut c_char,
    kind: c_int,
    file: *mut c_char,
    ctarget: *mut c_char,
}

#[repr(C)]
struct PackageOperation {
    kind: c_int,
    operation: c_int,
    old: *mut c_void,
    new: *mut c_void,
}

#[repr(C)]
struct Scriptlet {
    kind: c_int,
    line: *const c_char,
}

#[repr(C)]
struct Pacnew {
    kind: c_int,
    from_noupgrade: c_int,
    old: *mut c_void,
    new: *mut c_void,
    file: *const c_char,
}

#[repr(C)]
struct HookRun {
    kind: c_int,
    name: *const c_char,
    desc: *const c_char,
    position: usize,
    total: usize,
}

#[repr(C)]
struct Retrieve {
    kind: c_int,
    num: usize,
    total_size: i64,
}

#[repr(C)]
struct QuestionAny {
    kind: c_int,
    answer: c_int,
}

#[repr(C)]
struct QuestionPackages {
    kind: c_int,
    answer: c_int,
    old: *mut c_void,
    new: *mut c_void,
}

#[repr(C)]
struct QuestionConflict {
    kind: c_int,
    answer: c_int,
    conflict: *mut Conflict,
}

#[repr(C)]
struct QuestionKey {
    kind: c_int,
    answer: c_int,
    uid: *const c_char,
    fingerprint: *const c_char,
}

#[repr(C)]
struct DownloadProgress {
    downloaded: i64,
    total: i64,
}

fn text(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: a NUL-terminated string libalpm gave, read before it's freed.
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

/// The items of a libalpm list.
fn items(mut l: *mut List) -> Vec<*mut c_void> {
    let mut out = Vec::new();
    while !l.is_null() {
        // SAFETY: a node of a list libalpm made, read before it's freed.
        unsafe {
            out.push((*l).data);
            l = (*l).next;
        }
    }
    out
}

fn cstring(s: impl AsRef<std::ffi::OsStr>) -> CString {
    use std::os::unix::ffi::OsStrExt as _;
    CString::new(s.as_ref().as_bytes()).unwrap_or_default()
}

/// What the callbacks share: where what's heard goes, and what the
/// questions while preparing were answered with.
#[derive(Default)]
struct Shared {
    hear: Option<*mut (dyn FnMut(Heard) -> bool + 'static)>,
    /// The handle, to interrupt at the first change when Stop was asked.
    handle: Option<*mut c_void>,
    stop: Stop,
    /// Whether it was interrupted there.
    interrupted: bool,
    /// Each package taken away, by the one that replaces it or conflicts
    /// with it.
    replaced: HashMap<String, String>,
    conflicted: HashMap<String, String>,
    problems: Vec<String>,
    /// Each file's bytes downloaded, and the packages' total.
    downloaded: HashMap<String, u64>,
    total: u64,
}

impl Shared {
    fn hear(&mut self, h: Heard) -> bool {
        match self.hear {
            // SAFETY: set by `Transaction::hearing` for as long as the call
            // it wraps, on this thread.
            Some(f) => unsafe { (*f)(h) },
            None => false,
        }
    }
}

/// A transaction against pacman's databases under `root`, as pacman.conf
/// sets it up.
pub struct Transaction {
    lib: &'static Lib,
    handle: *mut c_void,
    shared: Box<Shared>,
    begun: bool,
    /// Packages loaded from files, freed once the transaction is.
    loaded: Vec<*mut c_void>,
    /// What was asked for (removals and files): chosen, not needed.
    chosen: Vec<String>,
    /// The signature level a package file is loaded with.
    local_file_level: c_int,
    /// A preview: no lock, never committed.
    preview: bool,
    /// Whether downloads run in libalpm's sandbox, a process of their own.
    sandboxed: bool,
}

impl Transaction {
    /// libalpm set up for the system under `root` ("/", or a test's), as
    /// its pacman.conf (`config`, read under that root) says.
    pub fn open(root: &Path, config: &Config) -> Result<Transaction, String> {
        Transaction::at(root, config, &config.db_path, false)
    }

    /// A preview against the databases at `db_path` (Olo's copy of the
    /// lists, or pacman's own): worked out without pacman's lock, as the
    /// person, and never committed.
    pub fn preview(root: &Path, config: &Config, db_path: &Path) -> Result<Transaction, String> {
        Transaction::at(root, config, db_path, true)
    }

    fn at(root: &Path, config: &Config, db_path: &Path, preview: bool) -> Result<Transaction, String> {
        let lib = lib()?;
        let mut err: c_int = 0;
        // (libalpm wants both ending in a slash.)
        let slash = |p: &Path| cstring(format!("{}/", p.display().to_string().trim_end_matches('/')));
        // SAFETY: two NUL-terminated paths and where to put the error.
        let handle = unsafe { (lib.alpm_initialize)(slash(root).as_ptr(), slash(db_path).as_ptr(), &mut err) };
        if handle.is_null() {
            return Err(format!("pacman’s databases couldn’t be opened: {}", text(unsafe { (lib.alpm_strerror)(err) })));
        }
        // (Downloads are sandboxed where root and pacman.conf names a user.)
        // SAFETY: no arguments; never fails.
        let sandboxed = config.download_user.is_some() && !(config.disable_sandbox_filesystem && config.disable_sandbox_syscalls) && unsafe { libc::geteuid() } == 0;
        let mut t = Transaction { lib, handle, shared: Box::default(), begun: false, loaded: Vec::new(), chosen: Vec::new(), local_file_level: sig_levels(config).local_file, preview, sandboxed };
        t.shared.handle = Some(handle);
        t.configure(root, config)?;
        if preview {
            // (Nothing is logged by a preview.)
            // SAFETY: the handle we own; a NUL-terminated path.
            unsafe { (lib.alpm_option_set_logfile)(handle, c"/dev/null".as_ptr()) };
        }
        Ok(t)
    }

    fn configure(&mut self, root: &Path, config: &Config) -> Result<(), String> {
        let (l, h) = (self.lib, self.handle);
        let ctx = (&mut *self.shared as *mut Shared).cast::<c_void>();
        let levels = sig_levels(config);
        // SAFETY: the handle we own; NUL-terminated strings, which libalpm
        // copies; callbacks of the types libalpm calls them as, with a
        // context that lives as long as the handle (boxed, freed after it).
        unsafe {
            for d in &config.cache_dirs {
                (l.alpm_option_add_cachedir)(h, cstring(d).as_ptr());
            }
            // libalpm's own hooks first, as pacman adds them.
            (l.alpm_option_add_hookdir)(h, cstring(root.join("usr/share/libalpm/hooks")).as_ptr());
            for d in &config.hook_dirs {
                (l.alpm_option_add_hookdir)(h, cstring(d).as_ptr());
            }
            (l.alpm_option_set_gpgdir)(h, cstring(&config.gpg_dir).as_ptr());
            (l.alpm_option_set_logfile)(h, cstring(&config.log_file).as_ptr());
            if let Some(u) = &config.download_user {
                (l.alpm_option_set_sandboxuser)(h, cstring(u).as_ptr());
            }
            (l.alpm_option_set_disable_sandbox_filesystem)(h, c_ushort::from(config.disable_sandbox_filesystem));
            (l.alpm_option_set_disable_sandbox_syscalls)(h, c_ushort::from(config.disable_sandbox_syscalls));
            // (Newer than 7.1.0: where the library has it.)
            // (The library already open: its handle again.)
            let own = libc::dlopen(c"libalpm.so.16".as_ptr(), libc::RTLD_NOW | libc::RTLD_NOLOAD);
            let network = if own.is_null() { own } else { libc::dlsym(own, c"alpm_option_set_disable_sandbox_network".as_ptr()) };
            if !network.is_null() && config.disable_sandbox_network {
                let set = std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void, c_ushort) -> c_int>(network);
                set(h, 1);
            }
            for (add, list) in [(l.alpm_option_add_noupgrade, &config.no_upgrade), (l.alpm_option_add_noextract, &config.no_extract), (l.alpm_option_add_ignorepkg, &config.ignore), (l.alpm_option_add_ignoregroup, &config.ignore_groups), (l.alpm_option_add_architecture, &config.architectures)] {
                for v in list {
                    add(h, cstring(v).as_ptr());
                }
            }
            (l.alpm_option_set_checkspace)(h, c_int::from(config.check_space));
            (l.alpm_option_set_disable_dl_timeout)(h, c_ushort::from(config.disable_download_timeout));
            (l.alpm_option_set_parallel_downloads)(h, config.parallel_downloads.max(1));
            (l.alpm_option_set_default_siglevel)(h, levels.default);
            (l.alpm_option_set_local_file_siglevel)(h, levels.local_file);
            (l.alpm_option_set_remote_file_siglevel)(h, levels.remote_file);
            (l.alpm_option_set_eventcb)(h, on_event as Cb, ctx);
            (l.alpm_option_set_questioncb)(h, on_question as Cb, ctx);
            (l.alpm_option_set_dlcb)(h, on_download as Cb, ctx);
            #[cfg(target_arch = "x86_64")]
            (l.alpm_option_set_logcb)(h, on_log as Cb, ctx);
            for r in &config.repos {
                let level = levels.repos.get(&r.name).copied().unwrap_or(levels.default);
                let db = (l.alpm_register_syncdb)(h, cstring(&r.name).as_ptr(), level);
                if db.is_null() {
                    return Err(format!("[{}] couldn’t be set up: {}", r.name, self.error()));
                }
                let usage = usage(&r.usage);
                (l.alpm_db_set_usage)(db, usage);
                for s in &r.servers {
                    (l.alpm_db_add_server)(db, cstring(s).as_ptr());
                }
            }
        }
        Ok(())
    }

    /// libalpm's last error, in its words.
    fn error(&self) -> String {
        // SAFETY: the handle we own.
        text(unsafe { (self.lib.alpm_strerror)((self.lib.alpm_errno)(self.handle)) })
    }

    fn errno(&self) -> c_int {
        // SAFETY: the handle we own.
        unsafe { (self.lib.alpm_errno)(self.handle) }
    }

    /// `f` run with what libalpm says going to `hear`.
    fn hearing<R>(&mut self, hear: &mut dyn FnMut(Heard) -> bool, f: impl FnOnce(&mut Self) -> R) -> R {
        // SAFETY: the closure's lifetime is erased only for as long as `f`
        // runs: it's taken away again before this returns.
        let hear: *mut (dyn FnMut(Heard) -> bool + '_) = hear;
        self.shared.hear = Some(unsafe { std::mem::transmute::<*mut (dyn FnMut(Heard) -> bool + '_), *mut (dyn FnMut(Heard) -> bool + 'static)>(hear) });
        let r = f(self);
        self.shared.hear = None;
        r
    }

    /// The repositories' lists fetched afresh, where they've changed
    /// (`pacman -Sy`).
    pub fn sync(&mut self, hear: &mut dyn FnMut(Heard) -> bool) -> Result<(), String> {
        self.hearing(hear, |t| {
            // SAFETY: the handle we own, and its own list of databases.
            let r = unsafe { (t.lib.alpm_db_update)(t.handle, (t.lib.alpm_get_syncdbs)(t.handle), 0) };
            if r < 0 { Err(t.failure()) } else { Ok(()) }
        })
    }

    /// What stops this transaction's commit, from another thread.
    pub fn stopper(&self) -> Stop {
        self.shared.stop.clone()
    }

    /// The transaction begun (pacman's lock taken, but for a preview),
    /// with `flags`.
    fn begin(&mut self, flags: c_int) -> Result<(), String> {
        let flags = if self.preview { flags | FLAG_NOLOCK } else { flags };
        // SAFETY: the handle we own.
        if unsafe { (self.lib.alpm_trans_init)(self.handle, flags) } < 0 {
            return Err(self.failure());
        }
        self.begun = true;
        Ok(())
    }

    /// Every package updated, but those in `held` (`pacman -Syu
    /// --ignore`), worked out.
    pub fn upgrade(&mut self, held: &[String], hear: &mut dyn FnMut(Heard) -> bool) -> Result<Planned, String> {
        for name in held {
            // SAFETY: the handle we own; a NUL-terminated name, copied.
            unsafe { (self.lib.alpm_option_add_ignorepkg)(self.handle, cstring(name).as_ptr()) };
        }
        self.begin(0)?;
        // SAFETY: the handle we own, its transaction begun.
        if unsafe { (self.lib.alpm_sync_sysupgrade)(self.handle, 0) } < 0 {
            return Err(self.failure());
        }
        self.prepare(hear)
    }

    /// `names` removed, with what only they needed and their saved
    /// settings (`pacman -Rns`), worked out.
    pub fn remove(&mut self, names: &[String], hear: &mut dyn FnMut(Heard) -> bool) -> Result<Planned, String> {
        self.begin(FLAG_RECURSE | FLAG_NOSAVE)?;
        // SAFETY: the handle we own.
        let local = unsafe { (self.lib.alpm_get_localdb)(self.handle) };
        for name in names {
            // SAFETY: the local database, a NUL-terminated name.
            let p = unsafe { (self.lib.alpm_db_get_pkg)(local, cstring(name).as_ptr()) };
            if p.is_null() {
                return Err(format!("{name} isn’t installed."));
            }
            // SAFETY: the handle we own, its transaction begun; a package of
            // its local database.
            if unsafe { (self.lib.alpm_remove_pkg)(self.handle, p) } < 0 {
                return Err(format!("{name}: {}", self.error()));
            }
            self.chosen.push(name.clone());
        }
        self.prepare(hear)
    }

    /// Package `files` installed (`pacman -U`: an older version put back,
    /// one reinstalled), worked out.
    pub fn install(&mut self, files: &[PathBuf], hear: &mut dyn FnMut(Heard) -> bool) -> Result<Planned, String> {
        self.begin(0)?;
        for f in files {
            let mut p: *mut c_void = std::ptr::null_mut();
            // SAFETY: the handle we own; a NUL-terminated path; where to put
            // the package, which we free once the transaction is.
            let r = unsafe { (self.lib.alpm_pkg_load)(self.handle, cstring(f).as_ptr(), 1, self.local_file_level, &mut p) };
            if r < 0 || p.is_null() {
                return Err(format!("{}: {}", f.display(), self.error()));
            }
            self.loaded.push(p);
            // SAFETY: the handle we own, its transaction begun; a package
            // libalpm loaded.
            if unsafe { (self.lib.alpm_add_pkg)(self.handle, p) } < 0 {
                return Err(format!("{}: {}", f.display(), self.error()));
            }
            // SAFETY: a package libalpm loaded.
            self.chosen.push(text(unsafe { (self.lib.alpm_pkg_get_name)(p) }));
        }
        self.prepare(hear)
    }

    /// The transaction worked out: what it adds and takes away, or why it
    /// can't be.
    fn prepare(&mut self, hear: &mut dyn FnMut(Heard) -> bool) -> Result<Planned, String> {
        self.shared.problems.clear();
        let mut data: *mut List = std::ptr::null_mut();
        // SAFETY: the handle we own, its transaction begun.
        let r = self.hearing(hear, |t| unsafe { (t.lib.alpm_trans_prepare)(t.handle, &mut data) });
        let mut problems = std::mem::take(&mut self.shared.problems);
        if r < 0 {
            problems.extend(self.failed_with(data));
            return Ok(Planned { changes: Vec::new(), problems, ok: false });
        }
        Ok(Planned { changes: self.changes(), problems, ok: true })
    }

    /// What the transaction, prepared, adds and takes away.
    fn changes(&self) -> Vec<Change> {
        let l = self.lib;
        // SAFETY: the handle we own, its transaction prepared: its lists and
        // packages are libalpm's, read here and not kept.
        unsafe {
            let local = (l.alpm_get_localdb)(self.handle);
            let name = |p| text((l.alpm_pkg_get_name)(p));
            let version = |p| text((l.alpm_pkg_get_version)(p));
            let adds = items((l.alpm_trans_get_add)(self.handle));
            let mut out = Vec::new();
            for &p in &adds {
                let n = name(p);
                let old = (l.alpm_db_get_pkg)(local, cstring(&n).as_ptr());
                let v = version(p);
                let action = if old.is_null() {
                    Action::Install
                } else {
                    match crate::vercmp(&v, &version(old)) {
                        std::cmp::Ordering::Less => Action::Downgrade,
                        std::cmp::Ordering::Equal => Action::Reinstall,
                        std::cmp::Ordering::Greater => Action::Upgrade,
                    }
                };
                let db = (l.alpm_pkg_get_db)(p);
                let repo = if db.is_null() { "local".to_owned() } else { text((l.alpm_db_get_name)(db)) };
                let chosen = self.chosen.contains(&n) || action != Action::Install;
                out.push(Change {
                    action,
                    name: n,
                    version: v,
                    old: (!old.is_null()).then(|| version(old)),
                    repo,
                    download: (l.alpm_pkg_download_size)(p).max(0) as u64,
                    size: (l.alpm_pkg_get_isize)(p).max(0) as u64,
                    old_size: if old.is_null() { 0 } else { (l.alpm_pkg_get_isize)(old).max(0) as u64 },
                    reason: if chosen { Reason::Chosen } else { Reason::Needed },
                });
            }
            // What each added package replaces, by name.
            let mut replacer: HashMap<String, String> = self.shared.replaced.clone();
            for &p in &adds {
                for d in items((l.alpm_pkg_get_replaces)(p)) {
                    let dep = d.cast::<Depend>();
                    if !dep.is_null() {
                        replacer.entry(text((*dep).name)).or_insert_with(|| name(p));
                    }
                }
            }
            for p in items((l.alpm_trans_get_remove)(self.handle)) {
                let n = name(p);
                let reason = if self.chosen.contains(&n) {
                    Reason::Chosen
                } else if let Some(by) = replacer.get(&n) {
                    Reason::ReplacedBy(by.clone())
                } else if let Some(by) = self.shared.conflicted.get(&n) {
                    Reason::ConflictsWith(by.clone())
                } else {
                    Reason::Unneeded
                };
                out.push(Change {
                    action: Action::Remove,
                    name: n,
                    version: version(p),
                    old: None,
                    repo: "local".into(),
                    download: 0,
                    size: (l.alpm_pkg_get_isize)(p).max(0) as u64,
                    old_size: 0,
                    reason,
                });
            }
            out
        }
    }

    /// The prepared transaction carried out: what it says as it goes to
    /// `hear`. [`Stop`] stops it until packages begin to change
    /// ([`STOPPED`]); from there it finishes.
    pub fn commit(&mut self, hear: &mut dyn FnMut(Heard) -> bool) -> Result<(), String> {
        if self.preview {
            return Err("A preview isn’t carried out.".into());
        }
        if self.sandboxed {
            stop_signal_kept();
            self.shared.stop.0.lock().unwrap_or_else(|e| e.into_inner()).sandboxed = true;
        }
        if self.shared.stop.asked() {
            return Err(STOPPED.into());
        }
        self.shared.problems.clear();
        let mut data: *mut List = std::ptr::null_mut();
        // SAFETY: the handle we own, its transaction prepared.
        let r = self.hearing(hear, |t| unsafe { (t.lib.alpm_trans_commit)(t.handle, &mut data) });
        if self.shared.interrupted || (r < 0 && self.shared.stop.asked() && !self.shared.stop.changing()) {
            // (What libalpm handed back with the download it was told to end.)
            let _ = self.failed_with(data);
            return Err(STOPPED.into());
        }
        if r < 0 {
            let errno = self.errno();
            let mut said = self.failed_with(data);
            said.extend(std::mem::take(&mut self.shared.problems));
            return Err(plain(errno, &said).unwrap_or_else(|| said.join("\n")));
        }
        Ok(())
    }

    /// What libalpm said went wrong, and what it handed back of it
    /// (`data`, freed here).
    fn failed_with(&self, data: *mut List) -> Vec<String> {
        let (l, errno) = (self.lib, self.errno());
        let mut out = vec![self.error()];
        // SAFETY: the list libalpm handed back for this error, of the type
        // alpm.h says it holds for it; each item and the list freed once.
        unsafe {
            let dep = |d: *const Depend| {
                if d.is_null() {
                    return String::new();
                }
                let s = (l.alpm_dep_compute_string)(d);
                let t = text(s);
                libc::free(s.cast());
                t
            };
            for item in items(data) {
                match errno {
                    ERR_UNSATISFIED_DEPS => {
                        let m = item.cast::<DepMissing>();
                        out.push(format!("{} needs {}", text((*m).target), dep((*m).depend)));
                        (l.alpm_depmissing_free)(item);
                    }
                    ERR_CONFLICTING_DEPS => {
                        let c = item.cast::<Conflict>();
                        out.push(format!("{} and {} conflict", text((l.alpm_pkg_get_name)((*c).package1)), text((l.alpm_pkg_get_name)((*c).package2))));
                        (l.alpm_conflict_free)(item);
                    }
                    ERR_FILE_CONFLICTS => {
                        let c = item.cast::<FileConflict>();
                        let owner = text((*c).ctarget);
                        out.push(if owner.is_empty() {
                            format!("{}: {} is already on the disk", text((*c).target), text((*c).file))
                        } else {
                            format!("{}: {} is also {}’s", text((*c).target), text((*c).file), owner)
                        });
                        (l.alpm_fileconflict_free)(item);
                    }
                    // (The package files at fault, by name.)
                    _ => {
                        out.push(text(item.cast()));
                        libc::free(item);
                    }
                }
            }
            (l.alpm_list_free)(data);
        }
        out
    }

    /// The last error, said plainly where a person can act on it.
    fn failure(&self) -> String {
        let errno = self.errno();
        let said = vec![self.error()];
        plain(errno, &said).unwrap_or_else(|| said.join("\n"))
    }
}

/// libalpm's error `errno` (with what it said) in plainer words, where
/// there are some.
fn plain(errno: c_int, said: &[String]) -> Option<String> {
    let all = said.join("\n");
    Some(
        match errno {
            ERR_HANDLE_LOCK => LOCKED,
            ERR_DISK_SPACE => NO_SPACE,
            ERR_RETRIEVE | ERR_RETRIEVE_PREPARE | ERR_LIBCURL => NOT_DOWNLOADED,
            ERR_PKG_INVALID_SIG | ERR_PKG_MISSING_SIG | ERR_SIG_MISSING | ERR_SIG_INVALID | ERR_DB_INVALID_SIG => UNTRUSTED,
            _ if all.contains("key") && all.contains("unknown trust") => UNTRUSTED,
            _ => return None,
        }
        .to_owned(),
    )
}

/// `Usage` words as libalpm's bits (everything where none are said).
fn usage(words: &[String]) -> c_int {
    let mut u = 0;
    for w in words {
        u |= match w.as_str() {
            "Sync" => 1,
            "Search" => 2,
            "Install" => 4,
            "Upgrade" => 8,
            "All" => 15,
            _ => 0,
        };
    }
    if u == 0 { 15 } else { u }
}

impl Drop for Transaction {
    fn drop(&mut self) {
        // SAFETY: the handle we own: its transaction released (its lock
        // with it), the packages loaded from files freed, then the handle.
        unsafe {
            if self.begun {
                (self.lib.alpm_trans_release)(self.handle);
            }
            for p in self.loaded.drain(..) {
                (self.lib.alpm_pkg_free)(p);
            }
            (self.lib.alpm_release)(self.handle);
        }
    }
}

/// The shared state behind a callback's context.
///
/// # Safety
/// `ctx` is the `Shared` a `Transaction` set as its callbacks' context.
unsafe fn shared<'a>(ctx: *mut c_void) -> &'a mut Shared {
    // SAFETY: as the function says.
    unsafe { &mut *ctx.cast::<Shared>() }
}

/// Stops a transaction's commit, from another thread, until its packages
/// begin to change.
#[derive(Clone, Default)]
pub struct Stop(Arc<Mutex<StopState>>);

#[derive(Default)]
struct StopState {
    asked: bool,
    changing: bool,
    sandboxed: bool,
}

impl Stop {
    /// Stop asked: a download running is ended, and the transaction stops
    /// before its first change. False when it's too late: packages are
    /// being changed, and it finishes.
    pub fn stop(&self) -> bool {
        let mut st = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if st.changing {
            return false;
        }
        st.asked = true;
        if st.sandboxed {
            end_downloads();
        }
        true
    }

    pub fn asked(&self) -> bool {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).asked
    }

    fn changing(&self) -> bool {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).changing
    }

    fn end_downloads(&self) {
        if self.0.lock().unwrap_or_else(|e| e.into_inner()).sandboxed {
            end_downloads();
        }
    }
}

/// libalpm's download processes ended: this process's children that are
/// forks of it (a hook's program has a name of its own), sent SIGTERM.
/// libalpm then says the download failed, and changes nothing.
fn end_downloads() {
    let me = std::process::id();
    let own = std::fs::read_to_string("/proc/self/comm").unwrap_or_default();
    let Ok(dir) = std::fs::read_dir("/proc") else { return };
    for e in dir.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<i32>().ok()) else { continue };
        let Ok(stat) = std::fs::read_to_string(e.path().join("stat")) else { continue };
        // pid (comm) state ppid …: the name can hold spaces and brackets.
        let Some(after) = stat.rfind(')').map(|i| &stat[i + 1..]) else { continue };
        let ppid = after.split_whitespace().nth(1).and_then(|p| p.parse::<u32>().ok());
        if ppid == Some(me) && std::fs::read_to_string(e.path().join("comm")).ok() == Some(own.clone()) {
            // SAFETY: a signal to a child of ours.
            unsafe { libc::kill(pid, libc::SIGTERM) };
        }
    }
}

/// SIGTERM kept from ending this process when libalpm passes it on: once
/// its download process is ended by it, libalpm sends this process the
/// same signal (pacman's way to leave when Ctrl+C ended it). From anyone
/// else, SIGTERM ends it as ever.
fn stop_signal_kept() {
    static KEPT: OnceLock<()> = OnceLock::new();
    KEPT.get_or_init(|| {
        extern "C" fn on_term(_: c_int, info: *mut libc::siginfo_t, _: *mut c_void) {
            // SAFETY: the kernel's siginfo for this signal; getpid, signal
            // and raise are safe in a handler.
            unsafe {
                if (*info).si_pid() == libc::getpid() {
                    return;
                }
                libc::signal(libc::SIGTERM, libc::SIG_DFL);
                libc::raise(libc::SIGTERM);
            }
        }
        // SAFETY: a handler of the type SA_SIGINFO calls, set once.
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = on_term as *const () as usize;
            sa.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
            libc::sigemptyset(&mut sa.sa_mask);
            libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());
        }
    });
}

// libalpm 16's event numbers (alpm_event_type_t).
const EVENT_TRANSACTION_START: c_int = 9;
const EVENT_PACKAGE_OPERATION_START: c_int = 11;
const EVENT_INTEGRITY_START: c_int = 13;
const EVENT_LOAD_START: c_int = 15;
const EVENT_SCRIPTLET_INFO: c_int = 17;
const EVENT_PKG_RETRIEVE_START: c_int = 21;
const EVENT_DISKSPACE_START: c_int = 24;
const EVENT_KEYRING_START: c_int = 28;
const EVENT_PACNEW_CREATED: c_int = 32;
const EVENT_HOOK_RUN_START: c_int = 36;
const EVENT_FILECONFLICTS_START: c_int = 3;

extern "C" fn on_event(ctx: *mut c_void, event: *mut c_void) {
    // SAFETY: our context; an event of the type its first field says.
    unsafe {
        let s = shared(ctx);
        let kind = *event.cast::<c_int>();
        let step = match kind {
            EVENT_TRANSACTION_START => {
                // From here packages change: stopped here, or never.
                let mut st = s.stop.0.lock().unwrap_or_else(|e| e.into_inner());
                if st.asked {
                    if let (Ok(lib), Some(h)) = (lib(), s.handle) {
                        (lib.alpm_trans_interrupt)(h);
                    }
                    s.interrupted = true;
                    return;
                }
                st.changing = true;
                drop(st);
                Step::Committing
            }
            EVENT_PACKAGE_OPERATION_START => {
                let e = event.cast::<PackageOperation>();
                let lib = match lib() {
                    Ok(l) => l,
                    Err(_) => return,
                };
                let action = match (*e).operation {
                    1 => Action::Install,
                    2 => Action::Upgrade,
                    3 => Action::Reinstall,
                    4 => Action::Downgrade,
                    _ => Action::Remove,
                };
                let p = if (*e).new.is_null() { (*e).old } else { (*e).new };
                Step::Package { action, name: text((lib.alpm_pkg_get_name)(p)) }
            }
            EVENT_INTEGRITY_START | EVENT_LOAD_START | EVENT_KEYRING_START | EVENT_FILECONFLICTS_START | EVENT_DISKSPACE_START => Step::Checking,
            EVENT_SCRIPTLET_INFO => Step::Said(text((*event.cast::<Scriptlet>()).line).trim_end().to_owned()),
            EVENT_PACNEW_CREATED => Step::Pacnew(text((*event.cast::<Pacnew>()).file)),
            EVENT_HOOK_RUN_START => {
                let e = event.cast::<HookRun>();
                let desc = text((*e).desc);
                Step::Hook { done: (*e).position as u32, total: (*e).total as u32, what: if desc.is_empty() { text((*e).name) } else { desc } }
            }
            EVENT_PKG_RETRIEVE_START => {
                s.total = (*event.cast::<Retrieve>()).total_size.max(0) as u64;
                s.downloaded.clear();
                return;
            }
            _ => return,
        };
        s.hear(Heard::Step(step));
    }
}

// libalpm 16's question numbers (alpm_question_type_t).
const QUESTION_INSTALL_IGNOREPKG: c_int = 1;
const QUESTION_REPLACE_PKG: c_int = 1 << 1;
const QUESTION_CONFLICT_PKG: c_int = 1 << 2;
const QUESTION_CORRUPTED_PKG: c_int = 1 << 3;
const QUESTION_IMPORT_KEY: c_int = 1 << 6;

/// libalpm's questions, answered as pacman answers them under
/// `--noconfirm`, but for a key to trust, which is put to the person, and
/// a package to take away for a conflict, which is taken away and shown
/// in the review (where the person can still say no to all of it).
extern "C" fn on_question(ctx: *mut c_void, question: *mut c_void) {
    // SAFETY: our context; a question of the type its first field says.
    unsafe {
        let s = shared(ctx);
        let q = question.cast::<QuestionAny>();
        let Ok(lib) = lib() else { return };
        let name = |p: *mut c_void| if p.is_null() { String::new() } else { text((lib.alpm_pkg_get_name)(p)) };
        (*q).answer = match (*q).kind {
            QUESTION_INSTALL_IGNOREPKG | QUESTION_CORRUPTED_PKG => 1,
            QUESTION_REPLACE_PKG => {
                let r = question.cast::<QuestionPackages>();
                s.replaced.insert(name((*r).old), name((*r).new));
                1
            }
            QUESTION_CONFLICT_PKG => {
                let c = (*question.cast::<QuestionConflict>()).conflict;
                if !c.is_null() {
                    // (package1 is the one coming, package2 the one installed.)
                    s.conflicted.insert(name((*c).package2), name((*c).package1));
                }
                1
            }
            QUESTION_IMPORT_KEY => {
                let k = question.cast::<QuestionKey>();
                c_int::from(s.hear(Heard::Asked(Question::Key { fingerprint: text((*k).fingerprint), owner: text((*k).uid) })))
            }
            // Which provider: the first; packages to skip: none.
            _ => 0,
        };
    }
}

const DOWNLOAD_INIT: c_int = 0;
const DOWNLOAD_PROGRESS: c_int = 1;

extern "C" fn on_download(ctx: *mut c_void, file: *const c_char, event: c_int, data: *mut c_void) {
    // SAFETY: our context; the file's name; the event's data, of the type
    // its number says.
    unsafe {
        let s = shared(ctx);
        let file = text(file);
        match event {
            DOWNLOAD_INIT if s.stop.asked() => s.stop.end_downloads(),
            DOWNLOAD_INIT => {
                let step = match file.strip_suffix(".db") {
                    Some(repo) => Step::Syncing(repo.to_owned()),
                    None => Step::Downloading(file),
                };
                s.hear(Heard::Step(step));
            }
            DOWNLOAD_PROGRESS if !data.is_null() && !file.ends_with(".db") && !file.ends_with(".sig") => {
                let p = data.cast::<DownloadProgress>();
                s.downloaded.insert(file, (*p).downloaded.max(0) as u64);
                let done = s.downloaded.values().sum();
                let total = s.total;
                s.hear(Heard::Downloaded { done, total });
            }
            _ => {}
        }
    }
}

#[cfg(target_arch = "x86_64")]
unsafe extern "C" {
    fn vsnprintf(s: *mut c_char, n: usize, format: *const c_char, args: *mut c_void) -> c_int;
}

/// libalpm's warnings and errors, kept with the plan or said as they come.
/// (On x86_64 a `va_list` is passed as a pointer, which `vsnprintf` takes
/// as it is.)
#[cfg(target_arch = "x86_64")]
extern "C" fn on_log(ctx: *mut c_void, level: c_int, format: *const c_char, args: *mut c_void) {
    if level != LOG_ERROR && level != LOG_WARNING {
        return;
    }
    let mut buf = [0 as c_char; 1024];
    // SAFETY: our context; libalpm's format and its arguments, written into
    // a buffer of the size given.
    unsafe {
        vsnprintf(buf.as_mut_ptr(), buf.len(), format, args);
        let line = text(buf.as_ptr()).trim().to_owned();
        if line.is_empty() {
            return;
        }
        let s = shared(ctx);
        s.problems.push(line.clone());
        if level == LOG_WARNING {
            s.hear(Heard::Step(Step::Warning(line)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        fake::{installed, repository},
        tests::scratch,
    };

    /// An update through libalpm, on a made-up Arch: what it plans is what
    /// it does. The review has the package another one replaces, which
    /// pacman's printed plan left out; nothing changes until it's
    /// committed, while pacman's lock is held; committing does what was
    /// planned and says each package as it goes; a plan dropped changes
    /// nothing and lets the lock go.
    #[test]
    fn what_is_reviewed_is_what_is_committed() {
        // (Not on a computer without pacman; where it is, it must open.)
        if !Path::new("/usr/lib/libalpm.so.16").exists() {
            return;
        }
        assert!(available(), "{:?}", lib().err());
        let root = scratch("alpm");
        installed(&root, &[("pipewire-media-session", "1:0.4.2-3", &["usr/bin/pipewire-media-session"]), ("nano", "8.6-1", &["usr/bin/nano"])]);
        repository(&root, &[("wireplumber", "0.5.12-1", "pipewire-media-session", &["usr/bin/wireplumber"]), ("nano", "8.7-1", "", &["usr/bin/nano"])]);
        let config = Config::read(&root).unwrap();
        let lock = root.join("var/lib/pacman/db.lck");
        let mut heard = Vec::new();
        let mut t = Transaction::open(&root, &config).unwrap();
        t.sync(&mut |h| {
            heard.push(h);
            false
        })
        .unwrap();
        let mut plan = t.upgrade(&[], &mut |_| false).unwrap();
        assert!(plan.ok, "{plan:?}");
        assert!(lock.exists(), "pacman's lock is held while it's reviewed");
        plan.changes.sort_by(|a, b| a.name.cmp(&b.name));
        let said: Vec<(Action, &str, &str, Option<&str>, &Reason)> = plan.changes.iter().map(|c| (c.action, c.name.as_str(), c.version.as_str(), c.old.as_deref(), &c.reason)).collect();
        assert_eq!(
            said,
            [
                (Action::Upgrade, "nano", "8.7-1", Some("8.6-1"), &Reason::Chosen),
                (Action::Remove, "pipewire-media-session", "1:0.4.2-3", None, &Reason::ReplacedBy("wireplumber".into())),
                (Action::Install, "wireplumber", "0.5.12-1", None, &Reason::Needed),
            ]
        );
        assert!(plan.changes.iter().filter(|c| c.action != Action::Remove).all(|c| c.download > 0), "{plan:?}");
        assert!(root.join("usr/bin/pipewire-media-session").exists(), "nothing changed while it's reviewed");
        // Stopped as it downloads: interrupted before its first change.
        let stop = t.stopper();
        let mut t2 = Transaction::open(&root, &config).unwrap();
        assert!(t2.upgrade(&[], &mut |_| false).is_err(), "a second transaction waits for the lock");
        drop(t2);
        let r = t.commit(&mut |h| {
            if matches!(h, Heard::Step(Step::Downloading(_))) {
                assert!(stop.stop());
            }
            false
        });
        assert_eq!(r, Err(STOPPED.to_owned()));
        drop(t);
        assert!(!lock.exists());
        let still: Vec<String> = crate::local(&config.db_path).unwrap().into_iter().map(|p| format!("{} {}", p.name, p.version)).collect();
        assert_eq!(still, ["nano 8.6-1", "pipewire-media-session 1:0.4.2-3"]);
        // Reviewed again, and carried out.
        let mut t = Transaction::open(&root, &config).unwrap();
        let plan = t.upgrade(&[], &mut |_| false).unwrap();
        assert_eq!(plan.changes.len(), 3);
        let mut steps = Vec::new();
        let stop = t.stopper();
        t.commit(&mut |h| {
            if let Heard::Step(s) = h {
                // Too late once packages change: it finishes.
                if matches!(s, Step::Package { .. }) {
                    assert!(!stop.stop());
                }
                steps.push(s);
            }
            false
        })
        .unwrap();
        drop(t);
        assert!(steps.contains(&Step::Committing), "{steps:?}");
        let mut done: Vec<(Action, String)> = steps.iter().filter_map(|s| if let Step::Package { action, name } = s { Some((*action, name.clone())) } else { None }).collect();
        done.sort_by(|a, b| a.1.cmp(&b.1));
        assert_eq!(done, [(Action::Upgrade, "nano".into()), (Action::Remove, "pipewire-media-session".into()), (Action::Install, "wireplumber".into())]);
        let now: Vec<(String, String)> = crate::local(&config.db_path).unwrap().into_iter().map(|p| (p.name, p.version)).collect();
        assert_eq!(now, [("nano".to_owned(), "8.7-1".to_owned()), ("wireplumber".to_owned(), "0.5.12-1".to_owned())]);
        assert!(root.join("usr/bin/wireplumber").exists() && !root.join("usr/bin/pipewire-media-session").exists());
        assert!(!lock.exists());
        // Another update, reviewed and then dropped: nothing changes.
        repository(&root, &[("wireplumber", "0.5.12-1", "pipewire-media-session", &["usr/bin/wireplumber"]), ("nano", "8.8-1", "", &["usr/bin/nano"])]);
        let mut t = Transaction::open(&root, &config).unwrap();
        t.sync(&mut |_| false).unwrap();
        let plan = t.upgrade(&[], &mut |_| false).unwrap();
        assert_eq!(plan.changes.iter().map(|c| (c.name.as_str(), c.version.as_str())).collect::<Vec<_>>(), [("nano", "8.8-1")]);
        drop(t);
        assert!(!lock.exists());
        assert!(crate::local(&config.db_path).unwrap().iter().any(|p| p.name == "nano" && p.version == "8.7-1"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
