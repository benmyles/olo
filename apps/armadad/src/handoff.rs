//! The daemon handed to its next build in place (`SIGURG`: an update), and what that
//! build takes up: each terminal (`handoff.json`, as every build has written it) and each
//! running agent's sockets (`handoff-v2.json`), which its programs know by their paths and
//! which must be the same ones after. Both are taken up only by the build this one executes:
//! it is given a token in its environment that the plan names, and the plan names the very
//! terminals file written with it. A build before v2026.12.07 leaves no such plan, nor says
//! each terminal's run and whether it is a person's: what it started is ended, by the sweep
//! ([`sweep_legacy`]).

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use olo_armada_core::ArmadaEngine;
use olo_armada_core::endpoints::EndpointHandoff;
use olo_armada_pty::HandoffEntry;
use serde::{Deserialize, Serialize};

/// What the runs a build takes over must be: an older build's are ended at this one's first
/// start. Raised whenever a run of an older build can't be taken up as it is (3, v2026.12.07:
/// each terminal's run and whether it is a person's said in the hand-over, each agent's own
/// sockets handed over in a plan). Kept in the state as `sandbox_version`, its name while
/// runs were sandboxes, which builds from then read; a run one of them started in its sandbox
/// is taken up as it is, and keeps that sandbox till it is started again.
pub const RUNS_VERSION: u32 = 3;
/// The token the build executed for an update is given.
const TOKEN_ENV: &str = "OLO_ARMADA_HANDOFF_TOKEN";
const PLAN_FILE: &str = "handoff-v2.json";

#[derive(Serialize, Deserialize)]
struct Plan {
    version: u32,
    token: String,
    endpoints: Vec<EndpointHandoff>,
    /// The terminals file written with it ([`file_id`]): a plan is taken up only with that
    /// very file. (A build of the older kind put in between, which reads only that file and
    /// leaves the plan and the token in its environment, executed this kind again: its own
    /// terminals were taken with the plan's sockets, whose numbers were its things now.)
    #[serde(default)]
    terminals_file: Option<FileId>,
}

/// Which file it is: its device, inode and change time (a file put in its place by rename,
/// as every build writes the terminals file, is another).
#[derive(Serialize, Deserialize, PartialEq, Eq, Clone, Copy, Debug)]
pub struct FileId {
    dev: u64,
    ino: u64,
    ctime_ns: i128,
}

/// The terminals file the build before wrote at `path`, read once, from the one file opened
/// (its identity and its entries both that file's: a file put in its place between a look
/// at which it was and the reading of it gave entries the identity didn't vouch for), and
/// gone: its entries; which file it was, where it was read whole (none: nothing vouches
/// for them); and whether one was there.
pub fn take_terminals(path: &Path) -> (Vec<HandoffEntry>, Option<FileId>, bool) {
    use std::io::Read as _;
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
    const MAX: u64 = 16 << 20;
    let opened = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path);
    // (Its identity before it is removed: the removal changes its inode's change time, and
    // no plan was ever taken up.)
    let met = opened.as_ref().ok().map(|f| f.metadata());
    let there = opened.is_ok() || std::fs::symlink_metadata(path).is_ok();
    if there {
        let _ = std::fs::remove_file(path);
    }
    let (Ok(file), Some(Ok(m))) = (opened, met) else { return (Vec::new(), None, there) };
    if !m.is_file() {
        return (Vec::new(), None, true);
    }
    let id = FileId { dev: m.dev(), ino: m.ino(), ctime_ns: i128::from(m.ctime()) * 1_000_000_000 + i128::from(m.ctime_nsec()) };
    let mut bytes = Vec::new();
    if file.take(MAX + 1).read_to_end(&mut bytes).is_err() || bytes.len() as u64 > MAX {
        return (Vec::new(), None, true);
    }
    match serde_json::from_slice(&bytes) {
        Ok(entries) => (entries, Some(id), true),
        Err(_) => (Vec::new(), None, true),
    }
}

/// [`FileId`] of the file at `path`, if one is there.
pub fn file_id(path: &Path) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt as _;
    let m = std::fs::symlink_metadata(path).ok()?;
    Some(FileId { dev: m.dev(), ino: m.ino(), ctime_ns: i128::from(m.ctime()) * 1_000_000_000 + i128::from(m.ctime_nsec()) })
}

fn token() -> String {
    let mut raw = [0u8; 16];
    let _ = getrandom::fill(&mut raw);
    raw.iter().map(|b| format!("{b:02x}")).collect()
}

/// Writes what the next build takes up, with the terminals file written for it just before
/// (`terminals`); the token it is to be given.
pub fn write(state_dir: &Path, engine: &ArmadaEngine, terminals: &Path) -> std::io::Result<String> {
    let token = token();
    let terminals_file = Some(file_id(terminals).ok_or_else(|| std::io::Error::other("the terminals file isn't there"))?);
    let plan = Plan { version: 2, token: token.clone(), endpoints: engine.endpoints.handoff(), terminals_file };
    let path = state_dir.join(PLAN_FILE);
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec(&plan).map_err(std::io::Error::other)?)?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    std::fs::rename(&tmp, &path)?;
    Ok(token)
}

/// The hand-over didn't happen: the sockets are this daemon's alone again.
pub fn undo(state_dir: &Path, engine: &ArmadaEngine) {
    let _ = std::fs::remove_file(state_dir.join(PLAN_FILE));
    engine.endpoints.handoff_undone();
}

/// The token for the build to be executed, by its environment's name.
pub fn token_env() -> &'static str {
    TOKEN_ENV
}

/// What a start takes up, and whether it came from a build of this kind (else the
/// terminals are a build from before's, to be ended by the sweep).
pub struct TakenUp {
    pub terminals: Vec<HandoffEntry>,
    pub endpoints: Vec<EndpointHandoff>,
    pub ours: bool,
}

/// The token this start was given ([`token_env`]), taken out of its environment: read once.
pub fn given_token() -> Option<String> {
    let given = std::env::var(TOKEN_ENV).ok();
    // SAFETY: at the daemon's start, before any thread reads the environment.
    unsafe { std::env::remove_var(TOKEN_ENV) };
    given
}

/// What the build before handed over, if this start is its update: read once, and gone.
/// `terminals`: the terminals file's entries, read from the file `terminals_file` names;
/// `given`: the token this start was given ([`given_token`]).
pub fn take(state_dir: &Path, terminals: Vec<HandoffEntry>, terminals_file: Option<FileId>, given: Option<String>) -> TakenUp {
    let path = state_dir.join(PLAN_FILE);
    let plan: Option<Plan> = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok());
    let _ = std::fs::remove_file(&path);
    match plan {
        Some(plan) if plan.version == 2 && given.as_deref() == Some(plan.token.as_str()) && terminals_file.is_some() && plan.terminals_file == terminals_file => {
            TakenUp { terminals: terminals.into_iter().map(|e| confined(e, state_dir)).collect(), endpoints: plan.endpoints, ours: true }
        }
        // (Anything else is a build from before's hand-over, or none: a plan this start
        // wasn't given the token of, or of a terminals file not this one's, was left by an
        // update that didn't happen or another build's put in between, its descriptors no
        // one's. A terminal is taken only where it is shown to have come with this process,
        // and its screen only from the state folder: a file left by one, read at a cold
        // start, named descriptors and files that were no one's of this process.)
        _ => TakenUp { terminals: terminals.into_iter().filter(inherited).map(|e| confined(e, state_dir)).collect(), endpoints: Vec::new(), ours: false },
    }
}

/// Whether `entry`'s descriptor is, in this process, the master of a terminal whose session
/// is the one its process leads: as a build that executed this one held it, and as no
/// descriptor of a cold start is.
fn inherited(entry: &HandoffEntry) -> bool {
    let mut n: libc::c_uint = 0;
    let mut sid: libc::pid_t = 0;
    // SAFETY: two queries of a descriptor into integers of ours; on any descriptor that
    // isn't a terminal's master they fail and change nothing.
    entry.master_fd > 2
        && unsafe { libc::ioctl(entry.master_fd, libc::TIOCGPTN, &mut n) } == 0
        && unsafe { libc::ioctl(entry.master_fd, libc::TIOCGSID, &mut sid) } == 0
        && sid > 1
        && sid as u32 == entry.pid
}

/// `entry` with its screen kept only where it is a file of the state folder's own.
fn confined(mut entry: HandoffEntry, state_dir: &Path) -> HandoffEntry {
    // (The very file a hand-over writes for this terminal, and no other: by any name in the
    // state folder, a damaged record had the database, or the vault's key, read as a screen
    // and removed.)
    let own = state_dir.join(format!("handoff-{}.screen", entry.pty_id));
    if entry.screen.as_deref().is_some_and(|f| f != own || entry.pty_id.contains('/') || !std::fs::symlink_metadata(f).is_ok_and(|m| m.file_type().is_file() && m.len() <= 64 * 1024 * 1024)) {
        entry.screen = None;
    }
    entry
}

/// What the sweep is told of this process by the machine (`/proc`, `/sys`): read once,
/// and given to [`sweep`] (a test gives its own).
pub(crate) struct Machine {
    /// This process's cgroup, as `/proc/self/cgroup`'s unified line names it.
    pub cgroup: Option<String>,
    /// That cgroup's `cgroup.procs`, as this process reads it.
    pub members: Option<String>,
    /// systemd started this process as a service's (`INVOCATION_ID` is set).
    pub invocation_id: bool,
    /// Its parent is systemd (the system's, or an account's `systemd --user`), as the kernel
    /// says its parent's name: a service's daemon is systemd's child, and an update in place
    /// (an exec) keeps it so.
    pub parent_is_systemd: bool,
    /// This process.
    pub me: i32,
    /// Its children.
    pub children: Vec<i32>,
}

impl Machine {
    fn this() -> Self {
        // SAFETY: getpid has no preconditions.
        let me = unsafe { libc::getpid() };
        let cgroup = std::fs::read_to_string("/proc/self/cgroup").ok().and_then(|line| line.lines().find_map(|l| l.strip_prefix("0::")).map(|p| p.trim().to_owned()));
        let members = cgroup.as_ref().and_then(|path| std::fs::read_to_string(PathBuf::from("/sys/fs/cgroup").join(path.trim_start_matches('/')).join("cgroup.procs")).ok());
        let children = std::fs::read_to_string(format!("/proc/{me}/task/{me}/children")).unwrap_or_default().split_whitespace().filter_map(|c| c.parse::<i32>().ok()).collect();
        // SAFETY: getppid has no preconditions.
        let parent = unsafe { libc::getppid() };
        // (Its name, not its number: in a PID namespace of its own (a container's, an older
        // build's sandbox) the first process has the number 1 too.)
        let parent_is_systemd = std::fs::read_to_string(format!("/proc/{parent}/comm")).is_ok_and(|name| name.trim_end() == "systemd");
        Self { cgroup, members, invocation_id: std::env::var_os("INVOCATION_ID").is_some_and(|v| !v.is_empty()), parent_is_systemd, me, children }
    }

    /// Every process of this daemon's own service (`olo-armadad.service`), where this
    /// process is that service's daemon: everything it ever started is in its cgroup, and
    /// what outlived a daemon before it (`KillMode=process`) is there too, a state made
    /// anew or not. None elsewhere: a daemon run by hand, by a shell or a test, or one
    /// started from an agent's run, which is in the service's cgroup too (2026-12-07: a
    /// builder's scratch daemon, for a picture, took the cgroup for its own and ended the
    /// builder's whole run).
    fn service_members(&self) -> Option<Vec<i32>> {
        let path = self.cgroup.as_deref()?;
        // (systemd's word that it started this as a service, which an agent's environment
        // can say too; and systemd its parent, which the kernel says and nothing started by
        // anyone else can be.)
        if !path.ends_with("/olo-armadad.service") || !self.invocation_id || !self.parent_is_systemd {
            return None;
        }
        let members: Vec<i32> = self.members.as_deref()?.lines().map(str::trim).filter(|l| !l.is_empty()).map(|l| l.parse::<i32>().ok()).collect::<Option<_>>()?;
        // (A member read as 0 is one this process can't see: it is in a PID namespace of its
        // own (a container's, an older build's sandbox), and the service's own daemon sees
        // every member. The kernel says this, not the environment: nothing in there can
        // change it.)
        if !members.contains(&self.me) || members.iter().any(|&p| p <= 0) {
            return None;
        }
        Some(members)
    }
}

/// What the sweep ends: a process, or a process group (a job's, all of it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ended {
    Process(i32),
    Group(i32),
}

/// Every process in session `sid` (a terminal's, by its first process).
fn session_members(sid: i32) -> Vec<i32> {
    let Ok(dir) = std::fs::read_dir("/proc") else { return Vec::new() };
    dir.flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<i32>().ok())
        .filter(|pid| {
            std::fs::read_to_string(format!("/proc/{pid}/stat")).ok().and_then(|stat| stat.rsplit_once(')').and_then(|(_, rest)| rest.split_whitespace().nth(3)?.parse::<i32>().ok())) == Some(sid)
        })
        .collect()
}

/// At the first start of a build that can't take up the runs of the builds before it
/// ([`RUNS_VERSION`]), what they started is ended, once: their terminals say neither their
/// run nor whether they are a person's, and their agents have no sockets of their own here
/// (a person's terminal would be taken for an agent's, and every agent refused on the
/// sockets it knows). Where the daemon is its service, everything else in
/// its cgroup; elsewhere, each terminal it took up (its whole session) and, where a build
/// executed this one, its children. `handed_over`: a build executed this one (an update in
/// place). `from_older`: this start took over from a build of the older kind (terminals
/// handed over with no token of this kind), which is swept whatever the database says: put
/// back for a while, an older build started agents of its kind on a database this kind had
/// swept once. How many processes were ended.
pub fn sweep_legacy(engine: &ArmadaEngine, handed_over: bool, from_older: bool) -> usize {
    sweep(engine, handed_over, from_older, &Machine::this(), &mut |what| {
        let target = match what {
            Ended::Process(pid) => pid,
            Ended::Group(group) => -group,
        };
        // SAFETY: SIGKILL to a process (or a group) of the account's, never this one.
        unsafe { libc::kill(target, libc::SIGKILL) == 0 }
    })
}

/// [`sweep_legacy`], told of the machine by `machine` and ending each process with `end`
/// (true: it was there, and is ended).
pub(crate) fn sweep(engine: &ArmadaEngine, handed_over: bool, from_older: bool, machine: &Machine, end: &mut dyn FnMut(Ended) -> bool) -> usize {
    let seen = engine.db.get_meta("sandbox_version").ok().flatten().and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
    if seen >= RUNS_VERSION && !from_older {
        return 0;
    }
    let me = machine.me;
    // (Never this process, nor the first of its namespace.)
    let ours = |pid: i32| pid > 1 && pid != me;
    let mut doomed: Vec<Ended> = Vec::new();
    if let Some(members) = machine.service_members() {
        doomed.extend(members.into_iter().filter(|&p| ours(p)).map(Ended::Process));
    } else {
        for sess in engine.ptys.all() {
            doomed.extend(session_members(sess.pid as i32).into_iter().filter(|&p| ours(p)).map(Ended::Process));
        }
        // (Children from before are a build's only where it executed this one: at a cold
        // start they are this start's own.)
        if handed_over {
            // (A job's own process group, all of it, then the child.)
            doomed.extend(machine.children.iter().filter(|&&c| ours(c)).flat_map(|&c| [Ended::Group(c), Ended::Process(c)]));
        }
    }
    let ended = doomed.into_iter().filter(|&what| end(what) && matches!(what, Ended::Process(_))).count();
    engine.forget_legacy_screens();
    let _ = engine.db.set_meta("sandbox_version", Some(&RUNS_VERSION.to_string()));
    // (Said where something was: a daemon on a state of its own, a test's, ends nothing.)
    if ended > 0 {
        tracing::warn!(ended, "ended what the daemon's builds from before v2026.12.07 started: this build can't take their runs up. Start the agents again.");
    }
    ended
}

/// What an older build of Armada left on the host for its keys: the link to a forwarded
/// agent, and the file (and its `Include`) that pointed `ssh` at it. The keys come by each
/// agent's own SSH agent now. Only Armada's own file is taken out of an `Include` (one may
/// name others, which stay); a config that is a link to another file is left as it is.
pub fn remove_old_keys_link(home: &Path) {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    const OURS: &str = "olo-armada-keys.conf";
    let _ = std::fs::remove_dir_all(home.join(".local/state/olo-armada-keys"));
    let _ = std::fs::remove_file(home.join(".ssh/olo-armada-keys.conf"));
    let config = home.join(".ssh/config");
    let Ok(meta) = std::fs::symlink_metadata(&config) else { return };
    if !meta.file_type().is_file() {
        return;
    }
    let Ok(text) = std::fs::read_to_string(&config) else { return };
    if !text.contains(OURS) {
        return;
    }
    let kept = olo_armada_core::engine::runs::without_old_keys_include(&text);
    if kept == text {
        return;
    }
    let kept = kept.trim_start_matches('\n');
    // (Written beside it under a name of its own, then put in its place whole.)
    let tmp = config.with_extension(format!("olo-armada-{}.tmp", olo_armada_proto::new_id()));
    let written =
        std::fs::OpenOptions::new().write(true).create_new(true).mode(meta.permissions().mode() & 0o777).open(&tmp).and_then(|mut f| f.write_all(kept.as_bytes()).and_then(|()| f.sync_all()));
    if written.is_err() || std::fs::rename(&tmp, &config).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A build from before's hand-over file read at a cold start (nothing was handed over)
    /// takes up nothing: its descriptor numbers are other things of this process's now,
    /// and a file it names outside the state folder is left alone.
    #[test]
    fn a_hand_over_no_build_made_takes_nothing_up() {
        use std::os::fd::AsRawFd as _;
        let dir = PathBuf::from("/var/tmp").join(format!("olo-armadad-take-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("state")).unwrap();
        let elsewhere = dir.join("someones-file");
        std::fs::write(&elsewhere, b"kept").unwrap();
        let open = std::fs::File::open(&elsewhere).unwrap();
        let entry = HandoffEntry {
            pty_id: "p".into(),
            tree_id: "terminals".into(),
            handle: "term-1".into(),
            master_fd: open.as_raw_fd(),
            pid: std::process::id(),
            cols: 80,
            rows: 24,
            screen: Some(elsewhere.clone()),
            input_seen: Vec::new(),
            run: 0,
            personal: false,
            started_ns: 0,
        };
        let taken = take(&dir.join("state"), vec![entry], None, None);
        assert!(taken.terminals.is_empty() && !taken.ours, "a terminal was taken up from a file no build handed over");
        assert_eq!(std::fs::read(&elsewhere).unwrap(), b"kept");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A plan is taken up only with the terminals file written with it and the token it
    /// names. A build of the older kind put in between (an update back to the last release,
    /// and forward again) reads only the terminals file, and leaves the plan, and the token
    /// in its environment: its own terminals file, written in place of this one's, is no
    /// plan's, and the plan's sockets, whose numbers were that build's things, are no one's.
    #[test]
    fn a_plan_is_taken_up_only_with_its_own_terminals_file() {
        let dir = PathBuf::from("/var/tmp").join(format!("olo-armadad-plan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let terminals = dir.join("handoff.json");
        let write_terminals = || {
            std::fs::write(dir.join("handoff.tmp"), "[]").unwrap();
            std::fs::rename(dir.join("handoff.tmp"), &terminals).unwrap();
        };
        let plan =
            |file: Option<FileId>| std::fs::write(dir.join(PLAN_FILE), serde_json::to_vec(&Plan { version: 2, token: "t0k".into(), endpoints: Vec::new(), terminals_file: file }).unwrap()).unwrap();
        write_terminals();
        let mine = file_id(&terminals);
        // (Held open, its inode isn't the next file's: the second case is a file of its own.)
        let _held = std::fs::File::open(&terminals).unwrap();
        // (Removed in a later tick of the file system's clock than it was written in, as a
        // hand-over's is, seen on a file beside it however coarse the clock: in the same
        // tick, a reader that took its identity after removing it found nothing changed,
        // and passed.)
        let changed = |f: &std::path::Path| {
            use std::os::unix::fs::MetadataExt as _;
            let m = std::fs::metadata(f).unwrap();
            (m.ctime(), m.ctime_nsec())
        };
        let written = changed(&terminals);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while {
            std::fs::write(dir.join("tick"), "").unwrap();
            changed(&dir.join("tick")) <= written
        } {
            assert!(std::time::Instant::now() < deadline, "the file system's clock didn't move in 5 s");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        plan(mine);
        let (_, read, there) = take_terminals(&terminals);
        assert!(there && take(&dir, Vec::new(), read, Some("t0k".into())).ours, "the plan written with its terminals file wasn't taken up");
        plan(mine);
        write_terminals();
        let (_, read, _) = take_terminals(&terminals);
        assert!(!take(&dir, Vec::new(), read, Some("t0k".into())).ours, "a plan was taken up with another build's terminals file");
        plan(mine);
        assert!(!take(&dir, Vec::new(), mine, Some("other".into())).ours, "a plan was taken up with another token");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A daemon on a state folder of its own (`older`: one a build before made, which never
    /// marked it swept), and its folder.
    fn daemon_on(name: &str, older: bool) -> (std::sync::Arc<ArmadaEngine>, PathBuf) {
        let dir = PathBuf::from("/var/tmp").join(format!("olo-armadad-sweep-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let run = dir.join("run");
        std::os::unix::fs::DirBuilderExt::mode(std::fs::DirBuilder::new().recursive(true), 0o700).create(&run).unwrap();
        if older {
            drop(olo_armada_core::db::Db::open(dir.join("state/armada.db")).unwrap());
        }
        let engine = ArmadaEngine::open_in(dir.join("state"), dir.join("armadad.sock"), dir.join("home"), "olo-agent-armada".into(), run).unwrap();
        (engine, dir)
    }

    /// The service's cgroup as `me` sees it, with `members` in it, `children` its own, and
    /// systemd its parent or not.
    fn in_the_services_cgroup(me: i32, members: &str, children: Vec<i32>, parent_is_systemd: bool) -> Machine {
        Machine { cgroup: Some("/system.slice/olo-armadad.service".into()), members: Some(members.into()), invocation_id: true, parent_is_systemd, me, children }
    }

    /// What `sweep` ended, and how many it counted.
    fn swept(engine: &ArmadaEngine, machine: &Machine) -> (usize, Vec<Ended>) {
        let mut ended = Vec::new();
        let n = sweep(engine, false, false, machine, &mut |e| {
            ended.push(e);
            true
        });
        (n, ended)
    }

    /// A daemon started by hand (by a shell, a test, a tool) in the service's cgroup, as
    /// everything an agent runs is, ends nothing, on a new state or an older one, even
    /// seeing every member and given `INVOCATION_ID`: systemd isn't its parent (2026-12-07:
    /// a builder's scratch daemon, for a picture, ended its whole run and the builder).
    #[test]
    fn a_daemon_started_by_hand_in_the_services_cgroup_ends_nothing() {
        for older in [false, true] {
            let (engine, dir) = daemon_on(if older { "hand-older" } else { "hand-new" }, older);
            let said = swept(&engine, &in_the_services_cgroup(40, "7\n9\n40\n", vec![41], false));
            assert_eq!(said, (0, Vec::new()), "a daemon started by hand (older state: {older}) ended processes");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// The service's own daemon on a state made a moment ago (a reset, a reinstall) ends
    /// what outlived the daemon before it in its cgroup: no state knows it, and nothing
    /// will take it up.
    #[test]
    fn the_service_on_a_new_state_ends_what_is_left_in_its_cgroup() {
        let (engine, dir) = daemon_on("service-new", false);
        assert_eq!(swept(&engine, &in_the_services_cgroup(40, "7\n9\n40\n", Vec::new(), true)), (2, vec![Ended::Process(7), Ended::Process(9)]));
        assert_eq!(engine.db.get_meta("sandbox_version").unwrap(), Some(RUNS_VERSION.to_string()), "its state wasn't marked swept");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The service's daemon on a state an older build left ends what that build started,
    /// everything in its cgroup but itself, once.
    #[test]
    fn the_service_on_an_older_state_is_swept_once() {
        let (engine, dir) = daemon_on("service-older", true);
        let machine = in_the_services_cgroup(40, "7\n9\n40\n", Vec::new(), true);
        assert_eq!(swept(&engine, &machine), (2, vec![Ended::Process(7), Ended::Process(9)]));
        assert_eq!(swept(&engine, &machine), (0, Vec::new()), "swept a second time");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A daemon started in a PID namespace of its own (a container's, an older build's
    /// sandbox), on a state of an older build's (one copied in), with `INVOCATION_ID` set by
    /// whoever started it and a first process of its own named systemd (a nested namespace
    /// makes one), is not the service: the cgroup's members it can't see read as 0. It ends
    /// none of them, nor, at a cold start, its own children.
    #[test]
    fn a_daemon_in_a_namespace_of_its_own_never_takes_the_service_for_its_own() {
        let (engine, dir) = daemon_on("namespaced", true);
        let said = swept(&engine, &in_the_services_cgroup(3, "0\n0\n0\n3\n5\n", vec![5], true));
        assert_eq!(said, (0, Vec::new()), "a daemon in a namespace of its own ended processes");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_old_keys_link_and_its_include_go_and_the_rest_stays() {
        let home = PathBuf::from("/var/tmp").join(format!("olo-armadad-keys-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::create_dir_all(home.join(".local/state/olo-armada-keys")).unwrap();
        std::fs::write(home.join(".ssh/olo-armada-keys.conf"), "Host *\n  IdentityAgent x\n").unwrap();
        std::fs::write(home.join(".ssh/config"), "Include ~/.ssh/olo-armada-keys.conf\n\nInclude ~/.ssh/olo-rex.conf\n\nHost build\n  User sam\n  include ~/.ssh/work.conf ~/.ssh/olo-armada-keys.conf\n  # not olo-armada-keys.conf\nInclude ~/.ssh/team-olo-armada-keys.conf\n").unwrap();
        std::fs::set_permissions(home.join(".ssh/config"), std::fs::Permissions::from_mode(0o644)).unwrap();
        remove_old_keys_link(&home);
        assert!(!home.join(".local/state/olo-armada-keys").exists() && !home.join(".ssh/olo-armada-keys.conf").exists());
        // (An Include naming another file as well keeps it; a comment naming it, and a file
        // whose name ends the same, stay as they were.)
        assert_eq!(
            std::fs::read_to_string(home.join(".ssh/config")).unwrap(),
            "Include ~/.ssh/olo-rex.conf\n\nHost build\n  User sam\n  Include ~/.ssh/work.conf\n  # not olo-armada-keys.conf\nInclude ~/.ssh/team-olo-armada-keys.conf\n"
        );
        assert_eq!(std::fs::metadata(home.join(".ssh/config")).unwrap().permissions().mode() & 0o777, 0o644);
        let _ = std::fs::remove_dir_all(&home);
    }
}
