//! Private scratch for tests. Include this module only in test builds.

use std::{fs::Permissions, os::unix::fs::PermissionsExt, path::PathBuf};

pub fn new(prefix: &str) -> tempfile::TempDir {
    let base = std::env::var_os("TMPDIR").filter(|dir| !dir.is_empty()).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/var/tmp"));
    let base = base.canonicalize().unwrap_or_else(|e| panic!("{}: {e}", base.display()));
    // /tmp is a RAM disk. A child can inherit TMPDIR=/tmp from its parent.
    let base = if base.starts_with("/tmp") { PathBuf::from("/var/tmp") } else { base };
    tempfile::Builder::new().prefix(prefix).permissions(Permissions::from_mode(0o700)).tempdir_in(base).unwrap()
}
