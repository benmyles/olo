//! What needs root and has no daemon to ask. On Fedora: a .repo file
//! written into /etc/yum.repos.d, or one taken away (DNF's daemon has no
//! call for it). On Arch: pacman run to update the system, to remove
//! packages nothing needs, and old packages taken out of its cache.
//!
//! As root: OS Updates' own program run again through pkexec
//! (`olo-updates --helper`; polkit asks for the password with Olo's
//! agent), handed one request as a JSON line on its input. A .repo
//! request is answered with one line; a pacman one with each line pacman
//! says, the bytes it has downloaded and each question it asks, then how
//! it ended. Each question's answer comes on its input as a line of its
//! own (`Down`), and its input closed early means Stop (passed on to
//! pacman only while it downloads: `olo_pacman::run::execute`). It
//! checks what it's handed itself: a .repo file's name is a plain name
//! ending .repo, its text a .repo file's (every repository saying where
//! it's from), an existing file never written over; a file taken away is
//! a .repo file directly in the folder, not a link; a package's name is
//! one pacman takes, never an option; a cached file is a package's (or
//! its signature) directly in one of pacman.conf's cache folders, not a
//! link. pacman is always /usr/bin/pacman, with pacman.conf's settings.
//!
//! Only from the person's own session at the computer, as Olo Doctor's
//! helper. `OLO_UPDATES_HELPER=direct` does it as this user instead: in
//! the folder `OLO_UPDATES_REPOS_DIR` names (tests: `dnf-fake --repos`
//! reads it), with the program `OLO_PACMAN` names under the made-up root
//! `OLO_PACMAN_ROOT`; `=off` never.

use std::{
    io::{BufRead, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

use olo_pacman::run::Heard;
use serde::{Deserialize, Serialize};

pub const REPOS_DIR: &str = "/etc/yum.repos.d";

#[derive(Debug, Serialize, Deserialize)]
enum Request {
    Write { name: String, text: String },
    Remove { path: String },
    Pacman(Pacman),
}

/// What pacman is asked to do.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Pacman {
    /// Update everything but these (`pacman -Syu --ignore`).
    Upgrade { held: Vec<String> },
    /// Remove these, and what only they needed (`pacman -Rns`).
    Remove { names: Vec<String> },
    /// Take these files out of pacman's cache.
    Clean { files: Vec<String> },
    /// Install these files of pacman's cache (`pacman -U`): older
    /// versions put back (Undo), the installed one again (Reinstall).
    Install { files: Vec<String> },
}

#[derive(Debug, Serialize, Deserialize)]
enum Reply {
    /// A line pacman said.
    Line(String),
    /// Bytes pacman has downloaded.
    Downloaded(u64),
    /// A question pacman asks: its answer is sent down (`Down`).
    Ask(olo_pacman::run::Question),
    Done(String),
    Failed(String),
}

/// What's sent to the helper after its request.
#[derive(Debug, Serialize, Deserialize)]
enum Down {
    /// The answer to the question pacman asked last.
    Answer(bool),
}

/// How a pacman request ended: the services still running a library it
/// replaced (to restart), or the bytes it freed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Ended {
    pub services: Vec<String>,
    pub freed: u64,
}

enum Way {
    Pkexec,
    Direct(Option<PathBuf>),
    Off(String),
}

fn way() -> Way {
    match std::env::var("OLO_UPDATES_HELPER").as_deref() {
        Ok("direct") => Way::Direct(std::env::var("OLO_UPDATES_REPOS_DIR").ok().filter(|d| !d.is_empty()).map(PathBuf::from)),
        Ok("off") => Way::Off("Changing the system is turned off here (OLO_UPDATES_HELPER).".into()),
        _ if olo_system::dnf::real() && std::env::var_os("OLO_PACMAN_ROOT").is_none() && olo_system::env::at_the_computer() => Way::Pkexec,
        _ => Way::Off("The system is changed only from the session at the computer.".into()),
    }
}

/// The folder repository files are written to and taken from: the
/// system's, or a test's (`OLO_UPDATES_HELPER=direct`).
pub fn repos_dir() -> PathBuf {
    match way() {
        Way::Direct(Some(dir)) => dir,
        _ => PathBuf::from(REPOS_DIR),
    }
}

/// Write `/etc/yum.repos.d/NAME` with `text`; where it went.
pub fn write_repo(name: &str, text: &str) -> Result<String, String> {
    ask(Request::Write { name: name.to_owned(), text: text.to_owned() })
}

/// Take away the .repo file at `path`.
pub fn remove_repo(path: &str) -> Result<(), String> {
    ask(Request::Remove { path: path.to_owned() }).map(|_| ())
}

fn ask(request: Request) -> Result<String, String> {
    ask_hearing(request, &mut |_| false, &AtomicBool::new(false))
}

/// Have pacman do `what`, as root: what it says and asks to `hear` (which
/// answers its questions); `stop` asks it to stop (while that's safe).
/// How it ended.
pub fn pacman(what: Pacman, hear: &mut dyn FnMut(Heard) -> bool, stop: &AtomicBool) -> Result<Ended, String> {
    let r = ask_hearing(Request::Pacman(what), hear, stop)?;
    serde_json::from_str(&r).map_err(|e| format!("The helper’s answer couldn’t be read: {e}"))
}

/// `request` carried out as root (or as a test has it), what's said and
/// asked on the way to `hear`; `stop` closes the helper's input, which it
/// takes as Stop.
fn ask_hearing(request: Request, hear: &mut dyn FnMut(Heard) -> bool, stop: &AtomicBool) -> Result<String, String> {
    match way() {
        Way::Off(why) => Err(why),
        Way::Direct(dir) => match request {
            Request::Pacman(what) => {
                let root = PathBuf::from(std::env::var_os("OLO_PACMAN_ROOT").unwrap_or_else(|| "/".into()));
                let program = std::env::var_os("OLO_PACMAN").map_or_else(|| PathBuf::from("pacman"), PathBuf::from);
                carry_out_pacman(&root, &program, what, hear, stop)
            }
            r => match dir {
                Some(dir) => carry_out(&dir, r),
                None => Err("OLO_UPDATES_HELPER=direct needs OLO_UPDATES_REPOS_DIR.".into()),
            },
        },
        Way::Pkexec => {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            // An upgrade replaced the program under us: its new self is at
            // the same path.
            let exe = PathBuf::from(exe.to_string_lossy().trim_end_matches(" (deleted)"));
            let mut child = Command::new("pkexec")
                .arg("--disable-internal-agent")
                .arg(&exe)
                .arg("--helper")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("pkexec couldn’t be started: {e}"))?;
            let mut line = serde_json::to_string(&request).map_err(|e| e.to_string())?;
            line.push('\n');
            let mut input = child.stdin.take();
            if let Some(i) = input.as_mut() {
                i.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
            }
            let (tx, rx) = mpsc::channel::<String>();
            let reader = child.stdout.take().map(|out| {
                std::thread::spawn(move || {
                    for l in std::io::BufReader::new(out).lines() {
                        let Ok(l) = l else { break };
                        if tx.send(l).is_err() {
                            break;
                        }
                    }
                })
            });
            let mut answer = None;
            loop {
                match rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(l) => match serde_json::from_str::<Reply>(l.trim()) {
                        Ok(Reply::Line(l)) => {
                            hear(Heard::Line(&l, olo_pacman::run::step(&l)));
                        }
                        Ok(Reply::Downloaded(n)) => {
                            hear(Heard::Downloaded(n));
                        }
                        Ok(Reply::Ask(q)) => {
                            // (Stopping: no, without asking.)
                            let yes = !stop.load(Ordering::Relaxed) && hear(Heard::Asked(q));
                            if let Some(i) = input.as_mut() {
                                let mut down = serde_json::to_string(&Down::Answer(yes)).unwrap_or_default();
                                down.push('\n');
                                let _ = i.write_all(down.as_bytes()).and_then(|()| i.flush());
                            }
                        }
                        Ok(end) => answer = Some(end),
                        Err(_) => {}
                    },
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
                // Stop: its input closed.
                if stop.load(Ordering::Relaxed) {
                    input = None;
                }
            }
            drop(input);
            if let Some(r) = reader {
                let _ = r.join();
            }
            let status = child.wait().map_err(|e| e.to_string())?;
            match answer {
                Some(Reply::Done(s)) => Ok(s),
                Some(Reply::Failed(e)) => Err(e),
                // pkexec: 126 refused, 127 not authorized or cancelled.
                _ if matches!(status.code(), Some(126 | 127)) => Err("Not allowed (authentication was refused or cancelled).".into()),
                _ => Err("The helper didn’t answer.".into()),
            }
        }
    }
}

/// Do what pacman is asked, under `root` (`/`: this computer) with
/// `program`, as root: what it says and asks to `hear`.
fn carry_out_pacman(root: &Path, program: &Path, what: Pacman, hear: &mut dyn FnMut(Heard) -> bool, stop: &AtomicBool) -> Result<String, String> {
    use olo_pacman::run;
    let bad = |names: &[String]| names.iter().find(|n| !run::good_name(n)).cloned();
    // (Where it downloads into: how far the download has got.)
    let cache_dirs = olo_pacman::Config::read(root).map(|c| c.cache_dirs).unwrap_or_default();
    // The services running what was replaced before pacman runs, so those
    // it leaves stale are told apart from an earlier update's (this
    // computer's only: a test's made-up Arch has no services).
    let proc = Path::new("/proc");
    let here = root == Path::new("/");
    let stale = || if here { olo_pacman::care::stale_mappings(proc) } else { Default::default() };
    let stale_since = |before| if here { olo_pacman::care::stale_since(before, proc) } else { Vec::new() };
    let ended = match what {
        Pacman::Upgrade { held } => {
            if let Some(n) = bad(&held) {
                return Err(format!("“{n}” isn’t a package’s name."));
            }
            let before = stale();
            run::execute(program, &run::upgrade_args(&held), &cache_dirs, hear, stop)?;
            Ended { services: stale_since(&before), freed: 0 }
        }
        Pacman::Remove { names } => {
            if names.is_empty() {
                return Err("Nothing to remove.".into());
            }
            if let Some(n) = bad(&names) {
                return Err(format!("“{n}” isn’t a package’s name."));
            }
            run::execute(program, &run::remove_args(&names), &cache_dirs, hear, stop)?;
            Ended::default()
        }
        Pacman::Install { files } => {
            if files.is_empty() {
                return Err("Nothing to install.".into());
            }
            let mut paths = Vec::new();
            for f in &files {
                // (A package, not its signature; there to install.)
                if f.ends_with(".sig") || !in_cache(&cache_dirs, f)? {
                    return Err(format!("{f} isn’t a package in pacman’s cache."));
                }
                paths.push(PathBuf::from(f));
            }
            let before = stale();
            run::execute(program, &run::install_args(&paths), &cache_dirs, hear, stop)?;
            Ended { services: stale_since(&before), freed: 0 }
        }
        Pacman::Clean { files } => {
            let mut freed = 0;
            for f in &files {
                if !in_cache(&cache_dirs, f)? {
                    continue;
                }
                let p = Path::new(f);
                let Ok(meta) = p.symlink_metadata() else { continue };
                std::fs::remove_file(p).map_err(|e| format!("{f}: {e}"))?;
                freed += meta.len();
                hear(Heard::Line(&format!("removed {f}"), None));
            }
            Ended { services: Vec::new(), freed }
        }
    };
    serde_json::to_string(&ended).map_err(|e| e.to_string())
}

/// Whether `f` is a package's file (or its signature) directly in one of
/// pacman's cache folders, a plain file there (never a link followed);
/// false where it's gone. Anything else is refused.
fn in_cache(cache_dirs: &[PathBuf], f: &str) -> Result<bool, String> {
    let p = Path::new(f);
    let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let package = olo_pacman::care::package_file(name.strip_suffix(".sig").unwrap_or(name)).is_some();
    if !package || !p.parent().is_some_and(|d| cache_dirs.iter().any(|c| c == d)) {
        return Err(format!("{f} isn’t a package in pacman’s cache."));
    }
    let Ok(meta) = p.symlink_metadata() else { return Ok(false) };
    if !meta.file_type().is_file() {
        return Err(format!("{f} isn’t a plain file."));
    }
    Ok(true)
}

/// Whether `name` is a plain .repo file's name.
fn good_name(name: &str) -> bool {
    name.ends_with(".repo") && name.len() <= 200 && !name.starts_with('.') && name.chars().all(|c| c.is_ascii_alphanumeric() || "._:+-@".contains(c))
}

/// Do what's asked, in `dir`.
fn carry_out(dir: &Path, request: Request) -> Result<String, String> {
    match request {
        Request::Pacman(_) => Err("Not a repository’s request.".into()),
        Request::Write { name, text } => {
            if !good_name(&name) {
                return Err(format!("“{name}” isn’t a .repo file’s name."));
            }
            crate::repos::parse_repo_file(&text)?;
            let path = dir.join(&name);
            if path.symlink_metadata().is_ok() {
                return Err(format!("{} is there already.", path.display()));
            }
            let tmp = dir.join(format!(".{name}.olo-new"));
            {
                use std::os::unix::fs::OpenOptionsExt;
                let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o644).open(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
                f.write_all(text.as_bytes()).and_then(|()| f.sync_all()).map_err(|e| {
                    let _ = std::fs::remove_file(&tmp);
                    format!("{}: {e}", tmp.display())
                })?;
            }
            std::fs::rename(&tmp, &path).map_err(|e| {
                let _ = std::fs::remove_file(&tmp);
                format!("{}: {e}", path.display())
            })?;
            Ok(path.display().to_string())
        }
        Request::Remove { path } => {
            let p = Path::new(&path);
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            if p.parent() != Some(dir) || !good_name(name) {
                return Err(format!("{path} isn’t a .repo file in {}.", dir.display()));
            }
            let meta = p.symlink_metadata().map_err(|e| format!("{path}: {e}"))?;
            if !meta.file_type().is_file() {
                return Err(format!("{path} isn’t a plain file."));
            }
            std::fs::remove_file(p).map_err(|e| format!("{path}: {e}"))?;
            Ok(path)
        }
    }
}

/// `olo-updates --helper`: one request on its input, as root, answered
/// (a pacman one line by line, its questions' answers read from its
/// input; its input closing is Stop).
pub fn serve() -> std::process::ExitCode {
    let mut line = String::new();
    let mut input = std::io::BufReader::new(std::io::stdin());
    if input.read_line(&mut line).is_err() {
        return std::process::ExitCode::FAILURE;
    }
    let send = |r: &Reply| {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{}", serde_json::to_string(r).unwrap_or_default());
        let _ = out.flush();
    };
    let result = match serde_json::from_str::<Request>(line.trim()) {
        Ok(Request::Pacman(what)) => {
            let stop = Arc::new(AtomicBool::new(false));
            let s = stop.clone();
            let (answers, answered) = mpsc::channel::<bool>();
            std::thread::spawn(move || {
                let mut line = String::new();
                while matches!(input.read_line(&mut line), Ok(n) if n > 0) {
                    if let Ok(Down::Answer(yes)) = serde_json::from_str(line.trim())
                        && answers.send(yes).is_err()
                    {
                        break;
                    }
                    line.clear();
                }
                // (Closed: Stop, and no to a question being asked.)
                s.store(true, Ordering::Relaxed);
            });
            carry_out_pacman(
                Path::new("/"),
                Path::new("/usr/bin/pacman"),
                what,
                &mut |h| match h {
                    Heard::Line(l, _) => {
                        send(&Reply::Line(l.to_owned()));
                        false
                    }
                    Heard::Downloaded(n) => {
                        send(&Reply::Downloaded(n));
                        false
                    }
                    Heard::Asked(q) => {
                        send(&Reply::Ask(q));
                        answered.recv().unwrap_or(false)
                    }
                },
                &stop,
            )
        }
        Ok(r) => carry_out(Path::new(REPOS_DIR), r),
        Err(e) => Err(format!("Not a request: {e}")),
    };
    send(&match result {
        Ok(s) => Reply::Done(s),
        Err(e) => Reply::Failed(e),
    });
    std::process::ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_repo_files_in_their_folder() {
        // (Beside the test's program, on disk: never /tmp, which is RAM.)
        let dir = std::env::current_exe().unwrap().parent().unwrap().join(format!("olo-updates-helper-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let text = "[olo]\nname=Olo\nbaseurl=https://example.org/\n";
        let path = carry_out(&dir, Request::Write { name: "olo.repo".into(), text: text.into() }).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        assert!(carry_out(&dir, Request::Write { name: "olo.repo".into(), text: text.into() }).is_err(), "never written over");
        assert!(carry_out(&dir, Request::Write { name: "../passwd.repo".into(), text: text.into() }).is_err());
        assert!(carry_out(&dir, Request::Write { name: "x.conf".into(), text: text.into() }).is_err());
        assert!(carry_out(&dir, Request::Write { name: "bad.repo".into(), text: "<html>".into() }).is_err());
        assert!(carry_out(&dir, Request::Remove { path: "/etc/passwd".into() }).is_err());
        carry_out(&dir, Request::Remove { path }).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What the helper runs as root for pacman, checked first: no option
    /// passed off as a package's name, no file outside pacman's cache (or
    /// not a package's) taken away, a link never followed; a good request
    /// runs pacman with the update's arguments and says its lines.
    #[test]
    fn pacman_requests_are_checked() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = std::env::current_exe().unwrap().parent().unwrap().join(format!("olo-updates-pacman-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("etc")).unwrap();
        std::fs::create_dir_all(root.join("var/cache/pacman/pkg")).unwrap();
        std::fs::write(root.join("etc/pacman.conf"), "[options]\n[core]\n").unwrap();
        let args = root.join("args");
        let program = root.join("pacman");
        std::fs::write(&program, format!("#!/bin/sh\necho \"$*\" > {}\necho 'upgrading bash...'\n", args.display())).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let stop = AtomicBool::new(false);
        let run = |what: Pacman| {
            let mut lines = Vec::new();
            let r = carry_out_pacman(
                &root,
                &program,
                what,
                &mut |h| {
                    if let Heard::Line(l, _) = h {
                        lines.push(l.to_owned());
                    }
                    false
                },
                &stop,
            );
            (r, lines)
        };
        let (r, _) = run(Pacman::Upgrade { held: vec!["--root=/tmp".into()] });
        assert!(r.is_err(), "an option as a name");
        let (r, _) = run(Pacman::Remove { names: vec!["-Syu".into()] });
        assert!(r.is_err());
        let (r, lines) = run(Pacman::Upgrade { held: vec!["linux-zen".into()] });
        assert_eq!(serde_json::from_str::<Ended>(&r.unwrap()).unwrap(), Ended::default());
        assert_eq!(lines, ["upgrading bash..."]);
        assert_eq!(std::fs::read_to_string(&args).unwrap().trim(), "-Syu --noprogressbar --color never --ignore linux-zen");
        // The cache: a package's file in it goes; anything else is refused.
        let cache = root.join("var/cache/pacman/pkg");
        std::fs::write(cache.join("bash-5.2-1-x86_64.pkg.tar.zst"), "12345").unwrap();
        std::fs::write(cache.join("notes.txt"), "keep").unwrap();
        std::os::unix::fs::symlink(&args, cache.join("evil-1-1-x86_64.pkg.tar.zst")).unwrap();
        let path = |n: &str| cache.join(n).display().to_string();
        assert!(run(Pacman::Clean { files: vec![path("notes.txt")] }).0.is_err());
        assert!(run(Pacman::Clean { files: vec![args.display().to_string()] }).0.is_err());
        assert!(run(Pacman::Clean { files: vec![path("evil-1-1-x86_64.pkg.tar.zst")] }).0.is_err(), "a link");
        assert!(args.exists());
        // Installing from the cache (Undo, Reinstall): only its packages,
        // never a file elsewhere, a link or a signature.
        std::fs::write(cache.join("bash-5.2-1-x86_64.pkg.tar.zst.sig"), "sig").unwrap();
        for f in [args.display().to_string(), path("evil-1-1-x86_64.pkg.tar.zst"), path("bash-5.2-1-x86_64.pkg.tar.zst.sig"), path("gone-1-1-x86_64.pkg.tar.zst")] {
            assert!(run(Pacman::Install { files: vec![f.clone()] }).0.is_err(), "{f}");
        }
        assert!(run(Pacman::Install { files: vec![] }).0.is_err());
        assert!(run(Pacman::Install { files: vec![path("bash-5.2-1-x86_64.pkg.tar.zst")] }).0.is_ok());
        assert_eq!(std::fs::read_to_string(&args).unwrap().trim(), format!("-U --noprogressbar --color never {}", path("bash-5.2-1-x86_64.pkg.tar.zst")));
        let (r, _) = run(Pacman::Clean { files: vec![path("bash-5.2-1-x86_64.pkg.tar.zst")] });
        assert_eq!(serde_json::from_str::<Ended>(&r.unwrap()).unwrap().freed, 5);
        assert!(!cache.join("bash-5.2-1-x86_64.pkg.tar.zst").exists() && cache.join("notes.txt").exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
