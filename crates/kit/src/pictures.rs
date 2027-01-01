//! Pictures made small (a wallpaper's preview, a picture file's), decoded
//! and shrunk on a thread of their own in the order asked for, kept by
//! the file (its path and when it last changed) and size. A drawing asks
//! as it's made; while its picture isn't ready it draws without, and is
//! drawn again, alone, when the picture comes
//! (`Painter::paint_unfinished`).
//!
//! Two kinds of picture leave that order. The one a person chose and
//! waits to see is made before anything else that waits, on a second
//! thread that makes only those ([`fitted_first`]: a viewer's picture,
//! chosen in its grid while the grid's small pictures are still on
//! their way). And a picture that may
//! be shown next can be asked for ahead ([`fitted_ahead`]: the pictures
//! the grid has in view, before one is chosen). Those are made when
//! nothing shown waits, and one a drawing then asks for takes its turn
//! among what's waited for.
//!
//! A notification's picture is another matter ([`covering`], [`carried`]:
//! the card of Deskbar's Inbox): its file is whatever its sender named,
//! so it is read only as the very file the notification came with
//! ([`open_file`]: a file of its own, opened without waiting, so a pipe
//! holds no worker), decoded within a bound ([`decode`]), and nothing of
//! it is looked at on the thread that draws.

use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Once},
    time::SystemTime,
};

use olo_interface::{DragImage, Painter, RenderImage};
use olo_protocol::notifications::FileId;
use olo_sync::{Condvar, Mutex};

/// A file, the size asked for, and when the file last changed. A height
/// of 0: no bigger than the width on a side ([`thumbnail`]); else fitted
/// within that many pixels ([`fitted`]).
type Key = (PathBuf, u32, u32, Option<SystemTime>);

enum Slot {
    Loading,
    Ready(Option<Arc<RenderImage>>),
}

static CACHE: Mutex<Option<HashMap<Key, Slot>>> = Mutex::new(None);

/// What's told when a picture it asked for is made ([`thumbnail_soon`]).
type Again = Box<dyn FnOnce() + Send>;
static WAITING: Mutex<Vec<(Key, Again)>> = Mutex::new(Vec::new());

/// What the worker is asked for: a file's picture made small, or a
/// notification's ([`covering`]).
enum Job {
    File(Key),
    Note(NoteKey),
}

/// What the worker has to make: what a person chose and waits to see
/// ([`fitted_first`]), the last asked for first; then what a drawing or
/// a view waits for, in the order asked for; and after all of that what
/// was asked for ahead ([`fitted_ahead`]).
struct Queue {
    first: VecDeque<Key>,
    waited: VecDeque<Job>,
    ahead: VecDeque<Key>,
}

/// Taken alone, or inside [`CACHE`]'s lock (never the other way round).
static QUEUE: Mutex<Queue> = Mutex::new(Queue { first: VecDeque::new(), waited: VecDeque::new(), ahead: VecDeque::new() });
/// Something was put in [`QUEUE`].
static ASKED: Condvar = Condvar::new();

/// How many pictures asked for ahead wait at most. A grid has a few
/// dozen in view; scrolled on, the ones asked for first give way.
const AHEAD_MOST: usize = 32;

impl Queue {
    /// What to make now.
    fn next(&mut self) -> Option<Job> {
        self.first.pop_front().map(Job::File).or_else(|| self.waited.pop_front()).or_else(|| self.ahead.pop_front().map(Job::File))
    }

    /// `key` is made before anything else that waits.
    fn ask_first(&mut self, key: Key) {
        self.first.push_front(key);
    }

    /// A person waits to see `key` now: wherever it waits, it is made
    /// before anything else that does.
    fn make_first(&mut self, key: &Key) {
        let is = |job: &Job| matches!(job, Job::File(k) if k == key);
        let waits = self.first.iter().position(|k| k == key).and_then(|at| self.first.remove(at));
        let waits = waits.or_else(|| self.ahead.iter().position(|k| k == key).and_then(|at| self.ahead.remove(at)));
        let waits = waits.or_else(|| match self.waited.iter().position(is).and_then(|at| self.waited.remove(at)) {
            Some(Job::File(key)) => Some(key),
            _ => None,
        });
        if let Some(key) = waits {
            self.first.push_front(key);
        }
    }

    /// `key` is asked for ahead. Returns what gives way to it and is not
    /// made: the same file asked for at another size (its place resized
    /// since: only the last size is made), and the oldest over
    /// [`AHEAD_MOST`].
    fn ask_ahead(&mut self, key: Key) -> Vec<Key> {
        let mut gone = Vec::new();
        self.ahead.retain(|k| {
            let same_file = k.0 == key.0;
            if same_file {
                gone.push(k.clone());
            }
            !same_file
        });
        self.ahead.push_back(key);
        while self.ahead.len() > AHEAD_MOST {
            gone.extend(self.ahead.pop_front());
        }
        gone
    }

    /// A drawing waits for `key` now: asked for ahead and not yet made,
    /// it takes its turn among what's waited for.
    fn wait_for(&mut self, key: &Key) {
        if let Some(key) = self.ahead.iter().position(|k| k == key).and_then(|at| self.ahead.remove(at)) {
            self.waited.push_back(Job::File(key));
        }
    }
}

/// Has the worker make `job` in its turn.
fn ask(job: Job) {
    QUEUE.lock().unwrap_or_else(|e| e.into_inner()).waited.push_back(job);
    wake(false);
}

/// When a picture a drawing asks for is made, among what waits.
#[derive(Clone, Copy)]
enum Turn {
    /// Before anything else ([`fitted_first`]).
    First,
    /// After what was asked for before it.
    Its,
}

/// Tells the workers the queue has something. The first picture asked
/// for starts the worker that makes everything, and the first a person
/// chose ([`fitted_first`]) starts a second that makes only those: what
/// a person waits to see then waits for no picture being made, a small
/// one or one asked for ahead. Both wait on [`ASKED`] when there is
/// nothing of theirs.
fn wake(first: bool) {
    static STARTED: Once = Once::new();
    static STARTED_FIRST: Once = Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("pictures".into()).spawn(|| work(false));
    });
    if first {
        STARTED_FIRST.call_once(|| {
            let _ = std::thread::Builder::new().name("pictures-first".into()).spawn(|| work(true));
        });
    }
    ASKED.notify_all();
}

/// A worker: makes what the queue has, one picture at a time, for as
/// long as the program runs. `only_first`: only what a person chose.
fn work(only_first: bool) {
    loop {
        let job = {
            let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                let job = if only_first { queue.first.pop_front().map(Job::File) } else { queue.next() };
                if let Some(job) = job {
                    break job;
                }
                queue = ASKED.wait(queue).unwrap_or_else(|e| e.into_inner());
            }
        };
        let key = match job {
            Job::File(key) => key,
            Job::Note(key) => {
                let made = make_covering(&key.0, key.1, (key.2, key.3));
                NOTES.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(key, NoteSlot::Ready(made));
                olo_interface::all_windows(|cx| cx.repaint_unfinished());
                continue;
            }
        };
        let img = if key.2 == 0 { make(&key.0, key.1) } else { make_fitted(&key.0, (key.1, key.2)) };
        CACHE.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(key.clone(), Slot::Ready(img));
        // What was drawn without it is drawn again, and what
        // waits to hand it on is told.
        olo_interface::all_windows(|cx| cx.repaint_unfinished());
        let waiting: Vec<Again> = {
            let mut w = WAITING.lock().unwrap_or_else(|e| e.into_inner());
            let (mine, rest) = std::mem::take(&mut *w).into_iter().partition(|(k, _)| *k == key);
            *w = rest;
            mine.into_iter().map(|(_, again)| again).collect()
        };
        for again in waiting {
            again();
        }
    }
}

/// The picture at `path` no bigger than `px` pixels on a side, its shape
/// kept, as the Interface Kit draws it (BGRA).
fn make(path: &Path, px: u32) -> Option<Arc<RenderImage>> {
    let (img, _) = olo_images::open(path).ok()?;
    let mut img = img.thumbnail(px, px).to_rgba8();
    for p in img.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new([image::Frame::new(img)])))
}

/// The picture at `path`, `px` device pixels at most on a side, for what
/// `g` is painting: None while it's made (the drawing is made again
/// when it has been), or if it isn't a picture that can be read.
pub fn thumbnail(g: &mut Painter, path: &Path, px: u32) -> Option<Arc<RenderImage>> {
    get(g, path, (px, 0), Turn::Its)
}

/// [`thumbnail`] for a view that hands its pictures on as it says what
/// it shows (a `ThumbnailPicker`'s choices), not a drawing: None while
/// it's made, and `again` is called once it has been, on the pictures'
/// thread (a view's `Cx::invalidator`, so it says what it shows again).
pub fn thumbnail_soon(path: &Path, px: u32, again: impl FnOnce() + Send + 'static) -> Option<Arc<RenderImage>> {
    let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let key: Key = (path.to_owned(), px, 0, mtime);
    {
        let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let map = c.get_or_insert_with(HashMap::new);
        match map.get(&key) {
            Some(Slot::Ready(img)) => return img.clone(),
            Some(Slot::Loading) => {
                WAITING.lock().unwrap_or_else(|e| e.into_inner()).push((key, Box::new(again)));
                return None;
            }
            None => {}
        }
        if map.len() > 64 {
            map.retain(|_, s| matches!(s, Slot::Loading));
        }
        map.insert(key.clone(), Slot::Loading);
        WAITING.lock().unwrap_or_else(|e| e.into_inner()).push((key.clone(), Box::new(again)));
    }
    ask(Job::File(key));
    None
}

/// The picture at `path` fitted whole within `place` device pixels, its
/// shape kept (to be centred there, a texture pixel to a device pixel):
/// resampled on its premultiplied colours (Lanczos made smaller,
/// Catmull-Rom made bigger), so one with clear corners (a person's round
/// picture) keeps clean edges. None while it's made (the drawing is made
/// again when it has been), or if it isn't a picture that can be read.
pub fn fitted(g: &mut Painter, path: &Path, place: (u32, u32)) -> Option<Arc<RenderImage>> {
    get(g, path, (place.0.max(1), place.1.max(1)), Turn::Its)
}

/// [`fitted`] for the one picture a person chose and waits to see (a
/// viewer's, chosen in its grid): made before anything else that waits,
/// the last asked for first. A grid's small pictures on their way, and
/// the sizes a window being resized has passed through, are made after
/// it, on a thread that makes nothing else, so a choice waits for no
/// other picture. One that already waits, in its turn or ahead
/// ([`fitted_ahead`]), moves to the front.
pub fn fitted_first(g: &mut Painter, path: &Path, place: (u32, u32)) -> Option<Arc<RenderImage>> {
    get(g, path, (place.0.max(1), place.1.max(1)), Turn::First)
}

/// [`fitted`] for a picture that may be shown next and isn't yet (a
/// viewer's grid has it in view): made when the worker has nothing a
/// drawing or a view waits for, so asking costs what's on the screen
/// nothing but the one picture being made at the time. None while it
/// waits or is made, and `again` is called once it has been, on the
/// pictures' thread, as [`thumbnail_soon`]'s is. A drawing that asks
/// for it meanwhile ([`fitted`], the same place) gets it in its turn
/// among what's waited for.
///
/// What's asked for ahead and not made yet gives way: a file asked for
/// again at another size is made at the last one only, and no more than
/// a few dozen wait, the first asked for dropped. `again` isn't called
/// for one that gave way: ask again each time it comes into view.
///
/// The pictures made are kept as [`fitted`]'s are: a few dozen, by the
/// file and size. Whoever asks ahead holds what it's handed for as long
/// as it means to show it at once.
pub fn fitted_ahead(path: &Path, place: (u32, u32), again: impl FnOnce() + Send + 'static) -> Option<Arc<RenderImage>> {
    let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let key: Key = (path.to_owned(), place.0.max(1), place.1.max(1), mtime);
    // (What gave way is dropped outside the locks: it's the asker's code.)
    let _gave_way: Vec<(Key, Again)> = {
        let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let map = c.get_or_insert_with(HashMap::new);
        match map.get(&key) {
            Some(Slot::Ready(img)) => return img.clone(),
            Some(Slot::Loading) => {
                WAITING.lock().unwrap_or_else(|e| e.into_inner()).push((key, Box::new(again)));
                return None;
            }
            None => {}
        }
        if map.len() > 64 {
            map.retain(|_, s| matches!(s, Slot::Loading));
        }
        map.insert(key.clone(), Slot::Loading);
        let gone = QUEUE.lock().unwrap_or_else(|e| e.into_inner()).ask_ahead(key.clone());
        for key in &gone {
            map.remove(key);
        }
        let mut w = WAITING.lock().unwrap_or_else(|e| e.into_inner());
        let (theirs, rest) = std::mem::take(&mut *w).into_iter().partition(|(k, _)| gone.contains(k));
        *w = rest;
        w.push((key, Box::new(again)));
        theirs
    };
    wake(false);
    None
}

/// [`fitted`]'s picture, made.
fn make_fitted(path: &Path, place: (u32, u32)) -> Option<Arc<RenderImage>> {
    let img = olo_images::open(path).ok()?.0.to_rgba8();
    let (sw, sh) = (img.width().max(1), img.height().max(1));
    let mut rgba = img.into_raw();
    premultiply(&mut rgba);
    let k = (place.0 as f32 / sw as f32).min(place.1 as f32 / sh as f32);
    let (w, h) = (((sw as f32 * k).round() as u32).max(1), ((sh as f32 * k).round() as u32).max(1));
    resampled(&rgba, (sw, sh), (w, h))
}

/// Straight RGBA made premultiplied, in place: what's resampled.
pub fn premultiply(rgba: &mut [u8]) {
    for p in rgba.as_chunks_mut::<4>().0 {
        let a = u32::from(p[3]);
        if a < 255 {
            for c in &mut p[..3] {
                *c = ((u32::from(*c) * a + 127) / 255) as u8;
            }
        }
    }
}

fn resampled_inner(rgba: &[u8], from: (u32, u32), to: (u32, u32), opaque: bool) -> Option<Arc<RenderImage>> {
    use std::cell::RefCell;
    use fast_image_resize::{
        FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer,
        images::{Image, ImageRef},
    };
    thread_local! {
        static RESIZER: RefCell<Resizer> = RefCell::new(Resizer::new());
    }
    let ((sw, sh), (w, h)) = (from, to);
    let mut out = if (sw, sh) == (w, h) {
        rgba.to_vec()
    } else {
        let from = ImageRef::new(sw, sh, rgba, PixelType::U8x4).ok()?;
        let mut to = Image::new(w, h, PixelType::U8x4);
        let filter = if w > sw || h > sh { FilterType::CatmullRom } else { FilterType::Lanczos3 };
        let opts = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(filter)).use_alpha(false);
        RESIZER.with(|cell| cell.borrow_mut().resize(&from, &mut to, &opts)).ok()?;
        to.into_vec()
    };
    // (Straight BGRA: as the Interface Kit draws it.)
    if opaque {
        for p in out.as_chunks_mut::<4>().0 {
            p.swap(0, 2);
        }
    } else {
        for p in out.as_chunks_mut::<4>().0 {
            let a = p[3];
            if a != 0 && a != 255 {
                let k = 255.0 / f32::from(a);
                for c in &mut p[..3] {
                    *c = (f32::from(*c) * k).round().min(255.0) as u8;
                }
            }
            p.swap(0, 2);
        }
    }
    Some(Arc::new(RenderImage::new([image::Frame::new(image::RgbaImage::from_raw(w, h, out)?)])))
}

/// Premultiplied RGBA pixels, `from` in size, resampled to `to` device
/// pixels (Lanczos made smaller; Catmull-Rom made bigger, as sharp to the
/// eye at a third of the cost), as a picture to draw a texel a device
/// pixel. Off the window's looper: it's milliseconds for a big one.
pub fn resampled(rgba: &[u8], from: (u32, u32), to: (u32, u32)) -> Option<Arc<RenderImage>> {
    resampled_inner(rgba, from, to, false)
}

/// Opaque RGBA pixels resampled to `to` device pixels with the same filter
/// choices as [`resampled`], skipping per-pixel alpha un-premultiplication.
pub fn resampled_opaque(rgba: &[u8], from: (u32, u32), to: (u32, u32)) -> Option<Arc<RenderImage>> {
    resampled_inner(rgba, from, to, true)
}

fn get(g: &mut Painter, path: &Path, (w, h): (u32, u32), turn: Turn) -> Option<Arc<RenderImage>> {
    let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let key: Key = (path.to_owned(), w, h, mtime);
    {
        let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let map = c.get_or_insert_with(HashMap::new);
        match map.get(&key) {
            Some(Slot::Ready(img)) => return img.clone(),
            Some(Slot::Loading) => {
                // (Asked for ahead: it's waited for now.)
                let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                match turn {
                    Turn::First => queue.make_first(&key),
                    Turn::Its => queue.wait_for(&key),
                }
                drop(queue);
                // (One moved to the front has a worker of its own to wake.)
                if matches!(turn, Turn::First) {
                    wake(true);
                }
                g.paint_unfinished();
                return None;
            }
            None => {}
        }
        // A few dozen kept: previews come a handful at a time.
        if map.len() > 64 {
            map.retain(|_, s| matches!(s, Slot::Loading));
        }
        map.insert(key.clone(), Slot::Loading);
    }
    g.paint_unfinished();
    match turn {
        Turn::First => {
            QUEUE.lock().unwrap_or_else(|e| e.into_inner()).ask_first(key);
            wake(true);
        }
        Turn::Its => ask(Job::File(key)),
    }
    None
}

/// A picture from pixels already as the Interface Kit draws them, BGRA
/// (`w` × `h`: a captured screen's frame, shrunk), to draw as it is.
pub fn from_bgra(w: u32, h: u32, bgra: Vec<u8>) -> Option<Arc<RenderImage>> {
    Some(Arc::new(RenderImage::new([image::Frame::new(image::RgbaImage::from_raw(w, h, bgra)?)])))
}

/// The file at `path`, opened to be read, if it's a file of its own (not
/// a pipe or a device, which could keep whoever opens it waiting for
/// ever: it's opened without waiting, and looked at as opened) and,
/// where `id` says, the very file a notification came with (whatever has
/// its name since). What's read from it is that file's.
pub fn open_file(path: impl AsRef<Path>, id: Option<FileId>) -> Option<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let file = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(path).ok()?;
    let m = file.metadata().ok()?;
    (m.is_file() && id.is_none_or(|id| FileId::of_meta(&m) == id)).then_some(file)
}

/// The most a picture read from a file a notification named takes,
/// decoded (bytes): a 64 megapixel one.
pub const DECODED_MOST: u64 = 256 << 20;

/// The picture in `file`, by what it holds (not its name), if it takes
/// no more than [`DECODED_MOST`] decoded.
pub fn decode(file: std::fs::File) -> Option<image::DynamicImage> {
    decode_within(std::io::BufReader::new(file), DECODED_MOST)
}

/// The picture `r` holds if it takes no more than `most` bytes as it's
/// decoded and as straight RGBA too (what's made of it: four bytes a
/// pixel, whatever it holds, so a grey one takes four times what it did
/// decoded): both told by its header, before any of it is decoded.
pub fn decode_within(r: impl std::io::BufRead + std::io::Seek, most: u64) -> Option<image::DynamicImage> {
    decoded(image::ImageReader::new(r).with_guessed_format().ok()?, most)
}

/// The picture `bytes` hold where they are a PNG or a JPEG, and it takes no more than
/// `most` bytes as it's decoded and as straight RGBA (as [`decode_within`]). Which it is is
/// read from its first bytes before any decoder is made, and no other format's decoder is
/// ever given them, whatever the build has (the workspace's `image` has every one Rex and
/// Screenshot use): for bytes from somewhere else, an agent's pin's.
pub fn decode_only(bytes: &[u8], most: u64) -> Option<image::DynamicImage> {
    let format = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        image::ImageFormat::Png
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        image::ImageFormat::Jpeg
    } else {
        return None;
    };
    decoded(image::ImageReader::with_format(std::io::Cursor::new(bytes), format), most)
}

fn decoded<R: std::io::BufRead + std::io::Seek>(mut r: image::ImageReader<R>, most: u64) -> Option<image::DynamicImage> {
    use image::ImageDecoder as _;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(most);
    r.limits(limits);
    let decoder = r.into_decoder().ok()?;
    let (w, h) = decoder.dimensions();
    let rgba = u64::from(w).checked_mul(u64::from(h)).and_then(|n| n.checked_mul(4));
    if decoder.total_bytes() > most || rgba.is_none_or(|b| b > most) {
        return None;
    }
    image::DynamicImage::from_decoder(decoder).ok()
}

/// A notification's picture file as it came, and the device pixels its
/// picture is to fill.
type NoteKey = (PathBuf, FileId, u32, u32);

/// A notification's picture, made: filling its place, and the whole of
/// it small (straight RGBA, [`CARRIED_MOST`] pixels at most on its long
/// side), from which what a drag of it carries is made ([`carried`]).
#[derive(Clone)]
struct NoteMade {
    shown: Arc<RenderImage>,
    whole: Arc<image::RgbaImage>,
}

enum NoteSlot {
    Loading,
    /// (None: not the file its notification came with any more, or not a
    /// picture that can be read.)
    Ready(Option<NoteMade>),
}

static NOTES: Mutex<Option<HashMap<NoteKey, NoteSlot>>> = Mutex::new(None);
/// How many are kept: a card's, at a scale or two.
const NOTES_KEPT: usize = 16;
/// The long side of the whole picture kept for a drag: what a drag
/// carries is 128 points at most, at 3× at most.
const CARRIED_MOST: u32 = 384;

/// A notification's picture, for a place it fills ([`covering`]).
pub enum Small {
    /// Being made: drawn again when it has been.
    Soon,
    Is(Arc<RenderImage>),
    /// Its file is gone, is another's now, or holds no picture.
    Not,
}

/// The picture in the file `path` that is `id` (the file a notification
/// came with), made to fill `place` device pixels: its middle, as wide
/// for its height as the place, resampled exactly (a texture pixel to a
/// device pixel). For what `g` is painting: [`Small::Soon`] while it's
/// made, on the pictures' thread, the drawing made again when it has
/// been. Nothing of the file is looked at here: kept by the path, the
/// file's identity and the place.
pub fn covering(g: &mut Painter, path: &Path, id: FileId, place: (u32, u32)) -> Small {
    let key: NoteKey = (path.to_owned(), id, place.0.max(1), place.1.max(1));
    {
        let mut c = NOTES.lock().unwrap_or_else(|e| e.into_inner());
        let map = c.get_or_insert_with(HashMap::new);
        match map.get(&key) {
            Some(NoteSlot::Ready(Some(made))) => return Small::Is(made.shown.clone()),
            Some(NoteSlot::Ready(None)) => return Small::Not,
            Some(NoteSlot::Loading) => {
                g.paint_unfinished();
                return Small::Soon;
            }
            None => {}
        }
        if map.len() >= NOTES_KEPT {
            map.retain(|_, s| matches!(s, NoteSlot::Loading));
        }
        map.insert(key.clone(), NoteSlot::Loading);
    }
    g.paint_unfinished();
    ask(Job::Note(key));
    Small::Soon
}

/// What a drag of that picture carries under the pointer
/// ([`dnd::picture_of`](crate::dnd::picture_of): the picture itself,
/// small, a line round it as its notification's banner's drag has), for
/// a window at `scale`: from the picture [`covering`] made, so None
/// until it has shown.
pub fn carried(path: &Path, id: FileId, scale: f32) -> Option<DragImage> {
    let edge = olo_theme::tint(crate::theme::palette().panel_background, 1.25);
    let whole = {
        let c = NOTES.lock().unwrap_or_else(|e| e.into_inner());
        c.as_ref()?.iter().find_map(|(k, slot)| match slot {
            NoteSlot::Ready(Some(made)) if k.0 == path && k.1 == id => Some(made.whole.clone()),
            _ => None,
        })?
    };
    crate::dnd::picture_of(&whole, scale, edge)
}

/// [`covering`]'s picture, made.
fn make_covering(path: &Path, id: FileId, place: (u32, u32)) -> Option<NoteMade> {
    let img = decode(open_file(path, Some(id))?)?.into_rgba8();
    let (sw, sh) = (img.width(), img.height());
    if sw == 0 || sh == 0 {
        return None;
    }
    // Its middle, as wide for its height as the place.
    let want = place.0 as f32 / place.1 as f32;
    let (cw, ch) = if sw as f32 / sh as f32 > want { (((sh as f32 * want).round() as u32).clamp(1, sw), sh) } else { (sw, ((sw as f32 / want).round() as u32).clamp(1, sh)) };
    let mut middle = image::imageops::crop_imm(&img, (sw - cw) / 2, (sh - ch) / 2, cw, ch).to_image().into_raw();
    premultiply(&mut middle);
    let shown = resampled(&middle, (cw, ch), place)?;
    let whole = if sw.max(sh) > CARRIED_MOST {
        // (Its shape kept.)
        let k = CARRIED_MOST as f32 / sw.max(sh) as f32;
        image::imageops::thumbnail(&img, ((sw as f32 * k).round() as u32).max(1), ((sh as f32 * k).round() as u32).max(1))
    } else {
        img
    };
    Some(NoteMade { shown, whole: Arc::new(whole) })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A notification's picture for its card: the middle of it, filling
    /// the place exactly and not squeezed into it (a wide screenshot in a
    /// square place shows its middle: here the seam between its red and
    /// blue halves, half of each); and only the file the notification
    /// came with: another given its name since makes none (the card then
    /// shows no picture, and hands nothing on).
    #[test]
    fn a_notes_picture_fills_its_place_from_the_file_it_came_with() {
        let dir = crate::test_dir::new("kit-covering-");
        let path = dir.path().join("screenshot1.png");
        image::RgbaImage::from_fn(400, 100, |x, _| if x < 200 { image::Rgba([255, 0, 0, 255]) } else { image::Rgba([0, 0, 255, 255]) }).save(&path).unwrap();
        let id = FileId::of(&path).unwrap();
        let made = make_covering(&path, id, (40, 40)).expect("made");
        assert_eq!(made.shown.size(0), olo_interface::size(olo_interface::DevicePixels(40), olo_interface::DevicePixels(40)));
        // (BGRA: red at its left edge, blue at its right.)
        let px = made.shown.as_bytes(0).unwrap();
        let at = |x: usize, y: usize| &px[(y * 40 + x) * 4..(y * 40 + x) * 4 + 4];
        assert_eq!((at(2, 20), at(37, 20)), (&[0, 0, 255, 255][..], &[255, 0, 0, 255][..]));
        // (The whole of it kept small, for what a drag carries.)
        assert_eq!((made.whole.width(), made.whole.height()), (384, 96));
        // Deleted, and another taken under its name.
        std::fs::rename(&path, dir.path().join("trashed.png")).unwrap();
        image::RgbaImage::from_pixel(8, 8, image::Rgba([0, 255, 0, 255])).save(&path).unwrap();
        assert!(make_covering(&path, id, (40, 40)).is_none());
    }

    fn key(name: &str, wide: u32) -> Key {
        (PathBuf::from(name), wide, 100, None)
    }

    fn files(queue: &mut Queue) -> Vec<(String, u32)> {
        std::iter::from_fn(|| queue.next())
            .map(|job| match job {
                Job::File(key) => (key.0.display().to_string(), key.1),
                Job::Note(_) => unreachable!("no test asks for a notification's"),
            })
            .collect()
    }

    fn queue() -> Queue {
        Queue { first: VecDeque::new(), waited: VecDeque::new(), ahead: VecDeque::new() }
    }

    /// The picture a person chose is made before a grid's small pictures
    /// that were asked for earlier, and before what was asked for ahead:
    /// chosen while those were on their way, it waited behind every one
    /// (a viewer just opened). The last chosen comes first, and one that
    /// already waits in another line moves to the front.
    #[test]
    fn what_a_person_chose_is_made_first() {
        let mut queue = queue();
        queue.waited.push_back(Job::File(key("small-1", 128)));
        queue.waited.push_back(Job::File(key("small-2", 128)));
        queue.ask_ahead(key("ahead-1", 200));
        queue.ask_ahead(key("ahead-2", 200));
        queue.ask_first(key("chosen-1", 200));
        queue.ask_first(key("chosen-2", 200));
        // (Asked for again by its drawing, and one nobody asked for.)
        queue.make_first(&key("chosen-2", 200));
        queue.make_first(&key("nobody's", 200));
        queue.make_first(&key("ahead-2", 200));
        queue.make_first(&key("small-2", 128));
        assert_eq!(files(&mut queue), [("small-2".into(), 128), ("ahead-2".into(), 200), ("chosen-2".into(), 200), ("chosen-1".into(), 200), ("small-1".into(), 128), ("ahead-1".into(), 200)]);
    }

    /// What's asked for ahead costs what a drawing waits for nothing:
    /// it's made after all of that, whichever was asked for first. A
    /// viewer that asks for its grid's pictures ahead would else keep the
    /// picture the person chose waiting behind them.
    #[test]
    fn what_is_waited_for_is_made_before_what_was_asked_for_ahead() {
        let mut queue = queue();
        assert!(queue.ask_ahead(key("ahead-1", 200)).is_empty());
        assert!(queue.ask_ahead(key("ahead-2", 200)).is_empty());
        queue.waited.push_back(Job::File(key("shown-1", 200)));
        queue.waited.push_back(Job::File(key("shown-2", 200)));
        assert_eq!(files(&mut queue), [("shown-1".into(), 200), ("shown-2".into(), 200), ("ahead-1".into(), 200), ("ahead-2".into(), 200)]);
    }

    /// A picture asked for ahead that a drawing then asks for (the
    /// person chose it) is waited for from then on: after what was
    /// waited for before it, and before the others asked for ahead.
    #[test]
    fn a_picture_asked_for_ahead_takes_its_turn_once_a_drawing_waits_for_it() {
        let mut queue = queue();
        for name in ["ahead-1", "ahead-2", "ahead-3"] {
            queue.ask_ahead(key(name, 200));
        }
        queue.waited.push_back(Job::File(key("shown", 200)));
        queue.wait_for(&key("ahead-3", 200));
        // (One nobody asked for ahead, or at another size: nothing moves.)
        queue.wait_for(&key("ahead-2", 300));
        assert_eq!(files(&mut queue), [("shown".into(), 200), ("ahead-3".into(), 200), ("ahead-1".into(), 200), ("ahead-2".into(), 200)]);
    }

    /// A window resized asks for each picture again at every size it
    /// passes through: only the last is made. And a long grid scrolled
    /// from end to end leaves no more than [`AHEAD_MOST`] waiting, the
    /// last asked for.
    #[test]
    fn what_is_asked_for_ahead_gives_way() {
        let mut queue = queue();
        assert!(queue.ask_ahead(key("a", 200)).is_empty());
        assert!(queue.ask_ahead(key("b", 200)).is_empty());
        assert_eq!(queue.ask_ahead(key("a", 210)), [key("a", 200)]);
        assert_eq!(queue.ask_ahead(key("a", 220)), [key("a", 210)]);
        assert_eq!(files(&mut queue), [("b".into(), 200), ("a".into(), 220)]);

        let mut gone = Vec::new();
        for n in 0..AHEAD_MOST + 3 {
            gone.extend(queue.ask_ahead(key(&format!("file-{n}"), 200)));
        }
        assert_eq!(gone, [key("file-0", 200), key("file-1", 200), key("file-2", 200)]);
        assert_eq!(files(&mut queue).len(), AHEAD_MOST);
    }

    /// Asked for ahead with no drawing and no window: the picture is
    /// made, fitted whole within the place, the asker is told on the
    /// pictures' thread, and asking again hands it over. One that gave
    /// way (asked for again at another size before it was made) is never
    /// told and its place in the store is free again.
    #[test]
    fn a_picture_asked_for_ahead_is_made_and_its_asker_told() {
        let dir = crate::test_dir::new("kit-ahead-");
        let path = dir.path().join("wide.png");
        image::RgbaImage::from_pixel(400, 100, image::Rgba([255, 0, 0, 255])).save(&path).unwrap();
        let (told, hears) = std::sync::mpsc::channel();
        let tell = told.clone();
        assert!(fitted_ahead(&path, (200, 200), move || tell.send(()).unwrap()).is_none());
        hears.recv_timeout(std::time::Duration::from_secs(30)).expect("told once made");
        let made = fitted_ahead(&path, (200, 200), || panic!("made already")).expect("made");
        assert_eq!(made.size(0), olo_interface::size(olo_interface::DevicePixels(200), olo_interface::DevicePixels(50)));

        // (The worker is held where it tells a first asker, while a
        // second picture gives way.)
        let other = dir.path().join("other.png");
        image::RgbaImage::from_pixel(8, 8, image::Rgba([0, 0, 255, 255])).save(&other).unwrap();
        let (go, held) = std::sync::mpsc::channel::<()>();
        let tell = told.clone();
        assert!(
            fitted_ahead(&other, (64, 64), move || {
                tell.send(()).unwrap();
                let _ = held.recv_timeout(std::time::Duration::from_secs(30));
            })
            .is_none()
        );
        hears.recv_timeout(std::time::Duration::from_secs(30)).expect("the worker is held");
        let gave_way = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let was_told = gave_way.clone();
        assert!(fitted_ahead(&path, (300, 300), move || was_told.store(true, std::sync::atomic::Ordering::SeqCst)).is_none());
        assert!(fitted_ahead(&path, (310, 310), move || told.send(()).unwrap()).is_none());
        let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        {
            let cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
            let map = cache.as_ref().unwrap();
            assert!(!map.contains_key(&(path.clone(), 300, 300, mtime)));
            assert!(matches!(map.get(&(path.clone(), 310, 310, mtime)), Some(Slot::Loading)));
        }
        go.send(()).unwrap();
        hears.recv_timeout(std::time::Duration::from_secs(30)).expect("the last size is made");
        assert!(!gave_way.load(std::sync::atomic::Ordering::SeqCst));
        assert!(fitted_ahead(&path, (310, 310), || {}).is_some());
    }
}
