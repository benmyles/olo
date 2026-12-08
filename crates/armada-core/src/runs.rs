//! What each run the daemon starts is given, and the folders it keeps for each agent. There
//! is no sandbox: an agent can do whatever the host account can. Each run is started under
//! the daemon's own program as its init ([`olo_armada_pty::init`]), which keeps every
//! process of the run below it and ends them with it, and is given its own sockets
//! ([`crate::endpoints`]), runtime folder and state folder.

use std::path::{Path, PathBuf};

use crate::db::StoredAgent;
use crate::endpoints::{Endpoint, Whose, make_private_dir};
use crate::engine::ArmadaEngine;

/// Where setting a host up installs the daemon.
const INSTALLED_DAEMON: &str = "/usr/local/bin/olo-armadad";

/// `config` (an `~/.ssh/config`'s text) without what an older build added to it for its keys'
/// link: its `Include` of `olo-armada-keys.conf`, that file alone. Another file the line names
/// stays, as does any other line (one that only mentions the name, a comment) and a file whose
/// name merely ends the same (`team-olo-armada-keys.conf`): each was taken with it.
pub fn without_old_keys_include(config: &str) -> String {
    const OURS: &str = "olo-armada-keys.conf";
    let ours = |word: &str| {
        let path = word.trim_matches('"');
        path == OURS || path.rsplit_once('/').is_some_and(|(_, file)| file == OURS)
    };
    let mut kept = String::with_capacity(config.len());
    for line in config.lines() {
        let mut words = line.split_whitespace();
        if words.next().is_some_and(|w| w.eq_ignore_ascii_case("Include")) {
            let named: Vec<&str> = words.collect();
            if named.iter().any(|w| ours(w)) {
                let others: Vec<&str> = named.into_iter().filter(|w| !ours(w)).collect();
                if !others.is_empty() {
                    let indent = &line[..line.len() - line.trim_start().len()];
                    kept.push_str(&format!("{indent}Include {}\n", others.join(" ")));
                }
                continue;
            }
        }
        kept.push_str(line);
        kept.push('\n');
    }
    kept
}

/// A folder held by its descriptor: what is read, made or put in it is in it, whatever is
/// done meanwhile to the path it was opened by, and nothing in it is followed through a link.
pub(crate) struct HeldDir(pub(crate) std::os::fd::OwnedFd);

impl HeldDir {
    pub(crate) fn open(path: &Path) -> std::io::Result<HeldDir> {
        use std::os::unix::fs::OpenOptionsExt as _;
        let dir = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC).open(path)?;
        Ok(HeldDir(dir.into()))
    }

    /// `name` as the kernel takes it: one name in this folder, never a path.
    pub(crate) fn name(name: &str) -> std::io::Result<std::ffi::CString> {
        if name.is_empty() || name == "." || name == ".." || name.contains('/') {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        std::ffi::CString::new(name).map_err(|_| std::io::ErrorKind::InvalidInput.into())
    }

    pub(crate) fn at(&self, name: &str, flags: libc::c_int, mode: libc::mode_t) -> std::io::Result<std::os::fd::OwnedFd> {
        use std::os::fd::{AsRawFd as _, FromRawFd as _};
        let c = Self::name(name)?;
        // SAFETY: a descriptor we hold, a name of ours; the descriptor returned is ours alone.
        let fd = unsafe { libc::openat(self.0.as_raw_fd(), c.as_ptr(), flags | libc::O_NOFOLLOW | libc::O_CLOEXEC, libc::c_uint::from(mode)) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: just opened, and owned by nothing else.
        Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) })
    }

    /// The names in it.
    pub(crate) fn names(&self) -> Vec<String> {
        use std::os::fd::AsRawFd as _;
        // (Listed through its descriptor.)
        std::fs::read_dir(format!("/proc/self/fd/{}", self.0.as_raw_fd())).map(|entries| entries.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default()
    }
}

impl ArmadaEngine {
    /// The daemon's command in the home (`~/.local/bin/olo-armadad`, which the app runs
    /// first when it signs in, and setting up writes where QUIC needs it), made as one that
    /// runs the daemon installed, where there is none (a person may have removed it).
    pub(crate) fn make_home_command(&self) {
        use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
        let command = self.home_dir.join(".local/bin/olo-armadad");
        let ours = std::env::current_exe().ok().and_then(|p| p.canonicalize().ok());
        if std::fs::symlink_metadata(&command).is_ok() || ours.is_none() || ours != Path::new(INSTALLED_DAEMON).canonicalize().ok() {
            return;
        }
        let Some(dir) = command.parent() else { return };
        let _ = std::fs::DirBuilder::new().recursive(true).mode(0o755).create(dir);
        let part = dir.join(format!(".olo-armadad.{}", std::process::id()));
        let _ = std::fs::remove_file(&part);
        let written = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o755)
            .open(&part)
            .and_then(|mut f| std::io::Write::write_all(&mut f, format!("#!/bin/sh\nexec {INSTALLED_DAEMON} \"$@\"\n").as_bytes()));
        if written.is_err() || std::fs::rename(&part, &command).is_err() {
            let _ = std::fs::remove_file(&part);
        }
    }

    /// The folder the daemon keeps of agent `agent_id`'s own (its state folder, where its
    /// screens keep theirs; its jobs' logs), made if it isn't there. (And an `ssh` folder an
    /// older build gave it as its `~/.ssh`, left where it is: [`Self::own_ssh_folders`].)
    pub(crate) fn agent_dir(&self, agent_id: &str, what: &str) -> Result<PathBuf, String> {
        if agent_id.is_empty() || agent_id.contains(['/', '.']) {
            return Err(format!("`{agent_id}` isn't an agent's id"));
        }
        let dir = self.state_dir.join("agents").join(agent_id).join(what);
        make_private_dir(&dir)?;
        Ok(dir)
    }

    /// Agent `agent`'s state folder (`XDG_STATE_HOME`): one of its own, where its screens
    /// keep theirs (a browser's profile, a screen's title: `olo/screens/NAME`), as they were
    /// in its sandbox, which bound this folder's at the account's. Two agents' screens of one
    /// name are two screens. One its manifest names, or takes out, is its own choice: None.
    pub(crate) fn agent_state_home(&self, agent: &StoredAgent) -> Option<PathBuf> {
        let named = agent.manifest.env.contains_key("XDG_STATE_HOME") || agent.manifest.env_strip.iter().any(|k| k == "XDG_STATE_HOME");
        if named {
            return None;
        }
        self.agent_dir(&agent.agent_id, "xdg-state").ok()
    }

    /// Whose process `pid` is ([`Whose`]): the run or the agent's job it is below, known by
    /// the process the daemon started for it (a run's init, a job's), which is the daemon's
    /// child. (After the daemon has handed itself to its next build too: that build is this
    /// process, and is given each run's terminal with its init's pid.)
    pub fn whose(&self, pid: i32) -> Whose {
        let top = match olo_armada_pty::tree::below(pid, std::process::id() as i32) {
            olo_armada_pty::tree::Below::At(top) => top,
            olo_armada_pty::tree::Below::Outside => return Whose::Other,
            olo_armada_pty::tree::Below::Gone => return Whose::Gone,
        };
        // (A run or a job is known once its start has returned, a moment after its init
        // runs: a process of one that asks at once is answered that moment later.)
        let by = std::time::Instant::now() + std::time::Duration::from_millis(500);
        loop {
            if let Some(run) = self.ptys.all().into_iter().find(|run| run.pid as i32 == top) {
                return Whose::Run { tree_id: run.tree_id.clone(), handle: run.handle.clone(), run: run.run, personal: run.personal };
            }
            if let Some((tree_id, handle)) = self.jobs.agents_job(top) {
                return Whose::Job { tree_id, handle };
            }
            // (Not an init: a person's (their job, a sign-in). An init the daemon doesn't
            // know, past that moment: a run or job it has let go of, whose processes are
            // nobody's, never a person's.)
            if !olo_armada_pty::tree::is_agent_init(top) {
                return Whose::Other;
            }
            if std::time::Instant::now() >= by {
                return Whose::Gone;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// The state folder the run whose sockets are `ep` keeps its screens' in, as it was
    /// started with it: its agent's own ([`Self::agent_state_home`]), the one its manifest
    /// names, or, for a person's terminal, the account's.
    pub(crate) fn run_state_home(&self, ep: &Endpoint) -> PathBuf {
        let account = || std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| self.home_dir.join(".local/state"));
        if self.ptys.get(&ep.tree_id, &ep.handle).is_some_and(|run| olo_armada_pty::pty::same_run(run.run, ep.spawn) && run.personal) {
            return account();
        }
        let Ok(agent) = self.db.get_agent_by_id(&ep.agent_id) else { return account() };
        if let Some(own) = self.agent_state_home(&agent) {
            return own;
        }
        let stripped = agent.manifest.env_strip.iter().any(|k| k == "XDG_STATE_HOME");
        agent.manifest.env.get("XDG_STATE_HOME").filter(|_| !stripped).map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(account)
    }

    /// What an agent's job is run with: its agent's own variables, its programs' folders,
    /// its home and state folder; none of its sockets.
    pub(crate) fn job_env(&self, agent: &StoredAgent) -> std::collections::BTreeMap<String, String> {
        let mut env = agent.manifest.env.clone();
        for k in &agent.manifest.env_strip {
            env.remove(k);
        }
        env.entry("PATH".into()).or_insert_with(|| {
            let mut dirs: Vec<String> = crate::agy_auth::account_bin_dirs(&self.home_dir).iter().map(|d| d.to_string_lossy().into_owned()).collect();
            dirs.push(std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".into()));
            dirs.join(":")
        });
        env.insert("HOME".into(), self.home_dir.to_string_lossy().into_owned());
        if let Some(state) = self.agent_state_home(agent) {
            env.insert("XDG_STATE_HOME".into(), state.to_string_lossy().into_owned());
        }
        env.insert(olo_armada_proto::ENV_TREE.into(), agent.manifest.tree_id.clone());
        env.insert(olo_armada_proto::ENV_AGENT.into(), agent.manifest.handle.clone());
        env.entry("LANG".into()).or_insert_with(|| "C.UTF-8".into());
        env
    }

    /// Screens given to agents by a build from before (which ran outside their sandboxes):
    /// nobody's now. (The sweep that ends that build's processes has ended them.)
    pub fn forget_legacy_screens(&self) {
        for mut screen in self.db.list_screens().unwrap_or_default() {
            if screen.assigned_agent.take().is_some() {
                let _ = self.db.upsert_screen(&screen);
            }
        }
    }

    /// Where the daemon's own executable is, run first in each run as its init
    /// (`agent-init`): set by the daemon once, before anything is started. Tests leave it
    /// unset, and their workloads are run directly.
    pub fn set_agent_init(&self, exe: PathBuf) {
        *self.agent_init.lock().unwrap_or_else(|e| e.into_inner()) = Some(exe);
    }
}
