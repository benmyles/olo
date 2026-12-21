//! Olo Remote: runs a program on another computer and shows its windows
//! among the person's own (a prototype: docs/designs/remote-windows.md).
//!
//! An Olo app sends what it drew, which is drawn here. Of any other program,
//! `olo-outside` there sends pictures of its windows ([`show`]). Either runs
//! in a session that outlives the connection, which `olo-outside` keeps, and
//! [`running`] lists those.
//!
//! The connection is the system's `ssh` (the best of several: [`race`]),
//! so the person's keys, hosts and prompts are ssh's. (Olo's own SSH, in
//! process, is what this should use: the design note says so.)

mod agents;
mod asking;
mod following;
mod race;
mod running;
mod show;

use std::{
    process::{Command, Stdio},
    sync::{Arc, atomic::AtomicBool},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, bail};
use asking::Host;
use olo_interface::remote::Connection;
use olo_protocol::far::{HERE, host_name, valid_host};

const USAGE: &str = "Usage: olo-remote HOST PROGRAM [ARGUMENT...]
       olo-remote HOST
       olo-remote HOST --list
       olo-remote HOST --again SESSION
       olo-remote HOST --close SESSION
       olo-remote HOST --open PATH
       olo-remote HOST --follow
       olo-remote HOST --set-up
       olo-remote --tell HOST ...

Runs a program on HOST over ssh and shows its windows here: a new one each
time. HOST needs Olo's programs in ~/olo-host. The program goes on there if
the connection is lost, or if this is stopped.
With HOST alone, a window lists what is running there, to reopen or close.
--list prints the same, a line of JSON each. --again and --close take the
\"session\" that a line has.
--open runs what HOST opens PATH with, there.
--follow goes on telling what HOST has and what runs there, for Deskbar.
--set-up puts this computer's build of Olo's programs in ~/olo-host on HOST,
in place of what is there, a line of JSON each step.
--tell first says what goes wrong in a notification, not only here.
--here in place of HOST is this computer, to try it without one.";

/// `--tell` was given.
static TELLS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn main() {
    // (What a self before an exec started, its connections, ended with it.)
    olo_kit::restore::reap_inherited_except(&[]);
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let tells = args.first().is_some_and(|first| first == "--tell");
    if tells {
        args.remove(0);
        TELLS.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    if let Err(e) = run(&args) {
        eprintln!("olo-remote: {e:#}");
        if tells {
            tell(&args, &format!("{e:#}"));
        }
        std::process::exit(1);
    }
}

/// Says in a notification why what `args` ask for didn't happen: what
/// started this has no terminal to read it in.
fn tell(args: &[String], why: &str) {
    let name = host_name(args.first().map_or("", String::as_str));
    let program = args.get(1).filter(|p| !p.starts_with('-')).and_then(|p| p.rsplit('/').next());
    let title = match program {
        Some(program) => olo_kit::tr!("{} on {} ended", program, name),
        None => olo_kit::tr!("Olo Remote on {} ended", name),
    };
    let notifier = olo_kit::notify::Notifier::with_events("Olo Remote", "olo-remote", |_| {});
    notifier.show(None, olo_kit::notify::Note::new(title).body(why).kind(olo_kit::notify::NoteKind::Error));
    notifier.sync(std::time::Duration::from_secs(5));
}

fn run(args: &[String]) -> anyhow::Result<()> {
    let Some((host, rest)) = args.split_first().filter(|(host, _)| !matches!(host.as_str(), "--help" | "-h")) else {
        eprintln!("{USAGE}");
        std::process::exit(2);
    };
    if !valid_host(host) {
        bail!("{host} isn't a host\n{USAGE}");
    }
    let rest: Vec<&str> = rest.iter().map(String::as_str).collect();
    match &rest[..] {
        [] => {
            running::open(host);
            Ok(())
        }
        ["--follow"] => following::follow(host),
        ["--set-up"] => following::set_up_now(host),
        ["--list"] => {
            for r in Host::new(host).list()? {
                println!("{}", serde_json::to_string(&r)?);
            }
            Ok(())
        }
        ["--close", session] => {
            if !Host::new(host).close(session)? {
                bail!("it's still running: it may be asking something first. See it with --again {session}");
            }
            Ok(())
        }
        ["--again", session] => view(host, session.starts_with("olo-"), vec!["--again".into(), (*session).into()]),
        ["--open", path] => {
            let command = opener(host, path)?;
            start(host, &command)
        }
        [option, ..] if option.starts_with('-') => bail!("{option} isn't a program\n{USAGE}"),
        _ => start(host, &rest.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>()),
    }
}

/// Runs `command` there in a session of its own, and shows it.
fn start(host: &str, command: &[String]) -> anyhow::Result<()> {
    let program = command.first().context("nothing to run")?;
    // (The same one again, if the connection is lost before anything is
    // heard of it.)
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_micros() as u64);
    let token = format!("{:x}", now ^ u64::from(std::process::id()) << 24);
    let olo = program.rsplit('/').next().is_some_and(|name| name.starts_with("olo-"));
    view(host, olo, ["--new".to_owned(), token].into_iter().chain(command.iter().cloned()).collect())
}

/// What `host` opens `path` with, as it says.
fn opener(host: &str, path: &str) -> anyhow::Result<Vec<String>> {
    let child = plain(host, &["--plan".to_owned(), path.to_owned()])?;
    let said = child.wait_with_output()?;
    if !said.status.success() {
        let why = String::from_utf8_lossy(&said.stderr);
        bail!("{}", why.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("it couldn't be opened").trim_start_matches("olo-outside: "));
    }
    let out = String::from_utf8_lossy(&said.stdout);
    // (The last line: a shell there may say things first.)
    let command: Vec<String> = out.lines().rev().find_map(|line| serde_json::from_str(line).ok()).context("its answer wasn't understood")?;
    if command.first().is_none_or(|program| program.starts_with('-')) {
        bail!("its answer wasn't a program");
    }
    Ok(command)
}

/// Shows the windows of what `words` ask `olo-outside` for, until it ends.
fn view(host: &str, olo: bool, words: Vec<String>) -> anyhow::Result<()> {
    if !olo {
        return show::show(host, &words);
    }
    again_when_lost(host, olo_interface::remote::shown_session);
    agents::serve(agents::olo);
    let host = host.to_owned();
    olo_interface::remote::view(
        host.clone(),
        Arc::new(move |session, gone| match session {
            Some(session) => connect(&host, &["--again".to_owned(), session.to_owned()], gone),
            None => connect(&host, &words, gone),
        }),
    )
}

/// When app_server restarts in place, this program starts over as a viewer
/// of the session it showed, so its windows come back. (The program there
/// waits for it, as for any connection lost.)
fn again_when_lost(host: &str, session: fn() -> Option<String>) {
    let host = host.to_owned();
    olo_interface::on_compositor_lost(move || {
        if let Some(session) = session() {
            show_again(&host, &session);
        }
        olo_interface::quit();
    });
}

/// Becomes a viewer of `session` on `host`, as this program again; back
/// only if that couldn't be done.
pub(crate) fn show_again(host: &str, session: &str) {
    let Ok(me) = std::env::current_exe() else { return };
    let mut again = Command::new(me);
    if TELLS.load(std::sync::atomic::Ordering::Relaxed) {
        again.arg("--tell");
    }
    again.args([host, "--again", session]);
    let e = olo_xdg::exec_self(&again);
    eprintln!("olo-remote: couldn't show it again: {e}");
}

/// Runs `olo-outside` there with `words`.
fn connect(host: &str, words: &[String], gone: &AtomicBool) -> anyhow::Result<Connection> {
    if host == HERE {
        let mut child = here(words)?.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().context("couldn't start olo-outside")?;
        let (to, from) = (child.stdin.take().context("no way to it")?, child.stdout.take().context("no way from it")?);
        return Ok(Connection { child, to, from });
    }
    race::connect(host, &there(words), gone)
}

/// The same by one connection, which asks the person nothing, with what it
/// says of errors to read: for what carries little and goes on by itself.
pub(crate) fn plain(host: &str, words: &[String]) -> anyhow::Result<std::process::Child> {
    let mut command = if host == HERE { here(words)? } else { race::ssh("ssh", host, &there(words), &["-o", "BatchMode=yes"]) };
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().context("it couldn't be started")
}

fn here(words: &[String]) -> anyhow::Result<Command> {
    let mut command = Command::new(std::env::current_exe()?.with_file_name("olo-outside"));
    command.args(words);
    Ok(command)
}

fn there(words: &[String]) -> String {
    let words: Vec<String> = words.iter().map(|w| quoted(w)).collect();
    format!("exec ~/olo-host/olo-outside {}", words.join(" "))
}

/// A word as the shell at the far end takes it whole.
pub(crate) fn quoted(word: &str) -> String {
    // (Its own `~/` is for that shell to find.)
    match word.strip_prefix("~/") {
        Some(rest) => format!("~/{}", quoted(rest)),
        None => format!("'{}'", word.replace('\'', r"'\''")),
    }
}
