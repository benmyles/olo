//! Work on It: a branch and a worktree of your copy of Olo, and your
//! coding agent started there with what you wrote, in Terminal, Rex or
//! Armada.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

use olo_rex_client::{control::ControlClient, error::RexError, model::ClientIdentity, transport::discover_or_start_local_socket};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::github;

/// The agents that take what they are asked as their one argument: the
/// program, and what it is called.
const AGENTS: [(&str, &str); 3] = [("claude", "Claude Code"), ("codex", "Codex"), ("pi", "pi")];

#[derive(Clone, Debug, PartialEq)]
pub struct Agent {
    pub name: &'static str,
    /// Its program's name, which Armada knows it by.
    pub bin: &'static str,
    pub program: PathBuf,
}

/// An agent started here: kept, so its work is found again.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Work {
    pub title: String,
    pub branch: String,
    pub folder: PathBuf,
    pub place: Place,
    /// The agent's program ([`Agent::bin`]).
    pub bin: String,
    /// Seconds since 1970.
    pub started: i64,
    /// Its session in Rex.
    #[serde(default)]
    pub session: Option<String>,
    /// Its agent ran when last looked at.
    #[serde(skip)]
    pub running: bool,
}

/// Whether the agent of each of `works` runs now; None where its folder
/// is gone. (Reads /proc: for a worker.)
pub fn look(works: &[Work]) -> Vec<(PathBuf, Option<bool>)> {
    let running = processes(works);
    works.iter().enumerate().map(|(i, w)| (w.folder.clone(), w.folder.is_dir().then(|| running.iter().any(|(of, _)| *of == i)))).collect()
}

/// The agents that run in the folders of `works`: which work's, and the
/// process's folder in /proc.
fn processes(works: &[Work]) -> Vec<(usize, PathBuf)> {
    let mut found = Vec::new();
    let pids = std::fs::read_dir("/proc").into_iter().flatten().flatten().filter(|e| e.file_name().to_string_lossy().bytes().all(|b| b.is_ascii_digit()));
    for pid in pids.map(|e| e.path()) {
        let Ok(cwd) = std::fs::read_link(pid.join("cwd")) else { continue };
        let Some(i) = works.iter().position(|w| cwd.starts_with(&w.folder)) else { continue };
        // (Its name, or the script's an interpreter was given.)
        let line = std::fs::read(pid.join("cmdline")).unwrap_or_default();
        let named = line.split(|b| *b == 0).take(2).any(|a| Path::new(&*String::from_utf8_lossy(a)).file_name().is_some_and(|n| n == works[i].bin.as_str()));
        if named {
            found.push((i, pid));
        }
    }
    found
}

/// Where an agent's process is on screen.
#[derive(Debug, PartialEq)]
enum Spot {
    /// A tab of Terminal's, by its shell.
    Tab(u64),
    /// A pane of Rex's, by its block.
    Pane(String),
}

/// The spot a process was started in, as Terminal and Rex tell it in its
/// environment. Each passes on what it was started with itself, so the
/// other's variables may be there too: the name the nearest terminal
/// gives itself decides.
fn spot(environ: &[u8]) -> Option<Spot> {
    let var = |name: &str| environ.split(|b| *b == 0).find_map(|v| v.strip_prefix(name.as_bytes())?.strip_prefix(b"=")).map(|v| String::from_utf8_lossy(v).into_owned()).filter(|v| !v.is_empty());
    match var("TERM_PROGRAM")?.as_str() {
        "Olo-Terminal" => u64::from_str_radix(&var("OLO_SHELL_ID")?, 16).ok().map(Spot::Tab),
        "rex" => var("REX_BLOCK").map(Spot::Pane),
        _ => None,
    }
}

/// Back to an agent: the very tab or pane it runs in, also where you
/// started it there yourself, or, where it has ended, started
/// again in its folder to go on with its last conversation.
pub fn resume(work: &Work) -> Result<Work, String> {
    let running = look(std::slice::from_ref(work))[0].1.ok_or_else(|| olo_kit::tr!("{} is gone.", work.folder.display()))?;
    let mut work = Work { running: true, ..work.clone() };
    match (work.place, running) {
        // (Its window has Start for an agent that has stopped.)
        (Place::Armada, _) => show_in_armada(&work)?,
        (place, true) => {
            let spot = processes(std::slice::from_ref(&work)).into_iter().find_map(|(_, pid)| spot(&std::fs::read(pid.join("environ")).ok()?));
            match (spot, place) {
                (Some(Spot::Tab(shell)), _) => show("olo-terminal", &["--show-shell", &shell.to_string()]),
                (Some(Spot::Pane(block)), _) => match session_of(&block)? {
                    Some(session) => show("olo-rex", &["--focus-block", "local", &session, &block]),
                    None => show_session(work.session.as_deref()),
                },
                (None, Place::Rex) => show_session(work.session.as_deref()),
                // (In a terminal that isn't Olo's: its folder, at least.)
                (None, _) => show("olo-terminal", &["--tab", "-w", &work.folder.to_string_lossy()]),
            }
        }
        (place, false) => {
            let agent = agents().into_iter().find(|a| a.bin == work.bin).ok_or_else(|| olo_kit::tr!("{} isn’t installed.", work.bin))?;
            let args: &[&str] = if agent.bin == "codex" { &["resume", "--last"] } else { &["--continue"] };
            if place == Place::Rex {
                work.session = in_rex(&agent, &work.folder, &work.branch, args)?;
            } else {
                in_terminal(&agent, &work.folder, args)?;
            }
        }
    }
    Ok(work)
}

/// The agents installed here.
pub fn agents() -> Vec<Agent> {
    // (An app started from Deskbar may not have the shell's own PATH.)
    let local = std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/bin"));
    AGENTS
        .iter()
        .filter_map(|(bin, name)| {
            let program = olo_xdg::find_program(bin).or_else(|| local.as_ref().map(|d| d.join(bin)).filter(|p| p.is_file()))?;
            Some(Agent { name, bin, program })
        })
        .collect()
}

/// `owner/name` of a remote on GitHub.
fn on_github(url: &str) -> Option<&str> {
    let rest = ["git@github.com:", "ssh://git@github.com/", "https://github.com/"].iter().find_map(|p| url.strip_prefix(p))?;
    Some(rest.trim_end_matches('/').trim_end_matches(".git"))
}

/// The remote of `repo` that is Olo's own repository.
fn upstream(repo: &git2::Repository) -> Option<String> {
    let names = repo.remotes().ok()?;
    names.iter().flatten().find(|n| repo.find_remote(n).is_ok_and(|r| r.url().and_then(on_github).is_some_and(|g| g.eq_ignore_ascii_case(&github::repo())))).map(str::to_owned)
}

/// The main folder of the copy of Olo `dir` is in, if it is in one.
pub fn copy_of_olo(dir: &Path) -> Option<PathBuf> {
    let repo = git2::Repository::discover(dir).ok()?;
    upstream(&repo)?;
    let common = repo.commondir().canonicalize().ok()?;
    if common.file_name().is_some_and(|n| n == ".git") { common.parent().map(Path::to_path_buf) } else { None }
}

/// Your copy of Olo: the one this program was built in, else one in a
/// usual place.
pub fn find() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf));
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let usual = ["olo", "src/olo", "code/olo", "projects/olo", "dev/olo", "git/olo"].iter().filter_map(|p| Some(home.as_ref()?.join(p)));
    exe.into_iter().chain(usual).filter(|d| d.is_dir()).find_map(|d| copy_of_olo(&d))
}

/// Where Terminal makes worktrees (Preferences ▸ Terminal), so its
/// repository menu lists this one with the rest.
pub fn worktrees() -> PathBuf {
    let set = olo_kit_base::settings::current().map_or_else(|| "~/worktrees".to_owned(), |s| s.terminal.worktrees);
    match set.strip_prefix('~') {
        Some(rest) => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(rest.trim_start_matches('/')),
        None => PathBuf::from(set),
    }
}

/// A branch's name from a title: its first words, 40 letters at most.
pub fn branch_name(title: &str) -> String {
    let mut out = String::new();
    for word in title.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()) {
        if !out.is_empty() && out.len() + 1 + word.len() > 40 {
            break;
        }
        if !out.is_empty() {
            out.push('-');
        }
        out.extend(word.chars().take(40).map(|c| c.to_ascii_lowercase()));
    }
    if out.is_empty() { "contribution".into() } else { out }
}

/// Makes a worktree of `main` in `under`, on a new branch `name` from
/// Olo's `main` as last fetched. Never takes over a branch or a folder
/// that is there already.
pub fn make(main: &Path, under: &Path, name: &str) -> Result<PathBuf, String> {
    let said = |e: git2::Error| e.message().to_owned();
    let name = name.trim();
    if name.contains('/') || name.starts_with(['.', '-']) || !git2::Branch::name_is_valid(name).unwrap_or(false) {
        return Err(olo_kit::tr!("“{}” can’t be a branch’s name. Use letters, digits and dashes.", name));
    }
    let repo = git2::Repository::open(main).map_err(said)?;
    if repo.find_branch(name, git2::BranchType::Local).is_ok() {
        return Err(olo_kit::tr!("There is a branch called {} already. Choose another name.", name));
    }
    let folder = under.join(main.file_name().unwrap_or("olo".as_ref()));
    let path = folder.join(name);
    if path.exists() {
        return Err(olo_kit::tr!("{} is there already. Choose another name.", path.display()));
    }
    std::fs::create_dir_all(&folder).map_err(|e| olo_kit::tr!("Can’t make {}: {}", folder.display(), e))?;
    let start =
        upstream(&repo).and_then(|r| repo.find_reference(&format!("refs/remotes/{r}/main")).ok()).map_or_else(|| repo.head().and_then(|h| h.peel_to_commit()), |r| r.peel_to_commit()).map_err(said)?;
    let branch = repo.branch(name, &start, false).map_err(said)?;
    let made = {
        let mut options = git2::WorktreeAddOptions::new();
        options.reference(Some(branch.get()));
        repo.worktree(name, &path, Some(&options)).map(drop)
    };
    if let Err(e) = made {
        unmake(main, &path, name);
        return Err(said(e));
    }
    Ok(path)
}

/// Takes away what [`make`] made a moment ago, before any agent has
/// worked in it.
fn unmake(main: &Path, path: &Path, name: &str) {
    let _ = std::fs::remove_dir_all(path);
    let Ok(repo) = git2::Repository::open(main) else { return };
    if let Ok(w) = repo.find_worktree(name) {
        let _ = w.prune(None);
    }
    if let Ok(mut branch) = repo.find_branch(name, git2::BranchType::Local) {
        let _ = branch.delete();
    }
}

/// What the agent is told: the report, how work is done here, and that
/// nothing leaves this computer until the person says so.
pub fn brief(report: &str) -> String {
    let repo = github::repo();
    format!(
        "Work on this change to Olo, for a pull request to {repo}. You are in a new worktree, on a branch of its own.

# The report

{report}

# How to work

1. Run `git fetch`, then move this branch onto the newest `main` of {repo}.
2. Read CLAUDE.md and the parts of docs/HACKING.md that apply. I am an outside contributor, so skip what is only for the Armada lead and its agents.
3. For a fault, find its cause and reproduce it before you change anything. For something new, look at what Olo has already, then tell me your plan and wait for my answer.
4. Make the smallest change that does it, with a test that would catch the fault. Run the checks CLAUDE.md asks for on the packages you changed. Use test sessions, never my desktop.
5. When it is ready, show me what changed, the test results, and pictures of anything visible. Tell me what you could not check.

Commit on this branch if you need to. Do not push, comment, or open an issue or a pull request until I say yes. When I do, help me fork {repo} if I have no fork, push the branch there, and show me the pull request's title and text before you open it.
"
    )
}

/// Where the agent runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Place {
    #[default]
    Terminal,
    Rex,
    Armada,
}

impl Place {
    pub const ALL: [Place; 3] = [Place::Terminal, Place::Rex, Place::Armada];

    pub fn name(self) -> &'static str {
        match self {
            Place::Terminal => "Terminal",
            Place::Rex => "Rex",
            Place::Armada => "Armada",
        }
    }

    /// Why nothing can be started here now, if it can't. (Asks the disk
    /// and a socket: for a worker.)
    pub fn missing(self) -> Option<String> {
        let gone = |program: &str| olo_xdg::find_program(program).is_none();
        let why = match self {
            Place::Terminal if gone("olo-terminal") => "Olo’s Terminal isn’t installed.",
            Place::Rex if gone("rex") => "Rex isn’t installed on this computer.",
            Place::Rex if gone("olo-rex") => "Olo Rex Client isn’t installed.",
            Place::Armada if gone("olo-armadad") || gone("olo-armada") => "Olo Agent Armada isn’t installed.",
            Place::Armada if std::os::unix::net::UnixStream::connect(armada_socket()).is_err() => "Armada isn’t running on this computer. Set up this computer as a host in Olo Agent Armada first.",
            _ => return None,
        };
        Some(olo_kit::words::tr(why).into())
    }
}

/// Makes the worktree `name` of `main` in `under` and starts `agent` in
/// it. Where no agent starts, the worktree goes again, so the same name
/// can be tried once more.
pub fn begin(place: Place, agent: &Agent, main: &Path, under: &Path, name: &str, title: &str, brief: &str) -> Result<Work, String> {
    if let Some(why) = place.missing() {
        return Err(why);
    }
    let folder = make(main, under, name)?;
    let started = match place {
        Place::Terminal => in_terminal(agent, &folder, &[brief]).map(|()| None),
        Place::Rex => in_rex(agent, &folder, name, &[brief]),
        Place::Armada => in_armada(agent, main, &folder, name, brief).map(|()| None),
    };
    let session = started.inspect_err(|_| unmake(main, &folder, name))?;
    Ok(Work { title: title.into(), branch: name.into(), folder, place, bin: agent.bin.into(), started: chrono::Utc::now().timestamp(), session, running: true })
}

/// What runs an agent in a terminal: this program, asked to
/// ([`in_a_shell`]).
fn runner() -> OsString {
    olo_xdg::find_program("olo-contribute").unwrap_or_else(|| "olo-contribute".into()).into()
}

/// The option for it.
pub const RUN: &str = "--run-agent";

/// `olo-contribute --run-agent PROGRAM ARGS…`: runs the agent as a shell
/// runs a program, then puts the person's own shell in its place, so the
/// folder stays at hand (`claude -c` goes on with a halted conversation)
/// and Terminal asks before it closes a tab an agent runs in. Not a shell
/// script: bash ends with a program that Ctrl+C ended. Returns only with
/// an error.
pub fn in_a_shell(args: &[OsString]) -> std::io::Error {
    use std::os::unix::process::CommandExt as _;
    let Some((program, args)) = args.split_first() else { return std::io::Error::other("no program to run") };
    // SAFETY: plain calls on this process and its terminal; in the child
    // only ones allowed between fork and exec.
    unsafe {
        // (Giving the terminal away, and taking it back, stops a process
        // in the background otherwise.)
        libc::signal(libc::SIGTTOU, libc::SIG_IGN);
        let mut command = std::process::Command::new(program);
        command.args(args).process_group(0).pre_exec(|| {
            libc::tcsetpgrp(0, libc::getpid());
            libc::signal(libc::SIGTTOU, libc::SIG_DFL);
            Ok(())
        });
        match command.spawn() {
            Ok(agent) => {
                let agent = agent.id() as libc::pid_t;
                let mut status = 0;
                loop {
                    let ended = libc::waitpid(agent, &mut status, libc::WUNTRACED);
                    if ended == agent && libc::WIFSTOPPED(status) {
                        // Ctrl+Z: there is no shell here yet to bring it back.
                        libc::kill(-agent, libc::SIGCONT);
                    } else if ended == agent || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                        break;
                    }
                }
            }
            Err(e) => eprintln!("{}: {e}", program.to_string_lossy()),
        }
        libc::tcsetpgrp(0, libc::getpgrp());
        libc::signal(libc::SIGTTOU, libc::SIG_DFL);
    }
    let shell = std::env::var_os("SHELL").filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/sh".into());
    std::process::Command::new(shell).exec()
}

fn in_terminal(agent: &Agent, folder: &Path, args: &[&str]) -> Result<(), String> {
    let terminal = olo_xdg::find_program("olo-terminal").unwrap_or_else(|| "olo-terminal".into());
    let mut argv: Vec<OsString> = vec![terminal.into(), "--tab".into(), "-w".into(), folder.into(), "-e".into()];
    argv.extend([runner(), RUN.into(), agent.program.clone().into()]);
    argv.extend(args.iter().map(Into::into));
    olo_xdg::open::spawn(&argv).map_err(|e| olo_kit::tr!("Terminal didn’t start: {}", e))
}

/// Shows what was started in `program`. The agent runs by now, so a
/// window that doesn't open is only logged.
fn show(program: &str, args: &[&str]) {
    let path = olo_xdg::find_program(program).unwrap_or_else(|| program.into());
    let argv: Vec<OsString> = std::iter::once(path.into()).chain(args.iter().map(Into::into)).collect();
    if let Err(e) = olo_xdg::open::spawn(&argv) {
        eprintln!("olo-contribute: open {program}: {e}");
    }
}

/// A session of its own on this computer's Rex server, which keeps the
/// agent running with every window closed. Its id, once it is shown.
fn in_rex(agent: &Agent, folder: &Path, name: &str, args: &[&str]) -> Result<Option<String>, String> {
    let said = |e: &dyn std::fmt::Display| olo_kit::tr!("Rex didn’t start the agent: {}", e);
    let program = agent.program.to_string_lossy();
    let runner = runner().to_string_lossy().into_owned();
    let command: Vec<&str> = [runner.as_str(), RUN, &*program].into_iter().chain(args.iter().copied()).collect();
    // (Through the person's login shell. Not its interactive set-up:
    // Rex's way of reading that ends at once in brush.)
    let options = json!({ "cwd": folder.to_string_lossy(), "command": command, "exit": { "on_completion": false } });
    let made = with_rex(async |client| client.session_create(Some(name), Some(options)).await).map_err(|e| said(&e))?;
    let id = made.payload["session_id"].as_str().map(str::to_owned);
    show_session(id.as_deref());
    Ok(id)
}

/// Asks this computer's Rex server, started if it isn't running.
fn with_rex<T>(ask: impl AsyncFnOnce(&ControlClient) -> Result<T, RexError>) -> Result<T, String> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
    runtime.block_on(async {
        let socket = discover_or_start_local_socket(true).await.map_err(|e| e.to_string())?;
        let stream = tokio::net::UnixStream::connect(socket).await.map_err(|e| e.to_string())?;
        let who = ClientIdentity { kind: Some("cli".into()), platform: Some("linux".into()), name: Some("Contribute".into()), version: Some(env!("CARGO_PKG_VERSION").into()), label: None };
        let (client, _events) = ControlClient::connect_unix(stream, who).await.map_err(|e| e.to_string())?;
        let answer = ask(&client).await.map_err(|e| e.to_string());
        client.close();
        answer
    })
}

/// The Rex session a block is in. (A program is told its block alone.)
fn session_of(block: &str) -> Result<Option<String>, String> {
    with_rex(async |client| {
        for session in client.session_list().await?.payload {
            // (Only a session attached to lists its blocks. One that ended
            // meanwhile hasn't the agent.)
            if client.session_attach(&session.session_id).await.is_err() {
                continue;
            }
            if client.session_list_blocks(&session.session_id).await?.payload.blocks.iter().any(|b| b.block_id.as_deref() == Some(block)) {
                return Ok(Some(session.session_id));
            }
        }
        Ok(None)
    })
    .map_err(|e| olo_kit::tr!("Rex didn’t say where the agent is: {}", e))
}

fn show_session(id: Option<&str>) {
    match id {
        Some(id) => show("olo-rex", &["--session", "local", id]),
        None => show("olo-rex", &[]),
    }
}

/// The Armada daemon's socket, as its own command finds it.
fn armada_socket() -> PathBuf {
    let set = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    set("OLO_ARMADA_SOCK")
        .unwrap_or_else(|| set("OLO_ARMADA_STATE_DIR").unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state/olo-armada")).join("armadad.sock"))
}

/// Asks the Armada daemon with its own command, and gives its answer.
fn armada(args: &[&str]) -> Result<Value, String> {
    let program = olo_xdg::find_program("olo-armadad").unwrap_or_else(|| "olo-armadad".into());
    let out = std::process::Command::new(program).args(args).arg("--json").stdin(std::process::Stdio::null()).output().map_err(|e| olo_kit::tr!("Armada didn’t answer: {}", e))?;
    let answer: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    if out.status.success() && answer["ok"] == true {
        return Ok(answer["data"]["data"].clone());
    }
    let why = answer["error"].as_str().map_or_else(|| String::from_utf8_lossy(&out.stderr).trim().to_owned(), str::to_owned);
    Err(olo_kit::tr!("Armada refused: {}", why))
}

/// An agent of its own in the project whose folder is your copy of Olo,
/// made if there is none. Its brief waits in its inbox as it starts.
fn in_armada(agent: &Agent, main: &Path, folder: &Path, name: &str, brief: &str) -> Result<(), String> {
    let (main, folder) = (main.to_string_lossy(), folder.to_string_lossy());
    let projects = armada(&["project", "list"])?;
    let known = projects.as_array().into_iter().flatten().find(|p| p["root_cwd"] == *main).and_then(|p| p["tree_id"].as_str()).map(str::to_owned);
    let project = match known {
        Some(id) => id,
        None => armada(&["project", "create", "Olo", "--folder", &main])?["tree_id"].as_str().map(str::to_owned).ok_or_else(|| olo_kit::words::tr("Armada’s answer couldn’t be read.").to_owned())?,
    };
    // (`agent add` would replace an agent of that name.)
    let agents = armada(&["list", "--tree", &project])?;
    if agents.as_array().into_iter().flatten().any(|a| a["handle"] == name) {
        return Err(olo_kit::tr!("Armada has an agent called {} already. Choose another name.", name));
    }
    armada(&["agent", "add", &project, name, "--cli", agent.bin, "--cwd", &folder, "--start"])?;
    // (It runs from here on. What isn't delivered is said in its window.)
    if let Err(e) = armada(&["send", &project, name, brief]) {
        eprintln!("olo-contribute: {e}");
    }
    let agents = armada(&["list", "--tree", &project]).unwrap_or_default();
    show_agent(&project, agents.as_array().into_iter().flatten().find(|a| a["handle"] == name), name);
    Ok(())
}

/// The agent of `work` in Armada, in whichever project it is.
fn show_in_armada(work: &Work) -> Result<(), String> {
    for project in armada(&["project", "list"])?.as_array().into_iter().flatten().filter_map(|p| p["tree_id"].as_str()) {
        let agents = armada(&["list", "--tree", project])?;
        if let Some(a) = agents.as_array().into_iter().flatten().find(|a| a["handle"] == *work.branch && a["cwd"] == *work.folder.to_string_lossy()) {
            show_agent(project, Some(a), &work.branch);
            return Ok(());
        }
    }
    Err(olo_kit::tr!("Armada has no agent called {} any more.", work.branch))
}

/// (An Armada from before `--show-agent` goes by the name.)
fn show_agent(project: &str, agent: Option<&Value>, name: &str) {
    match agent.and_then(|a| a["agent_id"].as_str()) {
        Some(id) => show("olo-armada", &["--show-agent", project, id, "--tab", "agent", "--agent", name]),
        None => show("olo-armada", &["--tab", "agent", "--agent", name]),
    }
}

#[cfg(test)]
mod tests {
    /// Terminal started from a Rex pane, or Rex from a Terminal tab,
    /// leaves the other's variables in place: the wrong window came.
    #[test]
    fn an_agent_is_found_in_the_terminal_nearest_to_it() {
        let both = "OLO_SHELL_ID=f0\0REX_BLOCK=block:2\0";
        assert_eq!(spot(format!("TERM_PROGRAM=Olo-Terminal\0{both}").as_bytes()), Some(Spot::Tab(0xf0)));
        assert_eq!(spot(format!("TERM_PROGRAM=rex\0{both}").as_bytes()), Some(Spot::Pane("block:2".into())));
        assert_eq!(spot(format!("TERM_PROGRAM=kitty\0{both}").as_bytes()), None);
    }

    use super::*;

    fn commit(repo: &git2::Repository, text: &str, parents: &[&git2::Commit]) -> git2::Oid {
        let blob = repo.blob(text.as_bytes()).unwrap();
        let mut tree = repo.treebuilder(None).unwrap();
        tree.insert("file.txt", blob, 0o100644).unwrap();
        let tree = repo.find_tree(tree.write().unwrap()).unwrap();
        let who = git2::Signature::now("Zoe", "zoe@example.invalid").unwrap();
        repo.commit(None, &who, &who, text, &tree, parents).unwrap()
    }

    /// Work starts from Olo's main, not from whatever branch the copy is
    /// on, and a name in use is refused with the work on it untouched.
    #[test]
    fn a_worktree_starts_from_olos_main_and_takes_nothing_over() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("olo");
        let repo = git2::Repository::init(&main).unwrap();
        repo.remote("fork", "git@github.com:zoe/olo.git").unwrap();
        assert_eq!(copy_of_olo(&main), None, "a fork alone isn't known for Olo's");
        repo.remote("theirs", "https://github.com/benmyles/olo").unwrap();
        assert_eq!(copy_of_olo(&main), Some(main.canonicalize().unwrap()));

        let old = commit(&repo, "mine", &[]);
        let new = commit(&repo, "olo's main", &[&repo.find_commit(old).unwrap()]);
        repo.reference("refs/heads/mine", old, true, "").unwrap();
        repo.set_head("refs/heads/mine").unwrap();
        repo.reference("refs/remotes/theirs/main", new, true, "").unwrap();

        let under = dir.path().join("worktrees");
        let path = make(&main, &under, "clock-gap").unwrap();
        assert_eq!(path, under.join("olo/clock-gap"));
        assert_eq!(std::fs::read_to_string(path.join("file.txt")).unwrap(), "olo's main");
        assert_eq!(git2::Repository::open(&path).unwrap().head().unwrap().shorthand(), Some("clock-gap"));

        std::fs::write(path.join("file.txt"), "half done").unwrap();
        assert!(make(&main, &under, "clock-gap").is_err());
        assert_eq!(std::fs::read_to_string(path.join("file.txt")).unwrap(), "half done");
        // Where no agent starts, the same name can be tried again.
        let again = make(&main, &under, "twice").unwrap();
        unmake(&main, &again, "twice");
        assert!(make(&main, &under, "twice").is_ok());

        assert!(make(&main, &under, "../out").is_err());
        assert!(make(&main, &under, "mine").is_err());
        assert_eq!(repo.find_branch("mine", git2::BranchType::Local).unwrap().get().target(), Some(old));
    }

    /// The name offered is one `make` takes, whatever the title.
    #[test]
    fn a_title_gives_a_branch_name() {
        assert_eq!(branch_name("Deskbar: the clock’s gap (again)"), "deskbar-the-clock-s-gap-again");
        for title in ["", "“…”", &"x".repeat(200), "-- a/../b.lock"] {
            let name = branch_name(title);
            assert!(name.len() <= 40 && git2::Branch::name_is_valid(&name).unwrap() && !name.starts_with('-'), "{name}");
        }
    }

    /// My Work says an agent runs while it does, and drops work whose
    /// folder was deleted.
    #[test]
    fn a_running_agent_is_seen() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().canonicalize().unwrap();
        let work = |folder: PathBuf| Work { title: "T".into(), branch: "b".into(), folder, place: Place::Rex, bin: "cat".into(), started: 0, session: None, running: false };
        let works = [work(folder.clone()), work(folder.join("gone"))];
        let seen = |works: &[Work]| look(works).into_iter().map(|(_, r)| r).collect::<Vec<_>>();
        assert_eq!(seen(&works), [Some(false), None]);
        // (It ends as its input closes. Started once `spawn` returns.)
        let mut agent = std::process::Command::new("cat").current_dir(&folder).stdin(std::process::Stdio::piped()).spawn().unwrap();
        assert_eq!(seen(&works), [Some(true), None]);
        drop(agent.stdin.take());
        agent.wait().unwrap();
        assert_eq!(seen(&works), [Some(false), None]);
    }
}
