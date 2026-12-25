//! Pseudo-terminal allocation and control.
//!
//! Encapsulates Linux `posix_openpt` + `TIOCGPTPEER` and BSD `posix_openpt` /
//! `openpty` behind opaque handles that guarantee close-on-exec from creation.

use std::fs::File;

use serde::{Deserialize, Serialize};

use crate::{PalResult, process::Pid};

/// Terminal window dimensions in cells and optional pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtySize {
    pub rows: u16,
    pub cols: u16,
    pub pixel_width: u16,
    pub pixel_height: u16,
}

impl Default for PtySize {
    fn default() -> Self {
        Self { rows: 24, cols: 80, pixel_width: 0, pixel_height: 0 }
    }
}

/// Master side of a pseudo-terminal.
pub trait PtyMaster: Sized + Send {
    fn resize(&self, size: PtySize) -> PalResult<()>;
    fn foreground_pgrp(&self) -> PalResult<Option<Pid>>;
    fn try_clone_file(&self) -> PalResult<File>;
    fn into_file(self) -> File;
}

/// Slave side of a pseudo-terminal.
pub trait PtySlave: Sized + Send {
    fn into_file(self) -> File;
}

/// Allocates a close-on-exec pseudo-terminal pair (ZST).
pub trait PtyProvider {
    type Master: PtyMaster;
    type Slave: PtySlave;

    fn open(size: PtySize) -> PalResult<(Self::Master, Self::Slave)>;
}
