//! Linux implementation of `olo-pal-core-api`.
//!
//! All `/proc`, `/sys`, `inotify`, `pidfd`, `O_PATH`, `SO_PEERCRED`, `netlink`,
//! `TIOCGPTPEER`, `uclamp`, and `xattr` details live inside this crate and are
//! never exposed directly to platform-independent crates.

#![cfg(target_os = "linux")]

pub mod capabilities;
pub mod crash;
pub mod fs;
pub mod hardware;
pub mod ipc;
pub mod net;
pub mod process;
pub mod pty;
pub mod sched;
pub mod telemetry;
pub mod watch;

use std::io;

use olo_pal_core_api::PalError;

pub(crate) fn last_os_err() -> PalError {
    PalError::from_io(io::Error::last_os_error())
}

pub(crate) fn signal_to_raw(sig: olo_pal_core_api::process::Signal) -> libc::c_int {
    use olo_pal_core_api::process::Signal;
    match sig {
        Signal::Hup => libc::SIGHUP,
        Signal::Int => libc::SIGINT,
        Signal::Quit => libc::SIGQUIT,
        Signal::Kill => libc::SIGKILL,
        Signal::Term => libc::SIGTERM,
        Signal::Stop => libc::SIGSTOP,
        Signal::Cont => libc::SIGCONT,
        Signal::Usr1 => libc::SIGUSR1,
        Signal::Usr2 => libc::SIGUSR2,
        Signal::Urg => libc::SIGURG,
    }
}
