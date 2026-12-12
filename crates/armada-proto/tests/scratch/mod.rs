//! Private folders for Armada's tests. Two runners can have the same PID.

use std::ffi::{CString, OsString};
use std::fs;
use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};
use std::path::{Path, PathBuf};

pub(crate) const RANDOM_BYTES: usize = 12;

fn on_disk(path: &Path) -> bool {
    const RAMFS_MAGIC: u32 = 0x8584_58f6; // linux/magic.h
    let Ok(name) = CString::new(path.as_os_str().as_bytes()) else { return false };
    let mut info = std::mem::MaybeUninit::uninit();
    // SAFETY: name is terminated and statfs fills info on success.
    unsafe {
        if libc::statfs(name.as_ptr(), info.as_mut_ptr()) != 0 {
            return false;
        }
        let kind = info.assume_init().f_type;
        kind != libc::TMPFS_MAGIC && kind as u32 != RAMFS_MAGIC
    }
}

pub(crate) fn root(parent: Option<OsString>) -> PathBuf {
    if let Some(parent) = parent.filter(|p| !p.is_empty()) {
        fs::create_dir_all(&parent).unwrap();
        return PathBuf::from(parent).canonicalize().unwrap();
    }
    std::env::var_os("TMPDIR")
        .filter(|p| !p.is_empty())
        .and_then(|p| PathBuf::from(p).canonicalize().ok())
        .filter(|p| p.is_dir() && !p.starts_with("/tmp") && on_disk(p))
        .unwrap_or_else(|| PathBuf::from("/var/tmp"))
}

pub(crate) struct TestDir(pub(crate) PathBuf);

impl TestDir {
    /// Reserve room for sockets before creating the directory. The caller
    /// gives the longest path the directory itself can have, in bytes.
    pub(crate) fn make(prefix: &str, tag: &str, limit: usize, parent: Option<OsString>) -> Self {
        let explicit = parent.as_ref().is_some_and(|p| !p.is_empty());
        let mut base = root(parent);
        let leaf = prefix.len() + RANDOM_BYTES;
        if base.as_os_str().len() + 1 + leaf > limit {
            assert!(!explicit, "OLO_ARMADAD_TEST_TMPDIR is {} bytes long. Use at most {} bytes to leave room for this test's sockets.", base.as_os_str().len(), limit - 1 - leaf);
            base = PathBuf::from("/var/tmp");
        }
        // Drop the descriptive tag before giving up space for the random name.
        let tag = if base.as_os_str().len() + 1 + leaf + tag.len() <= limit { tag } else { "" };
        let dir = tempfile::Builder::new()
            .prefix(&format!("{prefix}{tag}"))
            .rand_bytes(RANDOM_BYTES)
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(base)
            .unwrap();
        assert!(dir.path().as_os_str().len() <= limit, "too long for sockets: {}", dir.path().display());
        // TestDir owns cleanup, including the option to keep a failed test's files.
        Self(dir.keep())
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
        if std::thread::panicking() && std::env::var_os("OLO_KEEP_TEST_DIRS").is_some_and(|v| v == "1") {
            eprintln!("kept {} (OLO_KEEP_TEST_DIRS=1)", self.0.display());
            return;
        }
        let _ = fs::remove_dir_all(&self.0);
    }
}
