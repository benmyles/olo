//! pacman's part: what an update comes to, and how one goes.
//!
//! [`plan`]: `pacman -Sup` against Olo's copy (`refresh`), as the person
//! (printing needs no root and takes no lock): every package the update
//! downloads, from where and how big, and what pacman warns of. The
//! dependency solving, the replacements and conflicts are pacman's own.
//!
//! [`upgrade_args`] and [`step`]: the update itself is pacman run as root
//! (OS Updates' helper), in the C locale and without its progress bars,
//! so its words are the same everywhere; each line it says is read into
//! a [`Step`]. Once it says it's processing the package changes it must
//! not be stopped (`Step::Committing`): pacman interrupted then stops
//! between two packages, a system half updated. So its output is a
//! terminal of its own ([`execute`]), not a pipe: into a pipe the C
//! library holds its lines back, and that line could come after it had
//! begun.

use std::{
    io::{BufRead, BufReader},
    path::Path,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

/// A package an update downloads (and installs or upgrades).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Target {
    pub name: String,
    pub version: String,
    pub repo: String,
    /// Bytes to download.
    pub size: u64,
}

/// What an update comes to, as pacman works it out.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Plan {
    pub targets: Vec<Target>,
    /// pacman's warnings and errors, in its words.
    pub problems: Vec<String>,
    /// Whether pacman could work it out (no errors).
    pub ok: bool,
}

/// The arguments of the update, every package but those in `held`
/// (`--ignore`: pacman's own way to hold packages back).
pub fn upgrade_args(held: &[String]) -> Vec<String> {
    let mut args: Vec<String> = ["-Syu", "--noconfirm", "--noprogressbar", "--color", "never"].map(str::to_owned).to_vec();
    if !held.is_empty() {
        args.push("--ignore".into());
        args.push(held.join(","));
    }
    args
}

/// The arguments that remove `names` with what only they needed and
/// their saved settings (`-Rns`), as the update's are.
pub fn remove_args(names: &[String]) -> Vec<String> {
    let mut args: Vec<String> = ["-Rns", "--noconfirm", "--noprogressbar", "--color", "never"].map(str::to_owned).to_vec();
    args.extend(names.iter().cloned());
    args
}

/// Whether `name` is a package's name as pacman takes one (what the
/// helper, as root, is given is checked).
pub fn good_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 255 && !name.starts_with(['-', '.']) && name.chars().all(|c| c.is_ascii_alphanumeric() || "@._+-".contains(c))
}

/// What an update of everything but `held` comes to (`removing`: what
/// taking those packages away does instead), worked out by `pacman` (its
/// path) with `config` (pacman.conf) against the databases at `db_path`
/// (Olo's copy).
pub fn plan(pacman: &Path, config: &Path, db_path: &Path, held: &[String], removing: &[String]) -> std::io::Result<Plan> {
    let mut cmd = Command::new(pacman);
    // (`-n`, the removal's own, can't be printed with: it changes only what
    // files are kept.)
    cmd.arg(if removing.is_empty() { "-Sup" } else { "-Rsp" });
    cmd.args(["--noconfirm", "--logfile", "/dev/null", "--print-format", "%n|%v|%r|%s", "--config"]).arg(config).arg("--dbpath").arg(db_path).env("LC_ALL", "C");
    if !held.is_empty() {
        cmd.args(["--ignore", &held.join(",")]);
    }
    cmd.args(removing);
    let out = cmd.stdin(std::process::Stdio::null()).output()?;
    let mut plan = Plan { ok: out.status.success(), ..Default::default() };
    for line in String::from_utf8_lossy(&out.stdout).lines().chain(String::from_utf8_lossy(&out.stderr).lines()) {
        let parts: Vec<&str> = line.split('|').collect();
        if let [name, version, repo, size] = parts[..] {
            plan.targets.push(Target { name: name.into(), version: version.into(), repo: repo.into(), size: size.trim().parse().unwrap_or(0) });
        } else if let Some(p) = line.strip_prefix("error: ").or_else(|| line.strip_prefix("warning: ")) {
            plan.problems.push(p.trim().to_owned());
        } else if line.starts_with(":: ") && (line.contains("conflict") || line.contains("Replace") || line.contains("breaks dependency")) {
            plan.problems.push(line.trim_start_matches(":: ").trim().to_owned());
        }
    }
    Ok(plan)
}

/// A step of an update, from a line pacman says.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// Fetching the repositories' lists.
    Syncing,
    /// Downloading a package (or a list): its file's name.
    Downloading(String),
    /// Checking before changing anything ("checking package integrity").
    Checking(String),
    /// From here it changes the system, and must not be stopped.
    Committing,
    /// A package: "installing", "upgrading", "reinstalling",
    /// "downgrading" or "removing", and its name.
    Package {
        action: String,
        name: String,
    },
    /// A hook after the change: its place, of how many, and what it does.
    Hook {
        done: u32,
        total: u32,
        what: String,
    },
    /// Nothing to do: everything is up to date.
    NothingToDo,
    Warning(String),
    Error(String),
}

/// Run `pacman` with `args` (as root, by OS Updates' helper), in the C
/// locale: each line it says, and the step it is, to `said`. `stop` asks
/// it to stop (as Ctrl+C does) while that's still safe: before it starts
/// changing the system; after, it's let finish. Err: what went wrong, in
/// pacman's words or plainer ones.
///
/// Its output is a terminal's (a pseudo-terminal of its own), so each
/// line reaches us as it's said, the one that says it's begun changing
/// packages before it changes any; its errors come through a pipe, which
/// the C library never holds back.
pub fn execute(pacman: &Path, args: &[String], said: &mut dyn FnMut(&str, Option<Step>), stop: &AtomicBool) -> Result<(), String> {
    use std::os::fd::{FromRawFd as _, OwnedFd};
    let (mut main, mut side): (libc::c_int, libc::c_int) = (-1, -1);
    // SAFETY: two fds written by openpty, owned from here on.
    let (main, side) = unsafe {
        if libc::openpty(&mut main, &mut side, std::ptr::null_mut(), std::ptr::null(), std::ptr::null()) != 0 {
            return Err(format!("pacman couldn’t be given a terminal: {}", std::io::Error::last_os_error()));
        }
        (OwnedFd::from_raw_fd(main), OwnedFd::from_raw_fd(side))
    };
    let mut command = Command::new(pacman);
    command.args(args).env("LC_ALL", "C").env("TERM", "dumb").stdin(Stdio::null()).stdout(Stdio::from(side)).stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|e| format!("pacman couldn’t be started: {e}"))?;
    // (Its side of the terminal closed here, so ours ends when pacman does.)
    drop(command);
    let (tx, rx) = mpsc::channel::<String>();
    let mut readers = Vec::new();
    for out in [Some(Box::new(std::fs::File::from(main)) as Box<dyn std::io::Read + Send>), child.stderr.take().map(|e| Box::new(e) as Box<dyn std::io::Read + Send>)].into_iter().flatten() {
        let tx = tx.clone();
        readers.push(std::thread::spawn(move || {
            // (A terminal ends its lines \r\n; once pacman has gone, its
            // reading fails rather than ending: either way, done.)
            for line in BufReader::new(out).lines() {
                let Ok(line) = line else { break };
                if tx.send(line.trim_end_matches('\r').to_owned()).is_err() {
                    break;
                }
            }
        }));
    }
    drop(tx);
    let mut committing = false;
    let mut asked_to_stop = false;
    let mut errors: Vec<String> = Vec::new();
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(line) => {
                let s = step(&line);
                match &s {
                    Some(Step::Committing) => committing = true,
                    Some(Step::Error(e)) => errors.push(e.clone()),
                    _ => {}
                }
                said(&line, s);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if stop.load(Ordering::Relaxed) && !committing && !asked_to_stop {
            asked_to_stop = true;
            // SAFETY: a signal to the child we started.
            unsafe {
                libc::kill(child.id() as libc::pid_t, libc::SIGINT);
            }
        }
    }
    for r in readers {
        let _ = r.join();
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    if status.success() {
        return Ok(());
    }
    if asked_to_stop {
        return Err("Stopped before anything was changed.".into());
    }
    Err(plain_error(&errors).unwrap_or_else(|| format!("pacman stopped with code {}.", status.code().unwrap_or(-1))))
}

/// What pacman's errors come to, said as what to do where there's a
/// plainer way to say it.
fn plain_error(errors: &[String]) -> Option<String> {
    let all = errors.join("\n");
    if all.contains("unable to lock database") {
        return Some("Another program is changing packages (pacman, or the software service). Try again once it’s done.".into());
    }
    if all.contains("failed retrieving file") || all.contains("failed to retrieve some files") {
        return Some("Some packages couldn’t be downloaded: the mirrors couldn’t be reached, or are behind. Try again later.".into());
    }
    if all.contains("not enough free disk space") {
        return Some("There isn’t enough free disk space for the update. Clean the package cache (Maintenance), then try again.".into());
    }
    // The last that says more than "failed to commit transaction".
    errors.iter().rev().find(|e| !e.starts_with("failed to commit transaction") && !e.starts_with("failed to prepare transaction")).or(errors.last()).cloned()
}

/// What pacman's `line` (C locale, `--noprogressbar`) says of the update.
pub fn step(line: &str) -> Option<Step> {
    let t = line.trim();
    if t.is_empty() {
        return None;
    }
    if let Some(w) = t.strip_prefix("warning: ") {
        return Some(Step::Warning(w.to_owned()));
    }
    if let Some(e) = t.strip_prefix("error: ") {
        return Some(Step::Error(e.to_owned()));
    }
    match t {
        ":: Synchronizing package databases..." => return Some(Step::Syncing),
        ":: Processing package changes..." => return Some(Step::Committing),
        " there is nothing to do" | "there is nothing to do" => return Some(Step::NothingToDo),
        _ => {}
    }
    if let Some(what) = t.strip_suffix(" downloading...") {
        return Some(Step::Downloading(what.to_owned()));
    }
    for action in ["installing", "upgrading", "reinstalling", "downgrading", "removing"] {
        if let Some(name) = t.strip_prefix(action).and_then(|r| r.strip_prefix(' ')).and_then(|r| r.strip_suffix("...")) {
            return Some(Step::Package { action: action.to_owned(), name: name.to_owned() });
        }
    }
    if t.starts_with("checking ") && t.ends_with("...") {
        return Some(Step::Checking(t.trim_end_matches("...").to_owned()));
    }
    // "(2/7) Reloading system manager configuration...".
    if let Some(rest) = t.strip_prefix('(')
        && let Some((count, what)) = rest.split_once(") ")
        && let Some((done, total)) = count.split_once('/')
        && let (Ok(done), Ok(total)) = (done.parse(), total.parse())
    {
        return Some(Step::Hook { done, total, what: what.trim_end_matches("...").to_owned() });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{scratch, write};

    /// The review: pacman's `-Sup` lines read into the packages the update
    /// downloads, with pacman's warnings and errors; held packages given
    /// to pacman as `--ignore`, the copy's databases as `--dbpath`, in the
    /// C locale (pacman's words are read).
    #[test]
    fn the_review_is_pacmans_plan() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = scratch("plan");
        let args = root.join("args");
        write(
            &root,
            "pacman",
            &format!(
                "#!/bin/sh\necho \"$LC_ALL $*\" > {}\necho 'warning: firefox: local (2-1) is newer than extra (1-1)' >&2\necho 'bash|5.3.20-3|cachyos-znver4|2107124'\necho 'new-dep|1-1|extra|512'\n",
                args.display()
            ),
        );
        std::fs::set_permissions(root.join("pacman"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let p = plan(&root.join("pacman"), &root.join("pacman.conf"), &root.join("copy"), &["linux-zen".into(), "mesa".into()], &[]).unwrap();
        assert!(p.ok);
        assert_eq!(p.targets[0], Target { name: "bash".into(), version: "5.3.20-3".into(), repo: "cachyos-znver4".into(), size: 2_107_124 });
        assert_eq!(p.targets.len(), 2);
        assert_eq!(p.problems, ["firefox: local (2-1) is newer than extra (1-1)"]);
        let said = std::fs::read_to_string(&args).unwrap();
        assert!(said.starts_with("C -Sup --noconfirm"), "{said}");
        assert!(said.contains(&format!("--dbpath {}", root.join("copy").display())) && said.trim_end().ends_with("--ignore linux-zen,mesa"), "{said}");
        assert!(said.contains(&format!("--config {}", root.join("pacman.conf").display())), "{said}");
        // pacman failing: not ok, its error said.
        write(
            &root,
            "pacman",
            "#!/bin/sh\necho 'error: failed to prepare transaction (could not satisfy dependencies)' >&2\necho ':: unable to satisfy dependency 'libfoo.so=2' required by bar' >&2\nexit 1\n",
        );
        let p = plan(&root.join("pacman"), &root.join("pacman.conf"), &root.join("copy"), &[], &[]).unwrap();
        assert!(!p.ok);
        assert_eq!(p.problems, ["failed to prepare transaction (could not satisfy dependencies)"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// An update as pacman says it (C locale, no progress bars): each
    /// line read into its step, the moment it starts changing the system
    /// (after which Stop is gone) among them; its own lines that say
    /// nothing new are passed over.
    #[test]
    fn an_update_as_pacman_says_it() {
        let said = "\
:: Synchronizing package databases...
 core downloading...
:: Starting full system upgrade...
resolving dependencies...

Packages (2) bash-5.3.20-3  just-1.59.0-1.1

Total Download Size:   2.01 MiB
:: Proceed with installation? [Y/n]
:: Retrieving packages...
 bash-5.3.20-3-x86_64_v4 downloading...
checking keyring...
checking package integrity...
warning: could not get file information for opt/x
:: Processing package changes...
upgrading bash...
installing just...
:: Running post-transaction hooks...
(1/2) Arming ConditionNeedsUpdate...
(2/2) Reloading system manager configuration...
error: command failed to execute correctly
";
        let steps: Vec<Step> = said.lines().filter_map(step).collect();
        assert_eq!(
            steps,
            [
                Step::Syncing,
                Step::Downloading("core".into()),
                Step::Downloading("bash-5.3.20-3-x86_64_v4".into()),
                Step::Checking("checking keyring".into()),
                Step::Checking("checking package integrity".into()),
                Step::Warning("could not get file information for opt/x".into()),
                Step::Committing,
                Step::Package { action: "upgrading".into(), name: "bash".into() },
                Step::Package { action: "installing".into(), name: "just".into() },
                Step::Hook { done: 1, total: 2, what: "Arming ConditionNeedsUpdate".into() },
                Step::Hook { done: 2, total: 2, what: "Reloading system manager configuration".into() },
                Step::Error("command failed to execute correctly".into()),
            ]
        );
        assert_eq!(upgrade_args(&["mesa".into()]), ["-Syu", "--noconfirm", "--noprogressbar", "--color", "never", "--ignore", "mesa"]);
    }

    /// The update as the helper runs it: every line pacman says passed on
    /// with its step; Stop while it downloads interrupts it (pacman told
    /// as Ctrl+C tells it) and says nothing was changed; once it's
    /// changing the system Stop waits for it; its failure said in plainer
    /// words where there are some.
    #[test]
    fn pacman_run_and_stopped() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = scratch("execute");
        let program = root.join("pacman");
        let set = |text: &str| {
            write(&root, "pacman", text);
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let stop = AtomicBool::new(false);
        set("#!/bin/sh\necho ':: Synchronizing package databases...'\necho 'error: failed to init transaction (unable to lock database)' >&2\nexit 1\n");
        let mut lines = Vec::new();
        let r = execute(&program, &[], &mut |l, s| lines.push((l.to_owned(), s)), &stop);
        assert_eq!(r, Err("Another program is changing packages (pacman, or the software service). Try again once it’s done.".into()));
        assert!(lines.iter().any(|(_, s)| *s == Some(Step::Syncing)), "{lines:?}");
        // Downloading, stopped: it's interrupted.
        set("#!/bin/sh\ntrap 'echo interrupted; exit 130' INT\necho ' core downloading...'\nwhile :; do sleep 0.05; done\n");
        let stopping = std::sync::Arc::new(AtomicBool::new(false));
        let s2 = stopping.clone();
        let r = execute(
            &program,
            &[],
            &mut |_, s| {
                if matches!(s, Some(Step::Downloading(_))) {
                    s2.store(true, Ordering::Relaxed);
                }
            },
            &stopping,
        );
        assert_eq!(r, Err("Stopped before anything was changed.".into()));
        // Changing the system: Stop is not passed on, and it finishes.
        set("#!/bin/sh\ntrap 'echo interrupted; exit 130' INT\necho ':: Processing package changes...'\nsleep 0.4\necho 'upgrading bash...'\n");
        let stopping = std::sync::Arc::new(AtomicBool::new(false));
        let s2 = stopping.clone();
        let mut lines = Vec::new();
        let r = execute(
            &program,
            &[],
            &mut |l, s| {
                if s == Some(Step::Committing) {
                    s2.store(true, Ordering::Relaxed);
                }
                lines.push(l.to_owned());
            },
            &stopping,
        );
        assert_eq!(r, Ok(()));
        assert_eq!(lines.last().map(String::as_str), Some("upgrading bash..."));
        // A program whose C library holds back what it writes into a pipe
        // (Python's does as pacman's does): the line that it's begun
        // changing packages still comes as it's said, while it goes on,
        // not when it ends (Stop would have reached it mid-change).
        set("#!/usr/bin/python3\nimport time\nprint(':: Processing package changes...')\ntime.sleep(1.5)\nprint('upgrading bash...')\n");
        let started = std::time::Instant::now();
        let mut committed = None;
        let r = execute(
            &program,
            &[],
            &mut |_, s| {
                if s == Some(Step::Committing) {
                    committed = Some(started.elapsed());
                }
            },
            &AtomicBool::new(false),
        );
        assert_eq!(r, Ok(()));
        assert!(committed.is_some_and(|t| t < std::time::Duration::from_millis(1000)), "{committed:?}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
