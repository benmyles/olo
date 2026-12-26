//! Linux filesystem primitives: `/proc/self/mountinfo` (+ `POLLPRI`),
//! `O_PATH` + `*at()` `PinnedPath`, `renameat2`, `flock`, `user.*` xattrs,
//! and `memfd_create` with seals.

use std::{
    ffi::{CString, OsStr},
    fs::{File, OpenOptions},
    io::{self, Write as _},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    },
    path::{Path, PathBuf},
    time::Duration,
};

use olo_pal_core_api::{
    PalError, PalResult,
    fs::{
        AtomicFsOps as AtomicFsOpsTrait, ExtendedAttrs as ExtendedAttrsTrait, FileIdentity,
        FileLease as FileLeaseTrait, FileLock as FileLockTrait, FsSpaceInfo, LockMode, MountEntry,
        MountKind, MountTableProvider as MountTableProviderTrait, MountWatcher as MountWatcherTrait,
        OpenBeneathFlags, PinnedPath as PinnedPathTrait, RenameMode,
        SealedMemFile as SealedMemFileTrait,
    },
};

use crate::last_os_err;

const REMOTE_FS: &[&str] = &[
    "nfs", "nfs4", "cifs", "smb3", "smbfs", "9p", "afs", "ceph",
    "glusterfs", "lustre", "davfs", "ncpfs", "coda", "orangefs",
];

const VIRTUAL_FS: &[&str] = &[
    "proc", "sysfs", "devtmpfs", "devpts", "tmpfs", "cgroup", "cgroup2",
    "pstore", "bpf", "tracefs", "debugfs", "securityfs", "configfs",
    "hugetlbfs", "mqueue", "overlay", "ramfs", "efivarfs", "binfmt_misc",
    "rpc_pipefs", "nsfs",
];

fn path_to_cstring(path: &Path) -> PalResult<CString> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|_| PalError::InvalidInput("NUL byte in path".into()))
}

fn osstr_to_cstring(s: &OsStr) -> PalResult<CString> {
    CString::new(s.as_bytes()).map_err(|_| PalError::InvalidInput("NUL byte in name".into()))
}

fn unescape_mountinfo(field: &[u8]) -> PathBuf {
    let mut out = Vec::with_capacity(field.len());
    let mut i = 0;
    while i < field.len() {
        let octal = field
            .get(i + 1..i + 4)
            .filter(|d| field[i] == b'\\' && (b'0'..=b'3').contains(&d[0]) && d[1..].iter().all(|b| (b'0'..=b'7').contains(b)));
        if let Some(d) = octal {
            out.push((d[0] - b'0') * 64 + (d[1] - b'0') * 8 + (d[2] - b'0'));
            i += 4;
        } else {
            out.push(field[i]);
            i += 1;
        }
    }
    PathBuf::from(OsStr::from_bytes(&out))
}

/// Parse raw `/proc/self/mountinfo` bytes into structured `MountEntry` items.
pub fn parse_mountinfo(data: &[u8]) -> Vec<MountEntry> {
    data.split(|&b| b == b'\n')
        .filter_map(|line| {
            let dash = line.windows(3).position(|w| w == b" - ")?;
            let left: Vec<&[u8]> = line[..dash].split(|&b| b == b' ').collect();
            if left.len() < 6 {
                return None;
            }
            let dev_str = std::str::from_utf8(left[2]).ok()?;
            let device_id = dev_str.split_once(':').and_then(|(maj, min)| {
                Some((maj.parse::<u32>().ok()?, min.parse::<u32>().ok()?))
            });
            let mount_root = unescape_mountinfo(left[3]);
            let mount_point = unescape_mountinfo(left[4]);
            let opts = std::str::from_utf8(left[5]).unwrap_or("");
            let read_only = opts.split(',').any(|o| o == "ro");

            let right: Vec<&[u8]> = line[dash + 3..].split(|&b| b == b' ').collect();
            let fs_type = std::str::from_utf8(*right.first()?).ok()?.to_owned();
            let source = right.get(1).and_then(|s| std::str::from_utf8(s).ok()).unwrap_or("").to_owned();

            let kind = if fs_type == "autofs" {
                MountKind::Autofs
            } else if fs_type == "fuse"
                || fs_type == "fuseblk"
                || fs_type.starts_with("fuse.")
                || fs_type.starts_with("fuseblk.")
            {
                MountKind::Fuse
            } else if REMOTE_FS.contains(&fs_type.as_str()) {
                MountKind::Remote
            } else if VIRTUAL_FS.contains(&fs_type.as_str()) {
                MountKind::Virtual
            } else {
                MountKind::Local
            };

            Some(MountEntry { mount_point, mount_root, source, fs_type, kind, read_only, device_id })
        })
        .collect()
}

#[derive(Debug, Default, Clone, Copy)]
pub struct MountTableProvider;

impl MountTableProviderTrait for MountTableProvider {
    fn list_mounts() -> PalResult<Vec<MountEntry>> {
        let data = std::fs::read("/proc/self/mountinfo").map_err(PalError::from_io)?;
        Ok(parse_mountinfo(&data))
    }

    fn space_info(path: &Path) -> PalResult<FsSpaceInfo> {
        let c = path_to_cstring(path)?;
        let mut st = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: statvfs reads a NUL-terminated path and initializes st.
        if unsafe { libc::statvfs(c.as_ptr(), st.as_mut_ptr()) } != 0 {
            return Err(last_os_err());
        }
        // SAFETY: statvfs succeeded.
        let st = unsafe { st.assume_init() };
        let frsize = if st.f_frsize > 0 { st.f_frsize as u64 } else { st.f_bsize as u64 };
        Ok(FsSpaceInfo {
            total_bytes: (st.f_blocks as u64).saturating_mul(frsize),
            free_bytes: (st.f_bfree as u64).saturating_mul(frsize),
            available_bytes: (st.f_bavail as u64).saturating_mul(frsize),
            total_inodes: st.f_files as u64,
            free_inodes: st.f_ffree as u64,
            block_size: frsize,
        })
    }

    fn volume_labels() -> PalResult<Vec<(PathBuf, String)>> {
        let mut out = Vec::new();
        let Ok(rd) = std::fs::read_dir("/dev/disk/by-label") else {
            return Ok(out);
        };
        for entry in rd.flatten() {
            if let Ok(dev) = std::fs::canonicalize(entry.path()) {
                let raw = entry.file_name().to_string_lossy().replace("\\x20", "\\040");
                let decoded = unescape_mountinfo(raw.as_bytes()).to_string_lossy().into_owned();
                out.push((dev, decoded));
            }
        }
        Ok(out)
    }

    fn is_loop_source(source: &str) -> bool {
        source.starts_with("/dev/loop")
    }
}

#[derive(Debug)]
pub struct MountWatcher {
    file: File,
}

impl MountWatcherTrait for MountWatcher {
    fn open() -> PalResult<Self> {
        let file = File::open("/proc/self/mountinfo").map_err(PalError::from_io)?;
        Ok(Self { file })
    }

    fn wait_change(&self, timeout: Option<Duration>) -> PalResult<bool> {
        let ms = match timeout {
            None => -1,
            Some(d) => d.as_millis().min(libc::c_int::MAX as u128) as libc::c_int,
        };
        let mut pfd = libc::pollfd { fd: self.file.as_raw_fd(), events: libc::POLLPRI, revents: 0 };
        loop {
            // SAFETY: pfd points to one valid pollfd struct.
            let n = unsafe { libc::poll(&mut pfd, 1, ms) };
            if n > 0 {
                return Ok((pfd.revents & (libc::POLLPRI | libc::POLLERR)) != 0);
            }
            if n == 0 {
                return Ok(false);
            }
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(PalError::from_io(err));
        }
    }
}

#[derive(Debug)]
pub struct PinnedPath {
    fd: OwnedFd,
}

impl PinnedPath {
    #[inline]
    pub(crate) fn raw_fd(&self) -> i32 {
        self.fd.as_raw_fd()
    }
}

impl PinnedPathTrait for PinnedPath {
    fn open_dir(path: &Path) -> PalResult<Self> {
        let c = path_to_cstring(path)?;
        // SAFETY: open(2) with O_PATH | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC.
        let raw = unsafe {
            libc::open(
                c.as_ptr(),
                libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if raw < 0 {
            return Err(last_os_err());
        }
        // SAFETY: raw is a freshly created valid fd.
        Ok(Self { fd: unsafe { OwnedFd::from_raw_fd(raw) } })
    }

    fn open_entry(path: &Path) -> PalResult<Self> {
        let c = path_to_cstring(path)?;
        // SAFETY: open(2) with O_PATH | O_NOFOLLOW | O_CLOEXEC.
        let raw = unsafe { libc::open(c.as_ptr(), libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
        if raw < 0 {
            return Err(last_os_err());
        }
        Ok(Self { fd: unsafe { OwnedFd::from_raw_fd(raw) } })
    }

    fn open_following(path: &Path) -> PalResult<Self> {
        let c = path_to_cstring(path)?;
        // SAFETY: open(2) with O_PATH | O_CLOEXEC following symlinks.
        let raw = unsafe { libc::open(c.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
        if raw < 0 {
            return Err(last_os_err());
        }
        Ok(Self { fd: unsafe { OwnedFd::from_raw_fd(raw) } })
    }

    fn open_child(&self, name: &OsStr) -> PalResult<Self> {
        let c = osstr_to_cstring(name)?;
        // SAFETY: openat(2) relative to our owned O_PATH directory fd.
        let raw = unsafe {
            libc::openat(self.fd.as_raw_fd(), c.as_ptr(), libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        };
        if raw < 0 {
            return Err(last_os_err());
        }
        Ok(Self { fd: unsafe { OwnedFd::from_raw_fd(raw) } })
    }

    fn is_regular_file(&self) -> PalResult<bool> {
        let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: fstat(2) on an owned O_PATH fd.
        if unsafe { libc::fstat(self.fd.as_raw_fd(), st.as_mut_ptr()) } != 0 {
            return Err(last_os_err());
        }
        let st = unsafe { st.assume_init() };
        Ok((st.st_mode & libc::S_IFMT) == libc::S_IFREG)
    }

    fn set_mode(&self, mode: u32) -> PalResult<()> {
        const SYS_FCHMODAT2: libc::c_long = 452;
        // SAFETY: fchmodat2(AT_EMPTY_PATH) on owned fd.
        if unsafe { libc::syscall(SYS_FCHMODAT2, self.fd.as_raw_fd(), c"".as_ptr(), mode as libc::c_uint, libc::AT_EMPTY_PATH) } == 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if !matches!(e.raw_os_error(), Some(libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP)) {
            return Err(PalError::from_io(e));
        }
        let through = CString::new(format!("/proc/self/fd/{}", self.fd.as_raw_fd())).unwrap();
        // SAFETY: chmod on /proc/self/fd/N for the pinned inode.
        if unsafe { libc::chmod(through.as_ptr(), mode as libc::mode_t) } == 0 {
            Ok(())
        } else {
            Err(last_os_err())
        }
    }

    fn reopen_read(&self, nonblock: bool) -> PalResult<File> {
        let mut opts = OpenOptions::new();
        opts.read(true);
        let mut flags = libc::O_CLOEXEC;
        if nonblock {
            flags |= libc::O_NONBLOCK;
        }
        opts.custom_flags(flags);
        opts.open(format!("/proc/self/fd/{}", self.fd.as_raw_fd())).map_err(PalError::from_io)
    }

    fn reopen_write(&self, truncate: bool) -> PalResult<File> {
        let mut opts = OpenOptions::new();
        opts.write(true).truncate(truncate);
        opts.custom_flags(libc::O_CLOEXEC);
        opts.open(format!("/proc/self/fd/{}", self.fd.as_raw_fd())).map_err(PalError::from_io)
    }

    fn open_file_read(&self, name: &OsStr, nonblock: bool) -> PalResult<File> {
        let c = osstr_to_cstring(name)?;
        let mut flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        if nonblock {
            flags |= libc::O_NONBLOCK;
        }
        // SAFETY: openat(2) relative to owned fd.
        let raw = unsafe { libc::openat(self.fd.as_raw_fd(), c.as_ptr(), flags) };
        if raw < 0 {
            return Err(last_os_err());
        }
        // SAFETY: raw is a freshly created valid fd.
        Ok(unsafe { File::from_raw_fd(raw) })
    }

    fn create_file_new(&self, name: &OsStr, mode: u32) -> PalResult<File> {
        let c = osstr_to_cstring(name)?;
        // SAFETY: openat(2) with O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC.
        let raw = unsafe {
            libc::openat(
                self.fd.as_raw_fd(),
                c.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                mode as libc::mode_t,
            )
        };
        if raw < 0 {
            return Err(last_os_err());
        }
        Ok(unsafe { File::from_raw_fd(raw) })
    }

    fn create_dir(&self, name: &OsStr, mode: u32) -> PalResult<()> {
        let c = osstr_to_cstring(name)?;
        // SAFETY: mkdirat(2) relative to owned fd.
        if unsafe { libc::mkdirat(self.fd.as_raw_fd(), c.as_ptr(), mode as libc::mode_t) } == 0 {
            Ok(())
        } else {
            Err(last_os_err())
        }
    }

    fn unlink(&self, name: &OsStr, is_dir: bool) -> PalResult<()> {
        let c = osstr_to_cstring(name)?;
        let flags = if is_dir { libc::AT_REMOVEDIR } else { 0 };
        // SAFETY: unlinkat(2) relative to owned fd.
        if unsafe { libc::unlinkat(self.fd.as_raw_fd(), c.as_ptr(), flags) } == 0 {
            Ok(())
        } else {
            Err(last_os_err())
        }
    }

    fn read_dir_names(&self) -> PalResult<Vec<std::ffi::OsString>> {
        let rd = std::fs::read_dir(format!("/proc/self/fd/{}", self.fd.as_raw_fd())).map_err(PalError::from_io)?;
        let mut names = Vec::new();
        for entry in rd {
            let entry = entry.map_err(PalError::from_io)?;
            names.push(entry.file_name());
        }
        Ok(names)
    }

    fn bind_unix_listener(&self, name: &OsStr) -> PalResult<std::os::unix::net::UnixListener> {
        let mut p = PathBuf::from(format!("/proc/self/fd/{}", self.fd.as_raw_fd()));
        p.push(name);
        std::os::unix::net::UnixListener::bind(&p).map_err(PalError::from_io)
    }

    fn connect_unix_stream(&self, name: &OsStr) -> PalResult<std::os::unix::net::UnixStream> {
        let mut p = PathBuf::from(format!("/proc/self/fd/{}", self.fd.as_raw_fd()));
        p.push(name);
        std::os::unix::net::UnixStream::connect(&p).map_err(PalError::from_io)
    }

    fn read_link_child(&self, name: &OsStr) -> PalResult<PathBuf> {
        let c = osstr_to_cstring(name)?;
        let mut buf = vec![0u8; 4096];
        loop {
            // SAFETY: readlinkat into our buffer relative to owned dir fd.
            let n = unsafe {
                libc::readlinkat(
                    self.fd.as_raw_fd(),
                    c.as_ptr(),
                    buf.as_mut_ptr().cast(),
                    buf.len(),
                )
            };
            if n < 0 {
                return Err(last_os_err());
            }
            let n = n as usize;
            if n < buf.len() {
                buf.truncate(n);
                return Ok(PathBuf::from(OsStr::from_bytes(&buf)));
            }
            buf.resize(buf.len() * 2, 0);
        }
    }

    fn identity(&self) -> PalResult<FileIdentity> {
        let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: fstat(2) on a valid O_PATH fd is supported on Linux >= 3.6.
        if unsafe { libc::fstat(self.fd.as_raw_fd(), st.as_mut_ptr()) } != 0 {
            return Err(last_os_err());
        }
        let st = unsafe { st.assume_init() };
        Ok(FileIdentity { device: st.st_dev as u64, inode: st.st_ino as u64 })
    }

    fn debug_path(&self) -> Option<PathBuf> {
        std::fs::read_link(format!("/proc/self/fd/{}", self.fd.as_raw_fd())).ok()
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct AtomicFsOps;

impl AtomicFsOpsTrait for AtomicFsOps {
    fn rename_atomic(from: &Path, to: &Path, mode: RenameMode) -> PalResult<()> {
        let c_from = path_to_cstring(from)?;
        let c_to = path_to_cstring(to)?;
        let flags: libc::c_uint = match mode {
            RenameMode::NoReplace => libc::RENAME_NOREPLACE,
            RenameMode::Exchange => libc::RENAME_EXCHANGE,
        };
        // SAFETY: SYS_renameat2 with valid NUL-terminated paths and AT_FDCWD.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                libc::AT_FDCWD,
                c_from.as_ptr(),
                libc::AT_FDCWD,
                c_to.as_ptr(),
                flags,
            )
        };
        if rc == 0 { Ok(()) } else { Err(last_os_err()) }
    }

    fn identity(path: &Path, follow_symlinks: bool) -> PalResult<FileIdentity> {
        let c = path_to_cstring(path)?;
        let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
        let flags = if follow_symlinks { 0 } else { libc::AT_SYMLINK_NOFOLLOW };
        // SAFETY: fstatat(2) with AT_FDCWD and valid NUL-terminated path.
        if unsafe { libc::fstatat(libc::AT_FDCWD, c.as_ptr(), st.as_mut_ptr(), flags) } != 0 {
            return Err(last_os_err());
        }
        let st = unsafe { st.assume_init() };
        Ok(FileIdentity { device: st.st_dev as u64, inode: st.st_ino as u64 })
    }

    fn set_permissions_nofollow(path: &Path, mode: u32) -> PalResult<()> {
        const SYS_FCHMODAT2: libc::c_long = 452;
        let c = path_to_cstring(path)?;
        // SAFETY: fchmodat2 (Linux >= 6.6) with AT_SYMLINK_NOFOLLOW; fallback to O_PATH if ENOSYS.
        let rc = unsafe {
            libc::syscall(
                SYS_FCHMODAT2,
                libc::AT_FDCWD,
                c.as_ptr(),
                mode as libc::mode_t,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if rc == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ENOSYS) {
            let pinned = PinnedPath::open_entry(path)?;
            let proc_c = CString::new(format!("/proc/self/fd/{}", pinned.fd.as_raw_fd())).unwrap();
            // SAFETY: chmod on /proc/self/fd/N for non-symlink pinned fd.
            if unsafe { libc::chmod(proc_c.as_ptr(), mode as libc::mode_t) } == 0 {
                return Ok(());
            }
            return Err(last_os_err());
        }
        Err(PalError::from_io(err))
    }

    fn sync_dir(path: &Path) -> PalResult<()> {
        let c = path_to_cstring(path)?;
        // SAFETY: open directory read-only and fsync it.
        let raw = unsafe { libc::open(c.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) };
        if raw < 0 {
            return Err(last_os_err());
        }
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        if unsafe { libc::fsync(fd.as_raw_fd()) } == 0 {
            Ok(())
        } else {
            Err(last_os_err())
        }
    }

    fn reopen_file_readonly(file: &File) -> PalResult<File> {
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(format!("/proc/self/fd/{}", file.as_raw_fd()))
            .map_err(PalError::from_io)
    }

    fn reopen_file_readwrite(file: &File) -> PalResult<File> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(format!("/proc/self/fd/{}", file.as_raw_fd()))
            .map_err(PalError::from_io)
    }

    fn link_file_at(file: &File, dest: &Path) -> PalResult<()> {
        let src = CString::new(format!("/proc/self/fd/{}", file.as_raw_fd())).unwrap();
        let dst = path_to_cstring(dest)?;
        // SAFETY: linkat with AT_SYMLINK_FOLLOW materializes an O_TMPFILE or pinned fd at dest.
        if unsafe { libc::linkat(libc::AT_FDCWD, src.as_ptr(), libc::AT_FDCWD, dst.as_ptr(), libc::AT_SYMLINK_FOLLOW) } == 0 {
            Ok(())
        } else {
            Err(last_os_err())
        }
    }

    fn command_for_open_file(file: &File) -> PalResult<std::process::Command> {
        Ok(std::process::Command::new(format!("/proc/self/fd/{}", file.as_raw_fd())))
    }

    fn fd_path_for_tool(raw_fd: i32) -> PalResult<PathBuf> {
        Ok(PathBuf::from(format!("/proc/self/fd/{raw_fd}")))
    }

    fn open_shared_memory_readonly(name: &str) -> PalResult<File> {
        let trimmed = name.trim_start_matches('/');
        if trimmed.is_empty() || trimmed.contains('/') || trimmed.contains('\0') {
            return Err(PalError::InvalidInput("invalid shared memory name".into()));
        }
        let cname = CString::new(format!("/{trimmed}"))
            .map_err(|_| PalError::InvalidInput("NUL in shared memory name".into()))?;
        // SAFETY: shm_open with valid NUL-terminated name and O_RDONLY | O_CLOEXEC.
        let fd = unsafe { libc::shm_open(cname.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC, 0) };
        if fd < 0 {
            return Err(last_os_err());
        }
        // SAFETY: fd is a freshly created owned descriptor.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    fn unlink_shared_memory(name: &str) -> PalResult<()> {
        let trimmed = name.trim_start_matches('/');
        if trimmed.is_empty() || trimmed.contains('/') || trimmed.contains('\0') {
            return Err(PalError::InvalidInput("invalid shared memory name".into()));
        }
        let cname = CString::new(format!("/{trimmed}"))
            .map_err(|_| PalError::InvalidInput("NUL in shared memory name".into()))?;
        // SAFETY: shm_unlink with valid NUL-terminated name.
        if unsafe { libc::shm_unlink(cname.as_ptr()) } == 0 {
            Ok(())
        } else {
            Err(last_os_err())
        }
    }

    fn open_beneath_nofollow(parent: &File, relative: &Path, flags: OpenBeneathFlags) -> PalResult<File> {
        #[repr(C)]
        struct OpenHow {
            flags: u64,
            mode: u64,
            resolve: u64,
        }
        const RESOLVE_NO_XDEV: u64 = 0x01;
        const RESOLVE_NO_SYMLINKS: u64 = 0x04;
        const RESOLVE_BENEATH: u64 = 0x08;
        let mut oflags = libc::O_CLOEXEC as u64;
        if flags.read {
            oflags |= libc::O_RDONLY as u64;
        }
        if flags.directory {
            oflags |= libc::O_DIRECTORY as u64;
        }
        if flags.nonblock {
            oflags |= libc::O_NONBLOCK as u64;
        }
        let mut resolve = RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS;
        if flags.no_xdev {
            resolve |= RESOLVE_NO_XDEV;
        }
        let how = OpenHow { flags: oflags, mode: 0, resolve };
        let c_rel = path_to_cstring(relative)?;
        // SAFETY: SYS_openat2 with valid parent fd, NUL-terminated relative path, and OpenHow.
        let fd = unsafe {
            libc::syscall(
                libc::SYS_openat2,
                parent.as_raw_fd(),
                c_rel.as_ptr(),
                &how as *const OpenHow,
                std::mem::size_of::<OpenHow>(),
            ) as libc::c_int
        };
        if fd < 0 {
            return Err(last_os_err());
        }
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    fn reflink_file(src: &File, dst: &File) -> PalResult<bool> {
        // SAFETY: FICLONE between two open files.
        Ok(unsafe { libc::ioctl(dst.as_raw_fd(), libc::FICLONE, src.as_raw_fd()) } == 0)
    }

    fn is_mount_root_fd(raw_fd: i32) -> bool {
        const STATX_ATTR_MOUNT_ROOT: u64 = 0x2000;
        let mut stx: libc::statx = unsafe { std::mem::zeroed() };
        let r = unsafe { libc::statx(raw_fd, c"".as_ptr(), libc::AT_EMPTY_PATH, 0, &mut stx) };
        r == 0 && (stx.stx_attributes_mask & STATX_ATTR_MOUNT_ROOT) != 0 && (stx.stx_attributes & STATX_ATTR_MOUNT_ROOT) != 0
    }

    fn birthtime_fd(raw_fd: i32) -> Option<(i64, i64)> {
        let mut stx: libc::statx = unsafe { std::mem::zeroed() };
        let r = unsafe { libc::statx(raw_fd, c"".as_ptr(), libc::AT_EMPTY_PATH, libc::STATX_BTIME, &mut stx) };
        if r == 0 && (stx.stx_mask & libc::STATX_BTIME) != 0 {
            Some((stx.stx_btime.tv_sec, i64::from(stx.stx_btime.tv_nsec)))
        } else {
            None
        }
    }

    fn chmod_fd_nofollow(raw_fd: i32, mode: u32) -> PalResult<()> {
        const SYS_FCHMODAT2: libc::c_long = 452;
        if unsafe { libc::syscall(SYS_FCHMODAT2, raw_fd, c"".as_ptr(), mode as libc::c_uint, libc::AT_EMPTY_PATH) } == 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if !matches!(e.raw_os_error(), Some(libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP)) {
            return Err(PalError::from_io(e));
        }
        let through = CString::new(format!("/proc/self/fd/{raw_fd}")).map_err(|_| PalError::from_io(e))?;
        if unsafe { libc::chmod(through.as_ptr(), mode as libc::mode_t) } == 0 {
            Ok(())
        } else {
            Err(last_os_err())
        }
    }

    fn check_fd_access(raw_fd: i32, mode: u32) -> PalResult<bool> {
        let rc = unsafe { libc::syscall(libc::SYS_faccessat2, raw_fd, c"".as_ptr(), mode as libc::c_int, libc::AT_EMPTY_PATH) };
        if rc == 0 {
            return Ok(true);
        }
        let e = io::Error::last_os_error();
        if matches!(e.raw_os_error(), Some(libc::ENOSYS | libc::EINVAL | libc::EPERM)) {
            Err(PalError::Unsupported("fs::check_fd_access"))
        } else {
            Ok(false)
        }
    }

    fn shared_library_name(base: &str, soversion: Option<&str>) -> String {
        match soversion {
            Some(ver) if !ver.is_empty() => format!("lib{base}.so.{ver}"),
            _ => format!("lib{base}.so"),
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct FileLease;

impl FileLeaseTrait for FileLease {
    fn acquire_read(raw_fd: i32) -> PalResult<()> {
        const F_SETSIG: libc::c_int = 10;
        let ok = unsafe {
            libc::fcntl(raw_fd, F_SETSIG, libc::SIGCONT) == 0
                && libc::fcntl(raw_fd, libc::F_SETLEASE, libc::F_RDLCK) == 0
        };
        if ok { Ok(()) } else { Err(last_os_err()) }
    }

    fn acquire_write(raw_fd: i32) -> PalResult<()> {
        const F_SETSIG: libc::c_int = 10;
        let ok = unsafe {
            libc::fcntl(raw_fd, F_SETSIG, libc::SIGCONT) == 0
                && libc::fcntl(raw_fd, libc::F_SETLEASE, libc::F_WRLCK) == 0
        };
        if ok { Ok(()) } else { Err(last_os_err()) }
    }

    fn is_read_held(raw_fd: i32) -> bool {
        unsafe { libc::fcntl(raw_fd, libc::F_GETLEASE) == libc::F_RDLCK }
    }

    fn is_held_and_release(raw_fd: i32) -> bool {
        unsafe {
            libc::fcntl(raw_fd, libc::F_GETLEASE) != libc::F_UNLCK
                && libc::fcntl(raw_fd, libc::F_SETLEASE, libc::F_UNLCK) == 0
        }
    }

    fn release(raw_fd: i32) -> PalResult<()> {
        if unsafe { libc::fcntl(raw_fd, libc::F_SETLEASE, libc::F_UNLCK) } == 0 {
            Ok(())
        } else {
            Err(last_os_err())
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct FileLock;

impl FileLockTrait for FileLock {
    fn lock(file: &File, mode: LockMode, nonblocking: bool) -> PalResult<()> {
        let mut op = match mode {
            LockMode::Shared => libc::LOCK_SH,
            LockMode::Exclusive => libc::LOCK_EX,
        };
        if nonblocking {
            op |= libc::LOCK_NB;
        }
        // SAFETY: flock on an open File descriptor.
        if unsafe { libc::flock(file.as_raw_fd(), op) } == 0 {
            Ok(())
        } else {
            Err(last_os_err())
        }
    }

    fn unlock(file: &File) -> PalResult<()> {
        // SAFETY: flock LOCK_UN on an open File descriptor.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) } == 0 {
            Ok(())
        } else {
            Err(last_os_err())
        }
    }
}

fn user_xattr_key(key: &str) -> PalResult<CString> {
    if key.is_empty() || key.contains('\0') {
        return Err(PalError::InvalidInput("invalid xattr key".into()));
    }
    let full = if key.starts_with("user.") { key.to_owned() } else { format!("user.{key}") };
    CString::new(full).map_err(|_| PalError::InvalidInput("NUL in xattr key".into()))
}

#[derive(Debug, Default, Clone, Copy)]
pub struct ExtendedAttrs;

impl ExtendedAttrsTrait for ExtendedAttrs {
    fn get(path: &Path, key: &str) -> PalResult<Option<Vec<u8>>> {
        let c_path = path_to_cstring(path)?;
        let c_key = user_xattr_key(key)?;
        // SAFETY: query attribute size with null buffer.
        let len = unsafe { libc::getxattr(c_path.as_ptr(), c_key.as_ptr(), std::ptr::null_mut(), 0) };
        if len < 0 {
            let err = io::Error::last_os_error();
            return match err.raw_os_error() {
                Some(libc::ENODATA) => Ok(None),
                Some(libc::EOPNOTSUPP) => Err(PalError::Unsupported("xattr")),
                _ => Err(PalError::from_io(err)),
            };
        }
        let mut buf = vec![0u8; len as usize];
        // SAFETY: buf has capacity `len`.
        let n = unsafe { libc::getxattr(c_path.as_ptr(), c_key.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ENODATA) {
                return Ok(None);
            }
            return Err(PalError::from_io(err));
        }
        buf.truncate(n as usize);
        Ok(Some(buf))
    }

    fn set(path: &Path, key: &str, value: &[u8]) -> PalResult<()> {
        let c_path = path_to_cstring(path)?;
        let c_key = user_xattr_key(key)?;
        // SAFETY: setxattr with valid NUL-terminated path/key and byte slice.
        let rc = unsafe { libc::setxattr(c_path.as_ptr(), c_key.as_ptr(), value.as_ptr().cast(), value.len(), 0) };
        if rc == 0 {
            Ok(())
        } else {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EOPNOTSUPP) {
                Err(PalError::Unsupported("xattr"))
            } else {
                Err(PalError::from_io(err))
            }
        }
    }

    fn remove(path: &Path, key: &str) -> PalResult<()> {
        let c_path = path_to_cstring(path)?;
        let c_key = user_xattr_key(key)?;
        // SAFETY: removexattr with valid NUL-terminated path and key.
        let rc = unsafe { libc::removexattr(c_path.as_ptr(), c_key.as_ptr()) };
        if rc == 0 {
            Ok(())
        } else {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ENODATA) {
                Ok(())
            } else if err.raw_os_error() == Some(libc::EOPNOTSUPP) {
                Err(PalError::Unsupported("xattr"))
            } else {
                Err(PalError::from_io(err))
            }
        }
    }

    fn list(path: &Path) -> PalResult<Vec<String>> {
        let c_path = path_to_cstring(path)?;
        // SAFETY: query list buffer length.
        let len = unsafe { libc::listxattr(c_path.as_ptr(), std::ptr::null_mut(), 0) };
        if len < 0 {
            let err = io::Error::last_os_error();
            return if err.raw_os_error() == Some(libc::EOPNOTSUPP) {
                Err(PalError::Unsupported("xattr"))
            } else {
                Err(PalError::from_io(err))
            };
        }
        if len == 0 {
            return Ok(Vec::new());
        }
        let mut buf = vec![0u8; len as usize];
        // SAFETY: listxattr into allocated buffer.
        let n = unsafe { libc::listxattr(c_path.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
        if n < 0 {
            return Err(last_os_err());
        }
        buf.truncate(n as usize);
        let mut keys = Vec::new();
        for slice in buf.split(|&b| b == 0) {
            if slice.is_empty() {
                continue;
            }
            if let Ok(s) = std::str::from_utf8(slice)
                && let Some(logical) = s.strip_prefix("user.")
            {
                keys.push(logical.to_owned());
            }
        }
        Ok(keys)
    }

    fn get_file(file: &File, key: &str) -> PalResult<Option<Vec<u8>>> {
        let c_key = user_xattr_key(key)?;
        // SAFETY: fgetxattr size query on open File descriptor.
        let len = unsafe { libc::fgetxattr(file.as_raw_fd(), c_key.as_ptr(), std::ptr::null_mut(), 0) };
        if len < 0 {
            let err = io::Error::last_os_error();
            return match err.raw_os_error() {
                Some(libc::ENODATA) => Ok(None),
                Some(libc::EOPNOTSUPP) => Err(PalError::Unsupported("xattr")),
                _ => Err(PalError::from_io(err)),
            };
        }
        let mut buf = vec![0u8; len as usize];
        // SAFETY: buf has capacity `len`.
        let n = unsafe { libc::fgetxattr(file.as_raw_fd(), c_key.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ENODATA) {
                return Ok(None);
            }
            return Err(PalError::from_io(err));
        }
        buf.truncate(n as usize);
        Ok(Some(buf))
    }

    fn set_file(file: &File, key: &str, value: &[u8]) -> PalResult<()> {
        let c_key = user_xattr_key(key)?;
        // SAFETY: fsetxattr with open File descriptor and byte slice.
        let rc = unsafe { libc::fsetxattr(file.as_raw_fd(), c_key.as_ptr(), value.as_ptr().cast(), value.len(), 0) };
        if rc == 0 {
            Ok(())
        } else {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EOPNOTSUPP) {
                Err(PalError::Unsupported("xattr"))
            } else {
                Err(PalError::from_io(err))
            }
        }
    }

    fn remove_file(file: &File, key: &str) -> PalResult<()> {
        let c_key = user_xattr_key(key)?;
        // SAFETY: fremovexattr with open File descriptor.
        let rc = unsafe { libc::fremovexattr(file.as_raw_fd(), c_key.as_ptr()) };
        if rc == 0 {
            Ok(())
        } else {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ENODATA) {
                Ok(())
            } else if err.raw_os_error() == Some(libc::EOPNOTSUPP) {
                Err(PalError::Unsupported("xattr"))
            } else {
                Err(PalError::from_io(err))
            }
        }
    }

    fn list_file(file: &File) -> PalResult<Vec<String>> {
        // SAFETY: query list buffer length on open File descriptor.
        let len = unsafe { libc::flistxattr(file.as_raw_fd(), std::ptr::null_mut(), 0) };
        if len < 0 {
            let err = io::Error::last_os_error();
            return if err.raw_os_error() == Some(libc::EOPNOTSUPP) {
                Err(PalError::Unsupported("xattr"))
            } else {
                Err(PalError::from_io(err))
            };
        }
        if len == 0 {
            return Ok(Vec::new());
        }
        let mut buf = vec![0u8; len as usize];
        // SAFETY: flistxattr into allocated buffer.
        let n = unsafe { libc::flistxattr(file.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
        if n < 0 {
            return Err(last_os_err());
        }
        buf.truncate(n as usize);
        let mut keys = Vec::new();
        for slice in buf.split(|&b| b == 0) {
            if slice.is_empty() {
                continue;
            }
            if let Ok(s) = std::str::from_utf8(slice)
                && let Some(logical) = s.strip_prefix("user.")
            {
                keys.push(logical.to_owned());
            }
        }
        Ok(keys)
    }
}

#[derive(Debug)]
pub struct SealedMemFile {
    file: File,
}

impl SealedMemFileTrait for SealedMemFile {
    fn create(name: &str, size: usize) -> PalResult<Self> {
        let c = CString::new(name).map_err(|_| PalError::InvalidInput("NUL in memfd name".into()))?;
        // SAFETY: memfd_create with CLOEXEC and ALLOW_SEALING.
        let raw = unsafe { libc::memfd_create(c.as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING) };
        if raw < 0 {
            return Err(last_os_err());
        }
        // SAFETY: raw is a valid freshly allocated fd.
        let file = unsafe { File::from_raw_fd(raw) };
        if size > 0 {
            file.set_len(size as u64).map_err(PalError::from_io)?;
        }
        Ok(Self { file })
    }

    fn write_all(&mut self, data: &[u8]) -> PalResult<()> {
        self.file.write_all(data).map_err(PalError::from_io)
    }

    fn seal_readonly(&mut self) -> PalResult<()> {
        let seals = libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_WRITE | libc::F_SEAL_SEAL;
        // SAFETY: F_ADD_SEALS on a memfd opened with MFD_ALLOW_SEALING.
        if unsafe { libc::fcntl(self.file.as_raw_fd(), libc::F_ADD_SEALS, seals) } == 0 {
            Ok(())
        } else {
            Err(last_os_err())
        }
    }

    fn into_file(self) -> File {
        self.file
    }
}
