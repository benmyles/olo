use std::{fs::File, io, path::Path};

use olo_pal_core::{
    PalError,
    fs::{PinnedPath, PinnedPathTrait as _},
};

fn pal_err_to_io(err: PalError) -> io::Error {
    match err {
        PalError::NotFound => io::Error::from(io::ErrorKind::NotFound),
        PalError::PermissionDenied => io::Error::from(io::ErrorKind::PermissionDenied),
        PalError::AlreadyExists => io::Error::from(io::ErrorKind::AlreadyExists),
        PalError::WouldBlock => io::Error::from(io::ErrorKind::WouldBlock),
        PalError::Io(e) => e,
        other => io::Error::other(other.to_string()),
    }
}

pub(crate) fn open(path: &Path) -> io::Result<File> {
    // Resolve the path before a readable open can reach a device or pipe.
    let pinned = PinnedPath::open_following(path).map_err(pal_err_to_io)?;
    if !pinned.is_regular_file().map_err(pal_err_to_io)? {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Expected a regular file."));
    }
    pinned.reopen_read(true).map_err(pal_err_to_io)
}
