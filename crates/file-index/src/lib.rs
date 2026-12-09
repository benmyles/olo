//! Files under a home, for finding by name: the palette's index, and the
//! one the Armada daemon answers a file manager's Find with. Walked once,
//! then each folder followed ([`olo_watch`]) and only a folder that
//! changed listed again, so a new download is found at once and nothing
//! is walked on a timer ([`keep`]).

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use olo_sync::{Mutex, RwLock};

/// At most this many files are indexed.
const MAX_FILES: usize = 400_000;
/// How deep under home the index goes.
const MAX_DEPTH: usize = 12;

/// Files under home, for finding by name (hidden files and what
/// .gitignore files exclude are left out): walked once, then each folder
/// is followed (`olo_watch`) and only a folder that changed is
/// listed again, so a new download is found at once and nothing is
/// walked on a timer. The kernel's watches are shared by every program:
/// past a share of them the index is walked again instead, when asked
/// and a few minutes old.
#[derive(Default)]
pub struct Index {
    pub files: std::collections::BTreeSet<PathBuf>,
    dirs: std::collections::BTreeSet<PathBuf>,
    /// Folders that came and went since `take_moved`: what the watch
    /// gains and loses (not every folder handed to it again, ~37,000 in
    /// a home of code, at each one made or removed).
    came: Vec<PathBuf>,
    went: Vec<PathBuf>,
}

impl Index {
    fn depth(home: &Path, p: &Path) -> usize {
        p.strip_prefix(home).map_or(0, |r| r.components().count())
    }

    /// Add `root`'s items, and everything under them.
    pub fn walk(&mut self, home: &Path, root: &Path) {
        let left = MAX_DEPTH.saturating_sub(Self::depth(home, root));
        for entry in ignore::WalkBuilder::new(root).hidden(true).git_global(false).follow_links(false).max_depth(Some(left)).build().flatten() {
            if entry.depth() == 0 {
                continue;
            }
            if self.files.len() >= MAX_FILES {
                break;
            }
            if entry.file_type().is_some_and(|t| t.is_dir()) && self.dirs.insert(entry.path().to_owned()) {
                self.came.push(entry.path().to_owned());
            }
            self.files.insert(entry.into_path());
        }
    }

    /// Forget `p` and everything under it.
    fn forget(&mut self, p: &Path) {
        for (set, dirs) in [(&mut self.files, false), (&mut self.dirs, true)] {
            let gone: Vec<PathBuf> = set.range(p.to_owned()..).take_while(|q| q.starts_with(p)).cloned().collect();
            for g in &gone {
                set.remove(g);
            }
            if dirs {
                self.went.extend(gone);
            }
        }
    }

    /// The folders that came and went since last asked, as they are now
    /// (one that came and went is in neither).
    pub fn take_moved(&mut self) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let (came, went) = (std::mem::take(&mut self.came), std::mem::take(&mut self.went));
        (came.into_iter().filter(|d| self.dirs.contains(d)).collect(), went.into_iter().filter(|d| !self.dirs.contains(d)).collect())
    }

    /// Folder `dir` changed (or went): list it again, walking what is new
    /// in it.
    pub fn changed(&mut self, home: &Path, dir: &Path) {
        // (An item in a folder followed: its folder is listed again.)
        if dir != home && !self.dirs.contains(dir) {
            return;
        }
        if !dir.is_dir() {
            self.forget(dir);
            return;
        }
        let now: std::collections::BTreeSet<PathBuf> =
            ignore::WalkBuilder::new(dir).hidden(true).git_global(false).follow_links(false).max_depth(Some(1)).build().flatten().filter(|e| e.depth() == 1).map(|e| e.into_path()).collect();
        let had: Vec<PathBuf> = self.files.range(dir.to_owned()..).take_while(|q| q.starts_with(dir)).filter(|q| q.parent() == Some(dir)).cloned().collect();
        for gone in had.iter().filter(|p| !now.contains(*p)) {
            self.forget(gone);
        }
        let new: Vec<PathBuf> = now.into_iter().filter(|p| !self.files.contains(p)).collect();
        for new in new {
            if self.files.len() >= MAX_FILES {
                break;
            }
            if new.is_dir() && Self::depth(home, &new) < MAX_DEPTH {
                if self.dirs.insert(new.clone()) {
                    self.came.push(new.clone());
                }
                self.walk(home, &new);
            }
            self.files.insert(new);
        }
    }

    /// The folders to follow: home and every folder in the index.
    pub fn folders(&self, home: &Path) -> Vec<PathBuf> {
        std::iter::once(home.to_owned()).chain(self.dirs.iter().cloned()).collect()
    }
}

/// The most folders the index follows however many watches the kernel
/// allows: what Fedora's 524,288 gave it. Each holds a little of the
/// kernel's memory, never swapped, for as long as it is followed, and
/// where Olo sets the watches there is no limit on them in effect
/// (`olo_crash::INOTIFY_MOST`): a larger home is walked again when
/// asked, as before.
const FOLLOWED_AT_MOST: usize = 65_536;

/// How many folders the index may follow: a share of the kernel's
/// watches, and no more than [`FOLLOWED_AT_MOST`].
pub fn watch_budget() -> usize {
    let max = std::fs::read_to_string("/proc/sys/fs/inotify/max_user_watches").ok().and_then(|s| s.trim().parse::<usize>().ok()).unwrap_or(8192);
    (max / 8).min(FOLLOWED_AT_MOST)
}

/// An index kept by a thread of its own ([`keep`]).
pub struct Kept {
    pub index: Arc<RwLock<Index>>,
    /// Its folders are followed (else they were too many: walked again
    /// when asked, [`Kept::asked`]).
    following: Arc<AtomicBool>,
    rewalk: mpsc::Sender<Vec<PathBuf>>,
    walked_at: Mutex<Instant>,
}

impl Kept {
    /// Something was looked for in it: not followed (too many folders), it
    /// is walked again now and then, when asked.
    pub fn asked(&self) {
        let mut at = self.walked_at.lock().unwrap_or_else(|e| e.into_inner());
        if !self.following.load(Ordering::Relaxed) && at.elapsed() > Duration::from_secs(300) {
            *at = Instant::now();
            let _ = self.rewalk.send(Vec::new());
        }
    }
}

/// `home`'s index, walked once on a thread named `name` and then kept as
/// its folders change; `changed` is called after the walk and after each
/// change it takes in.
pub fn keep(name: &str, home: PathBuf, changed: impl Fn() + Send + 'static) -> Kept {
    let index = Arc::new(RwLock::new(Index::default()));
    let (changed_tx, changed_rx) = mpsc::channel::<Vec<PathBuf>>();
    let rewalk = changed_tx.clone();
    let following = Arc::new(AtomicBool::new(false));
    let (walk_home, walked, follows) = (home, index.clone(), following.clone());
    let _ = std::thread::Builder::new().name(name.into()).spawn(move || {
        walked.write().unwrap_or_else(|e| e.into_inner()).walk(&walk_home, &walk_home);
        changed();
        let budget = watch_budget();
        let folders = {
            let mut ix = walked.write().unwrap_or_else(|e| e.into_inner());
            // (All of them, followed at once below.)
            let _ = ix.take_moved();
            ix.folders(&walk_home)
        };
        let follow = folders.len() <= budget;
        let watch = if follow {
            let tx = changed_tx.clone();
            olo_watch::watch_dir_entries(folders.clone(), &[".ignore", ".gitignore", ".git"], move |dirs| {
                let _ = tx.send(dirs.to_vec());
            })
        } else {
            None
        };
        follows.store(watch.is_some(), Ordering::Relaxed);
        if watch.is_none() {
            tracing::info!(folders = folders.len(), budget, "not following the file index's folders: it is walked again when asked");
        }
        while let Ok(mut dirs) = changed_rx.recv() {
            // A burst (a copy, a checkout): every folder in it at once.
            while let Ok(more) = changed_rx.try_recv() {
                dirs.extend(more);
            }
            let mut ix = walked.write().unwrap_or_else(|e| e.into_inner());
            if dirs.is_empty() {
                // Asked again, not followed: walked whole.
                *ix = Index::default();
                ix.walk(&walk_home, &walk_home);
            }
            dirs.sort();
            dirs.dedup();
            for d in &dirs {
                ix.changed(&walk_home, d);
            }
            // The watch gains the folders that came, loses those that went.
            let (came, went) = ix.take_moved();
            if let Some(w) = &watch {
                if !went.is_empty() {
                    w.remove(went);
                }
                if !came.is_empty() {
                    w.add(came);
                }
            }
            drop(ix);
            changed();
        }
    });
    Kept { index, following, rewalk, walked_at: Mutex::new(Instant::now()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_index_follows_folders_that_change() {
        let home = std::env::temp_dir().join(format!("olo-palette-index-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("Documents/old")).unwrap();
        std::fs::write(home.join("Documents/old/a.txt"), "a").unwrap();
        std::fs::write(home.join("Documents/b.txt"), "b").unwrap();
        let mut ix = Index::default();
        ix.walk(&home, &home);
        assert!(ix.files.contains(&home.join("Documents/old/a.txt")));
        let _ = ix.take_moved();
        // A folder gone and one new (with things in it), seen as their
        // parent changing: only that one is listed again.
        std::fs::remove_dir_all(home.join("Documents/old")).unwrap();
        std::fs::create_dir_all(home.join("Documents/new/deep")).unwrap();
        std::fs::write(home.join("Documents/new/deep/c.txt"), "c").unwrap();
        ix.changed(&home, &home.join("Documents"));
        assert!(!ix.files.iter().any(|p| p.starts_with(home.join("Documents/old"))));
        assert!(ix.files.contains(&home.join("Documents/new/deep/c.txt")) && ix.files.contains(&home.join("Documents/b.txt")));
        assert!(ix.folders(&home).contains(&home.join("Documents/new/deep")));
        // What the watch gains and loses: only those folders.
        let (mut came, went) = ix.take_moved();
        came.sort();
        assert_eq!((came, went), (vec![home.join("Documents/new"), home.join("Documents/new/deep")], vec![home.join("Documents/old")]));
        assert_eq!(ix.take_moved(), (vec![], vec![]), "told once");
        // A folder that went, reported itself: forgotten with all inside.
        std::fs::remove_dir_all(home.join("Documents")).unwrap();
        ix.changed(&home, &home.join("Documents"));
        assert!(ix.files.is_empty(), "{:?}", ix.files);
        let (came, mut went) = ix.take_moved();
        went.sort();
        assert_eq!((came, went), (vec![], vec![home.join("Documents"), home.join("Documents/new"), home.join("Documents/new/deep")]));
        let _ = std::fs::remove_dir_all(&home);
    }
}
