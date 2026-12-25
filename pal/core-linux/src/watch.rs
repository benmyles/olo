//! Linux `inotify` + `eventfd` wakeable implementation of `olo_pal_core_api::watch::FsWatcher`.

use std::{
    ffi::{CStr, CString, OsStr},
    io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
    path::Path,
    time::Duration,
};

use olo_pal_core_api::{
    PalError, PalResult,
    watch::{FsWatcher as FsWatcherTrait, WatchEvent, WatchEventKind, WatchMask, WatchToken, WatchWaitResult},
};

use crate::{fs::PinnedPath, last_os_err};

fn to_inotify_mask(mask: WatchMask) -> u32 {
    let mut m = 0u32;
    if mask.contains(WatchMask::CREATE) { m |= libc::IN_CREATE; }
    if mask.contains(WatchMask::DELETE) { m |= libc::IN_DELETE; }
    if mask.contains(WatchMask::MODIFY) { m |= libc::IN_MODIFY; }
    if mask.contains(WatchMask::ATTRIB) { m |= libc::IN_ATTRIB; }
    if mask.contains(WatchMask::CLOSE_WRITE) { m |= libc::IN_CLOSE_WRITE; }
    if mask.contains(WatchMask::MOVED_FROM) { m |= libc::IN_MOVED_FROM; }
    if mask.contains(WatchMask::MOVED_TO) { m |= libc::IN_MOVED_TO; }
    if mask.contains(WatchMask::DELETE_SELF) { m |= libc::IN_DELETE_SELF; }
    if mask.contains(WatchMask::MOVE_SELF) { m |= libc::IN_MOVE_SELF; }
    if mask.contains(WatchMask::ONLY_DIR) { m |= libc::IN_ONLYDIR; }
    if mask.contains(WatchMask::EXCL_UNLINK) { m |= libc::IN_EXCL_UNLINK; }
    if mask.contains(WatchMask::OPEN) { m |= libc::IN_OPEN; }
    if mask.contains(WatchMask::MASK_ADD) { m |= libc::IN_MASK_ADD; }
    m
}

#[derive(Debug)]
pub struct FsWatcher {
    inotify: OwnedFd,
    wake_fd: OwnedFd,
}

impl FsWatcherTrait for FsWatcher {
    type Pinned = PinnedPath;

    fn open() -> PalResult<Self> {
        // SAFETY: inotify_init1 with NONBLOCK and CLOEXEC.
        let ino = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if ino < 0 {
            return Err(last_os_err());
        }
        // SAFETY: ino is freshly created.
        let inotify = unsafe { OwnedFd::from_raw_fd(ino) };

        // SAFETY: eventfd with NONBLOCK and CLOEXEC for cross-thread wakeups.
        let efd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        if efd < 0 {
            return Err(last_os_err());
        }
        // SAFETY: efd is freshly created.
        let wake_fd = unsafe { OwnedFd::from_raw_fd(efd) };

        Ok(Self { inotify, wake_fd })
    }

    fn watch_path(&self, path: &Path, mask: WatchMask) -> PalResult<WatchToken> {
        let c = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| PalError::InvalidInput("NUL in watch path".into()))?;
        let raw_mask = to_inotify_mask(mask);
        // SAFETY: inotify_add_watch with owned inotify fd and NUL-terminated path.
        let wd = unsafe { libc::inotify_add_watch(self.inotify.as_raw_fd(), c.as_ptr(), raw_mask) };
        if wd < 0 {
            return Err(last_os_err());
        }
        Ok(WatchToken(wd as u64))
    }

    fn watch_pinned(&self, pinned: &PinnedPath, mask: WatchMask) -> PalResult<WatchToken> {
        let path = format!("/proc/self/fd/{}", pinned.raw_fd());
        self.watch_path(Path::new(&path), mask)
    }

    fn unwatch(&self, token: WatchToken) -> PalResult<()> {
        // SAFETY: inotify_rm_watch with owned inotify fd.
        if unsafe { libc::inotify_rm_watch(self.inotify.as_raw_fd(), token.0 as libc::c_int) } == 0 {
            Ok(())
        } else {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINVAL) {
                Ok(())
            } else {
                Err(PalError::from_io(err))
            }
        }
    }

    fn wake(&self) -> PalResult<()> {
        let one: u64 = 1;
        // SAFETY: writing 8 bytes to an eventfd.
        let n = unsafe { libc::write(self.wake_fd.as_raw_fd(), (&one as *const u64).cast(), 8) };
        if n >= 0 {
            Ok(())
        } else {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::WouldBlock { Ok(()) } else { Err(PalError::from_io(err)) }
        }
    }

    fn wait_ready(&self, timeout: Option<Duration>, wake_only: bool) -> PalResult<WatchWaitResult> {
        let ms = match timeout {
            None => -1,
            Some(d) => d.as_micros().div_ceil(1000).min(libc::c_int::MAX as u128) as libc::c_int,
        };
        let mut pfds = [
            libc::pollfd { fd: self.wake_fd.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: self.inotify.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        ];
        let nfds = if wake_only { 1 } else { 2 };
        loop {
            // SAFETY: pfds is a valid array with at least nfds elements for the duration of poll.
            let n = unsafe { libc::poll(pfds.as_mut_ptr(), nfds, ms) };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(PalError::from_io(err));
            }
            if n == 0 {
                return Ok(WatchWaitResult::default());
            }
            break;
        }

        let woken = (pfds[0].revents & libc::POLLIN) != 0;
        if woken {
            let mut val: u64 = 0;
            // SAFETY: draining eventfd counter.
            let _ = unsafe { libc::read(self.wake_fd.as_raw_fd(), (&mut val as *mut u64).cast(), 8) };
        }
        let events_ready = !wake_only && (pfds[1].revents & libc::POLLIN) != 0;
        Ok(WatchWaitResult { events_ready, woken })
    }

    fn drain_events(&self, out: &mut Vec<WatchEvent>) -> PalResult<usize> {
        let start_len = out.len();
        let mut buf = [0u8; 16 * 1024];
        loop {
            // SAFETY: reading inotify events into stack buffer.
            let n = unsafe { libc::read(self.inotify.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::WouldBlock {
                    break;
                }
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(PalError::from_io(err));
            }
            if n == 0 {
                break;
            }
            let total = n as usize;
            let hdr_size = std::mem::size_of::<libc::inotify_event>();
            let mut offset = 0;
            while offset + hdr_size <= total {
                // SAFETY: read_unaligned handles any alignment within buf.
                let ev = unsafe { std::ptr::read_unaligned(buf.as_ptr().add(offset).cast::<libc::inotify_event>()) };
                let name_len = ev.len as usize;
                let next = offset + hdr_size + name_len;
                if next > total {
                    break;
                }
                let name = if name_len > 0 {
                    let raw_name = &buf[offset + hdr_size..next];
                    CStr::from_bytes_until_nul(raw_name)
                        .ok()
                        .map(|c| OsStr::from_bytes(c.to_bytes()).to_owned())
                        .filter(|s| !s.is_empty())
                } else {
                    None
                };
                let token = WatchToken(ev.wd.max(0) as u64);
                let is_dir = (ev.mask & libc::IN_ISDIR) != 0;
                let cookie = ev.cookie;
                let push = |out: &mut Vec<WatchEvent>, kind: WatchEventKind| {
                    out.push(WatchEvent { token, kind, name: name.clone(), is_dir, cookie });
                };
                if ev.mask & libc::IN_Q_OVERFLOW != 0 { push(out, WatchEventKind::QueueOverflow); }
                if ev.mask & libc::IN_CREATE != 0 { push(out, WatchEventKind::Created); }
                if ev.mask & libc::IN_DELETE != 0 { push(out, WatchEventKind::Deleted); }
                if ev.mask & libc::IN_MODIFY != 0 { push(out, WatchEventKind::Modified); }
                if ev.mask & libc::IN_ATTRIB != 0 { push(out, WatchEventKind::MetadataChanged); }
                if ev.mask & libc::IN_CLOSE_WRITE != 0 { push(out, WatchEventKind::ClosedAfterWrite); }
                if ev.mask & libc::IN_MOVED_FROM != 0 { push(out, WatchEventKind::MovedFrom); }
                if ev.mask & libc::IN_MOVED_TO != 0 { push(out, WatchEventKind::MovedTo); }
                if ev.mask & libc::IN_DELETE_SELF != 0 { push(out, WatchEventKind::SelfDeleted); }
                if ev.mask & libc::IN_MOVE_SELF != 0 { push(out, WatchEventKind::SelfMoved); }
                if ev.mask & libc::IN_IGNORED != 0 { push(out, WatchEventKind::WatchRemoved); }
                if ev.mask & libc::IN_OPEN != 0 { push(out, WatchEventKind::Opened); }
                offset = next;
            }
        }
        Ok(out.len() - start_len)
    }
}
