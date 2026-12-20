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
}
