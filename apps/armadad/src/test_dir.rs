//! Removes a test's scratch directory when the fixture is dropped, even after
//! a panic. During a panic with `OLO_KEEP_TEST_DIRS=1`, it keeps the directory
//! and prints its path. A random name gives each fixture its own directory.

use std::path::{Path, PathBuf};

pub(crate) struct TestDir(PathBuf);

impl TestDir {
    /// Use a short name under `OLO_ARMADAD_TEST_TMPDIR` so the daemon's Unix
    /// socket fits under the runner's scratch directory.
    pub(crate) fn new(kind: &str) -> TestDir {
        let id = olo_armada_proto::new_id();
        let nonce = &id[id.len() - 12..];
        let path = match std::env::var_os("OLO_ARMADAD_TEST_TMPDIR") {
            Some(root) => PathBuf::from(root).join(format!("oa-{nonce}")),
            None => PathBuf::from(format!("/var/tmp/olo-oa-{kind}-{nonce}")),
        };
        let dir = TestDir(path);
        std::fs::create_dir_all(&dir.0).unwrap();
        dir
    }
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
