//! What was typed and hasn't reached the program yet, shown where it will
//! go: over the caret, in a box that says it isn't the program's. As the
//! program draws each letter it leaves the box. (Its look is a stand-in for
//! a designer's.)

use std::time::{Duration, Instant};

use cosmic_text::{Attrs, Buffer, Color, Family, FontSystem, Metrics, Shaping, SwashCache};
use olo_remote::{
    pixels::{Picture, Rect},
    wire::Caret,
};
use wayland_client::{
    QueueHandle,
    protocol::{wl_subsurface::WlSubsurface, wl_surface::WlSurface},
};
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;
use xkbcommon::xkb::{Keysym, keysyms};

use super::{Globals, Sheet, Show, sheet};

/// What's answered sooner never shows here.
const AFTER: Duration = Duration::from_millis(60);
/// Slate, and white on it: the same in light and dark.
const BOX: u32 = 0xff5e_6e84;
const PAD: i32 = 3;

struct Letter {
    number: u64,
    what: String,
    since: Instant,
}

#[derive(Default)]
pub struct Bubble {
    letters: Vec<Letter>,
    /// Something else was done, so where more goes isn't known, until it's
    /// answered.
    stopped: Option<u64>,
    fonts: Option<(FontSystem, SwashCache)>,
    here: Option<Note>,
}

/// Words on a window, over what its program drew.
pub struct Note {
    on: u32,
    surface: WlSurface,
    sub: WlSubsurface,
    viewport: Option<WpViewport>,
    shows: (String, Option<Caret>, f64),
    _sheets: [Option<Sheet>; 2],
}

impl Note {
    fn new(g: &Globals, qh: &QueueHandle<Show>, on: u32, parent: &WlSurface) -> Option<Note> {
        let surface = g.compositor.create_surface(qh, ());
        let sub = g.subcompositor.as_ref()?.get_subsurface(&surface, parent, qh, ());
        sub.set_desync();
        // (A press there is one on the window under it.)
        let none = g.compositor.create_region(qh, ());
        surface.set_input_region(Some(&none));
        none.destroy();
        let viewport = g.viewporter.as_ref().map(|v| v.get_viewport(&surface, qh, ()));
        Some(Note { on, surface, sub, viewport, shows: (String::new(), None, 0.), _sheets: [None, None] })
    }

    fn put(&mut self, g: &Globals, qh: &QueueHandle<Show>, parent: &WlSurface, picture: &Picture, at: (i32, i32), scale: f64) {
        let Ok(mut s) = sheet(&g.shm, qh, (picture.w, picture.h), None, false) else { return };
        s.put(picture, &picture.bounds());
        self.sub.set_position(at.0, at.1);
        let points = |v: i32| (f64::from(v) / scale).round().max(1.) as i32;
        if let Some(viewport) = &self.viewport {
            viewport.set_destination(points(picture.w), points(picture.h));
        }
        self.surface.attach(Some(&s.buffer), 0, 0);
        self.surface.damage_buffer(0, 0, picture.w, picture.h);
        self.surface.commit();
        // (Where it is goes with what it's on.)
        parent.commit();
        // (The desktop may read the last until it has this one.)
        let [last, _] = std::mem::take(&mut self._sheets);
        self._sheets = [Some(s), last];
    }
}

impl Drop for Note {
    fn drop(&mut self) {
        if let Some(viewport) = &self.viewport {
            viewport.destroy();
        }
        self.sub.destroy();
        self.surface.destroy();
    }
}

impl Bubble {
    pub fn clear(&mut self) {
        self.letters.clear();
        self.stopped = None;
    }

    pub fn off(&mut self, window: u32) {
        self.here.take_if(|h| h.on == window);
    }

    /// The program drew what was typed up to this.
    pub fn shows(&mut self, number: u64) {
        self.letters.retain(|l| l.number > number);
        self.stopped.take_if(|n| *n <= number);
    }

    pub fn typed(&mut self, number: u64, what: &str, key: Keysym, plain: bool, since: Instant) {
        let shows = plain && !what.is_empty() && !what.chars().any(char::is_control);
        if shows && self.stopped.is_none() {
            self.letters.push(Letter { number, what: what.to_owned(), since });
        } else if key.raw() == keysyms::KEY_BackSpace && plain {
            self.letters.pop();
        } else if !key.is_modifier_key() {
            // (What was typed before it goes when it's answered.)
            self.stopped = Some(number);
        }
    }

    /// Shows what there is at the caret `on` says, or nothing. When to look
    /// again.
    pub fn show(&mut self, g: &Globals, qh: &QueueHandle<Show>, on: Option<(&Caret, WlSurface)>, scale: f64, now: Instant) -> Option<Instant> {
        let due = self.letters.first().map(|l| l.since + AFTER);
        let (Some((caret, parent)), Some(due)) = (on, due) else {
            self.here = None;
            return None;
        };
        if due > now {
            // (Between two letters, what's there stays till the next is due.)
            self.here = None;
            return Some(due);
        }
        let text: String = self.letters.iter().map(|l| l.what.as_str()).collect();
        let shows = (text, Some(caret.clone()), scale);
        if self.here.as_ref().is_some_and(|h| h.on == caret.id && h.shows == shows) {
            return None;
        }
        let tall = caret.at.h.clamp(14, 48);
        let size = tall as f32 * 0.72;
        let picture = self.drawn(&shows.0, tall, size, PAD, scale);
        // (About as wide there as here.)
        let past = if caret.past.is_empty() { 0 } else { self.drawn(&caret.past, 1, size, 0, 1.).w - 2 };
        let mut note = self.here.take().filter(|h| h.on == caret.id).or_else(|| Note::new(g, qh, caret.id, &parent))?;
        note.put(g, qh, &parent, &picture, (caret.at.x + past, caret.at.y), scale);
        note.shows = shows;
        self.here = Some(note);
        None
    }

    /// Says `what` at the top of a window, in the middle, where its title
    /// would be.
    pub fn note(&mut self, g: &Globals, qh: &QueueHandle<Show>, (id, inner, parent): (u32, Rect, &WlSurface), what: &str, scale: f64) -> Option<Note> {
        let picture = self.drawn(what, 26, 14., 10, scale);
        let mut note = Note::new(g, qh, id, parent)?;
        let wide = (f64::from(picture.w) / scale).round() as i32;
        note.put(g, qh, parent, &picture, (inner.x + (inner.w - wide) / 2, inner.y + 8), scale);
        Some(note)
    }

    /// The text in its box, this tall, in letters of this size,
    /// with this much room at its sides.
    fn drawn(&mut self, text: &str, tall: i32, size: f32, pad: i32, scale: f64) -> Picture {
        let (fonts, cache) = self.fonts.get_or_insert_with(|| (FontSystem::new(), SwashCache::new()));
        let px = |v: f64| (v * scale).round() as i32;
        let tall = px(f64::from(tall));
        let pad = px(f64::from(pad)).max(1);
        let size = size * scale as f32;
        let mut buffer = Buffer::new(fonts, Metrics::new(size, tall as f32));
        buffer.set_text(text, &Attrs::new().family(Family::SansSerif), Shaping::Advanced, None);
        buffer.shape_until_scroll(fonts, false);
        let wide = buffer.layout_runs().map(|r| r.line_w).fold(0., f32::max).ceil() as i32;
        let wide = wide.clamp(1, 4096);
        let mut p = Picture::new(wide + 2 * pad, tall);
        p.px.fill(BOX);
        for (x, y) in [(0, 0), (p.w - 1, 0), (0, p.h - 1), (p.w - 1, p.h - 1)] {
            p.row_mut(y, x, 1)[0] = 0;
        }
        buffer.draw(fonts, cache, Color::rgb(0xff, 0xff, 0xff), |x, y, w, h, color| {
            let a = u32::from(color.a());
            let r = Rect::new(x + pad, y, w as i32, h as i32).within(&Rect::new(0, 0, wide + 2 * pad, tall));
            for y in r.y..r.y + r.h {
                for to in p.row_mut(y, r.x, r.w) {
                    let mix = |by: u32| (((*to >> by) & 255) * (255 - a) + 255 * a) / 255;
                    *to = 0xff00_0000 | mix(16) << 16 | mix(8) << 8 | mix(0);
                }
            }
        });
        p
    }
}
