//! Workspaces that are another computer (docs/designs/remote-workspaces.md):
//! which computer a workspace belongs to, and how a window says where its
//! program runs.

use serde::{Deserialize, Serialize};

/// The word of a window's tag (xdg-toplevel-tag) that says which computer
/// its program runs on, before the computer's name.
const WORD: &str = "remote:";

/// What stands for this computer, to try all of this without another one.
pub const HERE: &str = "--here";

/// A workspace (counting from 0) of a display (its `OutputInfo::key`) that
/// belongs to another computer, as ssh names it ("me@build.example.com").
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceHost {
    pub workspace: u32,
    pub display: String,
    pub host: String,
}

/// Whether `host` can be given to ssh: one word, and not an option of its.
/// The socket on which program `pid` answers agents (what its windows
/// show, its menus: `olo_kit::commands`). A program whose windows show on
/// another computer answers on its own there, and its viewer here on the
/// viewer's, by asking it.
pub fn agent_socket(pid: u32) -> std::path::PathBuf {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from).unwrap_or_else(std::env::temp_dir);
    runtime.join(format!("olo-menus-{pid}.sock"))
}

pub fn valid_host(host: &str) -> bool {
    host == HERE || (!host.is_empty() && host.len() <= 255 && !host.starts_with('-') && !host.contains(|c: char| c.is_whitespace() || c.is_control()))
}

/// What to call the computer `host`: its name alone ("build"), or its
/// address.
pub fn host_name(host: &str) -> &str {
    if host == HERE {
        return "this computer";
    }
    let host = host.rsplit('@').next().unwrap_or(host);
    let address = host.contains(':') || host.chars().all(|c| c.is_ascii_digit() || c == '.');
    if address { host } else { host.split('.').next().filter(|first| !first.is_empty()).unwrap_or(host) }
}

/// `tag` with the word that says its window's program runs on `host`.
pub fn tag(tag: Option<&str>, host: &str) -> String {
    let others = tag.unwrap_or_default().split_whitespace().filter(|word| !word.starts_with(WORD));
    others.map(str::to_owned).chain([format!("{WORD}{host}")]).collect::<Vec<_>>().join(" ")
}

/// The computer that a window's tag says its program runs on.
pub fn tagged(tag: &str) -> Option<&str> {
    tag.split_whitespace().find_map(|word| word.strip_prefix(WORD)).filter(|host| valid_host(host))
}

/// The computer that `display`'s workspace belongs to; None is this one.
pub fn host_of<'a>(hosts: &'a [WorkspaceHost], workspace: u32, display: &str) -> Option<&'a str> {
    hosts.iter().find(|h| h.workspace == workspace && h.display == display).map(|h| h.host.as_str())
}

/// A workspace's name, as [`crate::workspace_name`], or its computer's after
/// its number: "3: build", "D1 3: build".
pub fn workspace_name(display: Option<i32>, index: u32, host: Option<&str>) -> String {
    let Some(host) = host else { return crate::workspace_name(display, index) };
    let display = display.map(|d| format!("{} ", crate::display_label(d))).unwrap_or_default();
    format!("{display}{}: {}", index + 1, host_name(host))
}

/// An application installed on another computer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct App {
    /// Its program's file name for one of Olo's, else its desktop entry's.
    pub id: String,
    pub name: String,
    pub icon: String,
    pub categories: Vec<String>,
    /// What starts it, a word each.
    pub command: Vec<String>,
}

/// A file or folder in another computer's desktop folder (`~/Desktop`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FarFile {
    pub name: String,
    pub dir: bool,
    pub size: u64,
    /// Its permission bits (`st_mode`).
    pub mode: u32,
    /// When it last changed, in seconds since 1970.
    pub modified: Option<u64>,
}

/// What this computer last heard of another that a workspace belongs to,
/// from its follower (`olo-remote HOST --follow`, which Deskbar runs). The
/// follower keeps it on disk ([`described`]), so that the command palette
/// and the desktop show that computer's applications and desktop folder
/// without connections of their own.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Described {
    /// Whether the follower is connected to it now.
    pub up: bool,
    pub apps: Vec<App>,
    /// Its home folder.
    pub home: String,
    /// What its desktop folder holds, by name.
    pub desktop: Vec<FarFile>,
}

/// The folder of every computer's [`Described`].
pub fn described_folder() -> std::path::PathBuf {
    olo_xdg::cache_dir().join("computers")
}

/// Where `host`'s [`Described`] is kept: its name, with anything a path
/// could trip on written as `%XX`.
pub fn described_path(host: &str) -> std::path::PathBuf {
    let mut name = String::new();
    for b in host.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'.' | b'-' | b'_' | b'@' if !(name.is_empty() && b == b'.') => name.push(b as char),
            _ => name.push_str(&format!("%{b:02X}")),
        }
    }
    described_folder().join(format!("{name}.json"))
}

/// What the follower of `host` last said of it, if one has.
pub fn described(host: &str) -> Option<Described> {
    serde_json::from_slice(&std::fs::read(described_path(host)).ok()?).ok()
}

/// Keeps `what` as what's known of `host`, whole or not at all.
pub fn describe(host: &str, what: &Described) -> std::io::Result<()> {
    let path = described_path(host);
    std::fs::create_dir_all(described_folder())?;
    let new = path.with_extension(format!("json.{}", std::process::id()));
    std::fs::write(&new, serde_json::to_vec(what).map_err(std::io::Error::other)?)?;
    std::fs::rename(&new, &path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A window tagged by a program can't name an option of ssh's, nor lose
    /// the other words its tag had.
    #[test]
    fn a_tag_names_a_host_and_nothing_else() {
        let said = tag(Some("floating remote:old"), "me@build.example.com");
        assert_eq!(said, "floating remote:me@build.example.com");
        assert_eq!(tagged(&said), Some("me@build.example.com"));
        assert_eq!(tagged("remote:-oProxyCommand=x"), None);
        assert_eq!(tagged("floating"), None);
    }

    #[test]
    fn a_computer_is_called_by_its_name_or_its_whole_address() {
        for (host, name) in [("me@build.example.com", "build"), ("build", "build"), ("me@10.0.0.7", "10.0.0.7"), ("fe80::1", "fe80::1")] {
            assert_eq!(host_name(host), name);
        }
    }

    /// Two computers' descriptions never share a file, and none is kept
    /// outside the folder of them, whatever ssh calls the computer.
    #[test]
    fn each_computer_is_described_in_a_file_of_its_own() {
        let folder = described_folder();
        let paths: Vec<_> = ["me@build", "me@build:22", "me/../build", "..", "build"].iter().map(|h| described_path(h)).collect();
        for (i, path) in paths.iter().enumerate() {
            assert_eq!(path.parent(), Some(folder.as_path()), "{path:?}");
            assert!(paths[..i].iter().all(|other| other != path), "{path:?}");
        }
    }
}
