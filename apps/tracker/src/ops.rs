//! File operations — copy, move, duplicate, move to Trash, restore from
//! the Trash, empty Trash, compress, extract —
//! on worker threads, with live progress and cancellation, so Tracker never
//! blocks however big the job (see "The responsiveness rule").
//!
//! Each reports what it did (`Outcome`: what it made, what it moved from
//! where to where), which is what Edit ▸ Undo takes back (`undo.rs`);
//! `Kind::PutBack` takes items back to exactly where they were.
//!
//! Copies use `copy_file_range` in chunks: zero-copy in the kernel (and
//! reflinks on btrfs) while still reporting progress and checking for Stop
//! between chunks. Moves on one file system are no-replace renames; across
//! file systems they copy into a stage of their own on the destination's
//! volume, publish it whole, and only then let go of the source — leaf by
//! leaf, each verified, so nothing new or changed in it is ever removed. A
//! crash can leave an abandoned stage (before the publish) or the whole copy
//! at its name with some or all of the source (after it).

use olo_sync::Mutex;
use std::{
    ffi::{OsStr, OsString},
    fs::{self as sfs, File},
    io::{self, Read, Write},
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use crate::fs;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Copy,
    Move,
    Duplicate,
    Trash,
    /// Put items in the Trash back where they came from.
    Restore,
    EmptyTrash,
    /// Permanently delete remote items on a Rex host (confirmed first).
    Delete,
    /// Each source back to exactly its target (`start_to`): a move
    /// undone. Not over anything now there, nor of anything gone.
    PutBack,
    /// The sources into a new archive of this format, beside them
    /// (`olo_archive`).
    Compress(olo_archive::Format),
    /// Each archive's contents out beside it (or into `dest`).
    Extract,
}

/// Counters the worker updates and the status window reads.
#[derive(Debug, Default)]
pub struct Progress {
    pub total_bytes: AtomicU64,
    pub done_bytes: AtomicU64,
    pub total_items: AtomicU64,
    pub done_items: AtomicU64,
    /// Still measuring what there is to do.
    pub counting: AtomicBool,
    /// Name of the item being worked on.
    pub current: Mutex<String>,
}

impl Progress {
    /// 0–1. Each item counts as `ITEM_COST` bytes of work as well as its
    /// size, so thousands of tiny files and one huge one both move the bar
    /// at the pace the job actually goes.
    pub fn fraction(&self) -> f32 {
        const ITEM_COST: f64 = 64.0 * 1024.0;
        let (tb, db) = (self.total_bytes.load(Ordering::Relaxed), self.done_bytes.load(Ordering::Relaxed));
        let (ti, di) = (self.total_items.load(Ordering::Relaxed), self.done_items.load(Ordering::Relaxed));
        let total = tb as f64 + ti as f64 * ITEM_COST;
        if total == 0.0 || self.counting.load(Ordering::Relaxed) {
            return 0.0;
        }
        ((db.min(tb) as f64 + di.min(ti) as f64 * ITEM_COST) / total).min(1.0) as f32
    }

    fn set_current(&self, p: &Path) {
        if let Ok(mut c) = self.current.lock() {
            *c = fs::leaf_name(p);
        }
    }
}

/// Wakeable `eventfd` paired with [`Job::cancel`] so blocking Unix-socket waits
/// in [`crate::rex`] observe Stop immediately with zero 200 ms polling.
#[derive(Debug)]
pub struct CancelWake(Option<OwnedFd>);

impl Default for CancelWake {
    fn default() -> Self {
        Self::new()
    }
}

impl CancelWake {
    pub fn new() -> Self {
        // SAFETY: eventfd(0, EFD_NONBLOCK | EFD_CLOEXEC) returns a fresh fd or -1.
        let fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        if fd < 0 {
            Self(None)
        } else {
            // SAFETY: fd >= 0 is a freshly created owned descriptor.
            Self(Some(unsafe { OwnedFd::from_raw_fd(fd) }))
        }
    }

    pub fn wake(&self) {
        if let Some(fd) = &self.0 {
            let one: u64 = 1;
            // SAFETY: writing 8 bytes to a non-blocking eventfd is thread-safe.
            let _ = unsafe { libc::write(fd.as_raw_fd(), (&raw const one).cast::<libc::c_void>(), 8) };
        }
    }

    pub fn raw_fd(&self) -> Option<RawFd> {
        self.0.as_ref().map(AsRawFd::as_raw_fd)
    }
}

pub struct Job {
    pub id: u64,
    pub kind: Kind,
    /// "Copying 3 items to “Documents”".
    pub title: String,
    /// "Finished copying 3 items to “Documents”", for a notification.
    pub finished: String,
    /// Where the items went, if anywhere.
    pub dest: Option<PathBuf>,
    /// What it was started on (to run it again with a password).
    pub sources: Vec<PathBuf>,
    pub progress: Arc<Progress>,
    pub cancel: Arc<AtomicBool>,
    pub cancel_wake: Arc<CancelWake>,
    pub started: Instant,
}

impl Job {
    pub fn request_cancel(&self) {
        self.cancel.store(true, Ordering::Release);
        self.cancel_wake.wake();
    }
}

/// What a finished job did.
#[derive(Debug, Default)]
pub struct Outcome {
    /// New items (copies, moved items at their new paths).
    pub created: Vec<PathBuf>,
    /// What was moved (moved, put back, trashed, restored): from, to.
    pub moved: Vec<(PathBuf, PathBuf)>,
    pub error: Option<String>,
    pub cancelled: bool,
    /// An archive wants a password: none was given (false), or the one
    /// given was wrong (true).
    pub needs_password: Option<bool>,
}

fn title(kind: Kind, sources: &[PathBuf], dest: Option<&Path>) -> String {
    let what = match sources {
        [one] => format!("“{}”", fs::leaf_name(one)),
        many => format!("{} items", many.len()),
    };
    let to = dest.map(|d| format!(" to “{}”", fs::display_name(d))).unwrap_or_default();
    match kind {
        Kind::Copy => format!("Copying {what}{to}"),
        Kind::Move => format!("Moving {what}{to}"),
        Kind::Duplicate => format!("Duplicating {what}"),
        Kind::Trash => olo_kit::tr!("Moving {} to the Trash", what),
        Kind::Restore => format!("Restoring {what}"),
        Kind::EmptyTrash => olo_kit::words::tr("Emptying the Trash").into(),
        Kind::Delete => olo_kit::tr!("Deleting {}", what),
        Kind::PutBack => olo_kit::tr!("Putting {} back", what),
        Kind::Compress(f) => format!("Compressing {what} ({})", f.label()),
        Kind::Extract => format!("Extracting {what}"),
    }
}

/// The job's title once it is done: "Finished copying …".
fn finished(kind: Kind, sources: &[PathBuf], dest: Option<&Path>) -> String {
    let t = title(kind, sources, dest);
    let mut lower = t.chars();
    let first = lower.next().map(|c| c.to_lowercase().collect::<String>()).unwrap_or_default();
    format!("Finished {first}{}", lower.as_str())
}

/// Start a job on a worker thread (`targets`: each source's own, for
/// `Kind::PutBack`); `done` runs on that thread when it ends.
#[cfg(test)]
pub fn start(id: u64, kind: Kind, sources: Vec<PathBuf>, dest: Option<PathBuf>, targets: Vec<PathBuf>, done: impl FnOnce(Outcome) + Send + 'static) -> Job {
    start_with(id, kind, sources, dest, targets, None, done)
}

/// `start`, with an archive's password (Compress, Extract).
pub fn start_with(id: u64, kind: Kind, sources: Vec<PathBuf>, dest: Option<PathBuf>, targets: Vec<PathBuf>, password: Option<String>, done: impl FnOnce(Outcome) + Send + 'static) -> Job {
    let job = Job {
        id,
        kind,
        title: title(kind, &sources, dest.as_deref()),
        finished: finished(kind, &sources, dest.as_deref()),
        dest: dest.clone(),
        sources: sources.clone(),
        progress: Arc::new(Progress { counting: AtomicBool::new(true), ..Default::default() }),
        cancel: Arc::new(AtomicBool::new(false)),
        cancel_wake: Arc::new(CancelWake::new()),
        started: Instant::now(),
    };
    let (progress, cancel, cancel_wake) = (job.progress.clone(), job.cancel.clone(), job.cancel_wake.clone());
    std::thread::Builder::new()
        .name("tracker-op".into())
        .spawn(move || {
            let w = Worker { p: &progress, cancel: &cancel, cancel_wake: &cancel_wake };
            let mut out = Outcome::default();
            let r = match kind {
                Kind::Compress(_) | Kind::Extract => w.archive(kind, &sources, dest.as_deref(), targets.first().map(PathBuf::as_path), password.as_deref(), &mut out),
                _ => w.run(kind, &sources, dest.as_deref(), &targets, &mut out),
            };
            match r {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::Interrupted => out.cancelled = true,
                Err(e) => out.error = Some(e.to_string()),
            }
            done(out);
        })
        .expect("thread");
    job
}

struct Worker<'a> {
    p: &'a Progress,
    cancel: &'a AtomicBool,
    cancel_wake: &'a CancelWake,
}

/// The error a cancelled job unwinds with.
fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "cancelled")
}

/// Attach the item's name to an error, for the alert.
fn context(e: io::Error, p: &Path) -> io::Error {
    if e.kind() == io::ErrorKind::Interrupted {
        return e;
    }
    io::Error::new(e.kind(), format!("“{}”: {e}", fs::leaf_name(p)))
}

impl Worker<'_> {
    /// Compress or extract (`olo_archive`), its progress as bytes of the
    /// whole; what it made in `out.created`.
    fn archive(&self, kind: Kind, sources: &[PathBuf], dest: Option<&Path>, named: Option<&Path>, password: Option<&str>, out: &mut Outcome) -> io::Result<()> {
        let p = self.p;
        let mut progress = |pr: &olo_archive::Progress| {
            p.total_bytes.store(pr.total, Ordering::Relaxed);
            p.done_bytes.store(pr.done, Ordering::Relaxed);
            if pr.total > 0 {
                p.counting.store(false, Ordering::Relaxed);
            }
            if let Ok(mut c) = p.current.lock() {
                *c = pr.item.rsplit('/').next().unwrap_or(&pr.item).to_owned();
            }
        };
        let ctl = olo_archive::Control::new(self.cancel, &mut progress);
        let result = match kind {
            Kind::Compress(format) => {
                let dir = match dest {
                    Some(d) => d.to_owned(),
                    None => sources.first().and_then(|s| s.parent()).unwrap_or(Path::new("/")).to_owned(),
                };
                // (Named by Compress As…, or after what's in it.)
                let to = olo_archive::unique(&named.map(Path::to_owned).unwrap_or_else(|| dir.join(olo_archive::archive_name(sources, format))));
                olo_archive::compress(sources, format, &to, password, &ctl).map(|()| out.created.push(to))
            }
            _ => sources.iter().try_for_each(|s| {
                let into = dest.map(Path::to_owned).unwrap_or_else(|| s.parent().unwrap_or(Path::new("/")).to_owned());
                olo_archive::extract(s, &into, password, &ctl).map(|made| out.created.extend(made))
            }),
        };
        match result {
            Ok(()) => Ok(()),
            Err(olo_archive::Error::Cancelled) => Err(cancelled()),
            Err(olo_archive::Error::Password(wrong)) => {
                out.needs_password = Some(wrong);
                Ok(())
            }
            Err(e) => Err(io::Error::other(e.to_string())),
        }
    }

    fn check(&self) -> io::Result<()> {
        if self.cancel.load(Ordering::Relaxed) { Err(cancelled()) } else { Ok(()) }
    }

    fn run(&self, kind: Kind, sources: &[PathBuf], dest: Option<&Path>, targets: &[PathBuf], out: &mut Outcome) -> io::Result<()> {
        let created = &mut out.created;
        let moved = &mut out.moved;
        let any_remote = sources.iter().any(|s| fs::is_remote(s)) || dest.is_some_and(fs::is_remote) || targets.iter().any(|t| fs::is_remote(t));
        if any_remote || kind == Kind::Delete {
            return self.run_remote(kind, sources, dest, targets, out);
        }
        match kind {
            Kind::Copy | Kind::Duplicate => {
                for s in sources {
                    self.measure(s)?;
                }
                self.p.counting.store(false, Ordering::Relaxed);
                for s in sources {
                    let dir = match dest {
                        Some(d) => d.to_owned(),
                        None => s.parent().unwrap_or(Path::new("/")).to_owned(),
                    };
                    let target = fs::copy_target(s, &dir);
                    created.push(target.clone());
                    if let Err(e) = self.copy(s, &target) {
                        created.pop();
                        return Err(e);
                    }
                }
            }
            Kind::Move => {
                let dir = dest.ok_or_else(|| io::Error::other("no destination"))?;
                self.p.total_items.store(sources.len() as u64, Ordering::Relaxed);
                self.p.counting.store(false, Ordering::Relaxed);
                for s in sources {
                    self.check()?;
                    self.p.set_current(s);
                    let mut mover = Moving::new(self, s, dir);
                    let target = fs::move_into_free(dir, &s.file_name().unwrap_or_default().to_string_lossy(), s, |_, to| mover.to(to)).map_err(|e| context(e, s))?;
                    moved.push((s.clone(), target.clone()));
                    created.push(target);
                    self.p.done_items.fetch_add(1, Ordering::Relaxed);
                }
            }
            Kind::PutBack => {
                self.p.total_items.store(sources.len() as u64, Ordering::Relaxed);
                self.p.counting.store(false, Ordering::Relaxed);
                for (s, target) in sources.iter().zip(targets) {
                    self.check()?;
                    self.p.set_current(s);
                    let name = |p: &Path| p.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    if sfs::symlink_metadata(s).is_err() {
                        return Err(io::Error::other(olo_kit::tr!("“{}” isn't there any more", name(s))));
                    }
                    if sfs::symlink_metadata(target).is_ok() {
                        return Err(io::Error::other(olo_kit::tr!("something else is called “{}” there now", name(target))));
                    }
                    // Its folder may have gone meanwhile: made again.
                    let dir = target.parent().unwrap_or(Path::new("/"));
                    sfs::create_dir_all(dir).map_err(|e| context(e, dir))?;
                    let mut mover = Moving::new(self, s, dir);
                    mover.to(target).map_err(|m| match m {
                        fs::Moved::Nowhere(e) if e.raw_os_error() == Some(libc::EEXIST) => io::Error::other(olo_kit::tr!("something else is called “{}” there now", name(target))),
                        fs::Moved::Nowhere(e) | fs::Moved::There(e) => context(e, s),
                    })?;
                    moved.push((s.clone(), target.clone()));
                    created.push(target.clone());
                    self.p.done_items.fetch_add(1, Ordering::Relaxed);
                }
            }
            Kind::Trash => {
                self.p.total_items.store(sources.len() as u64, Ordering::Relaxed);
                self.p.counting.store(false, Ordering::Relaxed);
                for s in sources {
                    self.check()?;
                    self.p.set_current(s);
                    let name = s.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    // (A copy across volumes is staged in the Trash's own folder,
                    // out of `files` and `info`, so an Empty Trash can't retire
                    // the copy; its record is in `info`, which one running
                    // alongside can still retire — BUG-22.)
                    let trash = fs::trash_dir();
                    let mut mover = Moving::new(self, s, &trash);
                    let target = fs::move_to_trash_in(&trash, s, &name, s, || self.check(), |_, to| mover.to(to)).map_err(|e| context(e, s))?;
                    moved.push((s.clone(), target));
                    self.p.done_items.fetch_add(1, Ordering::Relaxed);
                }
            }
            Kind::Restore => {
                self.p.total_items.store(sources.len() as u64, Ordering::Relaxed);
                self.p.counting.store(false, Ordering::Relaxed);
                for s in sources {
                    self.check()?;
                    self.p.set_current(s);
                    // (Emptied, or put back by hand, since: an undo said so.)
                    if sfs::symlink_metadata(s).is_err() {
                        return Err(io::Error::other(olo_kit::tr!("“{}” isn't in the Trash any more", s.file_name().unwrap_or_default().to_string_lossy())));
                    }
                    let (origin, info) = fs::trash_origin(s)?;
                    let dir = origin.parent().ok_or_else(|| io::Error::other("no folder to restore into"))?;
                    // Its folder may have gone too; something new in its
                    // place keeps its name and this one gets a number.
                    sfs::create_dir_all(dir).map_err(|e| context(e, dir))?;
                    let mut mover = Moving::new(self, s, dir);
                    let target = fs::move_into_free(dir, &origin.file_name().unwrap_or_default().to_string_lossy(), s, |_, to| mover.to(to)).map_err(|e| context(e, s))?;
                    let _ = sfs::remove_file(&info);
                    moved.push((s.clone(), target.clone()));
                    created.push(target);
                    self.p.done_items.fetch_add(1, Ordering::Relaxed);
                }
            }
            // (Run by `archive` or `run_remote`.)
            Kind::Compress(_) | Kind::Extract | Kind::Delete => {}
            Kind::EmptyTrash => {
                // Empty at once, as far as anyone looking can tell: the
                // Trash's files and info are swapped for empty folders (one
                // atomic rename each), so its icon and any Trash window
                // change now; what was in them is deleted where it went,
                // with progress. Cancelled or failed, what's left goes back.
                let trash = fs::trash_dir();
                let (files, info) = (fs::trash_files(), trash.join("info"));
                sfs::create_dir_all(&files)?;
                sfs::create_dir_all(&info)?;
                let stage = fs::unique(&trash, EMPTYING);
                let (old_files, old_info) = (stage.join("files"), stage.join("info"));
                sfs::create_dir_all(&old_files)?;
                sfs::create_dir_all(&old_info)?;
                if exchange(&files, &old_files).is_err() {
                    // (A file system that can't swap: emptied in place.)
                    let _ = sfs::remove_dir_all(&stage);
                    return self.empty_in(&files, &info);
                }
                let _ = exchange(&info, &old_info);
                // Left by an emptying that was cut short: going too.
                let earlier: Vec<PathBuf> = sfs::read_dir(&trash)?.flatten().filter(|e| e.file_name().to_string_lossy().starts_with(EMPTYING) && e.path() != stage).map(|e| e.path()).collect();
                let r = self.empty_in(&old_files, &old_info).and_then(|()| {
                    for e in &earlier {
                        self.remove(e).map_err(|err| context(err, e))?;
                    }
                    Ok(())
                });
                match r {
                    Ok(()) => sfs::remove_dir_all(&stage)?,
                    Err(e) => {
                        put_back(&old_files, &old_info, &files, &info);
                        let _ = sfs::remove_dir_all(&stage);
                        return Err(e);
                    }
                }
            }
        }
        Ok(())
    }

    /// Add `p`'s bytes and items to the totals.
    fn measure(&self, p: &Path) -> io::Result<()> {
        self.check()?;
        let md = sfs::symlink_metadata(p).map_err(|e| context(e, p))?;
        self.p.total_items.fetch_add(1, Ordering::Relaxed);
        if md.is_dir() {
            for e in sfs::read_dir(p).map_err(|e| context(e, p))?.flatten() {
                self.measure(&e.path())?;
            }
        } else if md.is_file() {
            self.p.total_bytes.fetch_add(md.len(), Ordering::Relaxed);
        }
        Ok(())
    }

    fn count_items(&self, p: &Path) -> io::Result<()> {
        self.check()?;
        self.p.total_items.fetch_add(1, Ordering::Relaxed);
        if sfs::symlink_metadata(p)?.is_dir() {
            for e in sfs::read_dir(p)?.flatten() {
                self.count_items(&e.path())?;
            }
        }
        Ok(())
    }

    fn copy(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.check()?;
        self.p.set_current(from);
        let md = sfs::symlink_metadata(from).map_err(|e| context(e, from))?;
        let r = if md.file_type().is_symlink() {
            std::os::unix::fs::symlink(sfs::read_link(from)?, to)
        } else if md.is_dir() {
            sfs::create_dir(to).map_err(|e| context(e, to))?;
            for entry in sfs::read_dir(from).map_err(|e| context(e, from))? {
                let e = entry.map_err(|err| context(err, from))?;
                self.copy(&e.path(), &to.join(e.file_name()))?;
            }
            sfs::set_permissions(to, md.permissions())
        } else {
            self.copy_file(from, to, &md)
        };
        self.p.done_items.fetch_add(1, Ordering::Relaxed);
        r.map_err(|e| context(e, from))
    }

    fn copy_file(&self, from: &Path, to: &Path, md: &sfs::Metadata) -> io::Result<()> {
        let src = File::open(from)?;
        let dst = sfs::OpenOptions::new().write(true).create_new(true).open(to)?;
        let r = self.copy_data(&src, &dst, md.len());
        if r.is_err() {
            drop(dst);
            let _ = sfs::remove_file(to);
            return r;
        }
        dst.set_permissions(md.permissions())?;
        let times = sfs::FileTimes::new().set_modified(md.modified()?).set_accessed(md.accessed()?);
        let _ = dst.set_times(times);
        Ok(())
    }

    /// Copy contents in chunks, kernel-side when possible.
    fn copy_data(&self, src: &File, dst: &File, len: u64) -> io::Result<()> {
        const CHUNK: usize = 8 << 20;
        let mut left = len;
        let mut kernel = true;
        let mut buf = Vec::new();
        while left > 0 || !kernel {
            self.check()?;
            let n = if kernel {
                // SAFETY: valid fds; null offsets use and advance the file positions.
                let n = unsafe { libc::copy_file_range(src.as_raw_fd(), std::ptr::null_mut(), dst.as_raw_fd(), std::ptr::null_mut(), CHUNK, 0) };
                if n < 0 {
                    let e = io::Error::last_os_error();
                    match e.raw_os_error() {
                        // Not supported here: fall back to read/write.
                        Some(libc::EXDEV | libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP) if left == len => {
                            kernel = false;
                            buf.resize(1 << 20, 0);
                            continue;
                        }
                        _ => return Err(e),
                    }
                }
                n as usize
            } else {
                let n = (&*src).read(&mut buf)?;
                (&*dst).write_all(&buf[..n])?;
                n
            };
            if n == 0 {
                break; // end of file (it may have shrunk meanwhile)
            }
            left = left.saturating_sub(n as u64);
            self.p.done_bytes.fetch_add(n as u64, Ordering::Relaxed);
        }
        Ok(())
    }

    /// Delete `p` (recursively), counting items as it goes.
    fn remove(&self, p: &Path) -> io::Result<()> {
        self.check()?;
        self.p.set_current(p);
        let md = sfs::symlink_metadata(p)?;
        if md.is_dir() {
            for e in sfs::read_dir(p)?.flatten() {
                self.remove(&e.path())?;
            }
            sfs::remove_dir(p)?;
        } else {
            sfs::remove_file(p)?;
        }
        self.p.done_items.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// Delete everything in a Trash's `files` and the `info` beside it.
    fn empty_in(&self, files: &Path, info: &Path) -> io::Result<()> {
        let items: Vec<PathBuf> = sfs::read_dir(files)?.flatten().map(|e| e.path()).collect();
        for i in &items {
            self.count_items(i)?;
        }
        self.p.counting.store(false, Ordering::Relaxed);
        for i in &items {
            self.remove(i).map_err(|e| context(e, i))?;
            if let Some(name) = i.file_name() {
                let mut record = name.to_os_string();
                record.push(".trashinfo");
                let _ = sfs::remove_file(info.join(record));
            }
        }
        Ok(())
    }

    /// Operations where any source or destination is a `rex://HOST/PATH` URI
    /// (same-host rename/copy/delete via `olo-rex-link fs`, cross-host and
    /// desktop↔host transfers via `olo-rex-sync` with progress and Stop).
    fn run_remote(&self, kind: Kind, sources: &[PathBuf], dest: Option<&Path>, targets: &[PathBuf], out: &mut Outcome) -> io::Result<()> {
        let created = &mut out.created;
        let moved = &mut out.moved;
        match kind {
            Kind::Delete => {
                self.p.total_items.store(sources.len() as u64, Ordering::Relaxed);
                self.p.counting.store(false, Ordering::Relaxed);
                for s in sources {
                    self.check()?;
                    self.p.set_current(s);
                    let rp = fs::rex_path(s).ok_or_else(|| io::Error::other("not a remote path"))?;
                    crate::rex::remove(&rp).map_err(|e| context(io::Error::other(e), s))?;
                    self.p.done_items.fetch_add(1, Ordering::Relaxed);
                }
            }
            Kind::PutBack => {
                self.p.total_items.store(sources.len() as u64, Ordering::Relaxed);
                self.p.counting.store(false, Ordering::Relaxed);
                for (s, target) in sources.iter().zip(targets) {
                    self.check()?;
                    self.p.set_current(s);
                    let (Some(sr), Some(tr)) = (fs::rex_path(s), fs::rex_path(target)) else {
                        return Err(io::Error::other("can’t undo across local and remote paths"));
                    };
                    let st = crate::rex::stat(&sr).map_err(|e| context(io::Error::other(e), s))?;
                    if !st.exists {
                        return Err(io::Error::other(olo_kit::tr!("“{}” isn't there any more", fs::leaf_name(s))));
                    }
                    let dst_st = crate::rex::stat(&tr).map_err(|e| context(io::Error::other(e), target))?;
                    if dst_st.exists {
                        return Err(io::Error::other(olo_kit::tr!("something else is called “{}” there now", fs::leaf_name(target))));
                    }
                    let back = crate::rex::rename(&sr, &tr, false).map_err(|e| context(io::Error::other(e), s))?;
                    let back_pb = back.to_path_buf();
                    moved.push((s.clone(), back_pb.clone()));
                    created.push(back_pb);
                    self.p.done_items.fetch_add(1, Ordering::Relaxed);
                }
            }
            Kind::Copy | Kind::Duplicate => {
                self.p.total_items.store(sources.len() as u64, Ordering::Relaxed);
                for s in sources {
                    if !fs::is_remote(s) {
                        let _ = self.measure(s);
                    } else if let Some(rp) = fs::rex_path(s)
                        && let Ok(st) = crate::rex::stat(&rp)
                        && let Some(e) = st.entry
                    {
                        self.p.total_bytes.fetch_add(e.size, Ordering::Relaxed);
                    }
                }
                self.p.counting.store(false, Ordering::Relaxed);
                for s in sources {
                    self.check()?;
                    self.p.set_current(s);
                    let dir = match dest {
                        Some(d) => d.to_owned(),
                        None => fs::parent_of(s).ok_or_else(|| io::Error::other("no destination folder"))?,
                    };
                    let made = self.copy_any(s, &dir).map_err(|e| context(e, s))?;
                    created.push(made);
                    self.p.done_items.fetch_add(1, Ordering::Relaxed);
                }
            }
            Kind::Move => {
                let dir = dest.ok_or_else(|| io::Error::other("no destination"))?;
                self.p.total_items.store(sources.len() as u64, Ordering::Relaxed);
                for s in sources {
                    if !fs::is_remote(s) {
                        let _ = self.measure(s);
                    } else if let Some(rp) = fs::rex_path(s)
                        && let Ok(st) = crate::rex::stat(&rp)
                        && let Some(e) = st.entry
                    {
                        self.p.total_bytes.fetch_add(e.size, Ordering::Relaxed);
                    }
                }
                self.p.counting.store(false, Ordering::Relaxed);
                for s in sources {
                    self.check()?;
                    self.p.set_current(s);
                    match (fs::rex_path(s), fs::rex_path(dir)) {
                        (Some(sr), Some(dr)) if sr.host.eq_ignore_ascii_case(&dr.host) => {
                            let target = dr.join(sr.file_name());
                            let moved_to = crate::rex::rename(&sr, &target, true).map_err(|e| context(io::Error::other(e), s))?;
                            let pb = moved_to.to_path_buf();
                            moved.push((s.clone(), pb.clone()));
                            created.push(pb);
                        }
                        (None, None) => {
                            // Local item inside a mixed local/remote selection: the
                            // same move as everywhere else — a no-replace rename, or
                            // a staged copy published whole, its source let go of
                            // only once that is done and verified.
                            let mut mover = Moving::new(self, s, dir);
                            let target = fs::move_into_free(dir, &s.file_name().unwrap_or_default().to_string_lossy(), s, |_, to| mover.to(to)).map_err(|e| context(e, s))?;
                            moved.push((s.clone(), target.clone()));
                            created.push(target);
                        }
                        _ => {
                            let copied = self.copy_any_checked(s, dir, true).map_err(|e| context(e, s))?;
                            // Only remove source when the transfer explicitly confirmed
                            // completeness AND source identity/endpoint matches what was copied.
                            if !copied.complete {
                                return Err(context(io::Error::other("Transfer did not confirm completeness (update Rex); leaving original in place."), s));
                            }
                            if let Some((sr, is_remote_dir, expect_res)) = copied.remote_source {
                                if is_remote_dir {
                                    // Never recursively `remove_dir_all` a remote source
                                    // folder from root-only metadata: keep the source intact
                                    // so modified or newly added descendants cannot be lost.
                                    created.push(copied.made);
                                    return Err(context(
                                        io::Error::other("Copied folder safely, but kept the original remote folder because per-entry verified remote removal is not yet available."),
                                        s,
                                    ));
                                }
                                let expect = expect_res.map_err(|e| context(io::Error::other(e), s))?;
                                crate::rex::remove_verified(&sr, &expect).map_err(|e| context(io::Error::other(e), s))?;
                            } else if let Some(local_manifest) = copied.local_source {
                                local_manifest.remove_verified().map_err(|e| context(e, s))?;
                            } else {
                                return Err(context(io::Error::other("Missing verified source identity; leaving original in place."), s));
                            }
                            created.push(copied.made);
                        }
                    }
                    self.p.done_items.fetch_add(1, Ordering::Relaxed);
                }
            }
            _ => return Err(io::Error::other("This operation isn’t available for remote folders.")),
        }
        Ok(())
    }

    /// Copy one source (`s`, local or `rex://`) into folder `dir` (local or `rex://`).
    fn copy_any(&self, s: &Path, dir: &Path) -> io::Result<PathBuf> {
        self.copy_any_checked(s, dir, false).map(|c| c.made)
    }

    fn copy_any_checked(&self, s: &Path, dir: &Path, for_move: bool) -> io::Result<CopiedItem> {
        let leaf = fs::leaf_name(s);
        let same_parent = fs::parent_of(s).as_deref() == Some(dir);
        let wanted_name = if same_parent { fs::copy_name(&leaf) } else { leaf };
        match (fs::rex_path(s), fs::rex_path(dir)) {
            // Same remote host: native copy on the host (cancellable via Stop).
            (Some(sr), Some(dr)) if sr.host.eq_ignore_ascii_case(&dr.host) => {
                let target = dr.join(&wanted_name);
                let made = crate::rex::copy_remote(&sr, &target, self.cancel, Some(self.cancel_wake))?;
                Ok(CopiedItem { made: made.to_path_buf(), complete: true, remote_source: None, local_source: None })
            }
            // Remote -> Local: olo-rex-sync download with progress & Stop.
            (Some(sr), None) => {
                let st = crate::rex::stat(&sr).map_err(io::Error::other)?;
                if !st.exists {
                    return Err(io::Error::new(io::ErrorKind::NotFound, format!("“{}” doesn’t exist on {}.", sr.file_name(), sr.host)));
                }
                // Treat symlinks-to-directories as symlinks, never as real directories!
                let is_dir = st.entry.as_ref().is_some_and(|e| e.is_dir && !e.is_link);
                let expect_res = crate::rex::RemoveExpect::from_stat(&st);
                let target = fs::unique(dir, &wanted_name);
                let local_name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or(wanted_name);
                let res = crate::rex::download_checked(&sr, dir, &local_name, is_dir, self.p, self.cancel, Some(self.cancel_wake))?;
                let expect_res = expect_res.and_then(|exp| {
                    if let Some(dl_ep) = &res.endpoint_id
                        && exp.endpoint_id != *dl_ep
                    {
                        return Err("Remote host endpoint changed between stat and download.".into());
                    }
                    Ok(exp)
                });
                Ok(CopiedItem { made: res.path, complete: res.complete, remote_source: Some((sr, is_dir, expect_res)), local_source: None })
            }
            // Local -> Remote: olo-rex-sync upload with progress & Stop.
            (None, Some(dr)) => {
                let (is_dir, manifest) = if for_move {
                    let m = LocalSourceManifest::capture(s)?;
                    (m.is_dir, Some(m))
                } else {
                    (sfs::symlink_metadata(s)?.is_dir(), None)
                };
                let res = crate::rex::upload_checked(s, &dr, &wanted_name, is_dir, self.p, self.cancel, Some(self.cancel_wake))?;
                Ok(CopiedItem { made: res.path.to_path_buf(), complete: res.complete, remote_source: None, local_source: manifest })
            }
            // Remote host A -> Remote host B: exclusive 0700 stage on disk in /var/tmp per hop.
            (Some(sr), Some(dr)) => {
                let st = crate::rex::stat(&sr).map_err(io::Error::other)?;
                if !st.exists {
                    return Err(io::Error::new(io::ErrorKind::NotFound, format!("“{}” doesn’t exist on {}.", sr.file_name(), sr.host)));
                }
                let is_dir = st.entry.as_ref().is_some_and(|e| e.is_dir && !e.is_link);
                let expect_res = crate::rex::RemoveExpect::from_stat(&st);
                let stage_guard = StageDir::claim(Path::new("/var/tmp"))?;
                let dl = crate::rex::download_checked(&sr, &stage_guard.0, &wanted_name, is_dir, self.p, self.cancel, Some(self.cancel_wake))?;
                let expect_res = expect_res.and_then(|exp| {
                    if let Some(dl_ep) = &dl.endpoint_id
                        && exp.endpoint_id != *dl_ep
                    {
                        return Err("Source host endpoint changed between stat and download.".into());
                    }
                    Ok(exp)
                });
                let up = crate::rex::upload_checked(&dl.path, &dr, &wanted_name, is_dir, self.p, self.cancel, Some(self.cancel_wake))?;
                Ok(CopiedItem { made: up.path.to_path_buf(), complete: dl.complete && up.complete, remote_source: Some((sr, is_dir, expect_res)), local_source: None })
            }
            (None, None) => {
                let target = fs::copy_target(s, dir);
                self.copy(s, &target)?;
                Ok(CopiedItem { made: target, complete: true, remote_source: None, local_source: None })
            }
        }
    }
}

/// One item's way to a name: a no-replace rename where the volumes allow it, or
/// (across volumes) a copy into a stage of its own claimed on the destination's
/// volume, published with a no-replace rename, the source let go of only once it
/// is published and verified.
///
/// One of these is kept for an item's whole numbering: a name taken costs one
/// more publish, never another copy, and once a stage exists only the stage goes
/// to a name — the source is never renamed again. Stop is asked before each name
/// and before each publish; letting go of the source after a publish runs to its
/// end whatever Stop says, since stopping half-way would leave both copies
/// partial (the item is there, and it is said that what it came from is not).
struct Moving<'a, 'w> {
    w: &'a Worker<'w>,
    from: &'a Path,
    /// Where a stage is claimed: the destination's folder, or the Trash's own
    /// folder for the Trash (never its `files`, which an emptying swaps).
    stage_in: &'a Path,
    manifest: Option<LocalSourceManifest>,
    staged: Option<Staged>,
}

/// The copy, in a directory of this move's own, and that directory's descriptor:
/// publishing by it, a rename of the directory's own name can't send another
/// file to the target.
struct Staged {
    dir: StageDir,
    fd: File,
    child: OsString,
}

impl<'a, 'w> Moving<'a, 'w> {
    fn new(w: &'a Worker<'w>, from: &'a Path, stage_in: &'a Path) -> Self {
        Self { w, from, stage_in, manifest: None, staged: None }
    }

    /// `from` moved to `to`, never over anything there: `EEXIST` where the name
    /// is taken (the stage kept for the next name), the item where it was on any
    /// other failure, `There` where it is published and only part of the source
    /// could not be let go of.
    fn to(&mut self, to: &Path) -> Result<(), fs::Moved> {
        // (Stop between names, before anything is committed.)
        self.w.check().map_err(fs::Moved::Nowhere)?;
        if self.staged.is_none() {
            match fs::rename_new(self.from, to) {
                Ok(()) => return Ok(()),
                Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {}
                Err(e) => return Err(fs::Moved::Nowhere(e)),
            }
            // (Its own stage on the destination's volume, made once: a copy,
            // whole or not at all, that any number of taken names can be
            // published from.)
            self.w.measure(self.from).map_err(fs::Moved::Nowhere)?;
            let manifest = LocalSourceManifest::capture(self.from).map_err(|e| fs::Moved::Nowhere(context(e, self.from)))?;
            let dir = StageDir::claim(self.stage_in).map_err(|e| fs::Moved::Nowhere(context(e, self.stage_in)))?;
            let child = self.from.file_name().map(OsStr::to_os_string).ok_or_else(|| fs::Moved::Nowhere(io::Error::other("nothing to move: a path with no name")))?;
            let child_path = dir.0.join(&child);
            let fd = open_dir(&dir.0).map_err(|e| fs::Moved::Nowhere(context(e, &dir.0)))?;
            if let Err(e) = self.w.copy(self.from, &child_path) {
                // (What the copy made goes with the stage; the name it was going
                // to has never been touched.)
                return Err(fs::Moved::Nowhere(context(e, self.from)));
            }
            self.manifest = Some(manifest);
            self.staged = Some(Staged { dir, fd, child });
        }
        // (The copy is done: Stop is asked once more before anything is
        // published, and before every publish after a name taken.)
        self.w.check().map_err(fs::Moved::Nowhere)?;
        let staged = self.staged.as_ref().expect("a stage");
        match fs::rename_new_from(&staged.fd, &staged.child, to) {
            Ok(()) => {}
            Err(e) if e.raw_os_error() == Some(libc::EEXIST) => return Err(fs::Moved::Nowhere(io::Error::from_raw_os_error(libc::EEXIST))),
            Err(e) => {
                // (The stage goes, and where it was left is said.)
                let left = staged.dir.0.display().to_string();
                let said = self.clean();
                return Err(fs::Moved::Nowhere(match said {
                    Some(ce) => io::Error::other(olo_kit::tr!("“{}” couldn’t be put in place: {} Its copy is at “{}”, and couldn’t be removed: {}", to.display(), e, left, ce)),
                    None => context(e, to),
                }));
            }
        }
        // (Published: it is there, and the move has happened. Letting go of the
        // source is all that is left — only what was copied and still matches
        // goes — and a failure there is said as such, never taken for a move
        // that didn't happen.)
        let manifest = self.manifest.take().expect("a manifest");
        self.finish();
        manifest.remove_verified().map_err(|e| {
            fs::Moved::There(io::Error::other(olo_kit::tr!(
                "“{}” was copied to “{}”, but what it came from, “{}”, couldn’t all be removed: {}",
                fs::leaf_name(self.from),
                to.display(),
                self.from.display(),
                e
            )))
        })
    }

    /// The stage, removed: what this move claimed, and a failure said with where
    /// it was left.
    fn clean(&mut self) -> Option<io::Error> {
        match self.staged.take() {
            Some(staged) => staged.dir.remove().err(),
            None => None,
        }
    }

    /// The stage of a published copy: empty, so it goes quietly.
    fn finish(&mut self) {
        let _ = self.staged.take();
    }
}

/// A directory's descriptor, never following a link: what a staged copy is
/// published by.
fn open_dir(p: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    sfs::OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC).open(p)
}

struct CopiedItem {
    made: PathBuf,
    complete: bool,
    remote_source: Option<(olo_kit_base::tracker::RexPath, bool, Result<crate::rex::RemoveExpect, String>)>,
    local_source: Option<LocalSourceManifest>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LocalLeafSnap {
    path: PathBuf,
    dev: u64,
    ino: u64,
    size: u64,
    mtime: i64,
    mtime_nsec: i64,
    ctime: i64,
    ctime_nsec: i64,
}

impl LocalLeafSnap {
    fn from_meta(path: PathBuf, md: &sfs::Metadata) -> Self {
        Self { path, dev: md.dev(), ino: md.ino(), size: md.len(), mtime: md.mtime(), mtime_nsec: md.mtime_nsec(), ctime: md.ctime(), ctime_nsec: md.ctime_nsec() }
    }
}

/// Complete pre-transfer manifest of a local source (single file/symlink or
/// directory tree). On post-transfer deletion, every leaf is verified against
/// its pre-transfer `lstat` identity before unlinking, and directories are
/// removed bottom-up with non-recursive `rmdir` so modified or newly added
/// descendants are NEVER deleted.
struct LocalSourceManifest {
    is_dir: bool,
    leaves: Vec<LocalLeafSnap>,
    /// Directories in bottom-up (post-order) removal order.
    dirs_bottom_up: Vec<PathBuf>,
}

impl LocalSourceManifest {
    fn capture(root: &Path) -> io::Result<Self> {
        let md = sfs::symlink_metadata(root)?;
        if !md.is_dir() {
            return Ok(Self { is_dir: false, leaves: vec![LocalLeafSnap::from_meta(root.to_path_buf(), &md)], dirs_bottom_up: Vec::new() });
        }
        let mut leaves = Vec::new();
        let mut dirs_bottom_up = Vec::new();
        fn walk(dir: &Path, leaves: &mut Vec<LocalLeafSnap>, dirs_bottom_up: &mut Vec<PathBuf>) -> io::Result<()> {
            for entry in sfs::read_dir(dir)? {
                let entry = entry?;
                let p = entry.path();
                let emd = sfs::symlink_metadata(&p)?;
                if emd.is_dir() {
                    walk(&p, leaves, dirs_bottom_up)?;
                } else {
                    leaves.push(LocalLeafSnap::from_meta(p, &emd));
                }
            }
            dirs_bottom_up.push(dir.to_path_buf());
            Ok(())
        }
        walk(root, &mut leaves, &mut dirs_bottom_up)?;
        Ok(Self { is_dir: true, leaves, dirs_bottom_up })
    }

    fn remove_verified(&self) -> io::Result<()> {
        for leaf in &self.leaves {
            let md = sfs::symlink_metadata(&leaf.path).map_err(|_| io::Error::other("Source changed during transfer; leaving remaining original files in place."))?;
            if md.is_dir() || LocalLeafSnap::from_meta(leaf.path.clone(), &md) != *leaf {
                return Err(io::Error::other("Source changed during transfer; leaving modified file in place."));
            }
            sfs::remove_file(&leaf.path)?;
        }
        for dir in &self.dirs_bottom_up {
            // Non-recursive `rmdir` fails with ENOTEMPTY if any new file appeared
            // inside the folder during transfer, preserving the new file safely!
            sfs::remove_dir(dir).map_err(|e| {
                if e.raw_os_error() == Some(libc::ENOTEMPTY) || e.kind() == io::ErrorKind::DirectoryNotEmpty {
                    io::Error::other("New files appeared in the source folder during transfer; leaving remaining folder in place.")
                } else {
                    e
                }
            })?;
        }
        Ok(())
    }
}

/// A directory of one move's own, claimed exclusively (mode `0700`) in the
/// folder the item is going to, holding the copy until it is published. What
/// it removes is what it claimed, and only that (including `0555` read-only
/// subdirectories); a name that is taken is passed over, never removed.
struct StageDir(PathBuf);

impl StageDir {
    /// A new directory of its own in `parent`: a unique name, made
    /// exclusively, so a claim can never take another job's.
    fn claim(parent: &Path) -> io::Result<Self> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let pid = std::process::id();
        for _ in 0..128 {
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
            let dir = parent.join(format!(".olo-stage-{pid}-{seq}-{nanos}"));
            match sfs::DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => return Ok(Self(dir)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(io::ErrorKind::AlreadyExists, "could not claim a staging directory"))
    }

    /// It, and what a copy left inside it, removed (through the
    /// permission-aware walk; a stage already gone is not an error).
    fn remove(&self) -> io::Result<()> {
        remove_stage_dir(&self.0)
    }
}

struct StageDirGuard(*mut libc::DIR);
impl Drop for StageDirGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` came from `libc::fdopendir` and is closed once here.
            unsafe { libc::closedir(self.0) };
        }
    }
}

fn remove_stage_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let c_dir = std::ffi::CString::new(dir.as_os_str().as_bytes()).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL byte"))?;
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: `c_dir` is NUL-terminated.
    let raw_fd = unsafe { libc::open(c_dir.as_ptr(), flags) };
    if raw_fd < 0 {
        let err = io::Error::last_os_error();
        return if err.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(err) };
    }
    // SAFETY: `raw_fd` is newly opened and owned here.
    let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    empty_stage_dir(fd)?;
    match sfs::remove_dir(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn empty_stage_dir(fd: OwnedFd) -> io::Result<()> {
    use std::os::fd::IntoRawFd as _;
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if (st.st_mode & libc::S_IFMT) != libc::S_IFDIR {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "hop stage is not a directory"));
    }
    let euid = unsafe { libc::geteuid() };
    if st.st_uid != euid {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "hop stage not owned by current user"));
    }
    if (st.st_mode & 0o700) != 0o700 {
        let _ = unsafe { libc::fchmod(fd.as_raw_fd(), (st.st_mode & 0o7777) | 0o700) };
    }
    let raw = fd.into_raw_fd();
    let dirp = unsafe { libc::fdopendir(raw) };
    if dirp.is_null() {
        let err = io::Error::last_os_error();
        let _ = unsafe { OwnedFd::from_raw_fd(raw) };
        return Err(err);
    }
    let guard = StageDirGuard(dirp);
    let dir_fd = unsafe { libc::dirfd(guard.0) };
    let mut names: Vec<std::ffi::CString> = Vec::new();
    loop {
        unsafe { *libc::__errno_location() = 0 };
        let ent = unsafe { libc::readdir(guard.0) };
        if ent.is_null() {
            let err_no = unsafe { *libc::__errno_location() };
            if err_no != 0 {
                return Err(io::Error::from_raw_os_error(err_no));
            }
            break;
        }
        let cname = unsafe { std::ffi::CStr::from_ptr((*ent).d_name.as_ptr()) };
        let bytes = cname.to_bytes();
        if bytes == b"." || bytes == b".." {
            continue;
        }
        names.push(cname.to_owned());
    }
    for name in names {
        if unsafe { libc::unlinkat(dir_fd, name.as_ptr(), 0) } == 0 {
            continue;
        }
        let err = io::Error::last_os_error();
        if matches!(err.raw_os_error(), Some(libc::EISDIR | libc::EPERM)) {
            let open_flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
            let child_raw = unsafe { libc::openat(dir_fd, name.as_ptr(), open_flags) };
            if child_raw < 0 {
                return Err(io::Error::last_os_error());
            }
            let child_fd = unsafe { OwnedFd::from_raw_fd(child_raw) };
            empty_stage_dir(child_fd)?;
            if unsafe { libc::unlinkat(dir_fd, name.as_ptr(), libc::AT_REMOVEDIR) } != 0 {
                return Err(io::Error::last_os_error());
            }
        } else if err.kind() != io::ErrorKind::NotFound {
            return Err(err);
        }
    }
    Ok(())
}

impl Drop for StageDir {
    fn drop(&mut self) {
        let _ = remove_stage_dir(&self.0);
    }
}

/// What an emptying's folder in the Trash is called (".emptying 2", …).
const EMPTYING: &str = ".emptying";

/// Swap two paths, atomically (both stay there throughout).
fn exchange(a: &Path, b: &Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let (ca, cb) = (std::ffi::CString::new(a.as_os_str().as_bytes())?, std::ffi::CString::new(b.as_os_str().as_bytes())?);
    // SAFETY: two NUL-terminated paths, relative to nothing.
    let r = unsafe { libc::renameat2(libc::AT_FDCWD, ca.as_ptr(), libc::AT_FDCWD, cb.as_ptr(), libc::RENAME_EXCHANGE) };
    if r == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// An emptying cut short: what is left in `old_files` (and its records in
/// `old_info`) back in the Trash, under names free there.
fn put_back(old_files: &Path, old_info: &Path, files: &Path, info: &Path) {
    let Ok(left) = sfs::read_dir(old_files) else { return };
    for e in left.flatten() {
        let name = e.file_name();
        let target = fs::unique(files, &name.to_string_lossy());
        if sfs::rename(e.path(), &target).is_err() {
            continue;
        }
        let mut record = name.clone();
        record.push(".trashinfo");
        let mut to = target.file_name().unwrap_or_default().to_os_string();
        to.push(".trashinfo");
        let _ = sfs::rename(old_info.join(record), info.join(to));
    }
}

/// The status bar's trailing text: "12.3 of 45 MB" (or items).
pub fn amount(job: &Job) -> String {
    let p = &job.progress;
    let (tb, db) = (p.total_bytes.load(Ordering::Relaxed), p.done_bytes.load(Ordering::Relaxed));
    let (ti, di) = (p.total_items.load(Ordering::Relaxed), p.done_items.load(Ordering::Relaxed));
    if p.counting.load(Ordering::Relaxed) {
        "Preparing…".into()
    } else if tb > 0 {
        format!("{} of {}", fs::format_size(db.min(tb)), fs::format_size(tb))
    } else {
        format!("{} of {}", count(di.min(ti)), plural(ti, "item"))
    }
}

/// The line under the bar: the current item (cut short to fit, as it
/// changes), and how many items and the time left (shown whole).
pub fn detail(job: &Job) -> (String, String) {
    let p = &job.progress;
    let current = p.current.lock().map(|c| c.clone()).unwrap_or_default();
    let (tb, ti, di) = (p.total_bytes.load(Ordering::Relaxed), p.total_items.load(Ordering::Relaxed), p.done_items.load(Ordering::Relaxed));
    let mut parts = Vec::new();
    if p.counting.load(Ordering::Relaxed) {
        parts.push(olo_kit::words::count(ti, "1 item found so far", "{n} items found so far"));
    } else {
        if tb > 0 && ti > 1 {
            parts.push(format!("{} of {}", count(di.min(ti)), plural(ti, "item")));
        }
        // Estimate once there is enough to go on.
        let f = p.fraction() as f64;
        let elapsed = job.started.elapsed().as_secs_f64();
        if f > 0.02 && elapsed > 2.0 {
            let left = elapsed * (1.0 - f) / f;
            parts.push(if left < 60.0 { olo_kit::tr!("about {} s left", left.ceil().max(1.0)) } else { olo_kit::tr!("about {} min left", (left / 60.0).ceil()) });
        }
    }
    (current, parts.join(" · "))
}

/// 12,345
fn count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn plural(n: u64, what: &str) -> String {
    if n == 1 { format!("1 {what}") } else { format!("{} {what}s", count(n)) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::mpsc;

    /// How long a test waits for a worker before saying so.
    const WAIT: std::time::Duration = std::time::Duration::from_secs(20);

    fn run(kind: Kind, sources: Vec<PathBuf>, dest: Option<PathBuf>) -> Outcome {
        let (tx, rx) = mpsc::channel();
        start(1, kind, sources, dest, Vec::new(), move |o| tx.send(o).unwrap());
        rx.recv_timeout(WAIT).unwrap_or_else(|_| panic!("{kind:?}: the worker didn't finish within {WAIT:?}"))
    }

    #[test]
    fn an_emptying_swaps_and_puts_back_what_is_left() {
        let dir = std::env::temp_dir().join(format!("olo-empty-{}", std::process::id()));
        let _ = sfs::remove_dir_all(&dir);
        let (files, info, old_files, old_info) = (dir.join("files"), dir.join("info"), dir.join("s/files"), dir.join("s/info"));
        for d in [&files, &info, &old_files, &old_info] {
            sfs::create_dir_all(d).unwrap();
        }
        // Swapped at once: the Trash's folder is empty, what was in it aside.
        sfs::write(files.join("a.txt"), "a").unwrap();
        exchange(&files, &old_files).unwrap();
        assert!(sfs::read_dir(&files).unwrap().next().is_none());
        assert!(old_files.join("a.txt").exists());
        // Cancelled: it goes back, beside one trashed meanwhile.
        sfs::write(old_info.join("a.txt.trashinfo"), "[Trash Info]").unwrap();
        sfs::write(files.join("a.txt"), "new").unwrap();
        put_back(&old_files, &old_info, &files, &info);
        assert_eq!(sfs::read_to_string(files.join("a 2.txt")).unwrap(), "a");
        assert!(info.join("a 2.txt.trashinfo").exists() && sfs::read_dir(&old_files).unwrap().next().is_none());
        let _ = sfs::remove_dir_all(&dir);
    }

    fn run_pw(kind: Kind, sources: Vec<PathBuf>, dest: Option<PathBuf>, password: Option<&str>) -> Outcome {
        let (tx, rx) = mpsc::channel();
        start_with(1, kind, sources, dest, Vec::new(), password.map(str::to_owned), move |o| tx.send(o).unwrap());
        rx.recv().unwrap()
    }

    /// Compress beside, extract beside (into a folder named for it when
    /// it holds several things), a password asked for and checked.
    #[test]
    fn compress_and_extract() {
        let dir = std::env::current_exe().unwrap().parent().unwrap().join(format!("olo-arch-ops-{}", std::process::id()));
        let _ = sfs::remove_dir_all(&dir);
        sfs::create_dir_all(dir.join("photos/sub")).unwrap();
        sfs::write(dir.join("photos/sub/a.txt"), "a").unwrap();
        sfs::write(dir.join("notes.txt"), "n").unwrap();
        let o = run(Kind::Compress(olo_archive::Format::Zip), vec![dir.join("photos"), dir.join("notes.txt")], None);
        assert!(o.error.is_none(), "{o:?}");
        assert_eq!(o.created, [dir.join("Archive.zip")]);
        let o = run(Kind::Extract, vec![dir.join("Archive.zip")], None);
        assert_eq!(o.created, [dir.join("Archive")]);
        assert_eq!(sfs::read_to_string(dir.join("Archive/photos/sub/a.txt")).unwrap(), "a");
        // Undo puts what they made in the Trash: it's what they made.
        assert!(matches!(crate::undo::Change::of(Kind::Extract, &o), Some(crate::undo::Change::Made(_))));

        let o = run_pw(Kind::Compress(olo_archive::Format::SevenZip), vec![dir.join("notes.txt")], None, Some("pw"));
        assert_eq!(o.created, [dir.join("notes.txt.7z")]);
        let o = run(Kind::Extract, vec![dir.join("notes.txt.7z")], Some(dir.join("photos")));
        assert_eq!(o.needs_password, Some(false), "{o:?}");
        let o = run_pw(Kind::Extract, vec![dir.join("notes.txt.7z")], Some(dir.join("photos")), Some("no"));
        assert!(o.needs_password == Some(true) || o.error.is_some(), "{o:?}");
        let o = run_pw(Kind::Extract, vec![dir.join("notes.txt.7z")], Some(dir.join("photos")), Some("pw"));
        assert_eq!(o.created, [dir.join("photos/notes.txt")], "{o:?}");
        let _ = sfs::remove_dir_all(&dir);
    }

    #[test]
    fn copy_move_duplicate() {
        let dir = std::env::temp_dir().join(format!("olo-ops-{}", std::process::id()));
        let _ = sfs::remove_dir_all(&dir);
        sfs::create_dir_all(dir.join("a/sub")).unwrap();
        sfs::create_dir_all(dir.join("b")).unwrap();
        sfs::write(dir.join("a/sub/big.bin"), vec![7u8; 3 << 20]).unwrap();
        sfs::write(dir.join("a/x.txt"), "x").unwrap();
        std::os::unix::fs::symlink("x.txt", dir.join("a/link")).unwrap();

        let o = run(Kind::Copy, vec![dir.join("a")], Some(dir.join("b")));
        assert!(o.error.is_none(), "{o:?}");
        assert_eq!(o.created, [dir.join("b/a")]);
        assert_eq!(sfs::read(dir.join("b/a/sub/big.bin")).unwrap().len(), 3 << 20);
        assert_eq!(sfs::read_link(dir.join("b/a/link")).unwrap(), Path::new("x.txt"));

        let o = run(Kind::Duplicate, vec![dir.join("a/x.txt")], None);
        assert_eq!(o.created, [dir.join("a/x copy.txt")]);

        let o = run(Kind::Move, vec![dir.join("a/x copy.txt")], Some(dir.join("b")));
        assert_eq!(o.created, [dir.join("b/x copy.txt")]);
        assert!(!dir.join("a/x copy.txt").exists());
        let _ = sfs::remove_dir_all(&dir);
    }

    /// Items go back where their .trashinfo says, into folders made again
    /// if need be, never over something that has taken their place.
    #[test]
    fn restore_from_the_trash() {
        let dir = std::env::temp_dir().join(format!("olo-ops-r-{}", std::process::id()));
        let _ = sfs::remove_dir_all(&dir);
        let (files, info) = (dir.join("Trash/files"), dir.join("Trash/info"));
        sfs::create_dir_all(&files).unwrap();
        sfs::create_dir_all(&info).unwrap();
        sfs::create_dir_all(dir.join("docs")).unwrap();
        let trashed = |name: &str, from: &str| {
            sfs::write(files.join(name), name).unwrap();
            let path = dir.join(from).display().to_string().replace(' ', "%20");
            sfs::write(info.join(format!("{name}.trashinfo")), format!("[Trash Info]\nPath={path}\nDeletionDate=2026-10-26T22:00:00\n")).unwrap();
            files.join(name)
        };
        let a = trashed("a b.txt", "docs/a b.txt");
        let gone = trashed("deep.txt", "gone/away/deep.txt");
        let clash = trashed("taken.txt", "docs/taken.txt");
        sfs::write(dir.join("docs/taken.txt"), "new").unwrap();
        let o = run(Kind::Restore, vec![a, gone, clash], None);
        assert!(o.error.is_none(), "{o:?}");
        assert_eq!(o.created, [dir.join("docs/a b.txt"), dir.join("gone/away/deep.txt"), dir.join("docs/taken 2.txt")]);
        assert_eq!(sfs::read_to_string(dir.join("docs/taken.txt")).unwrap(), "new");
        assert_eq!(sfs::read_to_string(dir.join("docs/taken 2.txt")).unwrap(), "taken.txt");
        assert_eq!(sfs::read_dir(&files).unwrap().count() + sfs::read_dir(&info).unwrap().count(), 0, "nothing left in the Trash");
        // No record: an error, and it stays put.
        sfs::write(files.join("orphan"), "").unwrap();
        let o = run(Kind::Restore, vec![files.join("orphan")], None);
        assert!(o.error.is_some_and(|e| e.contains("no record")));
        assert!(files.join("orphan").exists());
        let _ = sfs::remove_dir_all(&dir);
    }

    /// What is in a folder, sorted (an entry that can't be read is a failure,
    /// never an empty folder).
    fn entries(dir: &Path) -> Vec<std::ffi::OsString> {
        let mut v: Vec<std::ffi::OsString> = sfs::read_dir(dir)
            .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
            .map(|e| e.map(|e| e.file_name()))
            .collect::<io::Result<Vec<_>>>()
            .unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
        v.sort();
        v
    }

    /// A folder of the test's own on /dev/shm (another file system here), made
    /// new; None where it is missing or is this one, said.
    fn on_another_volume(prefix: &str) -> Option<PathBuf> {
        use std::os::unix::fs::MetadataExt as _;
        let shm = Path::new("/dev/shm");
        match (sfs::metadata(shm), sfs::metadata("/var/tmp")) {
            (Ok(a), Ok(b)) if a.dev() != b.dev() => {}
            _ => {
                eprintln!("{prefix}: skipped, /dev/shm is not another file system here");
                return None;
            }
        }
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        loop {
            let dir = shm.join(format!("{prefix}-{}-{now}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
            match sfs::create_dir(&dir) {
                Ok(()) => return Some(dir),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("a test folder: {e}"),
            }
        }
    }

    /// A Move across file systems into a name that is taken keeps both — what
    /// was there and what came, the moved one numbered — and lets go of the
    /// source; and a Restore across file systems into a taken name likewise.
    /// (The fault: the copy's cleanup removing the file that was there, folder
    /// and all, while the move was said to have failed.)
    #[test]
    fn across_file_systems_into_a_taken_name_keeps_both() {
        let Some(other) = on_another_volume("olo-tracker-exdev") else { return };
        let dir = crate::fs::tests::fresh_test_dir("olo-tracker-exdev-test");
        let dest = dir.join("dest");
        sfs::create_dir_all(&dest).unwrap();
        sfs::create_dir_all(other.join("photos")).unwrap();
        sfs::write(other.join("photos/ours.txt"), "ours").unwrap();
        sfs::create_dir_all(dest.join("photos")).unwrap();
        sfs::write(dest.join("photos/theirs.txt"), "theirs").unwrap();
        let o = run(Kind::Move, vec![other.join("photos")], Some(dest.clone()));
        // (What was there first: the fault this is for removes it.)
        let there = entries(&dest.join("photos"));
        assert_eq!(there, ["theirs.txt"], "what was there is untouched");
        assert!(o.error.is_none(), "{o:?}");
        assert_eq!(o.moved, [(other.join("photos"), dest.join("photos 2"))]);
        assert_eq!(sfs::read_to_string(dest.join("photos/theirs.txt")).unwrap(), "theirs");
        assert_eq!(sfs::read_to_string(dest.join("photos 2/ours.txt")).unwrap(), "ours");
        assert!(!other.join("photos").exists(), "the source went with its copy");
        assert_eq!(entries(&dest).len(), 2, "and nothing of the copy is left beside it");
        // (And back: a Trash on this volume, the folder it came from on the
        // other, with something new of its own name there.)
        let (files, info) = (dir.join("Trash/files"), dir.join("Trash/info"));
        sfs::create_dir_all(&files).unwrap();
        sfs::create_dir_all(&info).unwrap();
        sfs::write(files.join("kept.txt"), "kept").unwrap();
        let origin = other.join("kept.txt");
        sfs::write(&origin, "new").unwrap();
        sfs::write(info.join("kept.txt.trashinfo"), format!("[Trash Info]\nPath={}\nDeletionDate=2026-11-30T10:00:00\n", origin.display())).unwrap();
        let o = run(Kind::Restore, vec![files.join("kept.txt")], None);
        assert!(o.error.is_none(), "{o:?}");
        assert_eq!(o.created, [other.join("kept 2.txt")]);
        assert_eq!(sfs::read_to_string(&origin).unwrap(), "new", "what came since is untouched");
        assert_eq!(sfs::read_to_string(other.join("kept 2.txt")).unwrap(), "kept");
        assert!(!files.join("kept.txt").exists(), "the Trash's copy is gone");
        assert_eq!(entries(&info).len(), 0, "and its record");
        let _ = sfs::remove_dir_all(&other);
        let _ = sfs::remove_dir_all(&dir);
    }

    /// A copy that can't be finished leaves no stage of its own behind, leaves a
    /// lookalike stage that isn't its own alone, and leaves the destination
    /// untouched. (The faults: a cleanup removing a directory it never claimed,
    /// and a retry loop leaving a partial tree for every collision inside the
    /// copy.)
    #[test]
    fn a_copy_that_fails_leaves_no_stage_of_its_own() {
        let Some(other) = on_another_volume("olo-tracker-stage") else { return };
        let dir = crate::fs::tests::fresh_test_dir("olo-tracker-stage-test");
        let dest = dir.join("dest");
        sfs::create_dir_all(&dest).unwrap();
        // (A lookalike stage, which isn't this move's: it and its file stay.)
        let decoy = dest.join(format!(".olo-stage-{}-0", std::process::id()));
        sfs::create_dir(&decoy).unwrap();
        sfs::write(decoy.join("theirs"), b"theirs").unwrap();
        // (A folder whose child is a socket: a copy makes the folder and the
        // file before it, then can't copy the socket — root or not.)
        let folder = other.join("box");
        sfs::create_dir(&folder).unwrap();
        sfs::write(folder.join("a.txt"), b"a").unwrap();
        let _listener = std::os::unix::net::UnixListener::bind(folder.join("a socket")).unwrap();
        let o = run(Kind::Move, vec![folder.clone()], Some(dest.clone()));
        assert!(o.error.is_some(), "{o:?}");
        assert_eq!(sfs::read(decoy.join("theirs")).unwrap(), b"theirs", "a lookalike stage isn't ours to remove");
        assert_eq!(entries(&dest), [decoy.file_name().unwrap()], "no stage of its own, nothing published");
        assert_eq!(sfs::read(folder.join("a.txt")).unwrap(), b"a", "the source is untouched");
        let _ = sfs::remove_dir_all(&other);
        let _ = sfs::remove_dir_all(&dir);
    }

    /// Once a copy is staged, a name taken costs another publish and nothing
    /// else: the source is never renamed again. (The fault: a retry renamed the
    /// source path again, so a folder swapped for a link to one on the
    /// destination's volume moved a different file there, dropped the copy and
    /// reported it as a source that had changed.)
    #[test]
    fn a_retry_publishes_the_stage_never_the_source_again() {
        let Some(other) = on_another_volume("olo-tracker-retry") else { return };
        let dir = crate::fs::tests::fresh_test_dir("olo-tracker-retry-test");
        let dest = dir.join("dest");
        sfs::create_dir_all(&dest).unwrap();
        // (Two names taken where it is going.)
        for name in ["box", "box 2"] {
            sfs::write(dest.join(name), b"taken").unwrap();
        }
        // (Its own folder, and a decoy of the same name on this volume.)
        sfs::create_dir_all(other.join("x/box")).unwrap();
        sfs::write(other.join("x/box/ours.txt"), b"ours").unwrap();
        let decoy = dir.join("decoy");
        sfs::create_dir_all(decoy.join("box")).unwrap();
        sfs::write(decoy.join("box/theirs.txt"), b"theirs").unwrap();
        let from = other.join("x/box");
        let p = Progress::default();
        let cancel = AtomicBool::new(false);
        let wake = CancelWake::new();
        let w = Worker { p: &p, cancel: &cancel, cancel_wake: &wake };
        let mut mover = Moving::new(&w, &from, &dest);
        for name in ["box", "box 2"] {
            match mover.to(&dest.join(name)) {
                Err(fs::Moved::Nowhere(e)) => assert_eq!(e.raw_os_error(), Some(libc::EEXIST), "{name}: {e}"),
                _ => panic!("{name}: not a name taken"),
            }
        }
        // (A synchroniser swaps the source's folder for a link to one here,
        // holding a folder of the same name.)
        sfs::rename(other.join("x"), other.join("x-moved")).unwrap();
        std::os::unix::fs::symlink(&decoy, other.join("x")).unwrap();
        let out = mover.to(&dest.join("box 3"));
        // (What is published is the copy that was staged, never the file the
        // link points at.)
        assert_eq!(sfs::read(dest.join("box 3/ours.txt")).unwrap(), b"ours");
        assert_eq!(sfs::read(decoy.join("box/theirs.txt")).unwrap(), b"theirs", "the file the link pointed at is untouched");
        assert_eq!(sfs::read(other.join("x-moved/box/ours.txt")).unwrap(), b"ours", "the source is still there");
        match out {
            Err(fs::Moved::There(e)) => assert!(e.to_string().contains("couldn’t all be removed"), "{e}"),
            _ => panic!("not a copy published with its source left"),
        }
        assert_eq!(entries(&dest).len(), 3, "two taken names and the published copy, nothing else");
        let _ = sfs::remove_dir_all(&other);
        let _ = sfs::remove_dir_all(&dir);
    }

    /// A name taken costs one more publish, never another copy: three taken
    /// names, one copy — what the status bar counts. (The fault: a 4 GiB move
    /// beside ten taken names copying the whole thing eleven times.)
    #[test]
    fn one_copy_for_three_taken_names() {
        let Some(other) = on_another_volume("olo-tracker-copy-once") else { return };
        let dir = crate::fs::tests::fresh_test_dir("olo-tracker-copy-once-test");
        let dest = dir.join("dest");
        sfs::create_dir_all(&dest).unwrap();
        for name in ["big", "big 2", "big 3"] {
            sfs::write(dest.join(name), b"taken").unwrap();
        }
        let size = 1 << 20;
        sfs::write(other.join("big"), vec![7u8; size]).unwrap();
        let (tx, rx) = mpsc::channel();
        let job = start(1, Kind::Move, vec![other.join("big")], Some(dest.clone()), Vec::new(), move |o| tx.send(o).unwrap());
        let o = rx.recv_timeout(WAIT).expect("the move");
        assert!(o.error.is_none(), "{o:?}");
        assert_eq!(o.moved, [(other.join("big"), dest.join("big 4"))]);
        let (done, total) = (job.progress.done_bytes.load(Ordering::Relaxed), job.progress.total_bytes.load(Ordering::Relaxed));
        assert_eq!((done, total), (size as u64, size as u64), "one copy of it, counted once");
        assert_eq!(sfs::read(dest.join("big 4")).unwrap().len(), size);
        let _ = sfs::remove_dir_all(&other);
        let _ = sfs::remove_dir_all(&dir);
    }

    /// A Trash move across volumes whose source can't all be let go of keeps its
    /// record, leaves the copy whole at its published path, and says both paths.
    /// (The faults: a record released once the item is in the Trash, so nothing
    /// can put it back — and an error that said "notes is notes".)
    #[test]
    fn a_trash_whose_source_cannot_all_be_removed_keeps_its_record() {
        let Some(other) = on_another_volume("olo-tracker-there") else { return };
        // (As root a read-only child is removable too, so there is no failure
        // to be had here: said, and passed over.)
        if unsafe { libc::geteuid() } == 0 {
            eprintln!("olo-tracker: a read-only child can be removed as root; this case needs a plain user");
            let _ = sfs::remove_dir_all(&other);
            return;
        }
        let dir = crate::fs::tests::fresh_test_dir("olo-tracker-there-test");
        let trash = dir.join("Trash");
        sfs::create_dir_all(&trash).unwrap();
        // (A folder with a read-only child: it copies, but its leaf can't be
        // unlinked, so the source can't all be let go of.)
        let from = other.join("box");
        sfs::create_dir_all(from.join("ro")).unwrap();
        sfs::write(from.join("ro/mine.txt"), b"mine").unwrap();
        sfs::set_permissions(from.join("ro"), sfs::Permissions::from_mode(0o555)).unwrap();
        let p = Progress::default();
        let cancel = AtomicBool::new(false);
        let wake = CancelWake::new();
        let w = Worker { p: &p, cancel: &cancel, cancel_wake: &wake };
        let mut mover = Moving::new(&w, &from, &trash);
        let e = fs::move_to_trash_in(&trash, &from, "box", &from, || Ok(()), |_, to| mover.to(to)).unwrap_err();
        let at = trash.join("files/box");
        assert_eq!(sfs::read(at.join("ro/mine.txt")).unwrap(), b"mine", "the copy is whole at its published path");
        let (origin, record) = fs::trash_origin(&at).unwrap();
        assert_eq!(origin, from, "its record says where it came from");
        assert!(record.exists(), "the record stays");
        let said = e.to_string();
        assert!(said.contains(&at.display().to_string()), "the published path: {said}");
        assert!(said.contains(&from.display().to_string()), "the source's path: {said}");
        assert!(from.join("ro/mine.txt").exists(), "the source's file is still there");
        assert_eq!(entries(&trash), ["files", "info"], "no stage of its own is left");
        // (Write access back on both copies — the published one is `0555` too —
        // and the fixtures go.)
        for ro in [from.join("ro"), at.join("ro")] {
            sfs::set_permissions(ro, sfs::Permissions::from_mode(0o755)).unwrap();
        }
        sfs::remove_dir_all(&other).unwrap();
        sfs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cancel_removes_partial_copy() {
        let dir = std::env::temp_dir().join(format!("olo-ops-c-{}", std::process::id()));
        let _ = sfs::remove_dir_all(&dir);
        sfs::create_dir_all(dir.join("dst")).unwrap();
        sfs::write(dir.join("f.bin"), vec![1u8; 1 << 20]).unwrap();
        let (tx, rx) = mpsc::channel();
        let job = start(1, Kind::Copy, vec![dir.join("f.bin")], Some(dir.join("dst")), Vec::new(), move |o| tx.send(o).unwrap());
        job.cancel.store(true, Ordering::Relaxed);
        let o = rx.recv().unwrap();
        // Either it finished before the cancel landed, or nothing is left behind.
        if o.cancelled {
            assert!(!dir.join("dst/f.bin").exists());
        }
        let _ = sfs::remove_dir_all(&dir);
    }

    #[test]
    fn hop_stage_dirs_are_exclusive_0700_and_clean_up_readonly_subdirs() {
        let h1 = StageDir::claim(Path::new("/var/tmp")).unwrap();
        let h2 = StageDir::claim(Path::new("/var/tmp")).unwrap();
        assert_ne!(h1.0, h2.0, "concurrent host-to-host hops must never share an outer stage");
        assert_eq!(sfs::metadata(&h1.0).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(sfs::metadata(&h2.0).unwrap().permissions().mode() & 0o777, 0o700);
        let ro = h1.0.join("sub");
        sfs::create_dir(&ro).unwrap();
        sfs::write(ro.join("f.txt"), b"x").unwrap();
        sfs::set_permissions(&ro, sfs::Permissions::from_mode(0o555)).unwrap();
        let p1 = h1.0.clone();
        let p2 = h2.0.clone();
        drop(h1);
        drop(h2);
        assert!(!p1.exists(), "hop stage with 0555 subdir must clean up on drop");
        assert!(!p2.exists());
    }

    #[test]
    fn verify_local_source_manifest_protects_replaced_modified_and_new_descendants() {
        let dir = PathBuf::from(format!("/var/tmp/olo-ops-snap-{}", std::process::id()));
        let _ = sfs::remove_dir_all(&dir);
        sfs::create_dir_all(&dir).unwrap();

        // 1. Single file replaced atomically with same length: manifest refuses deletion.
        let src = dir.join("doc.txt");
        sfs::write(&src, b"v1").unwrap();
        let manifest_file = LocalSourceManifest::capture(&src).unwrap();
        let tmp = dir.join("doc.tmp");
        sfs::write(&tmp, b"v2").unwrap();
        sfs::rename(&tmp, &src).unwrap();
        assert!(manifest_file.remove_verified().is_err(), "replaced single file must not be deleted");
        assert_eq!(sfs::read(&src).unwrap(), b"v2");

        // 2. Directory with a modified descendant: refuses deleting the modified file and keeps dir.
        let folder = dir.join("folder");
        sfs::create_dir_all(folder.join("sub")).unwrap();
        sfs::write(folder.join("sub/a.txt"), b"orig").unwrap();
        let m_mod = LocalSourceManifest::capture(&folder).unwrap();
        sfs::write(folder.join("sub/a.txt"), b"edited-during-transfer").unwrap();
        assert!(m_mod.remove_verified().is_err(), "modified descendant must not be deleted");
        assert_eq!(sfs::read(folder.join("sub/a.txt")).unwrap(), b"edited-during-transfer");

        // 3. Directory with a newly added descendant after manifest capture: non-recursive
        //    rmdir refuses ENOTEMPTY and leaves the new file completely intact!
        let folder2 = dir.join("folder2");
        sfs::create_dir_all(folder2.join("sub")).unwrap();
        sfs::write(folder2.join("sub/old.txt"), b"old").unwrap();
        let m_new = LocalSourceManifest::capture(&folder2).unwrap();
        sfs::write(folder2.join("sub/brand-new.txt"), b"precious-new").unwrap();
        let err = m_new.remove_verified().unwrap_err();
        assert!(err.to_string().contains("New files appeared"), "{err}");
        assert_eq!(sfs::read(folder2.join("sub/brand-new.txt")).unwrap(), b"precious-new");

        // 4. Unchanged directory removes cleanly leaf-by-leaf + bottom-up rmdir.
        let folder3 = dir.join("folder3");
        sfs::create_dir_all(folder3.join("sub")).unwrap();
        sfs::write(folder3.join("sub/ok.txt"), b"ok").unwrap();
        let m_ok = LocalSourceManifest::capture(&folder3).unwrap();
        m_ok.remove_verified().unwrap();
        assert!(!folder3.exists());

        // 5. Same-fs no-replace rename refuses clobbering an existing file or broken symlink.
        let s1 = dir.join("m1.txt");
        let d1 = dir.join("m2.txt");
        sfs::write(&s1, b"src").unwrap();
        std::os::unix::fs::symlink(dir.join("nowhere"), &d1).unwrap();
        assert_eq!(fs::rename_new(&s1, &d1).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert!(s1.exists());

        let _ = sfs::remove_dir_all(&dir);
    }
}
