//! Platform-independent pseudo-terminal wrapper backed by `olo-pal-core::pty`.
//!
//! Both ends are close-on-exec from the moment they are created so a process
//! spawned concurrently by another thread never inherits either descriptor.

use std::{fs::File, io};

use olo_pal_core::{
    PalError, PalResult,
    pty::{PtyMaster, PtyMasterTrait, PtyProvider, PtyProviderTrait, PtySlave, PtySlaveTrait},
};

pub use olo_pal_core::pty::PtySize;

/// Open a new close-on-exec pseudo-terminal pair sized to `size`, returning
/// the typed PAL master and slave handles.
pub fn open_pair(size: PtySize) -> PalResult<(PtyMaster, PtySlave)> {
    PtyProvider::open(size)
}

/// Open a new close-on-exec pseudo-terminal pair sized to `size`, returning
/// standard `File` handles for `(master, slave)`.
pub fn open(size: PtySize) -> io::Result<(File, File)> {
    let (master, slave) = PtyProvider::open(size).map_err(|err| match err {
        PalError::Io(e) => e,
        other => io::Error::other(other),
    })?;
    Ok((master.into_file(), slave.into_file()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_and_transfers_bytes() {
        use std::io::{Read, Write};
        let (mut master, mut slave) = open(PtySize { rows: 24, cols: 80, pixel_width: 0, pixel_height: 0 }).unwrap();
        slave.write_all(b"hi\n").unwrap();
        let mut buf = [0u8; 8];
        let n = master.read(&mut buf).unwrap();
        assert!(n >= 2);
    }
}
