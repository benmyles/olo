//! A report as GitHub is given it, and the issues already there that are
//! like it.

use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

use serde_json::Value;

use crate::github::Item;

/// The longest backtrace sent: GitHub takes 65,536 characters in all.
const BACKTRACE: usize = 20_000;
/// The longest title made, in characters.
const TITLE: usize = 90;

/// What a program left when it crashed (`olo_crash`).
#[derive(Clone, Debug, PartialEq)]
pub struct Crash {
    pub file: String,
    pub program: String,
    /// Milliseconds since 1970.
    pub at_ms: u64,
    pub what: String,
    pub place: String,
    pub thread: String,
    pub backtrace: String,
}

impl Crash {
    /// What a person calls the program.
    pub fn name(&self) -> &str {
        olo_xdg::apps::OUR_APPS.iter().find(|(bin, _, _)| *bin == self.program).map_or(&self.program, |(_, name, _)| name)
    }
}

fn crash(path: &Path) -> Option<Crash> {
    let file = path.file_name()?.to_str()?.to_owned();
    if file.starts_with('.') || !file.ends_with(".json") {
        return None;
    }
    let v: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    let text = |key: &str| v[key].as_str().unwrap_or_default().to_owned();
    let what = if v["kind"] == "signal" { format!("{} {}", text("signal"), text("address")).trim().to_owned() } else { text("message") };
    Some(Crash { file, program: text("program"), at_ms: v["at_ms"].as_u64()?, what, place: text("place"), thread: text("thread"), backtrace: text("backtrace") })
}

/// The crash reports in `dir`, the latest first, twenty at most.
pub fn crashes(dir: &Path) -> Vec<Crash> {
    let mut all: Vec<Crash> = std::fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| crash(&e.path())).collect();
    all.sort_by_key(|c| std::cmp::Reverse(c.at_ms));
    all.truncate(20);
    all
}

/// Olo's version and the system under it, a line each.
pub fn system() -> String {
    let read = |p: &str| std::fs::read_to_string(p).unwrap_or_default();
    let installed = std::env::current_exe().ok().and_then(|exe| std::fs::read_to_string(exe.parent()?.parent()?.join("share/olo/version")).ok());
    let olo = installed.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()).unwrap_or_else(|| format!("{} (built from source)", env!("CARGO_PKG_VERSION")));
    let release = read("/etc/os-release");
    let os = release.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=")).map_or("unknown", |v| v.trim_matches('"'));
    format!("- Olo: {olo}\n- System: {os}\n- Kernel: {} ({})", read("/proc/sys/kernel/osrelease").trim(), std::env::consts::ARCH)
}

/// `text` with the home folder as `~`: its path has the account's name.
fn without_home(text: &str, home: &str) -> String {
    let home = home.trim_end_matches('/');
    if home.len() < 2 {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(home) {
        let after = &rest[at + home.len()..];
        // (`/home/sam` in `/home/samuel` is another folder.)
        let whole = !after.starts_with(|c: char| c.is_alphanumeric() || "-_.".contains(c));
        out.push_str(&rest[..at]);
        out.push_str(if whole { "~" } else { home });
        rest = after;
    }
    out + rest
}

/// A block of code no backquotes inside `text` can end.
fn fenced(text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}text\n{}\n{fence}", text.trim_end())
}

/// The issue's text.
pub fn markdown(what: &str, crash: Option<&Crash>, system: Option<&str>, home: &str) -> String {
    let mut out = what.trim().to_owned();
    if let Some(c) = crash {
        let when = chrono::DateTime::from_timestamp_millis(c.at_ms as i64).map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string()).unwrap_or_default();
        let mut said = format!("{} ({}), {when}\n{}", c.name(), c.program, c.what);
        if !c.place.is_empty() {
            said += &format!("\nat {}", c.place);
        }
        if !c.thread.is_empty() {
            said += &format!("\nthread: {}", c.thread);
        }
        out += &format!("\n\n### Crash\n\n{}", fenced(&without_home(&said, home)));
        if !c.backtrace.trim().is_empty() {
            let trace: String = c.backtrace.chars().take(BACKTRACE).collect();
            out += &format!("\n\n<details><summary>Backtrace</summary>\n\n{}\n\n</details>", fenced(&without_home(&trace, home)));
        }
    }
    if let Some(system) = system {
        out += &format!("\n\n### System\n\n{system}");
    }
    out.trim().to_owned()
}

/// A title from what was written: its first sentence, or as much of it
/// as fits.
pub fn title(what: &str) -> String {
    let line = what.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    let end = line.match_indices(['.', '?', '!']).map(|(i, _)| i).find(|i| line[i + 1..].starts_with(' '));
    let first = end.map_or(line, |i| &line[..=i]);
    let first = first.strip_suffix('.').unwrap_or(first);
    if first.chars().count() <= TITLE {
        return first.to_owned();
    }
    let cut: String = first.chars().take(TITLE).collect();
    let cut = cut.rsplit_once(' ').map_or(cut.as_str(), |(words, _)| words);
    format!("{}…", cut.trim_end_matches([',', ';', ':']))
}

/// Words that say nothing of what an issue is about.
const COMMON: &[&str] = &[
    "the", "and", "for", "with", "when", "from", "that", "this", "its", "not", "are", "was", "can", "has", "have", "into", "olo", "idea", "bug", "feature", "add", "please", "should", "would", "does",
    "doesn", "don", "isn", "after", "under", "over", "some", "all", "one",
];

fn words(title: &str) -> HashSet<String> {
    // ("windows" and "window" are one word here.)
    title
        .split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .filter(|w| w.chars().count() > 2 && !COMMON.contains(&w.as_str()))
        .map(|w| w.strip_suffix('s').map_or(w.clone(), str::to_owned))
        .collect()
}

/// Up to three of `issues` whose titles share the most with `title`, a
/// word few titles have counting for more.
pub fn similar(title: &str, issues: &[Item]) -> Vec<Item> {
    let wanted = words(title);
    if wanted.is_empty() {
        return Vec::new();
    }
    let theirs: Vec<HashSet<String>> = issues.iter().map(|i| words(&i.title)).collect();
    let mut titles: HashMap<&str, f32> = HashMap::new();
    for w in theirs.iter().flatten() {
        *titles.entry(w).or_default() += 1.0;
    }
    let mut found: Vec<(f32, &Item)> = issues
        .iter()
        .zip(&theirs)
        .filter_map(|(i, t)| {
            let shared: Vec<&String> = wanted.intersection(t).collect();
            let enough = shared.len() >= 2 || (shared.len() == 1 && wanted.len() <= 2);
            enough.then(|| (shared.iter().map(|w| 1.0 / titles[w.as_str()]).sum::<f32>() + shared.len() as f32, i))
        })
        .collect();
    found.sort_by(|a, b| b.0.total_cmp(&a.0));
    found.into_iter().take(3).map(|(_, i)| i.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is posted is public for good: the account's name must not go
    /// with a crash, and a crash's own text must not break out of its
    /// block.
    #[test]
    fn a_crash_is_told_without_the_home_folder() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("olo-viewer-9-2000.json"),
            r#"{"program":"olo-viewer","at_ms":2000,"kind":"panic","thread":"main","message":"no /home/sam/a.png ``` here","place":"/home/sam/src/olo/x.rs:1:2","backtrace":"0: /home/sam/.cargo/x\n1: /home/samuel/y"}"#,
        )
        .unwrap();
        std::fs::write(dir.path().join(".olo-viewer-1-1.json"), "{").unwrap();
        let all = crashes(dir.path());
        assert_eq!(all.len(), 1, "one half written is passed over");
        let text = markdown("It closed.", Some(&all[0]), Some("- Olo: 1"), "/home/sam");
        assert!(text.starts_with("It closed.\n\n### Crash\n\n````text\nViewer (olo-viewer), 1970-01-01 00:00 UTC\nno ~/a.png ``` here\nat ~/src/olo/x.rs:1:2"), "{text}");
        assert!(text.contains("0: ~/.cargo/x\n1: /home/samuel/y"), "another account's folder is left as it is: {text}");
        assert!(text.ends_with("### System\n\n- Olo: 1"), "{text}");
    }

    /// An issue already there is offered, and one that shares only a
    /// common word isn't.
    #[test]
    fn issues_like_it_are_found() {
        let issues = crate::demo::issues();
        let found = similar("Deskbar clock has a wide gap", &issues);
        assert_eq!(found.first().map(|i| i.number), Some(63), "{found:?}");
        assert!(similar("A window’s tab flickers green at night", &issues).is_empty(), "one word of many");
        assert!(similar("", &issues).is_empty());
    }

    /// There is one box to write in: the title comes out of it.
    #[test]
    fn a_title_is_the_first_sentence() {
        assert_eq!(title("\n  The clock in v1.5 is wrong. It shows noon.\nAlways."), "The clock in v1.5 is wrong");
        assert_eq!(title("Can Tracker show sizes? I need them"), "Can Tracker show sizes?");
        let long = title(&"wörd ".repeat(60));
        assert!(long.chars().count() <= 91 && long.ends_with("wörd…"), "{long}");
        assert_eq!(title(" \n"), "");
    }
}
