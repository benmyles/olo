//! Contribute: report a bug in Olo or ask for a feature, and follow the
//! issues and pull requests you have opened.
//!
//! - github.rs: what GitHub is asked (the repository's issues, yours, a
//!   new one) and how Olo's labels are read as a status.
//! - report.rs: a report as the Markdown GitHub is given, a crash's
//!   details with the home folder taken out, and the issues like it.
//! - work.rs: a worktree of your copy of Olo, and your coding agent
//!   started there with the report, in Terminal, Rex or Armada.
//! - view.rs: the window: Report (written, then posted as an issue or
//!   handed to your agent, read through first either way) and My Work.
//!
//! `olo-contribute --list` prints your issues and pull requests as JSON,
//! with no window, for agents and scripts. `OLO_CONTRIBUTE_REPO` names
//! another repository (`owner/name`); `OLO_CONTRIBUTE_DEMO=1` shows
//! made-up work and connects to nothing.

mod demo;
mod github;
#[cfg(test)]
mod lint;
mod report;
mod view;
mod work;

use olo_kit::instance::{self, Launch};

const APP_ID: &str = "olo.contribute";

fn main() -> std::process::ExitCode {
    olo_crash::install();
    let given: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if given.first().is_some_and(|a| a == work::RUN) {
        eprintln!("olo-contribute: {}", work::in_a_shell(&given[1..]));
        return std::process::ExitCode::FAILURE;
    }
    let args: Vec<String> = given.iter().map(|a| a.to_string_lossy().into_owned()).collect();
    if args.first().is_some_and(|a| a == "--list") {
        return match github::Client::new().and_then(|c| c.mine()) {
            Ok(items) => {
                println!("{}", serde_json::to_string_pretty(&items).unwrap_or_default());
                std::process::ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("olo-contribute: {e}");
                std::process::ExitCode::FAILURE
            }
        };
    }
    if instance::forward(APP_ID, &args) {
        return std::process::ExitCode::SUCCESS;
    }
    olo_kit::run(APP_ID, |app| {
        let window = olo_kit::open_window(view::options(), view::Contribute::new);
        instance::listen(APP_ID, olo_kit::proxy());
        olo_kit::message_handler(app, move |message, _| {
            if message.is::<Launch>() {
                olo_kit::raise(Some(&window));
            }
        });
    });
    std::process::ExitCode::SUCCESS
}
