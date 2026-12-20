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

mod asking;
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

const USAGE: &str = "Usage: olo-remote HOST PROGRAM [ARGUMENT...]
       olo-remote HOST
       olo-remote HOST --list
       olo-remote HOST --again SESSION
       olo-remote HOST --close SESSION

Runs a program on HOST over ssh and shows its windows here: a new one each
time. HOST needs Olo's programs in ~/olo-host. The program goes on there if
the connection is lost, or if this is stopped.
With HOST alone, a window lists what is running there, to reopen or close.
--list prints the same, a line of JSON each. --again and --close take the
\"session\" that a line has.
--here in place of HOST is this computer, to try it without one.";

fn main() {
    if let Err(e) = run() {
        eprintln!("olo-remote: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some((host, rest)) = args.split_first().filter(|(host, _)| !matches!(host.as_str(), "--help" | "-h")) else {
        eprintln!("{USAGE}");
        std::process::exit(2);
    };
    if host.starts_with('-') && host != "--here" {
        bail!("{host} isn't a host\n{USAGE}");
    }
    let rest: Vec<&str> = rest.iter().map(String::as_str).collect();
    match &rest[..] {
        [] => {
            running::open(host);
            Ok(())
        }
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
        [option, ..] if option.starts_with('-') => bail!("{option} isn't a program\n{USAGE}"),
        [program, ..] => {
            // (The same one again, if the connection is lost before
            // anything is heard of it.)
            let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_micros() as u64);
            let token = format!("{:x}", now ^ u64::from(std::process::id()) << 24);
            let olo = program.rsplit('/').next().is_some_and(|name| name.starts_with("olo-"));
            view(host, olo, ["--new", &token].into_iter().chain(rest.iter().copied()).map(str::to_owned).collect())
        }
    }
}

/// What HOST is called to the person.
fn place(host: &str) -> &str {
    if host == "--here" { "this computer" } else { host.rsplit('@').next().unwrap_or(host) }
}

/// Shows the windows of what `words` ask `olo-outside` for, until it ends.
fn view(host: &str, olo: bool, words: Vec<String>) -> anyhow::Result<()> {
    if !olo {
        return show::show(host, &words);
    }
    let (at, host) = (place(host).to_owned(), host.to_owned());
    olo_interface::remote::view(
        at,
        Arc::new(move |session, gone| match session {
            Some(session) => connect(&host, &["--again".to_owned(), session.to_owned()], gone),
            None => connect(&host, &words, gone),
        }),
    )
}

/// Runs `olo-outside` there with `words`.
fn connect(host: &str, words: &[String], gone: &AtomicBool) -> anyhow::Result<Connection> {
    if host == "--here" {
        let mut child = Command::new(std::env::current_exe()?.with_file_name("olo-outside")).args(words).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().context("couldn't start olo-outside")?;
        let (to, from) = (child.stdin.take().context("no way to it")?, child.stdout.take().context("no way from it")?);
        return Ok(Connection { child, to, from });
    }
    let there: Vec<String> = words.iter().map(|w| quoted(w)).collect();
    race::connect(host, &format!("exec ~/olo-host/olo-outside {}", there.join(" ")), gone)
}

/// A word as the shell at the far end takes it whole.
fn quoted(word: &str) -> String {
    // (Its own `~/` is for that shell to find.)
    match word.strip_prefix("~/") {
        Some(rest) => format!("~/{}", quoted(rest)),
        None => format!("'{}'", word.replace('\'', r"'\''")),
    }
}
