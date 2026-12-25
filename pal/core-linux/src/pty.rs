//! Linux atomic close-on-exec pseudo-terminal allocation (`posix_openpt` + `TIOCGPTPEER`).

use std::{
    fs::File,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
};

use olo_pal_core_api::{
    PalResult,
    process::Pid,
    pty::{PtyMaster as PtyMasterTrait, PtyProvider as PtyProviderTrait, PtySize, PtySlave as PtySlaveTrait},
};

use crate::last_os_err;

#[derive(Debug)]
pub struct PtyMaster {
    fd: OwnedFd,
}

impl PtyMasterTrait for PtyMaster {
    fn resize(&self, size: PtySize) -> PalResult<()> {
        let ws = libc::winsize {
            ws_row: size.rows,
            ws_col: size.cols,
            ws_xpixel: size.pixel_width,
            ws_ypixel: size.pixel_height,
        };
        // SAFETY: TIOCSWINSZ with valid winsize pointer on owned PTY master fd.
        if unsafe { libc::ioctl(self.fd.as_raw_fd(), libc::TIOCSWINSZ, &ws) } == 0 {
            Ok(())
        } else {
            Err(last_os_err())
        }
    }

    fn foreground_pgrp(&self) -> PalResult<Option<Pid>> {
        let mut pgrp: libc::pid_t = 0;
        // SAFETY: TIOCGPGRP writes a pid_t on owned PTY master fd.
        if unsafe { libc::ioctl(self.fd.as_raw_fd(), libc::TIOCGPGRP, &mut pgrp) } == 0 {
            Ok((pgrp > 0).then_some(Pid(pgrp as u32)))
        } else {
            Err(last_os_err())
        }
    }

    fn try_clone_file(&self) -> PalResult<File> {
        // SAFETY: fcntl(F_DUPFD_CLOEXEC) duplicates an owned fd cleanly.
        let dup = unsafe { libc::fcntl(self.fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
        if dup < 0 {
            return Err(last_os_err());
        }
        // SAFETY: dup is a freshly created valid fd.
        Ok(unsafe { File::from_raw_fd(dup) })
    }

    fn into_file(self) -> File {
        File::from(self.fd)
    }
}

#[derive(Debug)]
pub struct PtySlave {
    fd: OwnedFd,
}

impl PtySlaveTrait for PtySlave {
    fn into_file(self) -> File {
        File::from(self.fd)
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct PtyProvider;

impl PtyProviderTrait for PtyProvider {
    type Master = PtyMaster;
    type Slave = PtySlave;

    fn open(size: PtySize) -> PalResult<(Self::Master, Self::Slave)> {
        // SAFETY: posix_openpt returns a new owned master fd with O_CLOEXEC.
        let master_raw = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC) };
        if master_raw < 0 {
            return Err(last_os_err());
        }
        // SAFETY: freshly created valid fd.
        let master = unsafe { OwnedFd::from_raw_fd(master_raw) };

        // SAFETY: grantpt and unlockpt on owned master fd.
        if unsafe { libc::grantpt(master.as_raw_fd()) } != 0 || unsafe { libc::unlockpt(master.as_raw_fd()) } != 0 {
            return Err(last_os_err());
        }

        // SAFETY: TIOCGPTPEER atomically opens the slave side with O_CLOEXEC without path lookup.
        let slave_raw = unsafe {
            libc::ioctl(master.as_raw_fd(), libc::TIOCGPTPEER, libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC)
        };
        if slave_raw < 0 {
            return Err(last_os_err());
        }
        // SAFETY: freshly created valid fd.
        let slave = unsafe { OwnedFd::from_raw_fd(slave_raw) };

        let ws = libc::winsize {
            ws_row: size.rows,
            ws_col: size.cols,
            ws_xpixel: size.pixel_width,
            ws_ypixel: size.pixel_height,
        };
        // SAFETY: TIOCSWINSZ on owned slave fd.
        if unsafe { libc::ioctl(slave.as_raw_fd(), libc::TIOCSWINSZ, &ws) } != 0 {
            return Err(last_os_err());
        }
        Ok((PtyMaster { fd: master }, PtySlave { fd: slave }))
    }
}
