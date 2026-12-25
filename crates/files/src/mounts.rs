//! Mounts where even a metadata lookup can wait for a server.

use std::{
    collections::HashSet,
    io,
    path::{Path, PathBuf},
};

use olo_pal_core::{
    PalError,
    fs::{MountEntry, MountKind, MountTableProvider, MountTableProviderTrait as _},
};

/// Network filesystems and triggers that can mount one on lookup (used when
/// parsing explicit fixture tables in tests).
const REMOTE_OR_TRIGGER: &[&str] = &["nfs", "nfs4", "cifs", "smb3", "smbfs", "9p", "afs", "ceph", "glusterfs", "lustre", "davfs", "ncpfs", "coda", "autofs", "orangefs"];

/// One snapshot for a walk. The paths use the kernel's spelling, even when
/// the selected folder is a symbolic link.
#[derive(Default)]
pub struct Mounts(HashSet<PathBuf>);

impl Mounts {
    /// Snapshot the live system mount table via the platform abstraction layer.
    pub fn current() -> io::Result<Self> {
        Self::current_with(|_, _| false)
    }

    /// Snapshot the live system mount table via PAL, allowing callers (such as
    /// Find) to also exclude virtual filesystems or runtime state.
    pub fn current_with(extra: impl Fn(&Path, &[u8]) -> bool) -> io::Result<Self> {
        let entries = MountTableProvider::list_mounts().map_err(|err| match err {
            PalError::Io(e) => e,
            other => io::Error::other(other),
        })?;
        Ok(Self::from_entries(entries, extra))
    }

    /// Construct a `Mounts` set from structured PAL `MountEntry` records.
    pub fn from_entries(entries: impl IntoIterator<Item = MountEntry>, extra: impl Fn(&Path, &[u8]) -> bool) -> Self {
        let out = entries
            .into_iter()
            .filter_map(|e| {
                let far = matches!(e.kind, MountKind::Remote | MountKind::Fuse | MountKind::Autofs);
                (far || extra(&e.mount_point, e.fs_type.as_bytes())).then_some(e.mount_point)
            })
            .collect();
        Self(out)
    }

    /// Parse an explicit mount-table fixture file (for deterministic unit tests).
    pub fn read(table: &Path) -> io::Result<Self> {
        Self::read_with(table, |_, _| false)
    }

    /// Parse an explicit mount-table fixture file with an extra filter predicate.
    pub fn read_with(table: &Path, extra: impl Fn(&Path, &[u8]) -> bool) -> io::Result<Self> {
        let info = std::fs::read(table)?;
        let out = info
            .split(|&b| b == b'\n')
            .filter_map(|line| {
                // "ID PARENT MAJ:MIN ROOT POINT OPTIONS [TAGS…] - TYPE SOURCE OPTIONS"
                let dash = line.windows(3).position(|w| w == b" - ")?;
                let point = unescape(line[..dash].split(|&b| b == b' ').nth(4)?);
                let kind = line[dash + 3..].split(|&b| b == b' ').next()?;
                let far = kind == b"fuse" || kind == b"fuseblk" || kind.starts_with(b"fuse.") || kind.starts_with(b"fuseblk.") || REMOTE_OR_TRIGGER.iter().any(|n| n.as_bytes() == kind);
                (far || extra(&point, kind)).then_some(point)
            })
            .collect();
        Ok(Self(out))
    }

    pub fn points(&self) -> &HashSet<PathBuf> {
        &self.0
    }

    /// Check a probe outside a directory walk, such as a startup file.
    /// canonicalize alone can enter a mount through a link before we
    /// get its answer. Allow a mount containing an explicitly chosen root.
    pub fn blocked(&self, path: &Path, selected: Option<&Path>) -> Option<PathBuf> {
        use std::path::Component;
        if self.0.is_empty() {
            return None;
        }
        let mut path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
        'resolve: for _ in 0..=40 {
            let mut at = PathBuf::new();
            let mut parts = path.components();
            while let Some(part) = parts.next() {
                match part {
                    Component::ParentDir => {
                        at.pop();
                    }
                    Component::Normal(name) => {
                        at.push(name);
                        if self.0.contains(&at) && !selected.is_some_and(|root| root.starts_with(&at)) {
                            return Some(at);
                        }
                        if let Ok(link) = std::fs::read_link(&at) {
                            at.pop();
                            path = at.join(link).join(parts.as_path());
                            continue 'resolve;
                        }
                    }
                    _ => at.push(part),
                }
            }
            return None;
        }
        Some(path)
    }

    /// Keep the selected root itself, and return the mounts below it in
    /// the spelling the caller will get from read_dir.
    pub fn below(&self, root: &Path) -> HashSet<PathBuf> {
        let real = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_owned());
        self.0
            .iter()
            .filter_map(|p| {
                let inside = p.strip_prefix(&real).ok().filter(|r| !r.as_os_str().is_empty())?;
                Some(root.join(inside))
            })
            .collect()
    }
}

/// A path as mountinfo writes it, with a space, tab, newline or backslash
/// as three octal digits ("Google\040Drive").
fn unescape(field: &[u8]) -> PathBuf {
    #[cfg(unix)]
    use std::os::unix::ffi::OsStrExt;
    let mut out = Vec::with_capacity(field.len());
    let mut i = 0;
    while i < field.len() {
        let octal = field.get(i + 1..i + 4).filter(|d| field[i] == b'\\' && (b'0'..=b'3').contains(&d[0]) && d[1..].iter().all(|b| (b'0'..=b'7').contains(b)));
        if let Some(d) = octal {
            out.push((d[0] - b'0') * 64 + (d[1] - b'0') * 8 + (d[2] - b'0'));
            i += 4;
        } else {
            out.push(field[i]);
            i += 1;
        }
    }
    #[cfg(unix)]
    {
        PathBuf::from(std::ffi::OsStr::from_bytes(&out))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(&out).into_owned())
    }
}
