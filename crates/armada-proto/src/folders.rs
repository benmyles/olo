//! A host's home, as a person's file manager in Olo Agent Armada sees it: its folders
//! listed, an item looked at, the folders shown followed as they change.
//!
//! One stream a connection of the app's to a host, opened as the other streams are: a
//! connection to the daemon's socket says `FOLDERS {"user":…}` first ([`FolderHeader`]);
//! over QUIC the stream says `AUTH TOKEN FOLDERS` and the header on the next line; over SSH,
//! `olo-armadad stdio-bridge --mode folders` reads the header first. Either way the bridge
//! puts the person it knows in the header, whatever the app said. Then JSON lines both ways:
//! the app's [`FolderAsk`]s, each with an id of its own, and the daemon's [`FolderSaid`]s,
//! the first a [`FolderSaid::Hello`].
//!
//! A person's alone: an agent's socket is refused the stream, in words (an agent reads and
//! writes the host's files as itself, with its own tools). Every path is relative to the
//! home of the host's account (`""` is home itself), and nothing outside it is listed,
//! looked at or read: a link leading out of home is shown as a link, its target said, and
//! never followed. A file's bytes come on a file's stream of their own
//! ([`crate::files::FileAsk::HomeGet`]), so a big one never holds up a listing.
//!
//! Every line the app sends is read within bounds ([`MAX_ASK`], [`MAX_NAME`], [`MAX_PATH`],
//! [`MAX_FOLLOWED`]); one past them is answered in words and the stream goes on. Nothing is
//! said while nothing changes.

use serde::{Deserialize, Serialize};

use crate::UserIdentity;

/// What a connection to the daemon's socket says first to open the stream.
pub const FOLDERS_HEADER: &str = "FOLDERS";
/// The longest line the app may send, header and asks alike.
pub const MAX_ASK: usize = 64 * 1024;
/// The longest name a path's part may have, in bytes (as Linux's file systems allow).
pub const MAX_NAME: usize = 255;
/// The longest path an ask may name, in bytes.
pub const MAX_PATH: usize = 4096;
/// The most items one [`FolderSaid::Items`] line carries; a folder with more comes in more
/// lines, and all of it comes.
pub const PAGE: usize = 2000;
/// How long a line of items grows before it is sent, whatever its count (a page of long
/// names and links' targets stays a line the app reads in one go).
pub const PAGE_BYTES: usize = 256 * 1024;
/// The longest line the daemon sends ([`PAGE_BYTES`], and one item more): what the app
/// reads at most.
pub const MAX_SAID: usize = PAGE_BYTES + 2 * (MAX_PATH + MAX_NAME) + 4096;
/// The most folders a stream follows at once ([`FolderAsk::Follow`]).
pub const MAX_FOLLOWED: usize = 256;
/// The most listings and lookings-at a stream runs at once; one more waits for one to end.
pub const MAX_AT_ONCE: usize = 4;

/// The first line of the stream, after [`FOLDERS_HEADER`].
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct FolderHeader {
    /// Who asks, as the bridge it came through knows them (never the app's own word over
    /// QUIC or SSH: the bridge puts its own here).
    #[serde(default)]
    pub user: Option<UserIdentity>,
}

/// What the app asks on the stream.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "ask", rename_all = "snake_case")]
pub enum FolderAsk {
    /// The items of folder `dir`: [`FolderSaid::Items`] as they are read, then
    /// [`FolderSaid::Listed`]; or [`FolderSaid::Refused`]. `hidden`: names beginning with a
    /// dot too.
    List {
        id: u64,
        dir: String,
        #[serde(default)]
        hidden: bool,
    },
    /// What is at `path`: [`FolderSaid::Info`] (with no item where nothing is there), or
    /// [`FolderSaid::Refused`].
    Stat { id: u64, path: String },
    /// Follow these folders from now on, instead of those before (none: follow nothing).
    /// What changes in them comes as [`FolderSaid::Changed`].
    Follow { dirs: Vec<String> },
    /// Stop ask `id` (a listing of a folder the person left): nothing more is said of it.
    Cancel { id: u64 },
}

/// What the daemon says on the stream.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "said", rename_all = "snake_case")]
pub enum FolderSaid {
    /// The stream's first line: the home's path as the host has it (what a link's full
    /// target is read against, and a full path typed is), and the host's own name.
    Hello { home: String, host: String },
    /// Some of a folder's items, read so far.
    Items { id: u64, items: Vec<FolderItem> },
    /// All of the folder's items have come: `dir` as it was found (relative to home, its
    /// links inside home followed), its file system's room left, and how many there were.
    Listed {
        id: u64,
        dir: String,
        #[serde(default)]
        free_bytes: Option<u64>,
        count: u64,
    },
    /// What is at the path asked (`path` as it was found); `item`: none where nothing is.
    Info {
        id: u64,
        path: String,
        #[serde(default)]
        item: Option<FolderItem>,
    },
    /// What changed in a folder followed: items that came or changed, the names of those
    /// gone; `relist`: too much to say, or the folder itself changed: list it again.
    Changed {
        dir: String,
        #[serde(default)]
        items: Vec<FolderItem>,
        #[serde(default)]
        gone: Vec<String>,
        #[serde(default)]
        relist: bool,
    },
    /// Ask `id` refused (none: a line that wasn't an ask), in words, with a code.
    Refused {
        #[serde(default)]
        id: Option<u64>,
        code: String,
        words: String,
    },
}

/// What an item is, as the file manager shows it. A link inside home is what it leads to
/// (with [`FolderItem::link`] said); one leading out of home, or to nothing, is said so.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    Folder,
    #[default]
    File,
    /// A device (a disk, a terminal): listed, never read.
    Device,
    Socket,
    /// A named pipe: listed, never read (a read could wait for ever).
    Pipe,
    /// A link to something that isn't there.
    Broken,
    /// A link leading out of home (by a full path elsewhere, or by `..`): shown, never
    /// followed.
    Out,
    /// Something this build doesn't know.
    #[serde(other)]
    Other,
}

/// One item of a folder.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderItem {
    /// Its name, as text (a name that isn't UTF-8 has its odd bytes replaced: [`Self::raw`]
    /// keeps them).
    pub name: String,
    /// The name's own bytes, where they aren't UTF-8.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<Vec<u8>>,
    pub kind: ItemKind,
    /// Its size in bytes (a folder's: 0).
    #[serde(default)]
    pub size: u64,
    /// When it was last changed, in milliseconds since 1970.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_ms: Option<i64>,
    /// Its permission bits and type, as `st_mode`.
    #[serde(default)]
    pub mode: u32,
    /// Where it leads, as the link says, when it is a link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

impl FolderItem {
    /// Whether it is a folder (or a link inside home to one).
    pub fn is_folder(&self) -> bool {
        self.kind == ItemKind::Folder
    }
}

/// `path` (a path asked, as the app has it: `~`, `~/a/b`, `a/b` or a full path) as the
/// stream names it, relative to `home` (`""` for home itself); none where it is plainly
/// elsewhere (a full path outside `home`). `..` parts are kept: what they lead to is the
/// daemon's to find, and refuse where it leaves home.
pub fn relative_to_home(path: &str, home: &str) -> Option<String> {
    if let Some(full) = path.strip_prefix('/') {
        // (`/` itself is home only for an account whose home it is.)
        let (full, home) = (full.trim_matches('/'), home.trim_matches('/'));
        return match full.strip_prefix(home) {
            _ if home.is_empty() => Some(full.to_owned()),
            Some("") => Some(String::new()),
            Some(rest) => rest.strip_prefix('/').map(|rest| rest.trim_start_matches('/').to_owned()),
            None => None,
        };
    }
    let path = path.trim_end_matches('/');
    if path.is_empty() || path == "~" {
        return Some(String::new());
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return Some(rest.trim_start_matches('/').to_owned());
    }
    Some(path.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_older_build_reads_a_kind_it_doesnt_know_as_other() {
        let item: FolderItem = serde_json::from_str(r#"{"name":"x","kind":"portal"}"#).unwrap();
        assert_eq!(item.kind, ItemKind::Other);
    }

    #[test]
    fn a_path_asked_is_named_from_home() {
        let home = "/home/sam";
        assert_eq!(relative_to_home("~", home).as_deref(), Some(""));
        assert_eq!(relative_to_home("~/src/olo/", home).as_deref(), Some("src/olo"));
        assert_eq!(relative_to_home("/home/sam", home).as_deref(), Some(""));
        assert_eq!(relative_to_home("/home/sam/notes", home).as_deref(), Some("notes"));
        assert_eq!(relative_to_home("/home/samuel", home), None);
        assert_eq!(relative_to_home("/etc", home), None);
        assert_eq!(relative_to_home("/", home), None, "the root was taken as home");
        assert_eq!(relative_to_home("//home/sam//notes", home).as_deref(), Some("notes"));
        assert_eq!(relative_to_home("/etc", "/").as_deref(), Some("etc"));
        assert_eq!(relative_to_home("~/../x", home).as_deref(), Some("../x"));
    }
}
