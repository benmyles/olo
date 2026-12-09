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

/// A daemon's socket where none listens or ever will: in a test's own folder that is never
/// made (its name random), so a call there fails at once, as one to a daemon gone does, and
/// reaches nothing (`transport::test_roads`). For a test whose window has a connection it
/// never answers on.
pub(crate) fn nowhere() -> PathBuf {
    TestDir::unmade("nowhere").join("d.sock")
}

/// Whether `path` is in a test's own folder, a [`TestDir`]'s (`/var/tmp/olo-armada-KIND-`
/// and its 12 hex digits), as a test's own home is (`pin_files`'): what a test may reach of
/// the account's files ([`crate::config::account_file`]). Never another folder of
/// `/var/tmp/olo-armada-…`: the lead's runs' and the live runs' are there too.
pub(crate) fn is_a_tests(path: &Path) -> bool {
    use std::path::Component;
    let a_test_dirs = |name: &str| {
        name.strip_prefix("olo-armada-")
            .and_then(|rest| rest.rsplit_once('-'))
            .is_some_and(|(kind, id)| !kind.is_empty() && id.len() == 12 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
    };
    path.strip_prefix("/var/tmp")
        .ok()
        .is_some_and(|rest| rest.components().all(|part| matches!(part, Component::Normal(_))) && rest.components().next().is_some_and(|folder| folder.as_os_str().to_str().is_some_and(a_test_dirs)))
}

/// What a test may reach of the account's files is a test's own folder and what is in it,
/// and nothing wider: never a path climbing out of one, another folder of `/var/tmp` (the
/// lead's runs', the live runs', anyone's), `/var/tmp` itself, a home's, or a relative one.
/// (The guard had no test: widened, a test would write the account's files again unseen,
/// found-7.)
#[test]
fn a_tests_own_folder_is_a_testdirs_and_nothing_wider() {
    let dir = TestDir::new("guard-test");
    let inside = |rest: &str| format!("{}/{rest}", dir.display());
    for own in [dir.display().to_string(), inside("hosts.json"), inside("config/olo-agent-armada/hosts.json")] {
        assert!(is_a_tests(Path::new(&own)), "{own}: a test's own");
    }
    for outside in [
        inside("../olo-armada-lead/hosts.json"),
        "/var/tmp/olo-armada-x/../y".into(),
        "/var/tmp/olo-armada-lead/hosts.json".into(),
        "/var/tmp/olo-armada-live/state".into(),
        "/var/tmp/olo-armada-vm-lab/disk".into(),
        "/var/tmp/olo-armada--0123456789ab/hosts.json".into(),
        "/var/tmp/olo-armada-guard-0123456789AB/hosts.json".into(),
        "/var/tmp/other/x".into(),
        "/var/tmp".into(),
        "/var/tmp/".into(),
        "/home/sam/.config/olo-agent-armada/hosts.json".into(),
        "/tmp/olo-armada-guard-0123456789ab/hosts.json".into(),
        "olo-armada-guard-0123456789ab/hosts.json".into(),
        "var/tmp/olo-armada-guard-0123456789ab/hosts.json".into(),
        String::new(),
    ] {
        assert!(!is_a_tests(Path::new(&outside)), "{outside:?}: not a test's own");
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
