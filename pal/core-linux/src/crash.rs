//! Linux crash context (`/proc/self/maps`) and systemd journald stderr redirection.

use std::{
    fs,
    io::Write as _,
    os::unix::{io::AsRawFd, net::UnixStream},
    path::{Path, PathBuf},
};

use olo_pal_core_api::{
    PalError, PalResult,
    crash::{CrashContextProvider as CrashContextProviderTrait, SystemLogSink as SystemLogSinkTrait},
};

use crate::last_os_err;

const JOURNAL_STDOUT: &str = "/run/systemd/journal/stdout";

#[derive(Debug, Default, Clone, Copy)]
pub struct CrashContextProvider;

impl CrashContextProviderTrait for CrashContextProvider {
    fn load_bias() -> PalResult<u64> {
        let exe = fs::read_link("/proc/self/exe").map_err(PalError::from_io)?;
        let exe_str = exe.to_string_lossy();
        let maps = fs::read_to_string("/proc/self/maps").map_err(PalError::from_io)?;
        for line in maps.lines() {
            let mut cols = line.split_whitespace();
            let Some(range) = cols.next() else { continue };
            let _perms = cols.next();
            let Some(offset_hex) = cols.next() else { continue };
            let _dev = cols.next();
            let _inode = cols.next();
            let mapped_path = cols.collect::<Vec<_>>().join(" ");
            if mapped_path == exe_str.as_ref() || mapped_path.strip_suffix(" (deleted)") == Some(exe_str.as_ref()) {
                let start_hex = range.split('-').next().unwrap_or("0");
                let start = u64::from_str_radix(start_hex, 16).unwrap_or(0);
                let offset = u64::from_str_radix(offset_hex, 16).unwrap_or(0);
                return Ok(start.saturating_sub(offset));
            }
        }
        Ok(0)
    }

    fn default_crash_dir() -> PathBuf {
        let abs = |k: &str| std::env::var_os(k).map(PathBuf::from).filter(|p| p.is_absolute());
        if let Some(state) = abs("XDG_STATE_HOME") {
            return state.join("olo/crashes");
        }
        match abs("HOME") {
            Some(home) if home != Path::new("/") => home.join(".local/state/olo/crashes"),
            // SAFETY: getuid has no preconditions.
            _ if unsafe { libc::getuid() } == 0 => PathBuf::from("/var/lib/olo/crashes"),
            _ => PathBuf::from(format!("/var/tmp/olo-crashes-{}", unsafe { libc::getuid() })),
        }
    }

    fn is_stderr_null() -> bool {
        let mut st_err = std::mem::MaybeUninit::<libc::stat>::uninit();
        let mut st_null = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: fstat(2) on STDERR_FILENO and stat("/dev/null").
        unsafe {
            libc::fstat(libc::STDERR_FILENO, st_err.as_mut_ptr()) == 0
                && libc::stat(c"/dev/null".as_ptr(), st_null.as_mut_ptr()) == 0
                && (*st_err.as_ptr()).st_dev == (*st_null.as_ptr()).st_dev
                && (*st_err.as_ptr()).st_ino == (*st_null.as_ptr()).st_ino
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemLogSink;

impl SystemLogSinkTrait for SystemLogSink {
    fn attach_stderr(program_name: &str) -> PalResult<bool> {
        let Ok(mut stream) = UnixStream::connect(JOURNAL_STDOUT) else {
            return Ok(false);
        };
        let header = format!("{program_name}\n\n6\n1\n0\n0\n0\n");
        if stream.write_all(header.as_bytes()).is_err() {
            return Ok(false);
        }
        // SAFETY: dup2 replaces STDERR_FILENO with the connected journal stream.
        if unsafe { libc::dup2(stream.as_raw_fd(), libc::STDERR_FILENO) } < 0 {
            return Err(last_os_err());
        }
        Ok(true)
    }
}
