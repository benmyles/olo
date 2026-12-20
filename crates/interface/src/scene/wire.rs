//! A window's commits as bytes, for a window whose program runs on another
//! computer (a prototype: docs/designs/remote-windows.md).
//!
//! What crosses is the commit ([`crate::stage::Commit`]), not a frame: each
//! drawing once, when it is made, then where the drawings go. The far end
//! keeps the drawings, so it scrolls, and draws again, by itself.
//!
//! Every kind of thing is a fixed count of four-byte words. A thing is
//! written as which of its words differ from the thing before it and those
//! words, and the whole connection is one zstd stream, so a drawing made
//! again nearly as it was costs little. Glyphs and pictures are atlas
//! tiles, each sent once and named by a number after.
//!
//! What is read is never trusted: lengths are checked against what is
//! there, enums and tiles against what is known, and numbers are finite.

use std::{borrow::Cow, collections::HashMap, io::Write as _, sync::Mutex};

use super::*;
use crate::{
    AtlasKey, AtlasTextureKind, BackgroundTag, ColorSpace, CursorStyle, DevicePixels, LinearColorStop, PlatformAtlas,
    element::Motion,
    px,
    stage::{Commit, Item, Knob, Layer, MotionRegion, Reacts, Recording, WheelKind, WheelRegion},
};

/// Why bytes aren't a commit.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Bad(&'static str);

type Read<T> = Result<T, Bad>;

/// An atlas tile's pixels, as the far end needs them.
#[derive(Clone)]
pub(crate) struct TileData {
    kind: AtlasTextureKind,
    size: Size<DevicePixels>,
    bytes: Arc<[u8]>,
}

// ---- Words ----

/// The words of one thing being read.
struct Words<'a> {
    words: &'a [u32],
    tiles: &'a HashMap<u32, AtlasTile>,
}

impl Words<'_> {
    fn u(&mut self) -> Read<u32> {
        let (first, rest) = self.words.split_first().ok_or(Bad("a thing with too few words"))?;
        self.words = rest;
        Ok(*first)
    }

    fn f(&mut self) -> Read<f32> {
        let v = f32::from_bits(self.u()?);
        if v.is_finite() { Ok(v) } else { Err(Bad("a number that isn't finite")) }
    }

    fn flag(&mut self) -> Read<bool> {
        match self.u()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Bad("a flag that is neither")),
        }
    }

    fn s(&mut self) -> Read<ScaledPixels> {
        self.f().map(ScaledPixels)
    }

    fn at(&mut self) -> Read<Point<ScaledPixels>> {
        Ok(point(self.s()?, self.s()?))
    }

    fn bounds(&mut self) -> Read<Bounds<ScaledPixels>> {
        Ok(Bounds { origin: self.at()?, size: size(self.s()?, self.s()?) })
    }

    fn mask(&mut self) -> Read<ContentMask<ScaledPixels>> {
        Ok(ContentMask { bounds: self.bounds()? })
    }

    fn corners(&mut self) -> Read<Corners<ScaledPixels>> {
        Ok(Corners { top_left: self.s()?, top_right: self.s()?, bottom_right: self.s()?, bottom_left: self.s()? })
    }

    fn color(&mut self) -> Read<Hsla> {
        Ok(Hsla { h: self.f()?, s: self.f()?, l: self.f()?, a: self.f()? })
    }

    fn background(&mut self) -> Read<Background> {
        let mut b = Background::default();
        b.tag = match self.u()? {
            0 => BackgroundTag::Solid,
            1 => BackgroundTag::LinearGradient,
            2 => BackgroundTag::PatternSlash,
            _ => return Err(Bad("an unknown kind of background")),
        };
        b.color_space = match self.u()? {
            0 => ColorSpace::Srgb,
            1 => ColorSpace::Oklab,
            _ => return Err(Bad("an unknown colour space")),
        };
        b.solid = self.color()?;
        b.gradient_angle_or_pattern_height = self.f()?;
        for stop in &mut b.colors {
            *stop = LinearColorStop { color: self.color()?, percentage: self.f()? };
        }
        Ok(b)
    }

    fn tile(&mut self) -> Read<AtlasTile> {
        self.tiles.get(&self.u()?).cloned().ok_or(Bad("a tile that was never sent"))
    }
}

/// The words of one thing being written.
struct Put<'a> {
    words: &'a mut Vec<u32>,
    tiles: &'a mut dyn FnMut(&AtlasTile) -> u32,
}

impl Put<'_> {
    fn u(&mut self, v: u32) {
        self.words.push(v);
    }

    fn f(&mut self, v: f32) {
        self.words.push(v.to_bits());
    }

    fn at(&mut self, p: &Point<ScaledPixels>) {
        self.f(p.x.0);
        self.f(p.y.0);
    }

    fn bounds(&mut self, b: &Bounds<ScaledPixels>) {
        self.at(&b.origin);
        self.f(b.size.width.0);
        self.f(b.size.height.0);
    }

    fn corners(&mut self, c: &Corners<ScaledPixels>) {
        for v in [c.top_left, c.top_right, c.bottom_right, c.bottom_left] {
            self.f(v.0);
        }
    }

    fn color(&mut self, c: &Hsla) {
        for v in [c.h, c.s, c.l, c.a] {
            self.f(v);
        }
    }

    fn background(&mut self, b: &Background) {
        self.u(b.tag as u32);
        self.u(b.color_space as u32);
        self.color(&b.solid);
        self.f(b.gradient_angle_or_pattern_height);
        for stop in &b.colors {
            self.color(&stop.color);
            self.f(stop.percentage);
        }
    }

    fn tile(&mut self, t: &AtlasTile) {
        let id = (self.tiles)(t);
        self.u(id);
    }
}

/// Something that crosses as `N` words.
trait Wire: Sized {
    const N: usize;
    fn put(&self, to: &mut Put);
    fn take(from: &mut Words) -> Read<Self>;
}

impl Wire for Shadow {
    const N: usize = 18;
    fn put(&self, to: &mut Put) {
        to.u(self.order);
        to.f(self.blur_radius.0);
        to.bounds(&self.bounds);
        to.corners(&self.corner_radii);
        to.bounds(&self.content_mask.bounds);
        to.color(&self.color);
    }
    fn take(from: &mut Words) -> Read<Self> {
        Ok(Shadow { order: from.u()?, blur_radius: from.s()?, bounds: from.bounds()?, corner_radii: from.corners()?, content_mask: from.mask()?, color: from.color()? })
    }
}

impl Wire for Quad {
    const N: usize = 39;
    fn put(&self, to: &mut Put) {
        to.u(self.order);
        to.u(self.border_style as u32);
        to.bounds(&self.bounds);
        to.bounds(&self.content_mask.bounds);
        to.background(&self.background);
        to.color(&self.border_color);
        to.corners(&self.corner_radii);
        let w = &self.border_widths;
        for v in [w.top, w.right, w.bottom, w.left] {
            to.f(v.0);
        }
    }
    fn take(from: &mut Words) -> Read<Self> {
        Ok(Quad {
            order: from.u()?,
            border_style: if from.flag()? { BorderStyle::Dashed } else { BorderStyle::Solid },
            bounds: from.bounds()?,
            content_mask: from.mask()?,
            background: from.background()?,
            border_color: from.color()?,
            corner_radii: from.corners()?,
            border_widths: Edges { top: from.s()?, right: from.s()?, bottom: from.s()?, left: from.s()? },
        })
    }
}

impl Wire for Underline {
    const N: usize = 15;
    fn put(&self, to: &mut Put) {
        to.u(self.order);
        to.bounds(&self.bounds);
        to.bounds(&self.content_mask.bounds);
        to.color(&self.color);
        to.f(self.thickness.0);
        to.u(self.wavy);
    }
    fn take(from: &mut Words) -> Read<Self> {
        Ok(Underline { order: from.u()?, pad: 0, bounds: from.bounds()?, content_mask: from.mask()?, color: from.color()?, thickness: from.s()?, wavy: from.u()? })
    }
}

impl Wire for Segment {
    const N: usize = 20;
    fn put(&self, to: &mut Put) {
        to.u(self.order);
        to.u(self.round);
        to.bounds(&self.bounds);
        to.bounds(&self.content_mask.bounds);
        to.color(&self.color);
        to.at(&self.from);
        to.at(&self.to);
        to.f(self.half_width.0);
        to.f(self.bottom.0);
    }
    fn take(from: &mut Words) -> Read<Self> {
        Ok(Segment {
            order: from.u()?,
            round: from.u()?,
            bounds: from.bounds()?,
            content_mask: from.mask()?,
            color: from.color()?,
            from: from.at()?,
            to: from.at()?,
            half_width: from.s()?,
            bottom: from.s()?,
        })
    }
}

impl Wire for Sector {
    const N: usize = 19;
    fn put(&self, to: &mut Put) {
        to.u(self.order);
        to.bounds(&self.bounds);
        to.bounds(&self.content_mask.bounds);
        to.color(&self.color);
        to.at(&self.center);
        to.f(self.inner.0);
        to.f(self.outer.0);
        to.f(self.start);
        to.f(self.sweep);
    }
    fn take(from: &mut Words) -> Read<Self> {
        Ok(Sector {
            order: from.u()?,
            pad: 0,
            bounds: from.bounds()?,
            content_mask: from.mask()?,
            color: from.color()?,
            center: from.at()?,
            inner: from.s()?,
            outer: from.s()?,
            start: from.f()?,
            sweep: from.f()?,
        })
    }
}

impl Wire for MonochromeSprite {
    const N: usize = 21;
    fn put(&self, to: &mut Put) {
        to.u(self.order);
        to.u(self.coverage);
        to.bounds(&self.bounds);
        to.bounds(&self.content_mask.bounds);
        to.color(&self.color);
        to.tile(&self.tile);
        let t = &self.transformation;
        for v in t.rotation_scale.as_flattened().iter().chain(&t.translation) {
            to.f(*v);
        }
    }
    fn take(from: &mut Words) -> Read<Self> {
        Ok(MonochromeSprite {
            order: from.u()?,
            coverage: from.u()?,
            bounds: from.bounds()?,
            content_mask: from.mask()?,
            color: from.color()?,
            tile: from.tile()?,
            transformation: TransformationMatrix { rotation_scale: [[from.f()?, from.f()?], [from.f()?, from.f()?]], translation: [from.f()?, from.f()?] },
        })
    }
}

impl Wire for PolychromeSprite {
    const N: usize = 17;
    fn put(&self, to: &mut Put) {
        to.u(self.order);
        to.u(self.nearest);
        to.u(u32::from(self.grayscale));
        to.f(self.opacity);
        to.bounds(&self.bounds);
        to.bounds(&self.content_mask.bounds);
        to.corners(&self.corner_radii);
        to.tile(&self.tile);
    }
    fn take(from: &mut Words) -> Read<Self> {
        Ok(PolychromeSprite {
            order: from.u()?,
            nearest: from.u()?,
            grayscale: from.flag()?,
            opacity: from.f()?,
            bounds: from.bounds()?,
            content_mask: from.mask()?,
            corner_radii: from.corners()?,
            tile: from.tile()?,
        })
    }
}

impl Wire for ImageTriangle {
    const N: usize = 27;
    fn put(&self, to: &mut Put) {
        to.u(self.order);
        to.f(self.opacity);
        to.bounds(&self.bounds);
        to.bounds(&self.content_mask.bounds);
        to.tile(&self.tile);
        for p in &self.corners {
            to.at(p);
        }
        for p in &self.uvs {
            to.f(p.x);
            to.f(p.y);
        }
        to.color(&self.tint);
    }
    fn take(from: &mut Words) -> Read<Self> {
        Ok(ImageTriangle {
            order: from.u()?,
            opacity: from.f()?,
            bounds: from.bounds()?,
            content_mask: from.mask()?,
            tile: from.tile()?,
            corners: [from.at()?, from.at()?, from.at()?],
            uvs: [point(from.f()?, from.f()?), point(from.f()?, from.f()?), point(from.f()?, from.f()?)],
            tint: from.color()?,
        })
    }
}

impl Wire for PathVertex<ScaledPixels> {
    const N: usize = 8;
    fn put(&self, to: &mut Put) {
        to.at(&self.xy_position);
        to.f(self.st_position.x);
        to.f(self.st_position.y);
        to.bounds(&self.content_mask.bounds);
    }
    fn take(from: &mut Words) -> Read<Self> {
        Ok(PathVertex { xy_position: from.at()?, st_position: point(from.f()?, from.f()?), content_mask: from.mask()? })
    }
}

/// A path but for its vertices: its order, where it is, its fill.
struct PathHead {
    order: DrawOrder,
    bounds: Bounds<ScaledPixels>,
    content_mask: ContentMask<ScaledPixels>,
    color: Background,
    vertices: u32,
}

impl Wire for PathHead {
    const N: usize = 27;
    fn put(&self, to: &mut Put) {
        to.u(self.order);
        to.bounds(&self.bounds);
        to.bounds(&self.content_mask.bounds);
        to.background(&self.color);
        to.u(self.vertices);
    }
    fn take(from: &mut Words) -> Read<Self> {
        Ok(PathHead { order: from.u()?, bounds: from.bounds()?, content_mask: from.mask()?, color: from.background()?, vertices: from.u()? })
    }
}

/// A run of glyphs of one order, as its recording holds it.
struct RunHead {
    glyphs: u32,
    reach: Bounds<ScaledPixels>,
}

impl Wire for RunHead {
    const N: usize = 5;
    fn put(&self, to: &mut Put) {
        to.u(self.glyphs);
        to.bounds(&self.reach);
    }
    fn take(from: &mut Words) -> Read<Self> {
        Ok(RunHead { glyphs: from.u()?, reach: from.bounds()? })
    }
}

impl Wire for Order {
    const N: usize = 5;
    fn put(&self, to: &mut Put) {
        to.u(self.kind as u32);
        to.bounds(&self.reach);
    }
    fn take(from: &mut Words) -> Read<Self> {
        const KINDS: [Kind; 11] =
            [Kind::None, Kind::Shadow, Kind::Quad, Kind::Path, Kind::Underline, Kind::Segment, Kind::Sector, Kind::Mono, Kind::Poly, Kind::ImageTriangle, Kind::Surface];
        let kind = *KINDS.get(from.u()? as usize).ok_or(Bad("an unknown kind of thing"))?;
        // (`last_texture` only says how a recording still being made goes on.)
        Ok(Order { kind, reach: from.bounds()?, last_texture: (0, 0) })
    }
}

/// An item, its recording by number.
struct Placed2 {
    list: u32,
    by: Point<ScaledPixels>,
    clip: Bounds<ScaledPixels>,
    layer: u32,
}

impl Wire for Placed2 {
    const N: usize = 8;
    fn put(&self, to: &mut Put) {
        to.u(self.list);
        to.at(&self.by);
        to.bounds(&self.clip);
        to.u(self.layer);
    }
    fn take(from: &mut Words) -> Read<Self> {
        Ok(Placed2 { list: from.u()?, by: from.at()?, clip: from.bounds()?, layer: from.u()? })
    }
}

/// A control's looks ([`crate::stage::Looks`]), each by its number.
struct LooksHead {
    item: u32,
    id: u64,
    rect: Bounds<ScaledPixels>,
    each: [u32; 4],
}

impl Wire for LooksHead {
    const N: usize = 11;
    fn put(&self, to: &mut Put) {
        to.u(self.item);
        to.u(self.id as u32);
        to.u((self.id >> 32) as u32);
        to.bounds(&self.rect);
        for id in self.each {
            to.u(id);
        }
    }
    fn take(from: &mut Words) -> Read<Self> {
        Ok(LooksHead { item: from.u()?, id: u64::from(from.u()?) | u64::from(from.u()?) << 32, rect: from.bounds()?, each: [from.u()?, from.u()?, from.u()?, from.u()?] })
    }
}

impl Wire for Layer {
    const N: usize = 20;
    fn put(&self, to: &mut Put) {
        to.u(self.id as u32);
        to.u((self.id >> 32) as u32);
        to.u(self.parent);
        to.bounds(&self.viewport);
        for v in [self.max.width, self.max.height, self.view.width, self.view.height, self.at.0.x, self.at.0.y] {
            to.f(v.0);
        }
        to.u(self.at.1);
        to.u(u32::from(self.axes.0));
        to.u(u32::from(self.axes.1));
        to.u(u32::from(self.set));
        let itself = self.itself.unwrap_or_default();
        to.u(u32::from(self.itself.is_some()));
        to.f(itself.x.0);
        to.f(itself.y.0);
    }
    fn take(from: &mut Words) -> Read<Self> {
        let id = u64::from(from.u()?) | u64::from(from.u()?) << 32;
        let (parent, viewport) = (from.u()?, from.bounds()?);
        let max = size(px(from.f()?), px(from.f()?));
        let view = size(px(from.f()?), px(from.f()?));
        let at = (point(px(from.f()?), px(from.f()?)), from.u()?);
        let (axes, set) = ((from.flag()?, from.flag()?), from.flag()?);
        let (is, by) = (from.flag()?, point(px(from.f()?), px(from.f()?)));
        Ok(Layer { id, parent, viewport, max, view, axes, at, set, itself: is.then_some(by) })
    }
}

impl Wire for WheelRegion {
    const N: usize = 6;
    fn put(&self, to: &mut Put) {
        to.u(self.layer);
        to.bounds(&self.rect);
        to.u(match self.kind {
            WheelKind::Taker => 0,
            WheelKind::Scroller(layer) => layer + 1,
        });
    }
    fn take(from: &mut Words) -> Read<Self> {
        let (layer, rect) = (from.u()?, from.bounds()?);
        Ok(WheelRegion { layer, rect, kind: from.u()?.checked_sub(1).map_or(WheelKind::Taker, WheelKind::Scroller) })
    }
}

impl Wire for MotionRegion {
    const N: usize = 6;
    fn put(&self, to: &mut Put) {
        to.u(self.layer);
        to.bounds(&self.rect);
        let every = match self.every {
            Motion::None => 0,
            Motion::Edge => 1,
            Motion::Every => 2,
            Motion::WithCommand => 3,
        };
        let cursor = self.cursor.and_then(|c| CURSORS.iter().position(|known| *known == c)).map_or(0, |i| i as u32 + 1);
        to.u(every | (self.reacts as u32) << 2 | cursor << 4);
    }
    fn take(from: &mut Words) -> Read<Self> {
        let (layer, rect) = (from.u()?, from.bounds()?);
        let how = from.u()?;
        let cursor = match how >> 4 {
            0 => None,
            n => Some(*CURSORS.get(n as usize - 1).ok_or(Bad("an unknown shape of pointer"))?),
        };
        let reacts = match how >> 2 & 3 {
            0 => Reacts::No,
            1 => Reacts::Pressed,
            2 => Reacts::Over,
            _ => return Err(Bad("an unknown way to react")),
        };
        let every = match how & 3 {
            0 => Motion::None,
            1 => Motion::Edge,
            2 => Motion::Every,
            3 => Motion::WithCommand,
            _ => return Err(Bad("an unknown kind of motion")),
        };
        Ok(MotionRegion { layer, rect, every, reacts, cursor })
    }
}

const CURSORS: [CursorStyle; 22] = {
    use CursorStyle::*;
    [
        Arrow, IBeam, Crosshair, ClosedHand, OpenHand, PointingHand, ResizeLeft, ResizeRight, ResizeLeftRight, ResizeUp, ResizeDown, ResizeUpDown, ResizeUpLeftDownRight, ResizeUpRightDownLeft,
        ResizeColumn, ResizeRow, IBeamCursorForVerticalLayout, OperationNotAllowed, DragLink, DragCopy, ContextualMenu, None,
    ]
};

impl Wire for Knob {
    const N: usize = 12;
    fn put(&self, to: &mut Put) {
        to.u(self.item);
        to.u(self.scroller as u32);
        to.u((self.scroller >> 32) as u32);
        to.u(u32::from(self.vertical));
        to.bounds(&self.track);
        to.bounds(&self.knob);
    }
    fn take(from: &mut Words) -> Read<Self> {
        Ok(Knob { item: from.u()?, scroller: u64::from(from.u()?) | u64::from(from.u()?) << 32, vertical: from.flag()?, track: from.bounds()?, knob: from.bounds()? })
    }
}

// ---- Bytes ----

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// A word: a whole number held as a float (most places and sizes), a small
/// integer (an order, a tile), or its four bytes.
fn put_word(out: &mut Vec<u8>, w: u32) {
    let f = f32::from_bits(w);
    if w < 1 << 20 {
        put_varint(out, u64::from(w) << 2 | 1);
    } else if f.abs() < 1_048_576.0 && (f as i32 as f32).to_bits() == w {
        let i = f as i32;
        put_varint(out, u64::from((i << 1 ^ i >> 31) as u32) << 2);
    } else {
        out.push(2);
        out.extend(w.to_le_bytes());
    }
}

struct Bytes<'a>(&'a [u8]);

impl<'a> Bytes<'a> {
    fn take(&mut self, n: usize) -> Read<&'a [u8]> {
        let (first, rest) = self.0.split_at_checked(n).ok_or(Bad("cut short"))?;
        self.0 = rest;
        Ok(first)
    }

    fn varint(&mut self) -> Read<u64> {
        let mut v = 0;
        for shift in (0..63).step_by(7) {
            let b = self.take(1)?[0];
            v |= u64::from(b & 0x7f) << shift;
            if b < 0x80 {
                return Ok(v);
            }
        }
        Err(Bad("a number too long"))
    }

    fn small(&mut self) -> Read<u32> {
        u32::try_from(self.varint()?).map_err(|_| Bad("a number too big"))
    }

    fn word(&mut self) -> Read<u32> {
        let v = self.varint()?;
        match v & 3 {
            0 => {
                let z = u32::try_from(v >> 2).map_err(|_| Bad("a number too big"))?;
                Ok((((z >> 1) as i32 ^ -((z & 1) as i32)) as f32).to_bits())
            }
            1 => u32::try_from(v >> 2).map_err(|_| Bad("a number too big")),
            2 => Ok(u32::from_le_bytes(self.take(4)?.try_into().expect("four bytes"))),
            _ => Err(Bad("an unknown kind of word")),
        }
    }
}

fn put_list<T: Wire>(out: &mut Vec<u8>, list: impl ExactSizeIterator<Item = T>, tiles: &mut dyn FnMut(&AtlasTile) -> u32) {
    put_varint(out, list.len() as u64);
    let (mut was, mut now) = (vec![0; T::N], Vec::with_capacity(T::N));
    for thing in list {
        now.clear();
        thing.put(&mut Put { words: &mut now, tiles });
        assert_eq!(now.len(), T::N, "a thing's words are counted");
        let mask = now.iter().zip(&was).enumerate().fold(0u64, |m, (i, (a, b))| m | u64::from(a != b) << i);
        put_varint(out, mask);
        for (a, b) in now.iter().zip(&was) {
            if a != b {
                put_word(out, *a);
            }
        }
        std::mem::swap(&mut was, &mut now);
    }
}

fn take_list<T: Wire>(from: &mut Bytes, tiles: &HashMap<u32, AtlasTile>) -> Read<Vec<T>> {
    let n = from.small()? as usize;
    // (Each is a byte at least: no more are made room for than can be there.)
    if n > from.0.len() {
        return Err(Bad("cut short"));
    }
    let mut out = Vec::with_capacity(n);
    let mut words = vec![0; T::N];
    for _ in 0..n {
        let mask = from.varint()?;
        if mask >> T::N != 0 {
            return Err(Bad("a word past the last"));
        }
        for (i, word) in words.iter_mut().enumerate() {
            if mask >> i & 1 == 1 {
                *word = from.word()?;
            }
        }
        out.push(T::take(&mut Words { words: &words, tiles })?);
    }
    Ok(out)
}

// ---- A recording ----

/// A glyph's words, as [`MonochromeSprite`]'s `Wire` has them.
type GlyphWords = [u32; MonochromeSprite::N];

/// Where in them its place is, and what clips it.
const PLACE: [usize; 2] = [2, 3];
const CLIP: std::ops::Range<usize> = 6..10;

/// How many glyphs in a row are worth saying where they were.
const COPIED: usize = 4;

/// `now` is `was` elsewhere, or clipped or stacked otherwise.
fn same_glyph(was: &GlyphWords, now: &GlyphWords) -> bool {
    (0..was.len()).all(|i| i == 0 || PLACE.contains(&i) || CLIP.contains(&i) || was[i] == now[i])
}

/// `was` moved by `by`, at `order` and clipped to `clip`.
fn moved_glyph(was: &GlyphWords, by: [f32; 2], order: u32, clip: &[u32]) -> GlyphWords {
    let mut now = *was;
    now[0] = order;
    for (at, by) in PLACE.into_iter().zip(by) {
        now[at] = (f32::from_bits(now[at]) + by).to_bits();
    }
    now[CLIP].copy_from_slice(clip);
    now
}

/// Glyphs, as what differs from `base`'s, a drawing the far end has: those
/// that were there before are named, with how far they moved (a page
/// scrolled, the lines under one typed in), and the rest written out.
fn put_glyphs(out: &mut Vec<u8>, glyphs: &[GlyphWords], base: &[GlyphWords]) {
    use std::hash::{Hash as _, Hasher as _};
    let key = |some: &[GlyphWords]| {
        let mut h = rustc_hash::FxHasher::default();
        for g in some {
            for (i, w) in g.iter().enumerate() {
                if i != 0 && !PLACE.contains(&i) && !CLIP.contains(&i) {
                    w.hash(&mut h);
                }
            }
        }
        h.finish()
    };
    let mut known: HashMap<u64, usize> = HashMap::new();
    for (at, some) in base.windows(COPIED).enumerate() {
        known.entry(key(some)).or_insert(at);
    }
    // How many from `at` on are `base`'s from `from` on, all moved alike.
    let run = |at: usize, from: usize| {
        let (Some(now), Some(was)) = (glyphs.get(at), base.get(from)) else { return (0, [0.; 2]) };
        let by = PLACE.map(|i| f32::from_bits(now[i]) - f32::from_bits(was[i]));
        let alike = glyphs[at..].iter().zip(&base[from..]).take_while(|(g, b)| same_glyph(b, g) && **g == moved_glyph(b, by, now[0], &now[CLIP])).count();
        (alike, by)
    };
    let mut written = 0;
    let mut was = [0; MonochromeSprite::N];
    let mut write = |out: &mut Vec<u8>, some: &[GlyphWords]| {
        if some.is_empty() {
            return;
        }
        put_varint(out, (some.len() as u64) << 1);
        for now in some {
            put_varint(out, now.iter().zip(&was).enumerate().fold(0u64, |m, (i, (a, b))| m | u64::from(a != b) << i));
            now.iter().zip(&was).filter(|(a, b)| a != b).for_each(|(a, _)| put_word(out, *a));
            was = *now;
        }
    };
    put_varint(out, glyphs.len() as u64);
    let (mut at, mut next) = (0, 0);
    while at < glyphs.len() {
        // (On from where the last ones were, first: a line like another is
        // taken for the one that moved with those before it.)
        let found = known.get(&key(&glyphs[at..(at + COPIED).min(glyphs.len())])).copied();
        let best = [Some(next), found].into_iter().flatten().map(|from| (run(at, from), from)).filter(|((n, _), _)| *n >= COPIED).max_by_key(|((n, _), _)| *n);
        let Some(((n, by), from)) = best else {
            at += 1;
            continue;
        };
        write(out, &glyphs[written..at]);
        put_varint(out, (n as u64) << 1 | 1);
        put_varint(out, from as u64);
        put_word(out, by[0].to_bits());
        put_word(out, by[1].to_bits());
        put_varint(out, glyphs[at][0].into());
        glyphs[at][CLIP].iter().for_each(|w| put_word(out, *w));
        at += n;
        (written, next) = (at, from + n);
    }
    write(out, &glyphs[written..]);
}

fn take_glyphs(from: &mut Bytes, base: &[GlyphWords]) -> Read<Vec<GlyphWords>> {
    let all = from.small()? as usize;
    if all > MOST / size_of::<GlyphWords>() {
        return Err(Bad("too many glyphs"));
    }
    let mut glyphs: Vec<GlyphWords> = Vec::new();
    let mut was = [0; MonochromeSprite::N];
    while glyphs.len() < all {
        let how = from.small()? as usize;
        let n = how >> 1;
        if n == 0 || n > all - glyphs.len() {
            return Err(Bad("more glyphs than there are"));
        }
        if how & 1 == 1 {
            let at = from.small()? as usize;
            let some = at.checked_add(n).and_then(|end| base.get(at..end)).ok_or(Bad("glyphs that were never sent"))?;
            let by = [f32::from_bits(from.word()?), f32::from_bits(from.word()?)];
            let order = from.small()?;
            let clip = [from.word()?, from.word()?, from.word()?, from.word()?];
            glyphs.extend(some.iter().map(|g| moved_glyph(g, by, order, &clip)));
            continue;
        }
        for _ in 0..n {
            let mask = from.varint()?;
            if mask >> MonochromeSprite::N != 0 {
                return Err(Bad("a word past the last"));
            }
            for (i, word) in was.iter_mut().enumerate() {
                if mask >> i & 1 == 1 {
                    *word = from.word()?;
                }
            }
            glyphs.push(was);
        }
    }
    Ok(glyphs)
}

/// A recording, its glyphs as what differs from `base`'s; and those, for
/// the next.
fn put_scene(out: &mut Vec<u8>, scene: &Scene, base: &[GlyphWords], tiles: &mut dyn FnMut(&AtlasTile) -> u32) -> Arc<[GlyphWords]> {
    put_list(out, scene.orders.iter().map(|o| Order { ..*o }), tiles);
    put_list(out, scene.shadows.iter().cloned(), tiles);
    put_list(out, scene.quads.iter().cloned(), tiles);
    put_list(
        out,
        scene.paths.iter().map(|p| PathHead { order: p.order, bounds: p.bounds, content_mask: p.content_mask.clone(), color: p.color, vertices: p.vertices.len() as u32 }),
        tiles,
    );
    for path in &scene.paths {
        put_list(out, path.vertices.iter().cloned(), tiles);
    }
    put_list(out, scene.underlines.iter().cloned(), tiles);
    put_list(out, scene.segments.iter().cloned(), tiles);
    put_list(out, scene.sectors.iter().cloned(), tiles);
    put_list(out, scene.mono_runs.iter().map(|r| RunHead { glyphs: r.range.len() as u32, reach: r.reach }), tiles);
    let mut words = Vec::with_capacity(MonochromeSprite::N);
    let mut of = |g: MonochromeSprite| -> GlyphWords {
        words.clear();
        g.put(&mut Put { words: &mut words, tiles });
        words.as_slice().try_into().expect("a glyph's words are counted")
    };
    let glyphs: Arc<[GlyphWords]> = scene.mono_runs.iter().flat_map(|r| r.placed(scene)).map(&mut of).collect();
    put_glyphs(out, &glyphs, base);
    put_list(out, scene.polychrome_sprites.iter().cloned(), tiles);
    put_list(out, scene.image_triangles.iter().cloned(), tiles);
    glyphs
}

fn take_scene(from: &mut Bytes, base: &[GlyphWords], tiles: &HashMap<u32, AtlasTile>) -> Read<(Scene, Arc<[GlyphWords]>)> {
    let mut scene = Scene::recording();
    scene.orders = take_list(from, tiles)?;
    scene.shadows = take_list(from, tiles)?;
    scene.quads = take_list(from, tiles)?;
    for head in take_list::<PathHead>(from, tiles)? {
        let vertices: Vec<PathVertex<ScaledPixels>> = take_list(from, tiles)?;
        if vertices.len() != head.vertices as usize {
            return Err(Bad("a path without its corners"));
        }
        let mut path = Path::new(Point::default()).scale(1.0);
        (path.order, path.bounds, path.content_mask, path.color, path.vertices) = (head.order, head.bounds, head.content_mask, head.color, vertices);
        scene.paths.push(path);
    }
    scene.underlines = take_list(from, tiles)?;
    scene.segments = take_list(from, tiles)?;
    scene.sectors = take_list(from, tiles)?;
    let runs: Vec<RunHead> = take_list(from, tiles)?;
    let words = take_glyphs(from, base)?;
    scene.mono_staging = words.iter().map(|w| MonochromeSprite::take(&mut Words { words: w, tiles })).collect::<Read<_>>()?;
    scene.polychrome_sprites = take_list(from, tiles)?;
    scene.image_triangles = take_list(from, tiles)?;

    // A run is glyphs of one order and one of the atlas's textures. This
    // atlas isn't the one they were painted with: its runs are found here.
    let mut start = 0;
    for run in runs {
        let end = start + run.glyphs as usize;
        let glyphs = scene.mono_staging.get_mut(start..end).filter(|g| !g.is_empty()).ok_or(Bad("a run without its glyphs"))?;
        let order = glyphs[0].order;
        if glyphs.iter().any(|g| g.order != order) {
            return Err(Bad("a run of several orders"));
        }
        glyphs.sort_by_key(|g| texture_key(&g.tile));
        let mut from = start;
        for same in glyphs.chunk_by(|a, b| a.tile.texture_id == b.tile.texture_id) {
            let to = from + same.len();
            scene.mono_runs.push(SpriteRun { order, texture: texture_key(&same[0].tile), range: from as u32..to as u32, reach: run.reach, made: None, kept: None, drawing: None, put: super::Put::AsIs });
            from = to;
        }
        start = end;
    }
    if start != scene.mono_staging.len() {
        return Err(Bad("glyphs of no run"));
    }
    let depth = scene.orders.len() as u32;
    let orders = (scene.shadows.iter().map(|x| x.order))
        .chain(scene.quads.iter().map(|x| x.order))
        .chain(scene.paths.iter().map(|x| x.order))
        .chain(scene.underlines.iter().map(|x| x.order))
        .chain(scene.segments.iter().map(|x| x.order))
        .chain(scene.sectors.iter().map(|x| x.order))
        .chain(scene.mono_runs.iter().map(|x| x.order))
        .chain(scene.polychrome_sprites.iter().map(|x| x.order))
        .chain(scene.image_triangles.iter().map(|x| x.order));
    let mut count = 0;
    for order in orders {
        if order >= depth {
            return Err(Bad("a thing above the last order"));
        }
        count += 1;
    }
    scene.count = count - scene.mono_runs.len() + scene.mono_staging.len();
    scene.extent = (scene.count > 0).then(|| scene.orders.iter().map(|o| o.reach).reduce(|a, b| a.union(&b)).unwrap_or_default());
    scene.seal();
    Ok((scene, words.into()))
}

// ---- A connection ----

/// How big a commit was, sent.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Sent {
    /// Before and after compression.
    pub(crate) plain: usize,
    pub(crate) packed: usize,
    /// Drawings sent, of those that show; glyphs and pictures sent, and
    /// their pixels' bytes (of `plain`).
    pub(crate) drawings: usize,
    pub(crate) items: usize,
    pub(crate) tiles: usize,
    pub(crate) tile_bytes: usize,
    /// What this doesn't send yet: videos and GPU pictures, and tiles
    /// whose pixels weren't kept.
    pub(crate) left_out: usize,
}

/// The program's end of a window's connection.
pub(crate) struct Sender {
    /// The drawings the far end has: those of the last commit. (Held, so
    /// that none is freed and another made at its address.)
    drawings: HashMap<*const Recording, (u32, Arc<Recording>)>,
    /// Their glyphs, as they went.
    glyphs: HashMap<u32, Arc<[GlyphWords]>>,
    next: u32,
    /// The tiles it has: by number, all that were ever sent.
    tiles: std::collections::HashSet<u32>,
    stream: zstd::stream::write::Encoder<'static, Vec<u8>>,
}

// (A `Recording` is never changed once made; the key is only an address.)
unsafe impl Send for Sender {}

impl Sender {
    pub(crate) fn new() -> std::io::Result<Sender> {
        Ok(Sender { drawings: HashMap::new(), glyphs: HashMap::new(), next: 0, tiles: Default::default(), stream: zstd::stream::write::Encoder::new(Vec::new(), 3)? })
    }

    /// `commit`, as what the far end hasn't got of it.
    pub(crate) fn commit(&mut self, commit: &Commit, atlas: &KeptTiles) -> std::io::Result<(Vec<u8>, Sent)> {
        let mut sent = Sent { items: commit.items.len(), ..Default::default() };
        let mut body = Vec::new();
        let mut new_tiles = Vec::new();
        let known = &mut self.tiles;
        let mut left_out = 0;
        let mut tile = |t: &AtlasTile| match atlas.find(t) {
            Some((id, data)) => {
                if known.insert(id) {
                    new_tiles.push((id, data));
                }
                id
            }
            None => {
                left_out += 1;
                0
            }
        };

        let mut drawings = HashMap::with_capacity(commit.items.len());
        let mut made = Vec::new();
        let mut items = Vec::with_capacity(commit.items.len());
        // (The sheet of letters goes as one more drawing, in no place.)
        let sheet = commit.typing.as_ref().map(|t| Item { list: t.sheet.clone(), by: Default::default(), clip: Default::default(), layer: 0 });
        let mut number = |list: &Arc<Recording>| {
            let key = Arc::as_ptr(list);
            let kept = drawings.entry(key).or_insert_with(|| {
                self.drawings.remove(&key).unwrap_or_else(|| {
                    self.next += 1;
                    made.push((self.next, list.clone()));
                    (self.next, list.clone())
                })
            });
            kept.0
        };
        for item in commit.items.iter().chain(&sheet) {
            items.push(Placed2 { list: number(&item.list), by: item.by, clip: item.clip, layer: item.layer });
        }
        let looks: Vec<LooksHead> = commit.looks.iter().map(|l| LooksHead { item: l.item, id: l.id, rect: l.rect, each: l.each.each_ref().map(&mut number) }).collect();
        // (What's left is what went: a drawing made is most likely one of
        // those made again.)
        let gone: Vec<(u32, Arc<Recording>)> = self.drawings.drain().map(|(_, kept)| kept).collect();
        self.drawings = drawings;
        sent.drawings = made.len();

        put_varint(&mut body, made.len() as u64);
        for (id, drawing) in &made {
            put_varint(&mut body, u64::from(*id));
            let b = &drawing.bounds;
            for v in [b.origin.x, b.origin.y, b.size.width, b.size.height] {
                put_word(&mut body, v.0.to_bits());
            }
            sent.left_out += drawing.scene.surfaces.len();
            let apart = |a: &Bounds<ScaledPixels>| [a.origin.x - b.origin.x, a.origin.y - b.origin.y, a.size.width - b.size.width, a.size.height - b.size.height].iter().map(|v| v.0.abs()).sum::<f32>();
            let base = gone.iter().filter(|(id, _)| self.glyphs.get(id).is_some_and(|g| g.len() >= COPIED)).min_by(|(_, a), (_, b)| apart(&a.bounds).total_cmp(&apart(&b.bounds))).map(|(id, _)| *id);
            put_varint(&mut body, base.unwrap_or_default().into());
            let base = base.and_then(|id| self.glyphs.get(&id).cloned()).unwrap_or_default();
            let glyphs = put_scene(&mut body, &drawing.scene, &base, &mut tile);
            self.glyphs.insert(*id, glyphs);
        }
        for (id, _) in &gone {
            self.glyphs.remove(id);
        }
        put_list(&mut body, items.into_iter(), &mut tile);
        put_list(&mut body, commit.layers.iter().cloned(), &mut tile);
        put_list(&mut body, commit.wheel.iter().cloned(), &mut tile);
        put_list(&mut body, commit.motion.iter().cloned(), &mut tile);
        put_list(&mut body, commit.knobs.iter().cloned(), &mut tile);
        put_list(&mut body, looks.into_iter(), &mut tile);
        for v in [commit.size.width.0, commit.size.height.0, commit.scale] {
            put_word(&mut body, v.to_bits());
        }
        put_varint(&mut body, u64::from(commit.all_motion) | u64::from(commit.everything) << 1 | u64::from(commit.animating) << 2 | u64::from(sheet.is_some()) << 3);
        put_varint(&mut body, commit.answered);
        if let Some(t) = &commit.typing {
            for v in [t.at.x, t.at.y, t.cell.width, t.cell.height, t.by.x, t.by.y] {
                put_word(&mut body, v.0.to_bits());
            }
            put_varint(&mut body, u64::from(t.col));
            put_varint(&mut body, u64::from(t.cols));
            put_varint(&mut body, u64::from(t.program));
            put_varint(&mut body, u64::from(t.at_shell));
            put_varint(&mut body, u64::from(t.layer));
            put_varint(&mut body, t.before.len() as u64);
            body.extend_from_slice(t.before.as_bytes());
            // (The drawing it's in, by its place among the items, from 1.)
            let flowing = t.text.as_ref().and_then(|f| Some((f, commit.items.iter().position(|i| Arc::ptr_eq(&i.list, &f.drawing))?)));
            put_varint(&mut body, flowing.map_or(0, |(_, item)| item as u64 + 1));
            if let Some((f, _)) = flowing {
                put_varint(&mut body, f.ground.is_some().into());
                let ground = f.ground.unwrap_or_default();
                for v in [f.caret, f.caret_width, f.rest, f.end, f.room, f.hint, ground.h, ground.s, ground.l, ground.a].iter().chain(&*f.advances) {
                    put_word(&mut body, v.to_bits());
                }
            }
        }
        sent.left_out += left_out;

        // (The tiles go first: what is read names only tiles that came.)
        let mut out = Vec::new();
        put_varint(&mut out, new_tiles.len() as u64);
        for (id, data) in &new_tiles {
            put_varint(&mut out, u64::from(*id));
            out.push(data.kind as u8);
            put_varint(&mut out, data.size.width.0 as u64);
            put_varint(&mut out, data.size.height.0 as u64);
            put_varint(&mut out, data.bytes.len() as u64);
            out.extend_from_slice(&data.bytes);
            sent.tile_bytes += data.bytes.len();
        }
        sent.tiles = new_tiles.len();
        out.extend(body);
        sent.plain = out.len();

        self.stream.write_all(&(out.len() as u32).to_le_bytes())?;
        self.stream.write_all(&out)?;
        self.stream.flush()?;
        let packed = std::mem::take(self.stream.get_mut());
        sent.packed = packed.len();
        Ok((packed, sent))
    }
}

/// The far end: a commit from its bytes (unpacked), each new tile put where
/// `place` says.
#[derive(Default)]
pub(crate) struct Receiver {
    drawings: HashMap<u32, Arc<Recording>>,
    /// Their glyphs, as they came.
    glyphs: HashMap<u32, Arc<[GlyphWords]>>,
    tiles: HashMap<u32, AtlasTile>,
}

impl Receiver {
    pub(crate) fn commit(&mut self, bytes: &[u8], place: &mut dyn FnMut(u32, TileData) -> Option<AtlasTile>) -> Read<Commit> {
        let from = &mut Bytes(bytes);
        for _ in 0..from.small()? {
            let id = from.small()?;
            let (kind, per_pixel) = match from.take(1)?[0] {
                0 => (AtlasTextureKind::Monochrome, 1),
                1 => (AtlasTextureKind::Polychrome, 4),
                2 => (AtlasTextureKind::Subpixel, 4),
                3 => (AtlasTextureKind::Deep, 8),
                _ => return Err(Bad("an unknown kind of tile")),
            };
            let (w, h, len) = (from.small()?, from.small()?, from.small()? as usize);
            if w > 16384 || h > 16384 || w as usize * h as usize * per_pixel != len {
                return Err(Bad("a tile whose pixels aren't its size"));
            }
            let data = TileData { kind, size: size(DevicePixels(w as i32), DevicePixels(h as i32)), bytes: from.take(len)?.into() };
            self.tiles.insert(id, place(id, data).ok_or(Bad("no room for a tile"))?);
        }
        let mut drawings = std::mem::take(&mut self.drawings);
        for _ in 0..from.small()? {
            let id = from.small()?;
            let words = [from.word()?, from.word()?, from.word()?, from.word()?];
            let bounds = Words { words: &words, tiles: &self.tiles }.bounds()?;
            let base = match from.small()? {
                0 => Arc::default(),
                base => self.glyphs.get(&base).ok_or(Bad("a drawing that was never sent"))?.clone(),
            };
            let (scene, glyphs) = take_scene(from, &base, &self.tiles)?;
            self.glyphs.insert(id, glyphs);
            drawings.insert(id, Arc::new(Recording { scene, bounds }));
        }
        let placed: Vec<Placed2> = take_list(from, &self.tiles)?;
        let layers: Vec<Layer> = take_list(from, &self.tiles)?;
        let wheel: Vec<WheelRegion> = take_list(from, &self.tiles)?;
        let motion: Vec<MotionRegion> = take_list(from, &self.tiles)?;
        let knobs: Vec<Knob> = take_list(from, &self.tiles)?;
        let heads: Vec<LooksHead> = take_list(from, &self.tiles)?;
        let within = |layer: u32| (layer as usize) < layers.len().max(1);
        // (A layer is in one before it: no going round.)
        let nested = layers.iter().enumerate().all(|(i, l)| (l.parent as usize) < i.max(1));
        let scrolls = wheel.iter().all(|w| within(w.layer) && !matches!(w.kind, WheelKind::Scroller(l) if !within(l)));
        if !nested || !scrolls || !motion.iter().all(|m| within(m.layer)) || !placed.iter().all(|i| within(i.layer)) {
            return Err(Bad("a layer that isn't there"));
        }
        let mut items = Vec::with_capacity(placed.len());
        for p in placed {
            let list = drawings.get(&p.list).ok_or(Bad("a drawing that was never sent"))?.clone();
            self.drawings.insert(p.list, list.clone());
            items.push(Item { list, by: p.by, clip: p.clip, layer: p.layer });
        }
        let mut looks = Vec::with_capacity(heads.len());
        for h in heads {
            let mut each = Vec::with_capacity(4);
            for id in h.each {
                let list = drawings.get(&id).ok_or(Bad("a drawing that was never sent"))?.clone();
                self.drawings.insert(id, list.clone());
                each.push(list);
            }
            let Ok(each) = each.try_into() else { return Err(Bad("a control without its looks")) };
            looks.push(crate::stage::Looks { item: h.item, id: h.id, rect: h.rect, each });
        }
        let drawings = &self.drawings;
        self.glyphs.retain(|id, _| drawings.contains_key(id));
        let words = [from.word()?, from.word()?, from.word()?];
        let mut words = Words { words: &words, tiles: &self.tiles };
        let (width, height, scale) = (words.f()?, words.f()?, words.f()?);
        let flags = from.varint()?;
        let answered = from.varint()?;
        let typing = if flags & 8 != 0 {
            let words = [from.word()?, from.word()?, from.word()?, from.word()?];
            let place = Words { words: &words, tiles: &self.tiles }.bounds()?;
            let by = [from.word()?, from.word()?];
            let mut by = Words { words: &by, tiles: &self.tiles };
            let by = point(ScaledPixels(by.f()?), ScaledPixels(by.f()?));
            let (col, cols, program, at_shell, layer, len) = (from.small()?, from.small()?, from.small()?, from.small()? != 0, from.small()?, from.small()?);
            let before = std::str::from_utf8(from.take(len as usize)?).map_err(|_| Bad("a line that isn't text"))?;
            if !within(layer) {
                return Err(Bad("a layer that isn't there"));
            }
            if col >= cols || cols > 65535 || before.chars().count() != col as usize {
                return Err(Bad("a caret that isn't on its line"));
            }
            let sheet = items.pop().ok_or(Bad("no letters to type with"))?.list;
            let text = match from.small()? as usize {
                0 => None,
                item => {
                    let item = items.get(item - 1).ok_or(Bad("a line in no drawing"))?;
                    let grounded = from.small()? != 0;
                    let words = (0..10 + crate::typing::SHEET_LETTERS).map(|_| from.word()).collect::<Read<Vec<_>>>()?;
                    let mut words = Words { words: &words, tiles: &self.tiles };
                    let (caret, caret_width, rest, end, room, hint) = (words.f()?, words.f()?, words.f()?, words.f()?, words.f()?, words.f()?);
                    let color = words.color()?;
                    let ground = grounded.then_some(color);
                    let advances = (0..crate::typing::SHEET_LETTERS).map(|_| words.f()).collect::<Read<Vec<_>>>()?.into();
                    Some(crate::typing::Flowing { caret, caret_width, rest, end, room, hint, advances, ground, drawing: item.list.clone(), moved: item.by })
                }
            };
            Some(crate::typing::Typing { at: place.origin, cell: place.size, col, cols, before: before.into(), program, at_shell, sheet, layer, by, text })
        } else {
            None
        };
        if !from.0.is_empty() {
            return Err(Bad("more than a commit"));
        }
        Ok(Commit {
            size: size(px(width), px(height)),
            scale,
            items,
            layers,
            wheel,
            motion: Arc::new(motion),
            all_motion: flags & 1 != 0,
            work: Default::default(),
            everything: flags & 2 != 0,
            animating: flags & 4 != 0,
            externals: Vec::new(),
            noted: Vec::new(),
            answered,
            marks: Vec::new(),
            typing,
            knobs,
            looks,
            afar: true,
        })
    }
}

/// The far end's half of the zstd stream.
pub(crate) struct Unpack(zstd::stream::raw::Decoder<'static>);

impl Unpack {
    pub(crate) fn new() -> std::io::Result<Unpack> {
        Ok(Unpack(zstd::stream::raw::Decoder::new()?))
    }

    /// The next commit's bytes, `plain` of them.
    pub(crate) fn next(&mut self, packed: &[u8], plain: usize) -> Read<Vec<u8>> {
        use zstd::stream::raw::{InBuffer, Operation as _, OutBuffer};
        if plain > MOST {
            return Err(Bad("a commit too big to be one"));
        }
        let mut out = vec![0; plain + 4];
        let mut input = InBuffer::around(packed);
        let mut output = OutBuffer::around(&mut out[..]);
        while input.pos() < packed.len() || output.pos() < plain + 4 {
            let before = (input.pos(), output.pos());
            self.0.run(&mut input, &mut output).map_err(|_| Bad("not zstd"))?;
            if (input.pos(), output.pos()) == before {
                return Err(Bad("cut short"));
            }
        }
        if out[..4] != (plain as u32).to_le_bytes() {
            return Err(Bad("not the length said"));
        }
        out.drain(..4);
        Ok(out)
    }
}

/// The most a commit takes, unpacked: a few screens' worth of pictures.
pub(crate) const MOST: usize = 256 << 20;

// ---- The tiles' pixels ----

/// The atlas of a program whose windows show on another computer: each
/// tile has a place of its own and no pixels here ([`KeptTiles`] has them).
#[derive(Default)]
pub(crate) struct FarAtlas(Mutex<(i32, HashMap<AtlasKey, AtlasTile>)>);

impl PlatformAtlas for FarAtlas {
    fn get_or_insert_with<'a>(&self, key: &AtlasKey, build: &mut dyn FnMut() -> anyhow::Result<Option<(Size<DevicePixels>, Cow<'a, [u8]>)>>) -> anyhow::Result<Option<AtlasTile>> {
        if let Some(tile) = self.0.lock().unwrap_or_else(|e| e.into_inner()).1.get(key) {
            return Ok(Some(tile.clone()));
        }
        let Some((size, _)) = build()? else { return Ok(None) };
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.0 += 1;
        let tile = AtlasTile {
            texture_id: crate::AtlasTextureId { index: 0, kind: key.texture_kind() },
            tile_id: crate::TileId(state.0 as u32),
            padding: 0,
            bounds: Bounds { origin: point(DevicePixels(state.0), DevicePixels(0)), size },
        };
        state.1.insert(key.clone(), tile.clone());
        Ok(Some(tile))
    }

    fn remove(&self, key: &AtlasKey) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).1.remove(key);
    }
}

/// Puts a tile that came from the other computer into this one's atlas.
pub(crate) fn place_tile(atlas: &dyn PlatformAtlas, id: u32, data: &TileData) -> Option<AtlasTile> {
    atlas.get_or_insert_with(&AtlasKey::Far(id, data.kind), &mut || Ok(Some((data.size, Cow::Borrowed(&data.bytes[..]))))).ok().flatten()
}

// ---- The tiles' pixels, kept ----

#[derive(Default)]
struct Kept {
    /// By where each is in the atlas: its number and pixels.
    at: HashMap<(u8, u32, i32, i32), (u32, TileData)>,
    next: u32,
}

/// An atlas whose tiles' pixels are kept as they go in, for a far end that
/// hasn't got them.
pub(crate) struct KeptTiles {
    atlas: Arc<dyn PlatformAtlas>,
    /// (The windows of a program share an atlas: what one put in, another
    /// finds there.)
    kept: &'static Mutex<Kept>,
}

static KEPT: std::sync::LazyLock<Mutex<Kept>> = std::sync::LazyLock::new(Default::default);

impl KeptTiles {
    pub(crate) fn over(atlas: Arc<dyn PlatformAtlas>) -> KeptTiles {
        KeptTiles { atlas, kept: &KEPT }
    }

    fn place(tile: &AtlasTile) -> (u8, u32, i32, i32) {
        (tile.texture_id.kind as u8, tile.texture_id.index, tile.bounds.origin.x.0, tile.bounds.origin.y.0)
    }

    fn find(&self, tile: &AtlasTile) -> Option<(u32, TileData)> {
        self.kept.lock().unwrap_or_else(|e| e.into_inner()).at.get(&Self::place(tile)).cloned()
    }
}

impl PlatformAtlas for KeptTiles {
    fn get_or_insert_with<'a>(&self, key: &AtlasKey, build: &mut dyn FnMut() -> anyhow::Result<Option<(Size<DevicePixels>, Cow<'a, [u8]>)>>) -> anyhow::Result<Option<AtlasTile>> {
        let mut built = None;
        let tile = self.atlas.get_or_insert_with(key, &mut || {
            let made = build()?;
            built = made.as_ref().map(|(size, bytes)| (*size, Arc::<[u8]>::from(&bytes[..])));
            Ok(made)
        })?;
        if let (Some(tile), Some((size, bytes))) = (&tile, built) {
            let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
            // (From 1: 0 is a tile whose pixels weren't kept.)
            kept.next += 1;
            let id = kept.next;
            // (What was there before has gone from the atlas.)
            kept.at.insert(Self::place(tile), (id, TileData { kind: tile.texture_id.kind, size, bytes }));
        }
        Ok(tile)
    }

    fn remove(&self, key: &AtlasKey) {
        self.atlas.remove(key);
    }
}

// ---- Measuring ----

/// With `OLO_REMOTE_TAP=FILE`, every commit of every window is written as it
/// would be sent, read back and compared, and a line of JSON a commit says
/// what it took: what this would cost, on real programs.
pub(crate) struct Tap {
    sender: Sender,
    receiver: Receiver,
    unpack: Unpack,
    atlas: Arc<KeptTiles>,
    log: std::fs::File,
    window: crate::WindowId,
    began: std::time::Instant,
}

impl Tap {
    pub(crate) fn new(window: crate::WindowId, atlas: Arc<dyn PlatformAtlas>) -> Option<Tap> {
        let path = std::env::var_os("OLO_REMOTE_TAP")?;
        let log = std::fs::OpenOptions::new().create(true).append(true).open(path).ok()?;
        Some(Tap {
            sender: Sender::new().ok()?,
            receiver: Receiver::default(),
            unpack: Unpack::new().ok()?,
            atlas: Arc::new(KeptTiles::over(atlas)),
            log,
            window,
            began: std::time::Instant::now(),
        })
    }

    pub(crate) fn atlas(&self) -> Arc<dyn PlatformAtlas> {
        self.atlas.clone()
    }

    pub(crate) fn commit(&mut self, commit: &Commit) {
        let begun = std::time::Instant::now();
        let Ok((packed, sent)) = self.sender.commit(commit, &self.atlas) else { return };
        let write = begun.elapsed();
        let begun = std::time::Instant::now();
        let read = self.unpack.next(&packed, sent.plain).and_then(|plain| {
            // (The tiles as this end's atlas has them, so that the two
            // commits compare.)
            let kept = self.atlas.kept.lock().unwrap_or_else(|e| e.into_inner());
            let mut tiles: HashMap<u32, AtlasTile> = HashMap::new();
            for item in &commit.items {
                let scene = &item.list.scene;
                let mut note = |t: &AtlasTile| {
                    if let Some((id, _)) = kept.at.get(&KeptTiles::place(t)) {
                        tiles.insert(*id, t.clone());
                    }
                };
                scene.mono_runs.iter().flat_map(|r| r.placed(scene)).for_each(|g| note(&g.tile));
                scene.polychrome_sprites.iter().for_each(|p| note(&p.tile));
                scene.image_triangles.iter().for_each(|p| note(&p.tile));
            }
            self.receiver.commit(&plain, &mut |id, _| tiles.get(&id).cloned())
        });
        let read_in = begun.elapsed();
        let result = match read {
            Err(Bad(why)) => why,
            Ok(got) if !same_commit(commit, &got) => "different",
            Ok(_) => "same",
        };
        let line = serde_json::json!({
            "ms": self.began.elapsed().as_millis() as u64,
            "window": format!("{:?}", self.window),
            "plain": sent.plain, "packed": sent.packed,
            "drawings": sent.drawings, "items": sent.items,
            "tiles": sent.tiles, "tile_bytes": sent.tile_bytes, "left_out": sent.left_out,
            "write_us": write.as_micros() as u64, "read_us": read_in.as_micros() as u64,
            "read": result,
        });
        let _ = writeln!(self.log, "{line}");
    }
}

/// Whether two commits show the same (but for what isn't sent).
fn same_commit(a: &Commit, b: &Commit) -> bool {
    a.size == b.size
        && a.scale == b.scale
        && a.layers == b.layers
        && a.wheel == b.wheel
        && a.motion == b.motion
        && (a.all_motion, a.everything, a.animating, a.answered) == (b.all_motion, b.everything, b.animating, b.answered)
        && a.items.len() == b.items.len()
        && a.items.iter().zip(&b.items).all(|(a, b)| (a.by, a.clip, a.layer, a.list.bounds) == (b.by, b.clip, b.layer, b.list.bounds) && same_drawing(&a.list.scene, &b.list.scene))
}

fn same_drawing(a: &Scene, b: &Scene) -> bool {
    fn glyphs(s: &Scene) -> Vec<MonochromeSprite> {
        s.mono_runs.iter().flat_map(|r| r.placed(s)).collect()
    }
    a.orders.len() == b.orders.len()
        && a.shadows == b.shadows
        && a.quads == b.quads
        && a.underlines == b.underlines
        && a.segments == b.segments
        && a.sectors == b.sectors
        && glyphs(a) == glyphs(b)
        && a.polychrome_sprites == b.polychrome_sprites
        && a.image_triangles == b.image_triangles
        && a.paths.len() == b.paths.len()
        && a.paths.iter().zip(&b.paths).all(|(a, b)| (a.order, a.bounds, &a.content_mask, a.color, &a.vertices) == (b.order, b.bounds, &b.content_mask, b.color, &b.vertices))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lines of text, 40 letters each, `down` from the top.
    fn page(lines: std::ops::Range<u32>, down: f32) -> Vec<GlyphWords> {
        let glyph = |line: u32, i: u32| {
            let mut g: GlyphWords = [0; MonochromeSprite::N];
            g[0] = 3;
            g[2] = (10.5 + i as f32 * 7.25).to_bits();
            g[3] = (line as f32 * 16. + down + (i % 3) as f32).to_bits();
            g[CLIP].copy_from_slice(&[0f32, 0., 400., 600.].map(f32::to_bits));
            g[14] = (line * 31 + i * 7) % 60;
            g
        };
        lines.flat_map(|line| (0..40).map(move |i| glyph(line, i))).collect()
    }

    #[test]
    fn a_page_scrolled_sends_what_came_into_it() {
        let sent = |now: &[GlyphWords], was: &[GlyphWords]| {
            let mut out = Vec::new();
            put_glyphs(&mut out, now, was);
            let mut from = Bytes(&out);
            assert!(take_glyphs(&mut from, was).unwrap() == now && from.0.is_empty());
            out.len()
        };
        let before = page(0..100, 0.);
        let whole = sent(&before, &[]);
        // Three lines further: three lines' worth.
        assert!(sent(&page(3..103, -48.), &before) * 20 < whole);
        // A letter typed in the middle of a line, the rest moved along and
        // the lines under it down.
        let mut typed = before.clone();
        typed.insert(2020, before[7]);
        for g in &mut typed[2021..2041] {
            g[2] = (f32::from_bits(g[2]) + 7.25).to_bits();
        }
        for g in &mut typed[2041..] {
            g[3] = (f32::from_bits(g[3]) + 16.).to_bits();
        }
        assert!(sent(&typed, &before) < 200);
        // Nothing to go by, or cut short: told, not taken.
        let mut out = Vec::new();
        put_glyphs(&mut out, &typed, &before);
        assert!(take_glyphs(&mut Bytes(&out), &[]).is_err());
        assert!(take_glyphs(&mut Bytes(&out[..out.len() - 1]), &before).is_err());
    }
}
