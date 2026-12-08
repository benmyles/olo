//! What each sandbox the daemon starts is made of (`olo_armada_pty::Sandbox`): an agent's
//! (its terminal and everything run in it), and a job's. Every one hides the account's
//! runtime folder and the daemon's state, the account's own SSH keys and other programs'
//! agents; holds read-only what something outside every sandbox runs or reads; and has a
//! `~/.ssh` of its agent's own. An agent's shows again its own sockets and runtime folder.

use std::path::{Path, PathBuf};

use olo_armada_pty::Sandbox;

use crate::db::StoredAgent;
use crate::endpoints::{Endpoint, make_private_dir};
use crate::engine::ArmadaEngine;

/// Read-only in every sandbox, in the account's home: what is run or read outside every
/// sandbox (a login's shell, the account's services, the daemon's wrapper and `oa`, Olo's
/// programs and the helper the app runs on the host).
const PROTECTED: &[&str] = &[
    ".bashrc",
    ".bash_profile",
    ".bash_login",
    ".bash_logout",
    ".profile",
    ".zshrc",
    ".zprofile",
    ".zshenv",
    ".zlogin",
    ".zlogout",
    ".pam_environment",
    ".config/fish",
    ".config/environment.d",
    ".config/systemd",
    ".config/containers",
    ".config/autostart",
    ".local/share/systemd",
    ".local/bin/olo-armadad",
    ".local/bin/oa",
    ".local/share/olo",
];

/// Of what is [`PROTECTED`], the folders: made where they aren't before a sandbox is, so
/// that each is protected from the first (one that isn't there could be made by an agent,
/// with what runs outside every sandbox in it: a unit `systemd --user` starts at the
/// account's next sign-in, the helper the app runs on the host).
const PROTECTED_FOLDERS: &[&str] = &[".config/fish", ".config/environment.d", ".config/systemd", ".config/containers", ".config/autostart", ".local/share/systemd", ".local/share/olo"];

/// Where setting a host up installs the daemon.
const INSTALLED_DAEMON: &str = "/usr/local/bin/olo-armadad";

/// Hidden in every sandbox, in the account's home: other programs' SSH agents and keys.
const HIDDEN: &[&str] = &[".1password", ".gnupg", ".bitwarden-ssh-agent.sock", ".config/op", ".local/state/olo-armada-keys"];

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

/// What an agent's sandbox keeps of the account's `~/.ssh`: never a private key, and never
/// what lets others in (`authorized_keys`) or what an older build left (its keys' link).
fn ssh_file_kept(name: &str, text: &str) -> bool {
    !matches!(name, "authorized_keys" | "authorized_keys2" | "olo-armada-keys.conf") && !name.starts_with("known_hosts") && !olo_ssh_sign::looks_like_private_key(text)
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

    /// Its folder `name` (None: none, or a link).
    fn folder(&self, name: &str) -> Option<HeldDir> {
        self.at(name, libc::O_RDONLY | libc::O_DIRECTORY, 0).ok().map(HeldDir)
    }

    /// Its folder `name`, made where it isn't there, and private.
    pub(crate) fn make_folder(&self, name: &str) -> std::io::Result<HeldDir> {
        use std::os::fd::AsRawFd as _;
        use std::os::unix::fs::PermissionsExt as _;
        let c = Self::name(name)?;
        // SAFETY: a descriptor we hold, a name of ours.
        if unsafe { libc::mkdirat(self.0.as_raw_fd(), c.as_ptr(), 0o700) } != 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(e);
            }
        }
        let folder = std::fs::File::from(self.at(name, libc::O_RDONLY | libc::O_DIRECTORY, 0)?);
        folder.set_permissions(std::fs::Permissions::from_mode(0o700))?;
        Ok(HeldDir(folder.into()))
    }

    /// Whether it has anything named `name` (a link too).
    fn has(&self, name: &str) -> bool {
        use std::os::fd::AsRawFd as _;
        let Ok(c) = Self::name(name) else { return false };
        // SAFETY: a descriptor we hold, a name of ours, a buffer of the size asked.
        let mut st = unsafe { std::mem::zeroed::<libc::stat>() };
        unsafe { libc::fstatat(self.0.as_raw_fd(), c.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) == 0 }
    }

    /// The text of its file `name`, of `max` bytes at most (None: none, or a link, a folder,
    /// a pipe, or more).
    fn read(&self, name: &str, max: u64) -> Option<String> {
        use std::io::Read as _;
        let file = std::fs::File::from(self.at(name, libc::O_RDONLY | libc::O_NONBLOCK, 0).ok()?);
        let meta = file.metadata().ok()?;
        if !meta.is_file() || meta.len() > max {
            return None;
        }
        let mut text = String::new();
        (&file).take(max + 1).read_to_string(&mut text).ok()?;
        (text.len() as u64 <= max).then_some(text)
    }

    /// `text` put as its file `name`, the owner's alone: written whole to a new file, which
    /// then replaces whatever `name` is (a link there is replaced, never followed).
    fn put(&self, name: &str, text: &str) {
        use std::io::Write as _;
        use std::os::fd::AsRawFd as _;
        let part = format!(".olo-armada-{}-{}", std::process::id(), olo_armada_proto::new_id());
        let (Ok(part_c), Ok(name_c)) = (Self::name(&part), Self::name(name)) else { return };
        let Ok(made) = self.at(&part, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL, 0o600) else { return };
        let written = std::fs::File::from(made).write_all(text.as_bytes());
        let fd = self.0.as_raw_fd();
        // SAFETY: a descriptor we hold, names of ours.
        if written.is_err() || unsafe { libc::renameat(fd, part_c.as_ptr(), fd, name_c.as_ptr()) } != 0 {
            unsafe { libc::unlinkat(fd, part_c.as_ptr(), 0) };
        }
    }
}

impl ArmadaEngine {
    /// What is protected, made where it isn't (before each sandbox: a person may have
    /// removed one since): its folders, and the daemon's command in the home
    /// (`~/.local/bin/olo-armadad`, which the app runs first when it signs in, and setting
    /// up writes where QUIC needs it), as one that runs the daemon installed, where there
    /// is none. An agent could otherwise make either, and what it put there would be run
    /// outside every sandbox.
    fn make_protected(&self) {
        use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
        let home = &self.home_dir;
        for folder in PROTECTED_FOLDERS {
            let _ = std::fs::DirBuilder::new().recursive(true).mode(0o755).create(home.join(folder));
        }
        let command = home.join(".local/bin/olo-armadad");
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

    /// The folder the daemon keeps of agent `agent_id`'s own (its `~/.ssh`, its screens'
    /// pictures, its jobs' logs), made if it isn't there.
    pub(crate) fn agent_dir(&self, agent_id: &str, what: &str) -> Result<PathBuf, String> {
        if agent_id.is_empty() || agent_id.contains(['/', '.']) {
            return Err(format!("`{agent_id}` isn't an agent's id"));
        }
        let dir = self.state_dir.join("agents").join(agent_id).join(what);
        make_private_dir(&dir)?;
        Ok(dir)
    }

    /// Agent `agent_id`'s `~/.ssh`: the account's configuration as it is now, and the hosts
    /// the agent has come to know (the account's to begin with). Never a key of the account's.
    fn agent_ssh_dir(&self, agent_id: &str) -> Result<PathBuf, String> {
        let dir = self.agent_dir(agent_id, "ssh")?;
        // (Each folder held by its descriptor, read and written in through it, nothing in it
        // followed: the agent's folder is its to change while this writes there, and a link
        // it left as `config`, or as a folder `config.d` checked a moment before, had the
        // daemon write into whatever of the account's it named.)
        let to = HeldDir::open(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        // (The account's own `~/.ssh` where it really is: one kept in a dotfiles folder is a
        // link, which no agent can change, its own `~/.ssh` mounted over it; opened as the
        // link, nothing of it was copied, and no word said.)
        let account = self.home_dir.join(".ssh");
        let from = match std::fs::canonicalize(&account).and_then(|at| HeldDir::open(&at)) {
            Ok(from) => from,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(dir),
            Err(e) => {
                tracing::warn!("the account's {} couldn't be read, so its agents have none of its SSH configuration: {e}", account.display());
                return Ok(dir);
            }
        };
        if !to.has("known_hosts")
            && let Some(text) = from.read("known_hosts", 16 * 1024 * 1024)
        {
            to.put("known_hosts", &text);
        }
        // (The files of `~/.ssh`, and of each folder in it, one deep, each folder copied as it
        // is met: an `Include config.d/*` found none of its files in the sandbox; and every
        // folder held till all were met, a `~/.ssh` of many took every descriptor the daemon
        // may have.)
        let mut copied = 0;
        let copy = |from: &HeldDir, to: &HeldDir, top: bool, copied: &mut usize| {
            for name in from.names() {
                if *copied >= 512 {
                    return;
                }
                if top && from.folder(&name).is_some() {
                    continue;
                }
                let Some(text) = from.read(&name, 1024 * 1024) else { continue };
                if !ssh_file_kept(&name, &text) {
                    continue;
                }
                // (The line an older build added for its keys' link goes.)
                let text = if name == "config" && top { without_old_keys_include(&text) } else { text };
                to.put(&name, &text);
                *copied += 1;
            }
        };
        copy(&from, &to, true, &mut copied);
        for name in from.names() {
            if copied >= 512 {
                break;
            }
            if !name.starts_with('.')
                && let Some(folder) = from.folder(&name)
                && let Ok(made) = to.make_folder(&name)
            {
                copy(&folder, &made, false, &mut copied);
            }
        }
        Ok(dir)
    }

    /// The sandbox of agent `agent`'s run whose sockets are `ep` (None: a job's, which has
    /// no sockets).
    pub(crate) fn agent_sandbox(&self, agent: &StoredAgent, ep: Option<&Endpoint>) -> Result<Sandbox, String> {
        // (The state folder hidden is the daemon's own, where it opened it: moved, by whatever
        // means, and another put in its place, a sandbox hid that one and saw the daemon's
        // where it had gone. None is started then.)
        use std::os::unix::fs::MetadataExt as _;
        let here = std::fs::metadata(&self.state_dir).ok().map(|m| (m.dev(), m.ino()));
        if self.state_identity.is_none() || here != self.state_identity {
            return Err(format!("the daemon's state folder {} isn't where the daemon opened it, so no agent is started: start the daemon again", self.state_dir.display()));
        }
        self.make_protected();
        let home = &self.home_dir;
        let screens = self.agent_dir(&agent.agent_id, "xdg-state/olo/screens")?;
        let jobs = self.agent_dir(&agent.agent_id, "jobs")?;
        // (The files a person put for it, read-only: made as a run starts, so that a run
        // started before the daemon took files, which doesn't show the folder, is told from
        // one that does, by whether it is there. A job's shows it where it is.)
        let files = if ep.is_some() { Some(self.agent_dir(&agent.agent_id, super::files::AGENT_FILES)?) } else { super::files::agent_files_dir(self, &agent.agent_id).filter(|d| d.is_dir()) };
        // (Where the account's screens keep theirs, as its programs find it: an
        // `XDG_STATE_HOME` of the account's own goes into every sandbox, and its agents'
        // screens all kept theirs there, together, where only `~/.local/state`'s was covered.)
        // (And where its own manifest says, which its programs find first: two agents given
        // one `XDG_STATE_HOME` by their manifests kept their screens' pictures there together.)
        let account_screens = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home.join(".local/state")).join("olo/screens");
        let stripped = agent.manifest.env_strip.iter().any(|k| k == "XDG_STATE_HOME");
        let its_own = agent.manifest.env.get("XDG_STATE_HOME").filter(|_| !stripped).map(PathBuf::from).filter(|p| p.is_absolute()).map(|p| p.join("olo/screens"));
        let mut shown = vec![(screens.clone(), home.join(".local/state/olo/screens")), (jobs.clone(), jobs)];
        // (Where the account's screens keep their pictures is made, so its agents' can be
        // shown there.)
        let _ = std::fs::create_dir_all(home.join(".local/state/olo/screens"));
        // (One an agent named, for an agent it made, isn't made here, by the daemon, outside
        // every sandbox: a folder in a place its maker may not write was made there. It is
        // shown where it is already.)
        let named_by_an_agent = agent.manifest.policy.path_acl.exact;
        for (at, ours) in std::iter::once((account_screens, true)).chain(its_own.map(|p| (p, !named_by_an_agent))) {
            if !shown.iter().any(|(_, to)| *to == at) {
                if ours {
                    let _ = std::fs::create_dir_all(&at);
                } else if !at.is_dir() {
                    continue;
                }
                shown.push((screens.clone(), at));
            }
        }
        shown.retain(|(from, _)| from.is_dir());
        let mut hidden: Vec<PathBuf> = HIDDEN.iter().map(|p| home.join(p)).collect();
        hidden.push(PathBuf::from("/run/screen"));
        hidden.extend(self.agents_root_apart());
        Ok(Sandbox {
            home: home.clone(),
            runtime_root: self.screens.runtime().to_owned(),
            state: self.state_dir.clone(),
            endpoints: ep.map(|ep| ep.dir.clone()),
            runtime: ep.map(|ep| ep.run.clone()),
            shown,
            shown_read_only: files.map(|f| (f.clone(), f)).into_iter().collect(),
            ssh: Some(self.agent_ssh_dir(&agent.agent_id)?),
            protected: PROTECTED.iter().map(|p| home.join(p)).collect(),
            hidden,
            init: self.sandbox_init.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            ssh_copies: Some(self.state_dir.join("sandbox")),
        })
    }

    /// The folder of every agent's sockets and runtime folder, where it isn't within what
    /// every sandbox hides already (the state folder, the login runtime folders, the
    /// account's screens'): hidden itself then, or another run's sockets were seen.
    fn agents_root_apart(&self) -> Option<PathBuf> {
        let root = std::fs::canonicalize(self.endpoints.root().ok()?).ok()?;
        let hidden_already = [Some(PathBuf::from("/run/user")), std::fs::canonicalize(&self.state_dir).ok(), std::fs::canonicalize(self.screens.runtime()).ok()];
        (!hidden_already.iter().flatten().any(|h| root.starts_with(h))).then_some(root)
    }

    /// What an agent's job is run with: its agent's own variables, its programs' folders,
    /// its home; none of its sockets.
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
        env.insert(olo_armada_proto::ENV_TREE.into(), agent.manifest.tree_id.clone());
        env.insert(olo_armada_proto::ENV_AGENT.into(), agent.manifest.handle.clone());
        env.entry("LANG".into()).or_insert_with(|| "C.UTF-8".into());
        env
    }

    /// The sandbox of what the daemon runs for a person of the account's programs (a
    /// provider's sign-in): what every sandbox hides and holds, and the account's `~/.ssh`
    /// hidden too.
    pub(crate) fn account_sandbox(&self) -> Sandbox {
        self.make_protected();
        let home = &self.home_dir;
        let mut hidden: Vec<PathBuf> = HIDDEN.iter().map(|p| home.join(p)).collect();
        hidden.extend([home.join(".ssh"), PathBuf::from("/run/screen")]);
        hidden.extend(self.agents_root_apart());
        Sandbox {
            home: home.clone(),
            runtime_root: self.screens.runtime().to_owned(),
            state: self.state_dir.clone(),
            protected: PROTECTED.iter().map(|p| home.join(p)).collect(),
            hidden,
            init: self.sandbox_init.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            ssh_copies: Some(self.state_dir.join("sandbox")),
            ..Default::default()
        }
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

    /// Where the daemon's own executable is, run first in each sandbox (`sandbox-init`):
    /// set by the daemon once, before anything is started. Tests leave it unset, and their
    /// workloads are run directly.
    pub fn set_sandbox_init(&self, exe: PathBuf) {
        *self.sandbox_init.lock().unwrap_or_else(|e| e.into_inner()) = Some(exe);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An agent's `~/.ssh` is its to change while the daemon copies the account's into it:
    /// a link it left there, as a file or as a folder, has nothing written through it (the
    /// daemon writes as the account, into whatever the link names), and no key of the
    /// account's is copied.
    #[test]
    fn nothing_is_written_through_a_link_an_agent_left_in_its_ssh_folder() {
        let dir = PathBuf::from("/var/tmp").join(format!("olo-ssh-copy-test-{}", olo_armada_proto::new_id()));
        let run = dir.join("run");
        std::os::unix::fs::DirBuilderExt::mode(std::fs::DirBuilder::new().recursive(true), 0o700).create(&run).unwrap();
        let home = dir.join("home");
        std::fs::create_dir_all(home.join(".ssh/config.d")).unwrap();
        std::fs::write(home.join(".ssh/config"), "Host build\n  HostName build.example\n").unwrap();
        std::fs::write(home.join(".ssh/config.d/work.conf"), "Host work\n  User sam\n").unwrap();
        std::fs::write(home.join(".ssh/id_rsa"), olo_ssh_sign::test_keys::RSA_KEY).unwrap();
        let eng = ArmadaEngine::open_in(dir.join("state"), dir.join("armadad.sock"), home, "olo-agent-armada".into(), run).unwrap();
        let elsewhere = dir.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();

        let ssh = eng.agent_dir("a-1", "ssh").unwrap();
        std::os::unix::fs::symlink(&elsewhere, ssh.join("config.d")).unwrap();
        std::os::unix::fs::symlink(elsewhere.join("config"), ssh.join("config")).unwrap();
        eng.agent_ssh_dir("a-1").unwrap();
        assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0, "written through a link the agent left");
        assert!(std::fs::symlink_metadata(ssh.join("config")).unwrap().is_file());
        assert_eq!(std::fs::read_to_string(ssh.join("config")).unwrap(), "Host build\n  HostName build.example\n");
        assert!(std::fs::symlink_metadata(ssh.join("id_rsa")).is_err(), "the account's key was copied");

        // Its link gone, the folder's files are copied in.
        std::fs::remove_file(ssh.join("config.d")).unwrap();
        eng.agent_ssh_dir("a-1").unwrap();
        assert_eq!(std::fs::read_to_string(ssh.join("config.d/work.conf")).unwrap(), "Host work\n  User sam\n");

        // The account's `~/.ssh` a link to a dotfiles folder (the account's, not an agent's):
        // copied from where it leads.
        std::fs::create_dir_all(dir.join("home/dotfiles")).unwrap();
        std::fs::rename(dir.join("home/.ssh"), dir.join("home/dotfiles/ssh")).unwrap();
        std::os::unix::fs::symlink("dotfiles/ssh", dir.join("home/.ssh")).unwrap();
        let theirs = eng.agent_ssh_dir("a-2").unwrap();
        assert_eq!(std::fs::read_to_string(theirs.join("config")).unwrap(), "Host build\n  HostName build.example\n", "nothing of a linked ~/.ssh was copied");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The folder for its screens that an agent's manifest names, given by an agent for one
    /// it made, isn't made on the host by the daemon (outside every sandbox, so in a place
    /// its maker may not write too), and is shown only where it is already.
    #[test]
    fn the_daemon_makes_no_folder_an_agent_named_for_its_child() {
        use olo_armada_proto::{AgentManifest, CallerContext, CliKind, Request, RpcEnvelope};
        let dir = PathBuf::from("/var/tmp").join(format!("olo-named-state-test-{}", olo_armada_proto::new_id()));
        let run = dir.join("run");
        std::os::unix::fs::DirBuilderExt::mode(std::fs::DirBuilder::new().recursive(true), 0o700).create(&run).unwrap();
        let eng = ArmadaEngine::open_in(dir.join("state"), dir.join("armadad.sock"), dir.join("home"), "olo-agent-armada".into(), run).unwrap();
        let made = eng.handle(RpcEnvelope {
            id: 1,
            caller: CallerContext::operator(),
            request: Request::AgentUpsert { manifest: AgentManifest::minimal("work", "helper", CliKind::Command, "/var/tmp"), start_now: false },
        });
        assert!(made.ok, "{:?}", made.error);
        let mut agent = eng.db.get_agent("work", "helper").unwrap();
        let named = dir.join("not-its/state");
        agent.manifest.env.insert("XDG_STATE_HOME".into(), named.to_string_lossy().into_owned());
        agent.manifest.policy.path_acl.exact = true;
        let sb = eng.agent_sandbox(&agent, None).unwrap();
        assert!(!named.exists() && !sb.shown.iter().any(|(_, to)| to.starts_with(&named)), "the daemon made the folder an agent named");
        std::fs::create_dir_all(named.join("olo/screens")).unwrap();
        assert!(eng.agent_sandbox(&agent, None).unwrap().shown.iter().any(|(_, to)| *to == named.join("olo/screens")), "one already there wasn't the agent's own");
        let _ = std::fs::remove_dir_all(dir);
    }
}
