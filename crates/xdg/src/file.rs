//! A rename that never goes over anything: the file that is there stays.

use std::{
    fs::{self, File},
    io,
    os::unix::ffi::OsStrExt as _,
    path::Path,
};

/// `from` renamed `to`, never over anything there: `renameat2`'s
/// `RENAME_NOREPLACE`, so a name taken is `EEXIST` and both are as they were.
///
/// Where the file system can't rename without replacing (`EINVAL`, `ENOSYS`,
/// `EOPNOTSUPP`) the name is looked up and, only where there is nothing, renamed
/// over it: a window the file system leaves open, and a narrower one than the plain
/// rename this replaces (which looked for nothing). An entry there is `EEXIST`, a
/// lookup that fails for another reason is returned — never taken for a free name —
/// and nothing is ever removed to make room. Every other error of the rename itself
/// is the caller's.
pub fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    let (from_c, to_c) = (cstr(from.as_os_str())?, cstr(to.as_os_str())?);
    match renamed(libc::AT_FDCWD, &from_c, libc::AT_FDCWD, &to_c) {
        Err(e) if cannot_leave_alone(&e) => without_replacing(from, to),
        other => other,
    }
}

/// [`rename_new`] from `name` in `dir` (a directory's descriptor) to `to`: what a
/// staged copy is published by, so a rename of the directory's own name can't
/// redirect it. Where the file system can't rename without replacing, the same
/// fallback as [`rename_new`]'s, looking up `to`.
pub fn rename_new_from(dir: &File, name: &std::ffi::OsStr, to: &Path) -> io::Result<()> {
    use std::os::fd::AsRawFd as _;
    let (name_c, to_c) = (cstr(name)?, cstr(to.as_os_str())?);
    match renamed(dir.as_raw_fd(), &name_c, libc::AT_FDCWD, &to_c) {
        Err(e) if cannot_leave_alone(&e) => without_replacing_from(dir, name, to),
        other => other,
    }
}

/// What is done where the file system can't rename without replacing: the name
/// `to` is looked up — never the one being moved — and only where there is
/// nothing is it renamed over. An entry is `EEXIST`, a lookup that fails for
/// another reason is returned (never taken for a free name), and nothing is
/// ever removed. The window between the lookup and the rename is the file
/// system's, said in [`rename_new`]'s own words.
fn without_replacing(from: &Path, to: &Path) -> io::Result<()> {
    let to_c = cstr(to.as_os_str())?;
    give_way(|| there(libc::AT_FDCWD, &to_c), || fs::rename(from, to))
}

/// [`without_replacing`] for a name in `dir`, the descriptor publishing is by.
fn without_replacing_from(dir: &File, name: &std::ffi::OsStr, to: &Path) -> io::Result<()> {
    use std::os::fd::AsRawFd as _;
    let (name, to_c) = (cstr(name)?, cstr(to.as_os_str())?);
    let fd = dir.as_raw_fd();
    give_way(
        || there(libc::AT_FDCWD, &to_c),
        || {
            // SAFETY: as in `renamed`; `name` is in `dir`, the target as given.
            if unsafe { libc::renameat(fd, name.as_ptr(), libc::AT_FDCWD, to_c.as_ptr()) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
        },
    )
}

/// The fallback's one rule, for both ways of renaming: `look` says whether
/// something is at the target (an error of its own is returned), and `rename`
/// is the rename itself.
fn give_way(look: impl FnOnce() -> io::Result<bool>, rename: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    match look()? {
        true => Err(io::Error::from_raw_os_error(libc::EEXIST)),
        false => rename(),
    }
}

/// A path or a name the kernel can be given.
fn cstr(p: &std::ffi::OsStr) -> io::Result<std::ffi::CString> {
    std::ffi::CString::new(p.as_bytes()).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a name that can’t be given to the kernel"))
}

/// `name` in `dir` renamed `to` in `to_dir`, never over a name taken.
fn renamed(dir: libc::c_int, name: &std::ffi::CStr, to_dir: libc::c_int, to: &std::ffi::CStr) -> io::Result<()> {
    // SAFETY: both names are NUL-terminated and outlive the call; the descriptors are the caller's.
    if unsafe { libc::renameat2(dir, name.as_ptr(), to_dir, to.as_ptr(), libc::RENAME_NOREPLACE) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// Whether there is anything at `name` in `dir`.
fn there(dir: libc::c_int, name: &std::ffi::CStr) -> io::Result<bool> {
    // SAFETY: `name` is NUL-terminated; `st` is a plain old type, written by the call.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatat(dir, name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } == 0 {
        return Ok(true);
    }
    let e = io::Error::last_os_error();
    if e.kind() == io::ErrorKind::NotFound { Ok(false) } else { Err(e) }
}

/// Whether the file system says it can't rename without replacing.
fn cannot_leave_alone(e: &io::Error) -> bool {
    // (`EINVAL`: the flag isn't supported; `ENOSYS`: no `renameat2` at all;
    // `EOPNOTSUPP`: likewise. A name taken is `EEXIST`, which is the caller's
    // own to answer. vfat answers neither: it renames without replacing.)
    matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::unix::fs::OpenOptionsExt as _, path::PathBuf};

    /// A folder of a test's own under /var/tmp, made new (never one that was
    /// there); the test deletes it.
    fn fresh(prefix: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        loop {
            let dir = PathBuf::from(format!("/var/tmp/{prefix}-{}-{now}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
            match fs::create_dir(&dir) {
                Ok(()) => return dir,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("a test folder: {e}"),
            }
        }
    }

    /// A directory's descriptor, as the Trash's and Tracker's stages open one.
    fn open_dir(p: &Path) -> File {
        fs::OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC).open(p).unwrap()
    }

    /// The fallback every file system without `RENAME_NOREPLACE` gets, called
    /// directly (this one's takes the flag, so nothing else reaches it): a free
    /// name is renamed, a name taken is `EEXIST` with both as they were, and a
    /// lookup that fails for another reason is returned, nothing moved. Both
    /// ways in look up the *target*: the descriptor's used to look up its own
    /// child, which a completed stage always has, so every publish answered
    /// `EEXIST` and the numbering never ended.
    #[test]
    fn the_fallback_renames_only_where_there_is_nothing() {
        let dir = fresh("olo-file-fallback");
        let (mine, theirs) = (dir.join("mine"), dir.join("theirs"));
        // (Nothing there: renamed.)
        fs::write(&mine, b"mine").unwrap();
        without_replacing(&mine, &theirs).unwrap();
        assert_eq!(fs::read(&theirs).unwrap(), b"mine");
        assert!(!mine.exists());
        // (An entry: EEXIST, both as they were.)
        fs::write(&mine, b"mine2").unwrap();
        let e = without_replacing(&mine, &theirs).unwrap_err();
        assert_eq!(e.raw_os_error(), Some(libc::EEXIST), "{e}");
        assert_eq!(fs::read(&theirs).unwrap(), b"mine");
        assert_eq!(fs::read(&mine).unwrap(), b"mine2");
        // (A lookup that fails for another reason: returned, nothing moved.)
        let a_file = dir.join("a file");
        fs::write(&a_file, b"x").unwrap();
        let e = without_replacing(&mine, &a_file.join("child")).unwrap_err();
        assert_eq!(e.raw_os_error(), Some(libc::ENOTDIR), "{e}");
        assert_eq!(fs::read(&mine).unwrap(), b"mine2");
        // (And by a descriptor: the same three, the child being its own name.)
        let fd = open_dir(&dir);
        let staged = std::ffi::OsStr::new("staged");
        fs::write(dir.join(staged), b"staged").unwrap();
        let published = dir.join("published");
        without_replacing_from(&fd, staged, &published).unwrap();
        assert_eq!(fs::read(&published).unwrap(), b"staged");
        assert!(!dir.join(staged).exists());
        fs::write(dir.join(staged), b"staged2").unwrap();
        let e = without_replacing_from(&fd, staged, &published).unwrap_err();
        assert_eq!(e.raw_os_error(), Some(libc::EEXIST), "{e}");
        assert_eq!(fs::read(dir.join(staged)).unwrap(), b"staged2", "still staged");
        let e = without_replacing_from(&fd, staged, &a_file.join("child")).unwrap_err();
        assert_eq!(e.raw_os_error(), Some(libc::ENOTDIR), "{e}");
        assert!(dir.join(staged).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    /// A staged copy is published by the descriptor of the directory it was made
    /// in: that directory renamed aside and a decoy put at its old name change
    /// nothing, and a name taken is still refused. (The fault: publishing by a
    /// public path, where a synchroniser can put another file of its own.)
    #[test]
    fn a_stage_published_by_its_descriptor_cannot_be_redirected() {
        let dir = fresh("olo-file-stage");
        let stage = dir.join("stage");
        fs::create_dir(&stage).unwrap();
        fs::write(stage.join("child"), b"ours").unwrap();
        let fd = open_dir(&stage);
        // (Renamed aside, a decoy where it was.)
        fs::rename(&stage, dir.join("moved")).unwrap();
        fs::create_dir(&stage).unwrap();
        fs::write(stage.join("child"), b"decoy").unwrap();
        let published = dir.join("published");
        rename_new_from(&fd, std::ffi::OsStr::new("child"), &published).unwrap();
        assert_eq!(fs::read(&published).unwrap(), b"ours", "ours, not the decoy");
        assert_eq!(fs::read(stage.join("child")).unwrap(), b"decoy", "the decoy is untouched");
        // (A name taken is refused, and the staged copy stays.)
        fs::write(dir.join("moved/child2"), b"ours2").unwrap();
        let taken = dir.join("taken");
        fs::write(&taken, b"theirs").unwrap();
        let e = rename_new_from(&fd, std::ffi::OsStr::new("child2"), &taken).unwrap_err();
        assert_eq!(e.raw_os_error(), Some(libc::EEXIST), "{e}");
        assert_eq!(fs::read(&taken).unwrap(), b"theirs");
        assert_eq!(fs::read(dir.join("moved/child2")).unwrap(), b"ours2", "still staged");
        let _ = fs::remove_dir_all(&dir);
    }
}
