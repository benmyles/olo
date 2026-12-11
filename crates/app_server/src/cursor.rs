//! The pointer: Olo's own, Haiku's system cursors (`olo-hvif`), or a
//! cursor theme the person chose instead (Preferences ▸ Appearance ▸
//! Pointer, `Appearance::pointer`: GNOME's Adwaita, KDE's Breeze; read by
//! `olo_xdg::cursors`), drawn at each output's scale and kept once drawn.
//! Named cursors, from our own decorations or from clients over
//! cursor-shape-v1, map onto them.

use olo_sync::Mutex;
use std::{
    collections::HashMap,
    str::FromStr as _,
    sync::{Arc, OnceLock},
};

pub use olo_hvif::cursor::Shape;
use smithay::{
    backend::{allocator::Fourcc, renderer::element::memory::MemoryRenderBuffer},
    input::pointer::{CursorIcon, CursorImageAttributes, CursorImageStatus},
    utils::{Logical, Point, Transform},
    wayland::compositor,
};

/// Every CSS cursor name (cursor-shape-v1's, and the freedesktop cursor
/// spec's).
pub const NAMES: [&str; 36] = [
    "default",
    "context-menu",
    "help",
    "pointer",
    "progress",
    "wait",
    "cell",
    "crosshair",
    "text",
    "vertical-text",
    "alias",
    "copy",
    "move",
    "no-drop",
    "not-allowed",
    "grab",
    "grabbing",
    "e-resize",
    "n-resize",
    "ne-resize",
    "nw-resize",
    "s-resize",
    "se-resize",
    "sw-resize",
    "w-resize",
    "ew-resize",
    "ns-resize",
    "nesw-resize",
    "nwse-resize",
    "col-resize",
    "row-resize",
    "all-scroll",
    "zoom-in",
    "zoom-out",
    "dnd-ask",
    "all-resize",
];

/// The Haiku cursor for a CSS / cursor-shape-v1 name.
pub fn shape_for(icon: CursorIcon) -> Shape {
    match icon {
        CursorIcon::ContextMenu => Shape::ContextMenu,
        CursorIcon::Help => Shape::Help,
        CursorIcon::Pointer => Shape::FollowLink,
        CursorIcon::Progress | CursorIcon::Wait => Shape::Progress,
        CursorIcon::Cell | CursorIcon::Crosshair => Shape::CrossHair,
        CursorIcon::Text => Shape::IBeam,
        CursorIcon::VerticalText => Shape::IBeamHorizontal,
        CursorIcon::Alias => Shape::CreateLink,
        CursorIcon::Copy => Shape::Copy,
        CursorIcon::Move | CursorIcon::AllScroll => Shape::Move,
        CursorIcon::NoDrop | CursorIcon::NotAllowed => Shape::NotAllowed,
        CursorIcon::Grab => Shape::Grab,
        CursorIcon::Grabbing => Shape::Grabbing,
        CursorIcon::EResize => Shape::ResizeEast,
        CursorIcon::NResize => Shape::ResizeNorth,
        CursorIcon::NeResize => Shape::ResizeNorthEast,
        CursorIcon::NwResize => Shape::ResizeNorthWest,
        CursorIcon::SResize => Shape::ResizeSouth,
        CursorIcon::SeResize => Shape::ResizeSouthEast,
        CursorIcon::SwResize => Shape::ResizeSouthWest,
        CursorIcon::WResize => Shape::ResizeWest,
        CursorIcon::EwResize | CursorIcon::ColResize => Shape::ResizeEastWest,
        CursorIcon::NsResize | CursorIcon::RowResize => Shape::ResizeNorthSouth,
        CursorIcon::NeswResize => Shape::ResizeNorthEastSouthWest,
        CursorIcon::NwseResize => Shape::ResizeNorthWestSouthEast,
        CursorIcon::ZoomIn => Shape::ZoomIn,
        CursorIcon::ZoomOut => Shape::ZoomOut,
        _ => Shape::SystemDefault,
    }
}

/// The pointers in use: Olo's own, or a cursor theme's (each name's file
/// and its sizes; a picture is read from its file as it is first drawn,
/// at the size the screen's scale wants).
#[derive(Debug, Default)]
pub struct Look {
    /// The theme's folder's name ("Adwaita"); empty for Olo's own.
    pub theme: String,
    cursors: HashMap<CursorIcon, olo_xdg::cursors::Sizes>,
}

impl Look {
    /// Theme `theme`'s cursors, found by each CSS name or its old X names
    /// (`left_ptr`, `xterm`), the theme's own before those it inherits:
    /// a few dozen small reads, so a worker's (`desktop.rs`). A name the
    /// theme has no cursor for is drawn as Olo's own; for "" (or a theme
    /// that isn't there) every one is.
    pub fn load(theme: &str) -> Look {
        Look::load_from(&olo_xdg::cursors::icon_dirs(), theme)
    }

    /// [`Look::load`] from the icon themes in `dirs`.
    fn load_from(dirs: &[std::path::PathBuf], theme: &str) -> Look {
        let mut cursors = HashMap::new();
        if !theme.is_empty() {
            for name in NAMES {
                let Ok(icon) = CursorIcon::from_str(name) else { continue };
                let names: Vec<&str> = std::iter::once(icon.name()).chain(icon.alt_names().iter().copied()).collect();
                let Some(path) = olo_xdg::cursors::find_in(dirs, theme, &names) else { continue };
                match olo_xdg::cursors::Sizes::read(&path) {
                    Ok(sizes) => {
                        cursors.insert(icon, sizes);
                    }
                    Err(e) => tracing::warn!(theme, cursor = name, "can't read the cursor theme's {}: {e}", path.display()),
                }
            }
            if cursors.is_empty() {
                tracing::warn!(theme, "no cursor theme of that name, or no cursors in it: Olo's own pointer");
            }
        }
        Look { theme: theme.to_owned(), cursors }
    }
}

/// The look in use, and how many looks there have been before it (what
/// the caches of pictures are of).
fn look() -> &'static Mutex<(u64, Arc<Look>)> {
    static LOOK: OnceLock<Mutex<(u64, Arc<Look>)>> = OnceLock::new();
    LOOK.get_or_init(Default::default)
}

/// Draw the pointer as `new` has it from now on.
pub fn set_look(new: Look) {
    let mut l = look().lock().unwrap_or_else(|e| e.into_inner());
    *l = (l.0 + 1, Arc::new(new));
}

/// The built-in cursor `status` asks for, if any (none when hidden or
/// when the client draws its own).
pub fn named(status: &CursorImageStatus) -> Option<CursorIcon> {
    match status {
        CursorImageStatus::Named(icon) => Some(*icon),
        _ => None,
    }
}

/// What to draw for the pointer in a screenshot: the built-in cursor,
/// standing in for one a client draws itself; nothing when hidden.
pub fn pictured(status: &CursorImageStatus) -> Option<CursorIcon> {
    match status {
        CursorImageStatus::Hidden => None,
        _ => Some(named(status).unwrap_or(CursorIcon::Default)),
    }
}

/// Where the pointer's hot pixel is in its image, for either kind, on a
/// screen of `scale` (the built-in cursor's, as drawn for it).
pub fn hotspot(status: &CursorImageStatus, scale: f64) -> Point<f64, Logical> {
    match status {
        CursorImageStatus::Surface(surface) => compositor::with_states(surface, |states| {
            states.data_map.get::<olo_sync::Mutex<CursorImageAttributes>>().map(|a| a.lock().unwrap_or_else(|e| e.into_inner()).hotspot).unwrap_or_default().to_f64()
        }),
        CursorImageStatus::Named(icon) => {
            let (x, y) = image(*icon, scale).hotspot;
            (f64::from(x) / scale, f64::from(y) / scale).into()
        }
        CursorImageStatus::Hidden => (0.0, 0.0).into(),
    }
}

/// A pointer drawn for a screen of one scale: `size` premultiplied RGBA
/// pixels covering `points` exactly there, so one pixel of it lands on
/// one of the screen's (a picture whose own size is no whole number of
/// points at that scale is padded with clear pixels on the right and
/// below: Haiku's 27 pixels at 1.25× are 21.6 points, padded to 30 for
/// 24); its hot pixel at `hotspot`.
#[derive(Debug)]
pub struct Image {
    pub size: (u32, u32),
    pub points: (i32, i32),
    pub hotspot: (u32, u32),
    pub rgba: Vec<u8>,
}

impl Image {
    fn exact(width: u32, height: u32, hotspot: (u32, u32), rgba: Vec<u8>, scale: f64) -> Image {
        let ((w, pw), (h, ph)) = (whole(width, scale), whole(height, scale));
        let rgba = if (w, h) == (width, height) {
            rgba
        } else {
            let mut padded = vec![0u8; (w * h * 4) as usize];
            for (row, from) in padded.chunks_exact_mut(w as usize * 4).zip(rgba.chunks_exact(width as usize * 4)) {
                row[..from.len()].copy_from_slice(from);
            }
            padded
        };
        Image { size: (w, h), points: (pw, ph), hotspot, rgba }
    }
}

/// The fewest pixels from `pixels` up that are a whole number of points
/// at `scale`, and that number; `pixels` as they are and their points
/// rounded if none is near (a scale such as 121/120).
fn whole(pixels: u32, scale: f64) -> (u32, i32) {
    (pixels..pixels + 32)
        .find_map(|p| {
            let points = (f64::from(p) / scale).round();
            (points >= 1.0 && (points * scale - f64::from(p)).abs() < 1e-6).then_some((p, points as i32))
        })
        .unwrap_or((pixels, (f64::from(pixels) / scale).round().max(1.0) as i32))
}

/// The cursor `icon` for a screen of `scale`, in the look in use: drawn
/// (or read) once, then shared.
pub fn image(icon: CursorIcon, scale: f64) -> Arc<Image> {
    type Drawn = (u64, HashMap<(CursorIcon, u64), Arc<Image>>);
    static CACHE: OnceLock<Mutex<Drawn>> = OnceLock::new();
    let mut cache = CACHE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    let (made, now) = look().lock().unwrap_or_else(|e| e.into_inner()).clone();
    if cache.0 != made {
        *cache = (made, HashMap::new());
    }
    cache.1.entry((icon, scale.to_bits())).or_insert_with(|| Arc::new(draw(&now, icon, scale))).clone()
}

/// `icon` as `look` has it at `scale`: the theme's picture of the size
/// nearest its own at that scale (24 points), else Olo's own drawn.
fn draw(look: &Look, icon: CursorIcon, scale: f64) -> Image {
    if let Some(sizes) = look.cursors.get(&icon) {
        let nominal = sizes.nearest(f64::from(olo_xdg::cursors::SIZE) * scale);
        match sizes.picture(nominal) {
            Ok(p) => return Image::exact(p.width, p.height, p.hotspot, p.rgba, scale),
            Err(e) => tracing::warn!(theme = look.theme, cursor = icon.name(), "can't read the cursor at {nominal} px: {e}; Olo's own"),
        }
    }
    let c = olo_hvif::cursor::render(shape_for(icon), scale);
    Image::exact(c.size, c.size, c.hotspot, c.rgba, scale)
}

/// Each cursor's buffer by name and scale, with the picture it holds.
type Buffers = HashMap<(CursorIcon, u64), (Arc<Image>, MemoryRenderBuffer)>;

thread_local! {
    static BUFFERS: std::cell::RefCell<Buffers> = Default::default();
}

/// `icon` at `scale` as a buffer for the renderer (premultiplied, its
/// texture kept once uploaded, a new one once the look changes), with
/// the picture it holds.
pub fn buffer(icon: CursorIcon, scale: f64) -> (MemoryRenderBuffer, Arc<Image>) {
    let image = image(icon, scale);
    BUFFERS.with_borrow_mut(|b| {
        let kept = b.entry((icon, scale.to_bits())).or_insert_with(|| (image.clone(), made(&image)));
        if !Arc::ptr_eq(&kept.0, &image) {
            *kept = (image.clone(), made(&image));
        }
        (kept.1.clone(), image)
    })
}

fn made(image: &Image) -> MemoryRenderBuffer {
    MemoryRenderBuffer::from_slice(&image.rgba, Fourcc::Abgr8888, (image.size.0 as i32, image.size.1 as i32), 1, Transform::Normal, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One pixel of a cursor lands on one of the screen's at every scale
    /// Olo offers: its pixels are a whole number of points there, and
    /// what padding that takes is clear. Without it Haiku's cursors at
    /// 1.25× (27 pixels for 22 points: 27.5) were stretched a pixel.
    #[test]
    fn a_cursor_covers_whole_points_at_every_scale() {
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0] {
            for icon in [CursorIcon::Default, CursorIcon::Text, CursorIcon::Wait] {
                let c = draw(&Look::default(), icon, scale);
                assert_eq!(f64::from(c.points.0) * scale, f64::from(c.size.0), "{icon:?} at {scale}");
                assert_eq!(f64::from(c.points.1) * scale, f64::from(c.size.1), "{icon:?} at {scale}");
                assert_eq!(c.rgba.len(), (c.size.0 * c.size.1 * 4) as usize);
                let drawn = olo_hvif::cursor::render(shape_for(icon), scale);
                for y in 0..c.size.1 {
                    for x in 0..c.size.0 {
                        let i = ((y * c.size.0 + x) * 4) as usize;
                        let was = (x < drawn.size && y < drawn.size).then(|| &drawn.rgba[((y * drawn.size + x) * 4) as usize..][..4]);
                        assert_eq!(&c.rgba[i..i + 4], was.unwrap_or(&[0; 4]), "{icon:?} at {scale}: ({x}, {y})");
                    }
                }
            }
        }
        assert_eq!(draw(&Look::default(), CursorIcon::Default, 1.25).size, (30, 30));
        assert_eq!(draw(&Look::default(), CursorIcon::Text, 2.0).hotspot, (14, 18));
    }

    /// A theme chosen is drawn: each name's cursor found by its CSS name
    /// or an old X one, at the size nearest 24 points times the scale,
    /// whole; a name it has no cursor for is Olo's own; and `wait` and
    /// `progress`, one Haiku cursor, are the theme's two.
    #[test]
    fn a_cursor_theme_is_drawn() {
        let root = std::path::Path::new("/var/tmp").join(format!("olo-cursor-look-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let cursors = root.join("Pretty/cursors");
        std::fs::create_dir_all(&cursors).unwrap();
        std::fs::write(root.join("Pretty/index.theme"), "[Icon Theme]\nName=Pretty\n").unwrap();
        // Olo's own drawings stand in for a theme's, written as Xcursor
        // files (22, 27, 33, 38, 44, 55, 66 and 88 pixels), each under a
        // name that isn't its own: the arrow's file is the help cursor.
        for (name, shape) in [("left_ptr", Shape::Help), ("wait", Shape::ZoomIn), ("progress", Shape::ZoomOut)] {
            std::fs::write(cursors.join(name), crate::xcursor::file(shape)).unwrap();
        }
        let look = Look::load_from(std::slice::from_ref(&root), "Pretty");
        assert_eq!(look.theme, "Pretty");
        for scale in [1.0, 2.0] {
            let c = draw(&look, CursorIcon::Default, scale);
            let help = olo_hvif::cursor::render(Shape::Help, scale);
            assert_eq!((c.size, c.hotspot), ((help.size, help.size), help.hotspot), "the theme's arrow at {scale}");
            assert_eq!(c.rgba, help.rgba);
        }
        // 1.5× wants 36: 38 pixels (the file's 1.75×), padded to 26
        // points' 39. 1.25× wants 30, as near 27 as 33: the larger,
        // padded to 28 points' 35.
        let c = draw(&look, CursorIcon::Default, 1.5);
        assert_eq!((c.size, c.hotspot), ((39, 39), olo_hvif::cursor::render(Shape::Help, 1.75).hotspot));
        assert_eq!(draw(&look, CursorIcon::Default, 1.25).size, (35, 35));
        let wait = draw(&look, CursorIcon::Wait, 1.0);
        assert_eq!(wait.rgba, olo_hvif::cursor::render(Shape::ZoomIn, 1.0).rgba);
        assert_eq!(draw(&look, CursorIcon::Progress, 1.0).rgba, olo_hvif::cursor::render(Shape::ZoomOut, 1.0).rgba);
        assert_eq!(draw(&look, CursorIcon::Text, 2.0).rgba, olo_hvif::cursor::render(Shape::IBeam, 2.0).rgba, "none in the theme: Olo's");
        // No such theme: Olo's own throughout.
        assert_eq!(draw(&Look::load_from(std::slice::from_ref(&root), "Gone"), CursorIcon::Default, 1.0).rgba, olo_hvif::cursor::render(Shape::SystemDefault, 1.0).rgba);
        std::fs::remove_dir_all(&root).unwrap();
    }
}

/// Where the pointer is drawn for a frame (`Track::at`): resampled onto
/// the frame clock, as `pace.rs` does for scrolling and Android does for
/// touch. A mouse reports at its own rate (125 Hz, 1000 Hz) against the
/// display's (60, 120 Hz): drawn at the last report's position, one
/// frame got two reports' worth of motion and the next three, and the
/// pointer moved unevenly though the hand didn't. The frame shown at a
/// vblank draws the pointer where it was `LATENCY` before that vblank,
/// interpolated between the reports either side of then; past the last
/// report it goes on at the last velocity, but at most `AHEAD` (an
/// extrapolation a frame long overshot every turn of the hand, 2026-11-01).
/// Nothing while the mouse is still (reports older than `STALE`), or
/// after something warped the pointer. OLO_POINTER_AHEAD=0 draws it at
/// its real position, as before.
#[derive(Debug, Default)]
pub struct Track {
    /// The last reports, oldest first: when (the input clock, monotonic,
    /// the vblanks' too) and where.
    reports: std::collections::VecDeque<(std::time::Duration, Point<f64, Logical>)>,
    /// Reports in the last second (their times), for the rate.
    recent: std::collections::VecDeque<std::time::Duration>,
    /// Gaps over `GAP` within a burst of motion, in the last minute:
    /// when, and how long.
    gaps: std::collections::VecDeque<(std::time::Duration, std::time::Duration)>,
}

/// Reports older than this say nothing about now (the mouse stopped).
const STALE: std::time::Duration = std::time::Duration::from_millis(40);
/// Drawn this far behind the vblank, so the position is interpolated
/// between reports, not guessed, at any report rate of 250 Hz and up.
const LATENCY: std::time::Duration = std::time::Duration::from_millis(4);
/// At most this far past the last report, along its motion.
const AHEAD: std::time::Duration = std::time::Duration::from_millis(4);
const KEPT: usize = 256;
/// Number of recent intervals sampled for `Track::usual` (keeps median O(1)
/// even when `KEPT` holds 32 ms of an 8 kHz mouse).
const USUAL_SAMPLE: usize = 32;
/// The velocity is taken over at least this span of reports: two reports
/// a millisecond apart say little (a 1 kHz mouse's noise).
const VELOCITY_SPAN: std::time::Duration = std::time::Duration::from_millis(6);
/// A gap between reports, while moving, is one worth counting (a 2.4
/// GHz receiver dropping packets, a receiver asleep) when it is longer
/// than this and half as long again as the device's own usual interval
/// (`Track::usual`): a 1 kHz mouse's missing 5 ms, a touchpad's (about
/// 7 ms between its reports, give or take one) a report missed. 5 ms alone counted every report of the P1's
/// touchpad as a gap, 1,100 a minute, 2026-11-17.
const GAP: std::time::Duration = std::time::Duration::from_millis(5);
/// Intervals needed before the usual one is known (a run's first few
/// reports judge nothing).
const USUAL_FROM: usize = 4;
/// Gaps are counted over this long.
const GAP_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);

impl Track {
    /// A pointer report: at `at` the pointer was at `pos`.
    pub fn note(&mut self, at: std::time::Duration, pos: Point<f64, Logical>) {
        if let Some(&(last, _)) = self.reports.back()
            && at > last
        {
            let gap = at - last;
            // (A pause of the hand is no gap: only within a run of reports,
            // the one before this gap recent.)
            // (The usual interval only asked for past `GAP`: a mouse's
            // every report isn't.)
            if gap < STALE
                && gap > GAP
                && let Some(usual) = self.usual()
                && gap > usual * 3 / 2
            {
                self.gaps.push_back((at, gap));
            }
        }
        if self.reports.len() == KEPT {
            self.reports.pop_front();
        }
        self.reports.push_back((at, pos));
        self.recent.push_back(at);
        while self.recent.front().is_some_and(|&t| at.saturating_sub(t) > std::time::Duration::from_secs(1)) {
            self.recent.pop_front();
        }
        while self.gaps.front().is_some_and(|&(t, _)| at.saturating_sub(t) > GAP_WINDOW) {
            self.gaps.pop_front();
        }
    }

    /// The usual interval between the reports kept, those of a run of
    /// motion (under `STALE`): their median, once there are `USUAL_FROM`.
    /// Whichever device is moving it sets it (one at a time, as hands go).
    fn usual(&self) -> Option<std::time::Duration> {
        let mut iv = [std::time::Duration::ZERO; USUAL_SAMPLE];
        let mut n = 0;
        let skip = self.reports.len().saturating_sub(USUAL_SAMPLE + 1);
        for (a, b) in self.reports.iter().skip(skip).zip(self.reports.iter().skip(skip + 1)) {
            let d = b.0.saturating_sub(a.0);
            if d < STALE && n < USUAL_SAMPLE {
                iv[n] = d;
                n += 1;
            }
        }
        if n < USUAL_FROM {
            return None;
        }
        let iv = &mut iv[..n];
        iv.sort_unstable();
        Some(iv[n / 2])
    }

    /// The pointer's reports: how many in the last second, how many gaps
    /// in the last minute (reports gone missing, `GAP`), the longest of
    /// them, and the usual interval between reports.
    pub fn health(&self) -> olo_protocol::PointerHealth {
        let interval = self.usual().unwrap_or_default();
        olo_protocol::PointerHealth {
            reports_second: self.recent.len() as u32,
            gaps_minute: self.gaps.len() as u32,
            longest_gap_us: self.gaps.iter().map(|(_, g)| g.as_micros() as u64).max().unwrap_or(0),
            interval_us: interval.as_micros() as u64,
        }
    }

    /// The last report's time, and the interval from the one before.
    pub fn last(&self) -> Option<(std::time::Duration, std::time::Duration)> {
        let n = self.reports.len();
        let (t1, _) = *self.reports.get(n.checked_sub(1)?)?;
        let t0 = self.reports.get(n.checked_sub(2)?).map_or(t1, |(t, _)| *t);
        Some((t1, t1 - t0))
    }

    /// Where the pointer is drawn for a frame shown at `target`, given
    /// where it is now (`now`).
    pub fn at(&self, target: std::time::Duration, now: Point<f64, Logical>) -> Point<f64, Logical> {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("OLO_POINTER_AHEAD").is_none_or(|v| v != "0")) {
            return now;
        }
        let n = self.reports.len();
        if n < 2 {
            return now;
        }
        let (t1, p1) = self.reports[n - 1];
        if p1 != now || target <= t1 && t1 - target > STALE || target > t1 && target - t1 > STALE {
            return now;
        }
        let t = target.saturating_sub(LATENCY);
        if t >= t1 {
            // Past the last report: on at its velocity, a little. The
            // velocity over the last `VELOCITY_SPAN` of reports, not the
            // last two (a 1 kHz mouse's two reports a millisecond apart
            // are noise; this made the drawn steps less even than the
            // real ones, 2026-11-01).
            let Some(&(t0, p0)) = self.reports.iter().rev().skip(1).find(|(t, _)| t1.saturating_sub(*t) >= VELOCITY_SPAN).or_else(|| self.reports.front()) else { return now };
            if t1 <= t0 || t1 - t0 > STALE || t1 - t0 < std::time::Duration::from_millis(2) {
                return now;
            }
            let lead = (t - t1).min(AHEAD).as_secs_f64();
            let dt = (t1 - t0).as_secs_f64();
            return Point::from((p1.x + (p1.x - p0.x) / dt * lead, p1.y + (p1.y - p0.y) / dt * lead));
        }
        // Between two reports: where it was then.
        for i in (1..n).rev() {
            let (ta, pa) = self.reports[i - 1];
            let (tb, pb) = self.reports[i];
            if ta <= t && t <= tb {
                if tb == ta {
                    return pb;
                }
                let f = (t - ta).as_secs_f64() / (tb - ta).as_secs_f64();
                return Point::from((pa.x + (pb.x - pa.x) * f, pa.y + (pb.y - pa.y) * f));
            }
        }
        now
    }
}

#[cfg(test)]
mod track_tests {
    use super::*;
    use std::time::Duration;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn interpolates_between_reports_a_little_behind() {
        let mut t = Track::default();
        t.note(ms(100), Point::from((0.0, 0.0)));
        t.note(ms(108), Point::from((8.0, 0.0)));
        t.note(ms(116), Point::from((16.0, 0.0)));
        // A frame at 118: drawn where it was at 114, between the last two.
        let p = t.at(ms(118), Point::from((16.0, 0.0)));
        assert_eq!((p.x, p.y), (14.0, 0.0));
    }

    #[test]
    fn goes_on_a_little_past_the_last_report() {
        let mut t = Track::default();
        t.note(ms(100), Point::from((0.0, 0.0)));
        t.note(ms(108), Point::from((8.0, 0.0)));
        // At 1 px/ms: a frame at 130 wants 126, 18 ms past the last report: capped at 4 ms.
        let p = t.at(ms(130), Point::from((8.0, 0.0)));
        assert_eq!((p.x, p.y), (12.0, 0.0));
        // A frame at 114 wants 110: 2 ms on.
        let p = t.at(ms(114), Point::from((8.0, 0.0)));
        assert_eq!((p.x, p.y), (10.0, 0.0));
    }

    #[test]
    fn stays_put_when_stopped_or_unsure() {
        let mut t = Track::default();
        let now = Point::from((18.0, 10.0));
        assert_eq!(t.at(ms(112), now), now);
        t.note(ms(100), Point::from((10.0, 10.0)));
        assert_eq!(t.at(ms(112), now), now);
        t.note(ms(108), now);
        assert_eq!(t.at(ms(200), now), now);
        assert_eq!(t.at(ms(112), Point::from((500.0, 500.0))), Point::from((500.0, 500.0)));
        assert_eq!(t.last(), Some((ms(108), ms(8))));
    }

    /// Reports gone missing are counted against the device's own pace:
    /// a touchpad's every report 7 ms apart is none, a mouse's 1 ms
    /// reports gone for 6 ms is one, the touchpad's missing one is one,
    /// and a hand's pause (past `STALE`) is none.
    #[test]
    fn gaps_are_reports_gone_missing_at_the_device_s_own_pace() {
        let us = Duration::from_micros;
        let mut pad = Track::default();
        for i in 0..200u64 {
            pad.note(us(7_000 * i + (i % 3) * 400), Point::from((i as f64, 0.0)));
        }
        assert_eq!(pad.health().gaps_minute, 0, "a touchpad's own pace");
        // (7.4, 7.4 and 6.2 ms apart, over and over.)
        assert_eq!(pad.health().interval_us, 7_400, "its usual interval");
        pad.note(us(7_000 * 199 + 14_000), Point::from((0.0, 0.0)));
        assert_eq!(pad.health().gaps_minute, 1, "one report missed");
        pad.note(us(7_000 * 199 + 14_000 + 300_000), Point::from((0.0, 0.0)));
        assert_eq!(pad.health().gaps_minute, 1, "a pause");

        let mut mouse = Track::default();
        for i in 0..100u64 {
            mouse.note(us(1_000 * i), Point::from((i as f64, 0.0)));
        }
        mouse.note(us(1_000 * 99 + 4_000), Point::from((0.0, 0.0)));
        assert_eq!(mouse.health().gaps_minute, 0, "4 ms is under GAP");
        mouse.note(us(1_000 * 99 + 4_000 + 6_000), Point::from((0.0, 0.0)));
        assert_eq!(mouse.health().gaps_minute, 1, "a 1 kHz mouse's 6 ms");
        // A run's first reports judge nothing.
        let mut new = Track::default();
        new.note(us(0), Point::from((0.0, 0.0)));
        new.note(us(20_000), Point::from((0.0, 0.0)));
        assert_eq!(new.health().gaps_minute, 0);
    }

    #[test]
    fn interpolates_and_extrapolates_at_8khz() {
        let us = Duration::from_micros;
        let mut t = Track::default();
        // 80 reports at 8 kHz (125 µs apart) = 10 ms of history, moving at 1 px/ms.
        for i in 0..=80u64 {
            t.note(us(100_000 + 125 * i), Point::from((0.125 * i as f64, 0.0)));
        }
        let now = Point::from((10.0, 0.0));
        // Frame target at 110 ms wants 106 ms (4 ms behind latest report): must interpolate
        // cleanly at 6.0 instead of falling back to `now` (10.0).
        let p = t.at(us(110_000), now);
        assert!((p.x - 6.0).abs() < 1e-6, "expected 6.0, got {}", p.x);
        // Frame target at 116 ms wants 112 ms (2 ms ahead of latest report at 110 ms):
        // must extrapolate smoothly at 12.0 using >= VELOCITY_SPAN (6 ms) of 8 kHz history.
        let p = t.at(us(116_000), now);
        assert!((p.x - 12.0).abs() < 1e-6, "expected 12.0, got {}", p.x);
        assert_eq!(t.health().interval_us, 125);
        assert_eq!(t.health().gaps_minute, 0);
    }

    /// What a report costs to note (release: `cargo test --release -p
    /// olo-app-server note_costs -- --ignored --nocapture`).
    #[test]
    #[ignore]
    fn note_costs() {
        let mut t = Track::default();
        let n = 2_000_000u64;
        let start = std::time::Instant::now();
        for i in 0..n {
            // A 1 kHz mouse, a report missing every 64.
            let at = Duration::from_micros(1_000 * i + if i % 64 == 0 { 3_000 } else { 0 });
            t.note(at, Point::from((i as f64, 0.0)));
        }
        let each = start.elapsed().as_nanos() as f64 / n as f64;
        println!("note: {each:.1} ns a mouse's report; {} gaps", t.health().gaps_minute);
        // A touchpad: 7 ms apart, each past `GAP`, so each asks the usual.
        let mut t = Track::default();
        let start = std::time::Instant::now();
        for i in 0..n {
            t.note(Duration::from_micros(7_000 * i + (i % 3) * 400), Point::from((i as f64, 0.0)));
        }
        let each = start.elapsed().as_nanos() as f64 / n as f64;
        println!("note: {each:.1} ns a touchpad's report; {} gaps", t.health().gaps_minute);
    }
}
