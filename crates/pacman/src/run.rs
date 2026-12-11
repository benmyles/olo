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
//! a [`Step`], and each question it asks is put to the person
//! ([`Question`]): a key to trust, a package to replace, and whether to
//! go on with what it lists, read afresh after it fetches the lists, so
//! what it does is what was reviewed or the person is asked. Once it's
//! processing the package changes it must not be stopped
//! (`Step::Committing`): pacman interrupted then stops between two
//! packages, a system half updated. So its input and output are a
//! terminal of its own ([`execute`]), not pipes: into a pipe the C
//! library holds its lines back, and that line could come after it had
//! begun.

use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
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
/// (`--ignore`: pacman's own way to hold packages back). Never
/// `--noconfirm`: its questions are answered (`execute`).
pub fn upgrade_args(held: &[String]) -> Vec<String> {
    let mut args: Vec<String> = ["-Syu", "--noprogressbar", "--color", "never"].map(str::to_owned).to_vec();
    if !held.is_empty() {
        args.push("--ignore".into());
        args.push(held.join(","));
    }
    args
}

/// The arguments that install package `files` (`-U`: an older version
/// put back from the cache, one reinstalled), as the update's are.
pub fn install_args(files: &[PathBuf]) -> Vec<String> {
    let mut args: Vec<String> = ["-U", "--noprogressbar", "--color", "never"].map(str::to_owned).to_vec();
    args.extend(files.iter().map(|f| f.to_string_lossy().into_owned()));
    args
}

/// The arguments that remove `names` with what only they needed and
/// their saved settings (`-Rns`), as the update's are.
pub fn remove_args(names: &[String]) -> Vec<String> {
    let mut args: Vec<String> = ["-Rns", "--noprogressbar", "--color", "never"].map(str::to_owned).to_vec();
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
    planned(cmd)
}

/// What installing package `files` comes to (older versions put back from
/// the cache, one reinstalled: `pacman -Up`), against the databases at
/// `db_path` (pacman's own).
pub fn plan_files(pacman: &Path, config: &Path, db_path: &Path, files: &[PathBuf]) -> std::io::Result<Plan> {
    let mut cmd = Command::new(pacman);
    cmd.arg("-Up").args(["--noconfirm", "--logfile", "/dev/null", "--print-format", "%n|%v|%r|%s", "--config"]).arg(config).arg("--dbpath").arg(db_path).env("LC_ALL", "C").args(files);
    planned(cmd)
}

/// pacman's plan read from what `cmd` prints.
fn planned(mut cmd: Command) -> std::io::Result<Plan> {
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
    /// Bytes it will download ("Total Download Size").
    DownloadSize(u64),
    Warning(String),
    Error(String),
}

/// A question pacman asks as it runs, put to the person (or answered
/// for them: `execute`'s caller decides).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Question {
    /// "Proceed with installation?" (or the removal's): what pacman is
    /// about to do, worked out afresh. Each package to install or update
    /// and each to remove, name and version as pacman says them; bytes to
    /// download.
    Proceed { packages: Vec<(String, String)>, removals: Vec<(String, String)>, download: u64 },
    /// A key to trust (to import into pacman's keyring): its fingerprint,
    /// and whose it is (where pacman says).
    Key { fingerprint: String, owner: String },
    /// Any other: pacman's words, and the answer it gives by default.
    Other { text: String, default: bool },
}

/// What [`execute`] hears from pacman. The answer to `Asked` is what the
/// callback returns (`false` to anything else).
#[derive(Debug, Clone, PartialEq)]
pub enum Heard<'a> {
    /// A line, and the step it is.
    Line(&'a str, Option<Step>),
    /// Bytes of packages downloaded so far.
    Downloaded(u64),
    Asked(Question),
}

/// Run `pacman` with `args` (as root, by OS Updates' helper), in the C
/// locale: each line it says, and the step it is, to `hear`; each question
/// it asks, to be answered by `hear`; the bytes it has downloaded into one
/// of `cache_dirs` (pacman.conf's) as they grow. `stop` asks it to stop
/// (as Ctrl+C does) while that's still safe: before it starts changing the
/// system; after, it's let finish. Err: what went wrong, in pacman's words
/// or plainer ones.
///
/// pacman's input and output are a terminal of its own (a
/// pseudo-terminal), with nothing echoed: each line reaches us as it's
/// said (into a pipe the C library holds lines back, and the one that
/// says it's begun changing packages could come after it had), and its
/// questions, a line it doesn't end (`[Y/n] `), are read as soon as
/// they're asked and answered on its input. What it lists it will do,
/// plainly or as VerbosePkgLists's table where that fits its 80 columns
/// (the terminal has no width), read, is the question to proceed.
pub fn execute(pacman: &Path, args: &[String], cache_dirs: &[PathBuf], hear: &mut dyn FnMut(Heard) -> bool, stop: &AtomicBool) -> Result<(), String> {
    use std::os::fd::{AsRawFd as _, OwnedFd};
    // (Both ends close-on-exec: nothing pacman's hooks start keeps ours
    // open once pacman has gone. No width: it lists plainly.)
    // SAFETY: a plain struct of numbers.
    let ws: libc::winsize = unsafe { std::mem::zeroed() };
    let (main, side) = olo_pty::open(&ws).map_err(|e| format!("pacman couldn’t be given a terminal: {e}"))?;
    // Lines as typed, but our answers not said back.
    // SAFETY: termios read and written on the end we own.
    unsafe {
        let mut t: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(side.as_raw_fd(), &mut t) == 0 {
            t.c_lflag &= !(libc::ECHO | libc::ECHONL);
            libc::tcsetattr(side.as_raw_fd(), libc::TCSANOW, &t);
        }
    }
    let dup = |fd: &OwnedFd| fd.try_clone().map(Stdio::from).map_err(|e| format!("pacman couldn’t be given a terminal: {e}"));
    let mut command = Command::new(pacman);
    command.args(args).env("LC_ALL", "C").env("TERM", "dumb").env_remove("COLUMNS").stdin(dup(&side)?).stdout(dup(&side)?).stderr(Stdio::from(side));
    // (A process group of its own, which Stop interrupts whole, as Ctrl+C
    // at a terminal does: pacman downloads in a child of its own (its
    // DownloadUser's), and pacman itself, interrupted while that child
    // downloads, only marks its transaction. Signalled alone, it let the
    // download finish and changed the system after Stop.)
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    // (Downloads already begun, by an earlier pacman, aren't this one's.)
    let earlier = download_dirs(cache_dirs);
    let mut child = command.spawn().map_err(|e| format!("pacman couldn’t be started: {e}"))?;
    // (Its side of the terminal closed here, so ours ends when pacman does.)
    drop(command);
    let mut answers = std::fs::File::from(main.try_clone().map_err(|e| e.to_string())?);
    let (tx, rx) = mpsc::channel::<Said>();
    let reader = std::thread::spawn(move || read_terminal(std::fs::File::from(main), &tx));
    let mut committing = false;
    let mut asked_to_stop = false;
    let mut declined = false;
    let mut errors: Vec<String> = Vec::new();
    let mut listing = false;
    // (Its table instead, where it fits pacman's 80 columns: whether it has
    // a new version's column, and whether its rows have begun.)
    let mut table: Option<(bool, bool)> = None;
    let mut packages: Vec<(String, String)> = Vec::new();
    let mut removals: Vec<(String, String)> = Vec::new();
    let mut download = 0u64;
    let mut downloads: Option<PathBuf> = None;
    let mut downloaded = 0u64;
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Said::Line(line)) => {
                // What it's about to do: "Packages (2) a-1-1  b-2-1 [removal]",
                // on as many lines as it takes.
                let t = line.trim();
                if let Some(rest) = t.strip_prefix("Packages (").and_then(|r| r.split_once(") ")).map(|(_, r)| r) {
                    listing = true;
                    (packages, removals) = (Vec::new(), Vec::new());
                    listed(rest, &mut packages, &mut removals);
                } else if listing && !t.is_empty() && line.starts_with(' ') {
                    listed(t, &mut packages, &mut removals);
                } else if t.starts_with("Package (") {
                    // "Package (2)  Old Version  New Version  Net Change …".
                    table = Some((t.contains("New Version"), false));
                    (packages, removals) = (Vec::new(), Vec::new());
                } else if let Some((new_column, begun)) = &mut table {
                    if !t.is_empty() {
                        *begun = true;
                        row(t, *new_column, &mut packages, &mut removals);
                    } else if *begun {
                        table = None;
                    }
                } else {
                    listing = false;
                }
                let s = step(&line);
                match &s {
                    Some(Step::Committing) => committing = true,
                    Some(Step::Error(e)) => errors.push(e.clone()),
                    Some(Step::DownloadSize(n)) => download = *n,
                    Some(Step::Downloading(_)) if downloads.is_none() => downloads = download_dirs(cache_dirs).into_iter().find(|d| !earlier.contains(d)),
                    _ => {}
                }
                hear(Heard::Line(&line, s));
            }
            Ok(Said::Question(text)) => {
                let answer = match question(&text, std::mem::take(&mut packages), std::mem::take(&mut removals), download) {
                    // Which of several packages that provide what's needed:
                    // pacman's first, as the review had it.
                    None => "\n",
                    Some(q) => {
                        let yes = !stop.load(Ordering::Relaxed) && hear(Heard::Asked(q));
                        declined |= !yes;
                        if yes { "y\n" } else { "n\n" }
                    }
                };
                let _ = std::io::Write::write_all(&mut answers, answer.as_bytes());
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if let Some(d) = &downloads
            && !committing
        {
            let now = bytes_in(d);
            if now > downloaded {
                downloaded = now;
                hear(Heard::Downloaded(now));
            }
        }
        if stop.load(Ordering::Relaxed) && !committing && !asked_to_stop {
            asked_to_stop = true;
            // SAFETY: a signal to the process group of the child we
            // started (its own: `process_group(0)`).
            unsafe {
                libc::kill(-(child.id() as libc::pid_t), libc::SIGINT);
            }
        }
    }
    let _ = reader.join();
    let status = child.wait().map_err(|e| e.to_string())?;
    if status.success() {
        return Ok(());
    }
    // (Told no, pacman says why it can't go on, where it does: a key not
    // trusted is "required key missing from keyring".)
    if !committing && (asked_to_stop || (declined && errors.is_empty())) {
        return Err("Stopped before anything was changed.".into());
    }
    Err(plain_error(&errors).unwrap_or_else(|| format!("pacman stopped with code {}.", status.code().unwrap_or(-1))))
}

/// What's read from pacman's terminal.
enum Said {
    Line(String),
    /// A question it waits for the answer to (a line it hasn't ended).
    Question(String),
}

/// pacman's terminal read into lines and questions, until it closes.
fn read_terminal(mut from: std::fs::File, to: &mpsc::Sender<Said>) {
    use std::io::Read as _;
    let mut buf = [0u8; 4096];
    let mut pending: Vec<u8> = Vec::new();
    // (Once pacman has gone, reading fails rather than ending: either way,
    // done.)
    while let Ok(n) = from.read(&mut buf) {
        if n == 0 {
            break;
        }
        pending.extend_from_slice(&buf[..n]);
        while let Some(i) = pending.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = pending.drain(..=i).collect();
            if to.send(Said::Line(plain(&line))).is_err() {
                return;
            }
        }
        let partial = plain(&pending);
        let partial = partial.trim_end();
        if partial.ends_with("[Y/n]") || partial.ends_with("[y/N]") || (partial.starts_with("Enter a number") && partial.ends_with(':')) {
            pending.clear();
            if to.send(Said::Question(partial.to_owned())).is_err() {
                return;
            }
        }
    }
    if !pending.is_empty() {
        let _ = to.send(Said::Line(plain(&pending)));
    }
}

/// A terminal's bytes as text: its line end, and the codes pacman sends
/// whatever `--color` says (the cursor hidden and shown), taken off.
fn plain(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            // ESC [ parameters, then a letter.
            if chars.peek() == Some(&'[') {
                chars.next();
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() || c == '~' {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out.trim_end_matches(['\n', '\r']).to_owned()
}

/// pacman's list of what it will do, `name-version-release` each, a
/// package it takes away followed by `[removal]`.
fn listed(text: &str, packages: &mut Vec<(String, String)>, removals: &mut Vec<(String, String)>) {
    for word in text.split_whitespace() {
        if word == "[removal]" {
            if let Some(p) = packages.pop() {
                removals.push(p);
            }
        } else if let Some((name, version)) = name_version(word) {
            packages.push((name, version));
        }
    }
}

/// A row of pacman's table (VerbosePkgLists): `repo/name`, the old version
/// and the new where there's a column for it (one of them blank for a
/// package installed or taken away), the net change (`-1.86 MiB`), the
/// download. A row with one version, in a table with a new version's
/// column, is a package installed, or one taken away where it frees space.
fn row(text: &str, new_column: bool, packages: &mut Vec<(String, String)>, removals: &mut Vec<(String, String)>) {
    let words: Vec<&str> = text.split_whitespace().collect();
    let Some(name) = words.first().map(|w| w.rsplit('/').next().unwrap_or(w).to_owned()) else { return };
    let unit = |w: &&str| matches!(*w, "B" | "KiB" | "MiB" | "GiB" | "TiB");
    let Some(net) = (1..words.len()).find(|&i| words.get(i + 1).is_some_and(unit)) else { return };
    match &words[1..net] {
        [_, new] => packages.push((name, (*new).to_owned())),
        [one] if new_column && !words[net].starts_with('-') => packages.push((name, (*one).to_owned())),
        [one] => removals.push((name, (*one).to_owned())),
        _ => {}
    }
}

/// `name-version-release` (an epoch in the version: `1:6.8.4-1.1`) split
/// at its last two dashes.
fn name_version(word: &str) -> Option<(String, String)> {
    let mut parts = word.rsplitn(3, '-');
    let (release, version, name) = (parts.next()?, parts.next()?, parts.next()?);
    (!name.is_empty() && !version.is_empty()).then(|| (name.to_owned(), format!("{version}-{release}")))
}

/// pacman's question `text` (`:: … [Y/n]`) as one to put to the person;
/// `None` for which provider to take (answered with pacman's first).
fn question(text: &str, packages: Vec<(String, String)>, removals: Vec<(String, String)>, download: u64) -> Option<Question> {
    if text.starts_with("Enter a number") {
        return None;
    }
    let default = text.ends_with("[Y/n]");
    let words = text.trim_start_matches(":: ").trim_end_matches("[Y/n]").trim_end_matches("[y/N]").trim();
    Some(match words {
        "Proceed with installation?" | "Proceed with download?" => Question::Proceed { packages, removals, download },
        // (`-R` lists only what it takes away.)
        "Do you want to remove these packages?" => Question::Proceed { packages: Vec::new(), removals: [removals, packages].concat(), download: 0 },
        _ => match words.strip_prefix("Import PGP key ").and_then(|k| k.strip_suffix('?')) {
            Some(key) => {
                let (fingerprint, owner) = key.split_once(", ").unwrap_or((key, ""));
                Question::Key { fingerprint: fingerprint.to_owned(), owner: owner.trim_matches('"').to_owned() }
            }
            None => Question::Other { text: words.to_owned(), default },
        },
    })
}

/// The folders pacman is downloading into: `download-*` in each cache
/// folder (pacman makes one each time it downloads, as its download user).
fn download_dirs(cache_dirs: &[PathBuf]) -> Vec<PathBuf> {
    cache_dirs
        .iter()
        .filter_map(|c| std::fs::read_dir(c).ok())
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("download-") && e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect()
}

/// The bytes in the files of `dir`.
fn bytes_in(dir: &Path) -> u64 {
    std::fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| e.metadata().ok()).filter(|m| m.is_file()).map(|m| m.len()).sum()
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
    if all.contains("required key missing from keyring") {
        return Some("A package’s signing key wasn’t trusted, so nothing was changed.".into());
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
        // (Our terminal has no width, so it lists plainly: as asked.)
        if w == "insufficient columns available for table display" {
            return None;
        }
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
    if let Some(size) = t.strip_prefix("Total Download Size:") {
        return bytes(size).map(Step::DownloadSize);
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

/// pacman's size ("6591.53 MiB") in bytes.
fn bytes(text: &str) -> Option<u64> {
    let (n, unit) = text.trim().split_once(' ')?;
    let n: f64 = n.parse().ok()?;
    let k = match unit.trim() {
        "B" => 1u64,
        "KiB" => 1 << 10,
        "MiB" => 1 << 20,
        "GiB" => 1 << 30,
        "TiB" => 1 << 40,
        _ => return None,
    };
    Some((n * k as f64).round() as u64)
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
                Step::DownloadSize(2_107_638),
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
        assert_eq!(upgrade_args(&["mesa".into()]), ["-Syu", "--noprogressbar", "--color", "never", "--ignore", "mesa"]);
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
        let r = execute(&program, &[], &[], &mut |h| heard(h, &mut |l, s| lines.push((l.to_owned(), s))), &stop);
        assert_eq!(r, Err("Another program is changing packages (pacman, or the software service). Try again once it’s done.".into()));
        assert!(lines.iter().any(|(_, s)| *s == Some(Step::Syncing)), "{lines:?}");
        // Downloading, stopped: it's interrupted.
        set("#!/bin/sh\ntrap 'echo interrupted; exit 130' INT\necho ' core downloading...'\nwhile :; do sleep 0.05; done\n");
        let stopping = std::sync::Arc::new(AtomicBool::new(false));
        let s2 = stopping.clone();
        let r = execute(
            &program,
            &[],
            &[],
            &mut |h| {
                heard(h, &mut |_, s| {
                    if matches!(s, Some(Step::Downloading(_))) {
                        s2.store(true, Ordering::Relaxed);
                    }
                })
            },
            &stopping,
        );
        assert_eq!(r, Err("Stopped before anything was changed.".into()));
        // As pacman 7 downloads: in a child process, while pacman itself,
        // interrupted, only says so and goes on. Stop reaches the download
        // too, which fails, so nothing is changed (told to pacman alone,
        // the download finished and the system was updated after Stop).
        set("#!/usr/bin/python3\nimport signal, subprocess, sys\nsignal.signal(signal.SIGINT, lambda *a: print('Interrupt signal received', flush=True))\ndownload = subprocess.Popen(['sleep', '2'])\nprint(' core downloading...', flush=True)\nif download.wait() != 0:\n    print('error: failed to retrieve some files', flush=True)\n    sys.exit(1)\nprint(':: Processing package changes...', flush=True)\nprint('upgrading bash...', flush=True)\n");
        let stopping = std::sync::Arc::new(AtomicBool::new(false));
        let s2 = stopping.clone();
        let mut lines = Vec::new();
        let r = execute(
            &program,
            &[],
            &[],
            &mut |h| {
                heard(h, &mut |l, s| {
                    if matches!(s, Some(Step::Downloading(_))) {
                        s2.store(true, Ordering::Relaxed);
                    }
                    lines.push(l.to_owned());
                })
            },
            &stopping,
        );
        assert_eq!(r, Err("Stopped before anything was changed.".into()), "{lines:?}");
        assert!(!lines.iter().any(|l| l.starts_with("upgrading")), "{lines:?}");
        // Changing the system: Stop is not passed on, and it finishes.
        set("#!/bin/sh\ntrap 'echo interrupted; exit 130' INT\necho ':: Processing package changes...'\nsleep 0.4\necho 'upgrading bash...'\n");
        let stopping = std::sync::Arc::new(AtomicBool::new(false));
        let s2 = stopping.clone();
        let mut lines = Vec::new();
        let r = execute(
            &program,
            &[],
            &[],
            &mut |h| {
                heard(h, &mut |l, s| {
                    if s == Some(Step::Committing) {
                        s2.store(true, Ordering::Relaxed);
                    }
                    lines.push(l.to_owned());
                })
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
            &[],
            &mut |h| {
                heard(h, &mut |_, s| {
                    if s == Some(Step::Committing) {
                        committed = Some(started.elapsed());
                    }
                })
            },
            &AtomicBool::new(false),
        );
        assert_eq!(r, Ok(()));
        assert!(committed.is_some_and(|t| t < std::time::Duration::from_millis(1000)), "{committed:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A line heard, to `line`; no to any question.
    fn heard(h: Heard, line: &mut dyn FnMut(&str, Option<Step>)) -> bool {
        if let Heard::Line(l, s) = h {
            line(l, s);
        }
        false
    }

    /// pacman's questions, as the real one asks them on its terminal (a
    /// line not ended, the cursor's codes after it), each put to the
    /// caller and its answer typed back: the question to proceed carries
    /// the plan pacman lists (a package it replaces marked, an epoch in a
    /// version), the bytes it downloads, as its download folder fills;
    /// a key's fingerprint and owner; a no stops it before any change.
    #[test]
    fn questions_answered_downloads_counted() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = scratch("questions");
        let cache = root.join("pkg");
        std::fs::create_dir_all(cache.join("download-old")).unwrap();
        write(&cache, "download-old/left.part", &"x".repeat(5000));
        let program = root.join("pacman");
        write(
            &root,
            "pacman",
            r#"#!/usr/bin/python3
import os, sys, time
cache = sys.argv[1]
def ask(q):
    sys.stderr.write(':: ' + q + ' [Y/n] \x1b[?25h')
    sys.stderr.flush()
    return sys.stdin.readline().strip()
print(':: Starting full system upgrade...')
print('warning: insufficient columns available for table display')
print('Packages (4) bash-5.3.20-3  bluedevil-1:6.8.4-1.1')
print('             old-1-1 [removal]  just-1.40-1')
print('')
print('Total Download Size:    1.50 MiB')
a = ask('Proceed with installation?')
print('answered ' + a)
if a != 'y':
    sys.exit(1)
os.mkdir(os.path.join(cache, 'download-new'))
print(' bash-5.3.20-3-x86_64 downloading...')
with open(os.path.join(cache, 'download-new', 'bash.pkg.tar.zst.part'), 'wb') as f:
    f.write(b'x' * 1000000)
time.sleep(0.4)
a = ask('Import PGP key ABCD1234, "A Packager <p@example.org>"?')
print('key ' + a)
sys.exit(0 if a == 'y' else 1)
"#,
        );
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut asked = Vec::new();
        let mut lines = Vec::new();
        let mut downloaded = 0;
        let r = execute(
            &program,
            &[cache.to_string_lossy().into_owned()],
            std::slice::from_ref(&cache),
            &mut |h| match h {
                Heard::Line(l, s) => {
                    lines.push((l.to_owned(), s));
                    false
                }
                Heard::Downloaded(n) => {
                    downloaded = n;
                    false
                }
                Heard::Asked(q) => {
                    let yes = matches!(q, Question::Proceed { .. });
                    asked.push(q);
                    yes
                }
            },
            &AtomicBool::new(false),
        );
        let pair = |n: &str, v: &str| (n.to_owned(), v.to_owned());
        assert_eq!(
            asked,
            [
                Question::Proceed { packages: vec![pair("bash", "5.3.20-3"), pair("bluedevil", "1:6.8.4-1.1"), pair("just", "1.40-1")], removals: vec![pair("old", "1-1")], download: 1_572_864 },
                Question::Key { fingerprint: "ABCD1234".into(), owner: "A Packager <p@example.org>".into() },
            ]
        );
        let said: Vec<&str> = lines.iter().map(|(l, _)| l.as_str()).collect();
        assert!(said.contains(&"answered y") && said.contains(&"key n"), "{said:?}");
        assert!(!lines.iter().any(|(_, s)| matches!(s, Some(Step::Warning(_)))), "{lines:?}");
        assert_eq!(downloaded, 1_000_000, "only this run's download folder");
        assert_eq!(r, Err("Stopped before anything was changed.".into()));
        // A short list fits pacman's 80 columns, and comes as its table
        // (VerbosePkgLists): an upgrade's, and a removal's.
        write(
            &root,
            "pacman",
            r#"#!/usr/bin/python3
import sys
print('Package (3)  Old Version  New Version  Net Change  Download Size')
print('')
print('extra/zstd   1.5.7-4      1.6.0-2       0.10 MiB       0.50 MiB')
print('extra/just                1:1.40-1      3.00 MiB       1.00 MiB')
print('old                       1-1          -2.00 MiB')
print('')
print('Total Download Size:   1.50 MiB')
sys.stderr.write(':: Proceed with installation? [Y/n] '); sys.stderr.flush()
sys.stdin.readline()
print('Package (1)  Old Version                      Net Change')
print('')
print('stb          20260415.205329.g31c1ad374564-1   -1.86 MiB')
print('')
sys.stderr.write(':: Do you want to remove these packages? [Y/n] '); sys.stderr.flush()
sys.stdin.readline()
"#,
        );
        let mut asked = Vec::new();
        let r = execute(
            &program,
            &[],
            &[],
            &mut |h| {
                if let Heard::Asked(q) = h {
                    asked.push(q);
                }
                true
            },
            &AtomicBool::new(false),
        );
        assert_eq!(r, Ok(()));
        assert_eq!(
            asked,
            [
                Question::Proceed { packages: vec![pair("zstd", "1.6.0-2"), pair("just", "1:1.40-1")], removals: vec![pair("old", "1-1")], download: 1_572_864 },
                Question::Proceed { packages: Vec::new(), removals: vec![pair("stb", "20260415.205329.g31c1ad374564-1")], download: 0 },
            ]
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
