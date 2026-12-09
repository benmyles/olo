//! A test's own folder, removed as it is dropped: when its test passes and when it fails (a
//! panic's unwinding drops it too), so none is left standing in `/var/tmp`; a failed test's
//! is kept, and its path said, only with `OLO_KEEP_TEST_DIRS=1`. Its name is random, so no
//! test removes a folder it didn't make. It is its path wherever one is asked.

use std::path::{Path, PathBuf};

pub(crate) struct TestDir(PathBuf);

impl TestDir {
    /// `/var/tmp/olo-armada-KIND-` and 12 random hex digits, made.
    pub(crate) fn new(kind: &str) -> TestDir {
        let dir = Self::unmade(kind);
        std::fs::create_dir_all(&dir.0).unwrap();
        dir
    }

    /// [`TestDir::new`]'s name, made by what first writes in it (a test window's, which most
    /// windows never save in, and some tests never close).
    pub(crate) fn unmade(kind: &str) -> TestDir {
        let id = olo_armada_proto::new_id();
        TestDir(PathBuf::from(format!("/var/tmp/olo-armada-{kind}-{}", &id[id.len() - 12..])))
    }
}

/// Whether `path` is in a test's own folder (a [`TestDir`]'s, `/var/tmp/olo-armada-…`), as
/// a test's own home is (`pin_files`'): what a test may reach of the account's files
/// ([`crate::config::account_file`]).
pub(crate) fn is_a_tests(path: &Path) -> bool {
    use std::path::Component;
    path.strip_prefix("/var/tmp").ok().is_some_and(|rest| {
        rest.components().all(|part| matches!(part, Component::Normal(_))) && rest.components().next().is_some_and(|folder| folder.as_os_str().to_string_lossy().starts_with("olo-armada-"))
    })
}

impl std::ops::Deref for TestDir {
    type Target = PathBuf;
    fn deref(&self) -> &PathBuf {
        &self.0
    }
}

impl AsRef<Path> for TestDir {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        // (A failed test's folder kept, and where it is said, only with OLO_KEEP_TEST_DIRS=1:
        // the one switch to look at a failure's leftovers.)
        if std::thread::panicking() && std::env::var_os("OLO_KEEP_TEST_DIRS").is_some_and(|v| v == "1") {
            eprintln!("kept {} (OLO_KEEP_TEST_DIRS=1)", self.0.display());
            return;
        }
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
