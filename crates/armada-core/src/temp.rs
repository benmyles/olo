//! The account's temporary folder, `~/tmp`: the `TMPDIR` of everything the daemon starts.
//!
//! A host's `/tmp` is often memory (a tmpfs), so what an agent's build left there filled
//! the machine's, and its `/var/tmp` is every account's at once. So temporary files are on
//! the account's own disk, in a folder of its own (Ben, 2026-12-08, request 54):
//!
//! - **the daemon, a person's terminal and a person's job** have `~/tmp` itself;
//! - **an agent** (its jobs, its screens) has a folder of its own in it,
//!   `~/tmp/olo-armada/RUN`, for tidiness: what one left is found, and cleaned, apart.
//!
//! Nothing is enforced: there is no sandbox, and an agent can write wherever the account
//! can. What is in the folder is removed once unused for a number of days
//! ([`AccountTemp::clean`], run by the daemon at its start and as agents end, at most once
//! an hour): the agents' folders always, after [`RUNS_DAYS`]; the rest of `~/tmp`, which may
//! have been a person's before Olo Agent Armada came, only once a person chose the days
//! (Set Up's plan says what is there first, or `oa temp clean --days N`).

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::engine::runs::HeldDir;

/// The variable naming the temporary folder of a daemon that isn't the account's own (a
/// test's, the live suite's): without it, a daemon uses `~/tmp`, and a scratch daemon on the
/// account's real home would make and clean folders there.
pub const TEMP_ROOT_ENV: &str = "OLO_ARMADA_TEMP_ROOT";
/// The daemon's folder in the temporary folder, holding a folder for each agent.
pub const RUNS_FOLDER: &str = "olo-armada";
/// The variables a program asks for its temporary folder by: POSIX's; those Python, Node,
/// Ruby, Perl and others read too; and Claude Code's own (which doesn't follow `TMPDIR`:
/// without it, its files are in `/tmp/claude-UID`).
pub const TEMP_VARS: [&str; 5] = ["TMPDIR", "TMP", "TEMP", "TEMPDIR", "CLAUDE_CODE_TMPDIR"];
/// The days after which what is unused in an agent's folder goes, whatever a person chose
/// for the rest.
pub const RUNS_DAYS: u32 = 30;
/// The days Set Up offers for the rest of the folder.
pub const DEFAULT_DAYS: u32 = 30;
/// The key in the daemon's settings of the days after which what is unused in the rest of
/// the folder goes (not there: kept; 0: kept, as a person said).
pub const CLEAN_DAYS_KEY: &str = "temp_clean_days";
/// The longest path a Unix socket can be bound at (`sun_path`, less its NUL).
const SOCKET_PATH_MAX: usize = 107;
/// What a program needs left of [`SOCKET_PATH_MAX`] for a socket it makes in its temporary
/// folder (`ssh-agent`'s `ssh-XXXXXXXXXX/agent.NNNNNNN` is 29 bytes): an agent's folder whose
/// path leaves less is not given, and the agent has the account's folder itself.
const SOCKET_ROOM: usize = 40;
/// How long a walk of the folder for its size runs before it says "at least".
const USAGE_WALK: Duration = Duration::from_secs(2);
/// How long the size found is told again, rather than walked for anew.
const USAGE_KEPT: Duration = Duration::from_secs(60);
/// How often, at most, what is old is looked for as agents end.
const CLEAN_EVERY: Duration = Duration::from_secs(3600);
/// How deep a walk goes (deeper is left whole).
const DEPTH_MAX: usize = 64;
/// How many hex digits of an agent's id name its folder: its random end, short enough
/// to leave a socket its room.
const RUN_NAME_LEN: usize = 12;

/// The account's temporary folder as the daemon found it at its start.
#[derive(Debug)]
pub struct AccountTemp {
    /// Where it is: `~/tmp` (or the folder [`TEMP_ROOT_ENV`] named), else, where that
    /// couldn't be used, a folder in the daemon's state (`STATE/tmp`). Its real path.
    root: PathBuf,
    /// Why `~/tmp` wasn't used, in words.
    refused: Option<String>,
    /// The last size found, and when.
    usage: Mutex<Option<(Instant, TempUsage)>>,
    /// When what is old was last looked for (and in ms since the epoch), and what went.
    cleaned: Mutex<Option<(Instant, i64, CleanReport)>>,
    /// Held while a clean runs: one at a time.
    cleaning: Mutex<()>,
}

/// How much is in the folder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TempUsage {
    pub bytes: u64,
    pub files: u64,
    /// The walk was cut short: at least this much.
    pub at_least: bool,
}

/// What a clean removed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CleanReport {
    pub files: u64,
    pub bytes: u64,
    pub folders: u64,
    /// It stopped at its deadline, the rest left for the next.
    pub cut_short: bool,
}

impl AccountTemp {
    /// The temporary folder for a daemon of `home`'s, its state in `state`: `given` (where
    /// [`TEMP_ROOT_ENV`] named one), else `~/tmp`, made (0700) where it isn't there; else,
    /// where that is a link, not a folder, another account's or can't be made (a home that
    /// is read-only), `STATE/tmp`, with the reason kept to say.
    pub fn find(home: &Path, state: &Path, given: Option<&Path>) -> AccountTemp {
        let wanted = given.map(Path::to_path_buf).unwrap_or_else(|| home.join("tmp"));
        let (root, refused) = match usable(&wanted) {
            Ok(real) => (real, None),
            Err(why) => {
                let own = state.join("tmp");
                let _ = crate::endpoints::make_private_dir(&own);
                (std::fs::canonicalize(&own).unwrap_or(own), Some(why))
            }
        };
        AccountTemp { root, refused, usage: Mutex::new(None), cleaned: Mutex::new(None), cleaning: Mutex::new(()) }
    }

    /// [`Self::find`] for the daemon of `home` and `state`: the folder its environment names
    /// ([`TEMP_ROOT_ENV`]); else, for a daemon on a state folder of its own (a test's, the
    /// live suite's, a developer's), a folder in that state; else (the account's own daemon,
    /// on its default state folder) `~/tmp`. A scratch daemon never makes or cleans anything
    /// in the account's `~/tmp`.
    pub fn for_daemon(home: &Path, state: &Path) -> AccountTemp {
        let given = std::env::var_os(TEMP_ROOT_ENV).filter(|v| !v.is_empty()).map(PathBuf::from);
        let scratch = (state != home.join(".local/state/olo-armada")).then(|| state.join("tmp"));
        Self::find(home, state, given.or(scratch).as_deref())
    }

    /// Its real path.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Why `~/tmp` wasn't used (the state's folder is used then), in words.
    pub fn refused(&self) -> Option<&str> {
        self.refused.as_deref()
    }

    /// What the daemon, a person's terminal and a person's job are given: each of
    /// [`TEMP_VARS`], the folder itself.
    pub fn account_env(&self) -> Vec<(String, String)> {
        env_of(&self.root)
    }

    /// What agent `agent_id`'s run (its programs, jobs and screens) is given: each of
    /// [`TEMP_VARS`], its own folder, made (0700) where it isn't there, or made again where a
    /// clean or a person removed it. The account's folder itself where its own can't be
    /// made, or would leave a socket too little room.
    pub fn agent_env(&self, agent_id: &str) -> Vec<(String, String)> {
        match self.agent_folder(agent_id) {
            Some(own) if SOCKET_PATH_MAX.saturating_sub(own.as_os_str().len() + 1) >= SOCKET_ROOM => env_of(&own),
            _ => self.account_env(),
        }
    }

    /// Agent `agent_id`'s own folder, made through the folders above it, never through a
    /// link; `None` where it can't be.
    pub fn agent_folder(&self, agent_id: &str) -> Option<PathBuf> {
        let name = run_name(agent_id)?;
        let root = HeldDir::open(&self.root).ok()?;
        let runs = sub(&root, RUNS_FOLDER, true).ok()?;
        sub(&runs, &name, true).ok()?;
        Some(self.root.join(RUNS_FOLDER).join(name))
    }

    /// Agent `agent_id`'s own folder and everything in it, gone (with its other records,
    /// `oa prune`). Nothing in it is followed through a link.
    pub fn forget_agent(&self, agent_id: &str) {
        let Some(name) = run_name(agent_id) else { return };
        let Ok(root) = HeldDir::open(&self.root) else { return };
        let Ok(runs) = sub(&root, RUNS_FOLDER, false) else { return };
        if let Err(e) = remove_tree(&runs, &name, 0) {
            tracing::warn!(agent = agent_id, "its temporary folder wasn't removed: {e}");
        }
    }

    /// How much is in the folder: walked at most once a minute, and one walk at a time (a
    /// second asker waits for the first's answer), cut at [`USAGE_WALK`].
    pub fn usage(&self) -> TempUsage {
        let mut kept = self.usage.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, usage)) = *kept
            && at.elapsed() < USAGE_KEPT
        {
            return usage;
        }
        let mut usage = TempUsage::default();
        let until = Instant::now() + USAGE_WALK;
        if let Ok(root) = HeldDir::open(&self.root) {
            let dev = dev_of(&root);
            count(&root, dev, 0, until, &mut usage);
        }
        *kept = Some((Instant::now(), usage));
        usage
    }

    /// When what is old was last looked for (ms since the epoch), and what went.
    pub fn last_clean(&self) -> Option<(i64, CleanReport)> {
        self.cleaned.lock().unwrap_or_else(|e| e.into_inner()).map(|(_, at, report)| (at, report))
    }

    /// Whether what is old is due to be looked for: never yet, or not within the hour.
    pub fn clean_due(&self) -> bool {
        self.cleaned.lock().unwrap_or_else(|e| e.into_inner()).is_none_or(|(at, _, _)| at.elapsed() >= CLEAN_EVERY)
    }

    /// What nothing has used (read, written or changed) for its days, gone, as systemd's
    /// tmpfiles takes it from a temporary folder: a file or a link (never followed), and a
    /// folder left empty. In the agents' folders after [`RUNS_DAYS`]; in the rest of the
    /// folder after `days` where a person chose them (`None` or 0: kept). Left: what running
    /// agents' folders hold (`running`, their ids), a folder a program holds a lock on
    /// (`flock`) and all within it, sockets, pipes and devices, another file system mounted
    /// within, and the folders the daemon makes. `None` where another clean is running; cut
    /// at `until`.
    pub fn clean(&self, days: Option<u32>, running: &[String], until: Instant) -> Option<CleanReport> {
        self.clean_at(days, running, until, olo_armada_proto::now_ms() / 1000)
    }

    /// [`Self::clean`] as at `now` (seconds since the epoch): a file's change time can't be
    /// set back, so a test moves the clock on instead.
    fn clean_at(&self, days: Option<u32>, running: &[String], until: Instant, now: i64) -> Option<CleanReport> {
        let _one = self.cleaning.try_lock().ok()?;
        let mut report = CleanReport::default();
        let running: std::collections::HashSet<String> = running.iter().filter_map(|id| run_name(id)).collect();
        if let Ok(root) = HeldDir::open(&self.root) {
            let dev = dev_of(&root);
            let walk = Walk { dev, until };
            for name in root.names() {
                if name == RUNS_FOLDER {
                    let Ok(runs) = sub(&root, RUNS_FOLDER, false) else { continue };
                    let before = now - i64::from(RUNS_DAYS) * 86_400;
                    for name in runs.names() {
                        if running.contains(&name) {
                            continue;
                        }
                        // (A run's folder itself goes once empty and unused: made again at its
                        // next start.)
                        walk.entry(&runs, &name, before, 1, &mut report);
                    }
                } else if let Some(days) = days.filter(|d| *d > 0) {
                    walk.entry(&root, &name, now - i64::from(days) * 86_400, 0, &mut report);
                }
            }
        }
        *self.cleaned.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), olo_armada_proto::now_ms(), report));
        Some(report)
    }
}

/// Each of [`TEMP_VARS`] naming `folder`.
fn env_of(folder: &Path) -> Vec<(String, String)> {
    let folder = folder.to_string_lossy().into_owned();
    TEMP_VARS.iter().map(|k| ((*k).to_owned(), folder.clone())).collect()
}

/// The name of agent `agent_id`'s folder: the last [`RUN_NAME_LEN`] hex digits of its id
/// (a UUID's random end); `None` for what isn't an id.
fn run_name(agent_id: &str) -> Option<String> {
    let digits: String = agent_id.chars().filter(|c| *c != '-').collect();
    (digits.len() >= RUN_NAME_LEN && digits.chars().all(|c| c.is_ascii_hexdigit())).then(|| digits[digits.len() - RUN_NAME_LEN..].to_ascii_lowercase())
}

/// `wanted`'s real path, where it is (or has been made) a folder of this account's: else
/// why not, in words.
fn usable(wanted: &Path) -> Result<PathBuf, String> {
    use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
    let shown = wanted.display();
    let meta = match std::fs::symlink_metadata(wanted) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::DirBuilder::new().mode(0o700).create(wanted).map_err(|e| format!("{shown} isn’t there and can’t be made: {e}"))?;
            std::fs::symlink_metadata(wanted).map_err(|e| format!("{shown} can’t be read: {e}"))?
        }
        Err(e) => return Err(format!("{shown} can’t be read: {e}")),
    };
    // SAFETY: geteuid has no preconditions.
    let me = unsafe { libc::geteuid() };
    if meta.file_type().is_symlink() {
        let to = std::fs::read_link(wanted).map(|t| t.display().to_string()).unwrap_or_default();
        return Err(format!("{shown} is a link (to {to}), and no link is followed for it: make it a folder of the account’s"));
    }
    if !meta.is_dir() {
        return Err(format!("{shown} isn’t a folder"));
    }
    if meta.uid() != me {
        return Err(format!("{shown} belongs to another account"));
    }
    std::fs::canonicalize(wanted).map_err(|e| format!("{shown} can’t be read: {e}"))
}

/// Folder `name` in `folder`, held, never through a link: made (0700) first where `make`
/// and it isn't there.
fn sub(folder: &HeldDir, name: &str, make: bool) -> std::io::Result<HeldDir> {
    use std::os::fd::AsRawFd as _;
    if make {
        let c = HeldDir::name(name)?;
        // SAFETY: a descriptor we hold, a name of ours.
        if unsafe { libc::mkdirat(folder.0.as_raw_fd(), c.as_ptr(), 0o700) } != 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(e);
            }
        }
    }
    folder.at(name, libc::O_RDONLY | libc::O_DIRECTORY, 0).map(HeldDir)
}

/// The device a folder is on.
fn dev_of(folder: &HeldDir) -> u64 {
    use std::os::fd::AsRawFd as _;
    // SAFETY: a descriptor we hold, a buffer of the size asked.
    let mut st = unsafe { std::mem::zeroed::<libc::stat>() };
    if unsafe { libc::fstat(folder.0.as_raw_fd(), &mut st) } != 0 {
        return u64::MAX;
    }
    st.st_dev
}

/// What `name` in `folder` is, never through a link.
fn stat_at(folder: &HeldDir, name: &str) -> Option<libc::stat> {
    use std::os::fd::AsRawFd as _;
    let c = HeldDir::name(name).ok()?;
    // SAFETY: a descriptor we hold, a name of ours, a buffer of the size asked.
    let mut st = unsafe { std::mem::zeroed::<libc::stat>() };
    (unsafe { libc::fstatat(folder.0.as_raw_fd(), c.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } == 0).then_some(st)
}

/// Whether no program holds a lock on `folder` (what it keeps there is in use): the walk
/// takes one itself then, on the folder's own descriptor, until it lets the folder go.
fn unlocked(folder: &HeldDir) -> bool {
    use std::os::fd::AsRawFd as _;
    // SAFETY: a descriptor we hold.
    unsafe { libc::flock(folder.0.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
}

fn count(folder: &HeldDir, dev: u64, depth: usize, until: Instant, usage: &mut TempUsage) {
    if depth > DEPTH_MAX || Instant::now() > until {
        usage.at_least = true;
        return;
    }
    for name in folder.names() {
        if Instant::now() > until {
            usage.at_least = true;
            return;
        }
        let Some(st) = stat_at(folder, &name) else { continue };
        if st.st_dev != dev {
            continue;
        }
        if st.st_mode & libc::S_IFMT == libc::S_IFDIR {
            if let Ok(inner) = sub(folder, &name, false) {
                count(&inner, dev, depth + 1, until, usage);
            }
        } else {
            usage.files += 1;
            usage.bytes += u64::try_from(st.st_blocks).unwrap_or(0) * 512;
        }
    }
}

/// Whether nothing has used what `st` is since `before` (seconds since the epoch): read,
/// written, or (a file's) changed. (A folder's change time moves as what is in it goes.)
fn unused_since(st: &libc::stat, before: i64) -> bool {
    let folder = st.st_mode & libc::S_IFMT == libc::S_IFDIR;
    st.st_atime < before && st.st_mtime < before && (folder || st.st_ctime < before)
}

/// One clean's walk: on file system `dev`, till `until`.
struct Walk {
    dev: u64,
    until: Instant,
}

impl Walk {
    fn entry(&self, folder: &HeldDir, name: &str, before: i64, depth: usize, report: &mut CleanReport) {
        use std::os::fd::AsRawFd as _;
        if Instant::now() > self.until {
            report.cut_short = true;
            return;
        }
        let Some(st) = stat_at(folder, name) else { return };
        if st.st_dev != self.dev {
            return;
        }
        let Ok(c) = HeldDir::name(name) else { return };
        match st.st_mode & libc::S_IFMT {
            libc::S_IFDIR => {
                if depth >= DEPTH_MAX {
                    return;
                }
                let Some(inner) = sub(folder, name, false).ok().filter(|f| dev_of(f) == self.dev && unlocked(f)) else { return };
                for inside in inner.names() {
                    self.entry(&inner, &inside, before, depth + 1, report);
                }
                // (Its times as they were before the walk: emptying it changed them.)
                if inner.names().is_empty()
                    && unused_since(&st, before)
                    // SAFETY: a descriptor we hold, a name of ours.
                    && unsafe { libc::unlinkat(folder.0.as_raw_fd(), c.as_ptr(), libc::AT_REMOVEDIR) } == 0
                {
                    report.folders += 1;
                }
            }
            libc::S_IFREG | libc::S_IFLNK => {
                // SAFETY: a descriptor we hold, a name of ours.
                if unused_since(&st, before) && unsafe { libc::unlinkat(folder.0.as_raw_fd(), c.as_ptr(), 0) } == 0 {
                    report.files += 1;
                    report.bytes += u64::try_from(st.st_blocks).unwrap_or(0) * 512;
                }
            }
            // (Sockets, pipes and devices: a program's, perhaps listening still.)
            _ => {}
        }
    }
}

/// `name` in `folder` and all within it, gone, never through a link.
fn remove_tree(folder: &HeldDir, name: &str, depth: usize) -> std::io::Result<()> {
    use std::os::fd::AsRawFd as _;
    let c = HeldDir::name(name)?;
    let Some(st) = stat_at(folder, name) else { return Ok(()) };
    let dir = st.st_mode & libc::S_IFMT == libc::S_IFDIR;
    if dir {
        if depth > DEPTH_MAX * 4 {
            return Err(std::io::Error::other("folders within folders deeper than can be removed"));
        }
        let inner = sub(folder, name, false)?;
        for inside in inner.names() {
            remove_tree(&inner, &inside, depth + 1)?;
        }
    }
    // SAFETY: a descriptor we hold, a name of ours.
    if unsafe { libc::unlinkat(folder.0.as_raw_fd(), c.as_ptr(), if dir { libc::AT_REMOVEDIR } else { 0 }) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of the test's own on disk (never the account's `~/tmp`).
    fn scratch(what: &str) -> PathBuf {
        let dir = PathBuf::from("/var/tmp").join(format!("olo-armada-temp-{what}-{}", olo_armada_proto::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// `path`'s times (read and written, not followed) set to `at` (seconds since the epoch).
    fn used_at(path: &Path, at: i64) {
        let then = libc::timespec { tv_sec: at, tv_nsec: 0 };
        let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a path of ours, two times.
        assert_eq!(unsafe { libc::utimensat(libc::AT_FDCWD, c.as_ptr(), [then, then].as_ptr(), libc::AT_SYMLINK_NOFOLLOW) }, 0);
    }

    /// Cleaning by age (Ben, 2026-12-08: "yes clean ~/tmp by age"), as a person meets it: in
    /// an agent's folder, what is unused for 30 days goes and the rest stays; the rest of
    /// `~/tmp` is kept until a person chose its days, and then cleaned by them; what is in
    /// use (a running agent's folder, a folder a program holds a lock on, a socket) stays;
    /// a link out of the folder is removed, never followed; the folder itself stays.
    #[test]
    fn what_is_unused_goes_by_its_days_and_what_is_in_use_stays() {
        let home = scratch("home");
        let outside = scratch("outside");
        let temp = AccountTemp::find(&home, &home.join("state"), None);
        assert_eq!(temp.root(), std::fs::canonicalize(home.join("tmp")).unwrap(), "~/tmp made, and used");
        let (ended, running) = ("0193b3e0-0000-7000-8000-00000000e0d1", "0193b3e0-0000-7000-8000-0000000a11fe");
        let ended_dir = temp.agent_folder(ended).unwrap();
        let running_dir = temp.agent_folder(running).unwrap();
        for (dir, name) in [(&ended_dir, "old"), (&ended_dir, "new"), (&running_dir, "old"), (&home.join("tmp"), "persons-old"), (&home.join("tmp"), "persons-new")] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        let precious = outside.join("precious");
        std::fs::write(&precious, b"keep").unwrap();
        std::os::unix::fs::symlink(&precious, ended_dir.join("link-out")).unwrap();
        let held = ended_dir.join("held");
        std::fs::create_dir(&held).unwrap();
        std::fs::write(held.join("old"), b"x").unwrap();
        let lock = std::fs::File::open(&held).unwrap();
        // SAFETY: a descriptor we hold.
        assert_eq!(unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(&lock), libc::LOCK_EX) }, 0);
        let socket = std::os::unix::net::UnixListener::bind(ended_dir.join("sock")).unwrap();
        // (40 days on: what is used then is new, the rest unused since today. A file's change
        // time can't be set back, so the clock is moved on.)
        let later = olo_armada_proto::now_ms() / 1000 + 40 * 86_400;
        for path in [ended_dir.join("new"), home.join("tmp/persons-new")] {
            used_at(&path, later - 60);
        }
        let far = Instant::now() + Duration::from_secs(60);

        let report = temp.clean_at(None, &[running.to_owned()], far, later).unwrap();
        assert!(!ended_dir.join("old").exists(), "an ended agent's file unused for 40 days goes");
        assert!(ended_dir.join("new").exists() && running_dir.join("old").exists(), "a new file, and a running agent's, stay");
        assert!(std::fs::symlink_metadata(ended_dir.join("link-out")).is_err() && std::fs::read(&precious).unwrap() == b"keep", "a link goes; what it named stays");
        assert!(held.join("old").exists(), "a folder a program holds a lock on is left whole");
        assert!(std::fs::symlink_metadata(ended_dir.join("sock")).is_ok(), "a socket stays");
        assert!(home.join("tmp/persons-old").exists(), "the rest of ~/tmp is kept till a person chose its days");
        assert_eq!((report.files, report.folders), (2, 0));

        temp.clean_at(Some(30), &[running.to_owned()], far, later).unwrap();
        assert!(!home.join("tmp/persons-old").exists() && home.join("tmp/persons-new").exists(), "then what is unused for its days goes, and only that");
        assert!(home.join("tmp").is_dir(), "the folder itself stays");
        drop((socket, lock));
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&outside);
    }

    /// `~/tmp` a link, a file or not a folder of the account's is not used (nothing is made
    /// or cleaned through it): the daemon's own state folder is, and why is kept to say.
    #[test]
    fn a_tmp_that_is_a_link_or_a_file_is_refused_in_words() {
        let home = scratch("refused");
        let elsewhere = scratch("elsewhere");
        std::os::unix::fs::symlink(&elsewhere, home.join("tmp")).unwrap();
        let temp = AccountTemp::find(&home, &home.join("state"), None);
        assert!(temp.refused().is_some_and(|why| why.contains("is a link")), "{:?}", temp.refused());
        assert_eq!(temp.root(), std::fs::canonicalize(home.join("state/tmp")).unwrap());
        temp.agent_folder("0193b3e0-0000-7000-8000-00000000e0d1").unwrap();
        assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0, "nothing made through the link");
        std::fs::remove_file(home.join("tmp")).unwrap();
        std::fs::write(home.join("tmp"), b"").unwrap();
        assert!(AccountTemp::find(&home, &home.join("state"), None).refused().is_some_and(|why| why.contains("isn’t a folder")));
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&elsewhere);
    }
}
