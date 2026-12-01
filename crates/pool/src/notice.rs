//! The one change the pool has to tell a person about: Antigravity is no
//! longer served through it (Google's service doesn't work through a
//! pool), its own setup is put back, and an account of it left in the
//! vault is dormant. Kept in local state — never in a backup, which
//! copies this tree's bytes — and shown until acknowledged, which
//! survives restarts; a headless host says it once in its log.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// What the pool has said, and whether it was heard.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AgyNotice {
    /// The notice was set (a retirement removed setup, or an account is
    /// dormant): never set again once it has been, so a clean start
    /// writes nothing.
    #[serde(default)]
    pub set: bool,
    /// The person read it (the app's Got It): it stays said.
    #[serde(default)]
    pub acknowledged: bool,
    /// A headless host said it in its log (once).
    #[serde(default)]
    pub logged: bool,
    /// What the retirement found edited and left in place: what to remove,
    /// if the person wants to.
    #[serde(default)]
    pub left: Vec<String>,
}

pub fn path() -> PathBuf {
    olo_xdg::state_dir().join("pool").join("agy-notice.json")
}

fn read_at(path: &Path) -> AgyNotice {
    std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn write_at(path: &Path, n: &AgyNotice) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("Couldn’t make {}: {e}", dir.display()))?;
    }
    let bytes = serde_json::to_vec_pretty(n).map_err(|e| e.to_string())?;
    crate::store::write_private(path, &bytes).map_err(|e| format!("Couldn’t write {}: {e}", path.display()))
}

impl AgyNotice {
    pub fn read() -> AgyNotice {
        read_at(&path())
    }

    /// [`Self::note`], the file at `path` (a test's own).
    pub fn note_at(path: &Path, left: Vec<String>) -> Result<(), String> {
        let mut n = read_at(path);
        let first = !n.set;
        let new_left = !left.is_empty() && n.left != left;
        if !first && !new_left {
            return Ok(());
        }
        if first {
            n.set = true;
            n.acknowledged = false;
        }
        if new_left {
            n.left = left;
            n.acknowledged = false;
            n.logged = false;
        }
        write_at(path, &n)
    }

    /// [`Self::acknowledge`], the file at `path`.
    pub fn acknowledge_at(path: &Path) -> Result<(), String> {
        let mut n = read_at(path);
        if n.acknowledged {
            return Ok(());
        }
        n.acknowledged = true;
        write_at(path, &n)
    }

    /// Whether there's something to show: set, and not read yet.
    pub fn pending(&self) -> bool {
        self.set && !self.acknowledged
    }

    /// Say it (with what a retirement left edited, if anything): nothing
    /// is written where it was said already, and a new list of left files
    /// is news again.
    pub fn note(left: Vec<String>) -> Result<(), String> {
        Self::note_at(&path(), left)
    }

    /// The person read it.
    pub fn acknowledge() -> Result<(), String> {
        Self::acknowledge_at(&path())
    }

    /// Said in the log, once: the notice's line, and each file a
    /// retirement left as it is (a headless host has no window to say it
    /// in). Nothing where it isn't set, or was logged already.
    pub fn log_once() {
        let path = path();
        let mut n = read_at(&path);
        if !n.set || n.logged {
            return;
        }
        tracing::info!("The Token Pool no longer supports Antigravity: Google’s service doesn’t work through it. Antigravity uses its own sign-in again.");
        for left in &n.left {
            tracing::info!("pool: {left} was left as it is (it isn’t as Olo wrote it): remove Olo’s part if you don’t want it.");
        }
        n.logged = true;
        if let Err(e) = write_at(&path, &n) {
            tracing::warn!("pool: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The notice is set once, read, and stays read across a restart; a
    /// retirement that left something edited says so, and is news again.
    #[test]
    fn the_notice_is_said_once_and_stays_read() {
        let dir = tempfile::Builder::new().prefix("olo-pool-notice-").tempdir_in("/var/tmp").unwrap();
        let at = dir.path().join("pool").join("agy-notice.json");
        assert!(!read_at(&at).pending(), "nothing said yet");
        AgyNotice::note_at(&at, Vec::new()).unwrap();
        assert!(read_at(&at).pending(), "said, and to be read");
        AgyNotice::note_at(&at, Vec::new()).unwrap();
        AgyNotice::acknowledge_at(&at).unwrap();
        assert!(!read_at(&at).pending(), "read");
        // (A restart reads the same file: still read.)
        assert!(!read_at(&at).pending());
        AgyNotice::note_at(&at, Vec::new()).unwrap();
        assert!(!read_at(&at).pending(), "the same news isn't said again");
        // (A file it had to leave alone is new news.)
        AgyNotice::note_at(&at, vec!["/home/sam/.bashrc".into()]).unwrap();
        let n = read_at(&at);
        assert!(n.pending() && n.left == vec!["/home/sam/.bashrc".to_owned()], "the edited file is said");
        AgyNotice::acknowledge_at(&at).unwrap();
        assert!(!read_at(&at).pending());
    }
}
