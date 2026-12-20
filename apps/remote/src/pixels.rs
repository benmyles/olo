//! A window's picture as what changed of it. A change is one message and is
//! shown at once, whole: parts that moved up or down (a page scrolled) are
//! named, not sent, and the rest goes exactly, but for photographs. Those go
//! roughly, and better once they stay ([`Sent::sharpen`]).

use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn new(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }
    pub fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }
    pub fn within(&self, o: &Rect) -> Rect {
        let (x, y) = (self.x.max(o.x), self.y.max(o.y));
        let (r, b) = ((self.x.saturating_add(self.w)).min(o.x.saturating_add(o.w)), (self.y.saturating_add(self.h)).min(o.y.saturating_add(o.h)));
        Rect { x, y, w: (r - x).max(0), h: (b - y).max(0) }
    }
    pub fn with(&self, o: &Rect) -> Rect {
        if self.is_empty() {
            return *o;
        }
        if o.is_empty() {
            return *self;
        }
        let (x, y) = (self.x.min(o.x), self.y.min(o.y));
        Rect { x, y, w: (self.x + self.w).max(o.x + o.w) - x, h: (self.y + self.h).max(o.y + o.h) - y }
    }
}

/// Premultiplied BGRA, a word to each pixel.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Picture {
    pub w: i32,
    pub h: i32,
    pub px: Vec<u32>,
}

impl Picture {
    pub fn new(w: i32, h: i32) -> Picture {
        let (w, h) = (w.max(0), h.max(0));
        Picture { w, h, px: vec![0; w as usize * h as usize] }
    }
    pub fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.w, self.h)
    }
    pub fn row(&self, y: i32, x: i32, w: i32) -> &[u32] {
        let at = y as usize * self.w as usize + x as usize;
        &self.px[at..at + w as usize]
    }
    pub fn row_mut(&mut self, y: i32, x: i32, w: i32) -> &mut [u32] {
        let at = y as usize * self.w as usize + x as usize;
        &mut self.px[at..at + w as usize]
    }
    fn part(&self, r: &Rect) -> Picture {
        Picture { w: r.w, h: r.h, px: (r.y..r.y + r.h).flat_map(|y| self.row(y, r.x, r.w)).copied().collect() }
    }
    /// Makes it another size: what is past the old one is its last colour.
    pub fn resize(&mut self, w: i32, h: i32) {
        let was = std::mem::replace(self, Picture::new(w, h));
        self.px.fill(was.px.last().copied().unwrap_or(0));
        let both = was.bounds().within(&self.bounds());
        for y in 0..both.h {
            self.row_mut(y, 0, both.w).copy_from_slice(was.row(y, 0, both.w));
        }
    }
    /// Moves what is in `r`, less `by` rows, into it.
    fn shift(&mut self, r: &Rect, by: i32) {
        let move_row = |p: &mut Picture, y: i32| {
            let from = (y - by) as usize * p.w as usize + r.x as usize;
            p.px.copy_within(from..from + r.w as usize, y as usize * p.w as usize + r.x as usize);
        };
        if by > 0 {
            (r.y..r.y + r.h).rev().for_each(|y| move_row(self, y));
        } else {
            (r.y..r.y + r.h).for_each(|y| move_row(self, y));
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
enum Change {
    /// What's in it is what was `by` rows above.
    Moved { to: Rect, by: i32 },
    /// As it is. The pixels of all of these come first, as planes: green, red
    /// and blue less green, and how opaque they are. (Text is one plane then,
    /// and half as long.)
    Exact(Rect),
    /// So many bytes of JPEG, of which these parts are meant.
    Jpeg { on: Rect, half: bool, parts: Vec<Rect>, len: usize },
}

/// How a picture is looked over: a strip is searched for what moved, a cell
/// is sent or not.
const STRIP: i32 = 64;
const CELL: (i32, i32) = (32, 16);
/// A part that changed this often in a second keeps changing, and stays once
/// it hasn't for so long.
const OFTEN: u32 = 8;
const STAYS: Duration = Duration::from_millis(350);
/// What changed this often in this second or the last is in motion, which a
/// small change elsewhere doesn't wait for; small is up to so many cells.
const MOVES: u32 = 3;
const SMALL: usize = 512;
/// This many cells of photographs go roughly; and this many at half their
/// size, so that a large page is there as soon as a small one.
const PHOTOS: usize = 48;
const MANY: usize = 600;
const ROUGH: u8 = 45;
/// What went roughly goes as good as it looks, then exactly, once it has
/// stayed so long; in pieces of so many cells, for a click's answer may have
/// to wait for one.
const GOOD: u8 = 85;
const SOON: (Duration, usize) = (Duration::from_millis(150), 128);
const LATER: (Duration, usize) = (Duration::from_secs(1), 32);

/// How well the other end has a cell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum As {
    #[default]
    Exact,
    Good,
    Rough,
}

#[derive(Clone, Copy, Default)]
struct Cell {
    changes: u32,
    /// How many the second before had.
    before: u32,
    since: Option<Instant>,
    last: Option<Instant>,
    there: As,
    /// The other end's may be anything: nothing was sent of it.
    unknown: bool,
}

/// What the other end has of a window's picture.
#[derive(Default)]
pub struct Sent {
    has: Picture,
    cells: Vec<Cell>,
    /// What a change being made has of it.
    making: HashSet<(i32, i32)>,
}

/// A change of which the long part is still to do, anywhere: [`Self::make`].
/// What [`Sent`] gives after it is for an end that has it.
pub struct Making {
    changes: Vec<Change>,
    /// Those that are to go exactly, and as JPEG.
    exact: Vec<Picture>,
    jpegs: Vec<Picture>,
    /// It holds for what the other end has now, and not for what it may have
    /// by the time this is made.
    at_once: bool,
}

impl Making {
    /// Something small may go before it, and it is worth a thread.
    pub fn may_wait(&self) -> bool {
        !self.at_once && self.exact.iter().chain(&self.jpegs).map(|p| p.px.len()).sum::<usize>() > PHOTOS * (CELL.0 * CELL.1) as usize
    }

    pub fn make(mut self) -> Vec<u8> {
        let mut pixels = planes(&self.exact);
        let mut jpegs = self.jpegs.iter();
        for change in &mut self.changes {
            if let Change::Jpeg { half, len, .. } = change
                && let Some(p) = jpegs.next()
            {
                let jpeg = to_jpeg(p, &p.bounds(), *half, ROUGH);
                *len = jpeg.len();
                pixels.extend(jpeg);
            }
        }
        message(&self.changes, &pixels)
    }
}

/// The pixels of all of these as planes: see [`Change::Exact`].
fn planes(of: &[Picture]) -> Vec<u8> {
    let mut out = Vec::with_capacity(of.iter().map(|p| p.px.len() * 4).sum());
    for plane in [|c: u32| (c >> 8) as u8, |c| ((c >> 16) as u8).wrapping_sub((c >> 8) as u8), |c| (c as u8).wrapping_sub((c >> 8) as u8), |c| (c >> 24) as u8] {
        of.iter().for_each(|p| out.extend(p.px.iter().map(|c| plane(*c))));
    }
    out
}

impl Cell {
    fn moves(&self, time: Instant) -> bool {
        self.changes.max(self.before) >= MOVES && self.last.is_some_and(|t| time - t < STAYS)
    }
}

impl Sent {
    fn across(&self) -> i32 {
        (self.has.w + CELL.0 - 1) / CELL.0
    }
    fn cell(x: i32, y: i32, bounds: &Rect) -> Rect {
        Rect::new(x * CELL.0, y * CELL.1, CELL.0, CELL.1).within(bounds)
    }

    /// The change that was being made went.
    pub fn made(&mut self) {
        self.making.clear();
    }

    /// Much of it moves by itself.
    pub fn moves(&self, time: Instant) -> bool {
        self.cells.iter().filter(|c| c.moves(time)).count() >= PHOTOS
    }

    /// When some of it is due better than it went.
    pub fn due(&self) -> Option<Instant> {
        let after = |c: &Cell| match c.there {
            As::Exact => None,
            As::Good => Some(LATER.0),
            As::Rough => Some(SOON.0),
        };
        self.cells.iter().filter_map(|c| Some(c.last? + after(c)?)).min()
    }

    /// Takes `now`'s size. What both sizes have is kept, as at the other end.
    fn resize(&mut self, now: &Picture) {
        let (was, across, old) = (self.has.bounds(), self.across(), std::mem::take(&mut self.cells));
        self.has.resize(now.w, now.h);
        let bounds = now.bounds();
        for y in 0..(now.h + CELL.1 - 1) / CELL.1 {
            for x in 0..self.across() {
                let r = Self::cell(x, y, &bounds);
                let kept = r.within(&was) == r;
                self.cells.push(if kept { old[(y * across + x) as usize] } else { Cell { unknown: true, ..Cell::default() } });
            }
        }
    }

    /// What brings the other end to `now`, which changed within `damage` since
    /// the last. None: nothing did.
    pub fn change(&mut self, now: &Picture, damage: &Rect, time: Instant) -> Option<Making> {
        self.making.clear();
        let bounds = now.bounds();
        let mut damage = damage.within(&bounds);
        let resized = self.has.bounds() != bounds;
        if resized {
            self.resize(now);
            damage = bounds;
        }
        let mut changes = Vec::new();
        if damage.h >= 3 * CELL.1 && !self.cells.iter().any(|c| c.unknown) {
            for (to, by) in moved(&self.has, now, &damage) {
                self.has.shift(&to, by);
                self.spread_rough(&to, by);
                changes.push(Change::Moved { to, by });
            }
        }
        let new = self.look(now, &damage, time);
        if new.is_empty() && changes.is_empty() && !resized {
            return None;
        }
        // A photograph's plainer parts (a dark corner) go with it.
        let photo: HashSet<(i32, i32)> = new.iter().filter(|c| c.2 == Like::Photo).map(|c| (c.0, c.1)).collect();
        let beside = |x: i32, y: i32| (-1..=1).any(|by| (-1..=1).any(|bx| photo.contains(&(x + bx, y + by))));
        let photos: Vec<(i32, i32)> = new.iter().filter(|c| c.2 == Like::Photo || c.2 == Like::Either && beside(c.0, c.1)).map(|c| (c.0, c.1)).collect();
        let across = self.across();
        let many = photos.len() >= PHOTOS;
        let rough: Vec<(i32, i32)> = photos.into_iter().filter(|(x, y)| many || self.cells[(y * across + x) as usize].changes > OFTEN).collect();
        let half = rough.len() > MANY;
        // (A JPEG of a cell or two is no smaller.)
        let groups: Vec<Vec<(i32, i32)>> = together(rough).into_iter().filter(|g| g.len() >= 3).collect();
        let in_groups: HashSet<(i32, i32)> = groups.iter().flatten().copied().collect();
        let exact: Vec<(i32, i32)> = new.iter().map(|c| (c.0, c.1)).filter(|c| !in_groups.contains(c)).collect();
        let at_once = resized || !changes.is_empty();
        self.making = new.iter().map(|c| (c.0, c.1)).collect();
        let exact = self.put_exact(now, &exact, &mut changes);
        let mut jpegs = Vec::new();
        for g in &groups {
            let parts: Vec<Rect> = joined(g).into_iter().map(|r| in_pixels(r, &bounds)).collect();
            let on = parts.iter().fold(Rect::default(), |all, r| all.with(r));
            self.keep(now, g, As::Rough);
            changes.push(Change::Jpeg { on, half, parts, len: 0 });
            jpegs.push(now.part(&on));
        }
        Some(Making { changes, exact, jpegs, at_once })
    }

    /// What changed beside something that moves (a video), if that is small:
    /// it goes first, and the rest by [`Self::change`]. None where nothing
    /// else changed or all of it is one change, which is shown as one.
    pub fn ahead(&mut self, now: &Picture, damage: &Rect, time: Instant) -> Option<Vec<u8>> {
        let (bounds, across) = (now.bounds(), self.across());
        let damage = damage.within(&bounds);
        if self.has.bounds() != bounds || damage.is_empty() {
            return None;
        }
        let (mut still, mut moving) = (Vec::new(), HashSet::new());
        for y in damage.y / CELL.1..=(damage.y + damage.h - 1) / CELL.1 {
            for x in damage.x / CELL.0..=(damage.x + damage.w - 1) / CELL.0 {
                let cell = &self.cells[(y * across + x) as usize];
                if cell.unknown {
                    return None;
                }
                if cell.moves(time) {
                    moving.insert((x, y));
                    continue;
                }
                let r = Self::cell(x, y, &bounds);
                if (r.y..r.y + r.h).any(|y| now.row(y, r.x, r.w) != self.has.row(y, r.x, r.w)) {
                    still.push((x, y));
                }
            }
        }
        // (What touches what moves is its edge.)
        still.retain(|(x, y)| !(-1..=1).any(|by| (-1..=1).any(|bx| moving.contains(&(x + bx, y + by)))));
        // (Nor does it pass by an older picture of the same place.)
        if moving.is_empty() || still.is_empty() || still.len() > SMALL || still.iter().any(|c| self.making.contains(c)) {
            return None;
        }
        for (x, y) in &still {
            let cell = &mut self.cells[(y * across + x) as usize];
            (cell.changes, cell.last) = (cell.changes + 1, Some(time));
            cell.since.get_or_insert(time);
        }
        let mut changes = Vec::new();
        let pixels = planes(&self.put_exact(now, &still, &mut changes));
        Some(message(&changes, &pixels))
    }

    /// The next piece of what went roughly, better, if it's due; and whether
    /// there is more, without which it isn't to be shown yet.
    pub fn sharpen(&mut self, now: &Picture, time: Instant) -> Option<(Vec<u8>, bool)> {
        let due = |there: As, after: Duration| self.those(|c| c.there == there && c.last.is_none_or(|t| time - t >= after));
        let (mut cells, most, good) = match due(As::Rough, SOON.0) {
            cells if !cells.is_empty() => (cells, SOON.1, true),
            _ => (due(As::Good, LATER.0), LATER.1, false),
        };
        if cells.is_empty() {
            return None;
        }
        let more = cells.len() > most;
        cells.truncate(most);
        let mut changes = Vec::new();
        let pixels = if good {
            let mut pixels = Vec::new();
            for r in joined(&cells) {
                let on = in_pixels(r, &now.bounds());
                let jpeg = to_jpeg(now, &on, false, GOOD);
                changes.push(Change::Jpeg { on, half: false, parts: vec![on], len: jpeg.len() });
                pixels.extend(jpeg);
            }
            self.keep(now, &cells, As::Good);
            pixels
        } else {
            planes(&self.put_exact(now, &cells, &mut changes))
        };
        Some((message(&changes, &pixels), more))
    }

    fn put_exact(&mut self, now: &Picture, cells: &[(i32, i32)], changes: &mut Vec<Change>) -> Vec<Picture> {
        let rects: Vec<Rect> = joined(cells).into_iter().map(|r| in_pixels(r, &now.bounds())).collect();
        self.keep(now, cells, As::Exact);
        let out = rects.iter().map(|r| now.part(r)).collect();
        changes.extend(rects.into_iter().map(Change::Exact));
        out
    }

    fn those(&self, which: impl Fn(&Cell) -> bool) -> Vec<(i32, i32)> {
        let across = self.across().max(1);
        (0..).zip(&self.cells).filter(|(_, c)| which(c)).map(|(i, _)| (i % across, i / across)).collect()
    }

    /// The cells that differ within `damage`, and what they're like.
    fn look(&mut self, now: &Picture, damage: &Rect, time: Instant) -> Vec<(i32, i32, Like)> {
        let mut new = Vec::new();
        if damage.is_empty() {
            return new;
        }
        let (bounds, across) = (now.bounds(), self.across());
        for y in damage.y / CELL.1..=(damage.y + damage.h - 1) / CELL.1 {
            for x in damage.x / CELL.0..=(damage.x + damage.w - 1) / CELL.0 {
                let r = Self::cell(x, y, &bounds);
                let cell = &mut self.cells[(y * across + x) as usize];
                if !cell.unknown && (r.y..r.y + r.h).all(|y| now.row(y, r.x, r.w) == self.has.row(y, r.x, r.w)) {
                    continue;
                }
                if cell.since.is_none_or(|t| time - t > Duration::from_secs(1)) {
                    cell.before = cell.changes;
                    // (A second's count, kept if it was busy to its end.)
                    cell.changes = if cell.changes >= OFTEN && cell.last.is_some_and(|t| time - t < STAYS) { OFTEN } else { 0 };
                    cell.since = Some(time);
                }
                cell.changes += 1;
                cell.last = Some(time);
                new.push((x, y, like(now, &r)));
            }
        }
        new
    }

    /// The other end has these cells now.
    fn keep(&mut self, now: &Picture, cells: &[(i32, i32)], there: As) {
        let (bounds, across) = (now.bounds(), self.across());
        for &(x, y) in cells {
            let r = Self::cell(x, y, &bounds);
            (r.y..r.y + r.h).for_each(|y| self.has.row_mut(y, r.x, r.w).copy_from_slice(now.row(y, r.x, r.w)));
            let cell = &mut self.cells[(y * across + x) as usize];
            (cell.there, cell.unknown) = (there, false);
        }
    }

    /// What moved is as rough as where it came from.
    fn spread_rough(&mut self, to: &Rect, by: i32) {
        let across = self.across();
        let cells = |r: &Rect| (r.y / CELL.1..=(r.y + r.h - 1) / CELL.1).flat_map(move |y| (r.x / CELL.0..=(r.x + r.w - 1) / CELL.0).map(move |x| (y * across + x) as usize)).collect::<Vec<_>>();
        let from = cells(&Rect { y: to.y - by, ..*to });
        let Some(there) = from.iter().map(|i| self.cells[*i].there).find(|t| *t != As::Exact) else { return };
        let last = from.iter().filter_map(|i| self.cells[*i].last).max();
        for i in cells(to) {
            (self.cells[i].there, self.cells[i].last) = (there, last);
        }
    }
}

fn message(changes: &Vec<Change>, pixels: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    crate::wire::put(&mut bytes, changes, pixels).expect("a Vec takes everything");
    bytes
}

/// That nothing changed.
pub fn nothing() -> Vec<u8> {
    message(&Vec::new(), &[])
}

fn in_pixels((x, y, w, h): (i32, i32, i32, i32), bounds: &Rect) -> Rect {
    Rect::new(x * CELL.0, y * CELL.1, w * CELL.0, h * CELL.1).within(bounds)
}

/// Cells as groups of those that touch, each by rows.
fn together(cells: Vec<(i32, i32)>) -> Vec<Vec<(i32, i32)>> {
    let mut left: HashSet<(i32, i32)> = cells.iter().copied().collect();
    let mut out = Vec::new();
    for first in cells {
        if !left.remove(&first) {
            continue;
        }
        let (mut group, mut at) = (vec![first], 0);
        while let Some(&(x, y)) = group.get(at) {
            at += 1;
            group.extend((-1..=1).flat_map(|by| (-1..=1).map(move |bx| (x + bx, y + by))).filter(|c| left.remove(c)));
        }
        group.sort_by_key(|c| (c.1, c.0));
        out.push(group);
    }
    out
}

/// Cells as few rectangles: runs across, then the same runs down.
fn joined(cells: &[(i32, i32)]) -> Vec<(i32, i32, i32, i32)> {
    let mut runs: Vec<(i32, i32, i32, i32)> = Vec::new();
    for &(x, y) in cells {
        match runs.last_mut() {
            Some(r) if r.1 == y && r.0 + r.2 == x => r.2 += 1,
            _ => runs.push((x, y, 1, 1)),
        }
    }
    let mut out: Vec<(i32, i32, i32, i32)> = Vec::new();
    for r in runs {
        match out.iter_mut().rev().find(|o| o.0 == r.0 && o.2 == r.2 && o.1 + o.3 == r.1) {
            Some(o) => o.3 += 1,
            None => out.push(r),
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Like {
    Text,
    Photo,
    /// Many colours, and one of them is some of it: a photograph's, if it's
    /// beside one.
    Either,
}

/// What a part is like. A photograph has many colours, and none of them is
/// much of it. (Text has shades too, but mostly its background.)
fn like(p: &Picture, r: &Rect) -> Like {
    // (Looked at for every cell that changed: a table on the stack, with
    // room to spare for a cell's colours.)
    const ROOM: usize = 512;
    let mut table = [(0u32, 0u32); ROOM];
    let (mut all, mut colours, mut most) = (0, 0, 0);
    for y in (r.y..r.y + r.h).step_by(3) {
        for &c in p.row(y, r.x, r.w) {
            if c >> 24 != 0xff {
                return Like::Text;
            }
            let mut at = (c.wrapping_mul(0x9e37_79b1) >> 23) as usize;
            while table[at].1 != 0 && table[at].0 != c {
                at = (at + 1) % ROOM;
            }
            colours += usize::from(table[at].1 == 0);
            table[at] = (c, table[at].1 + 1);
            (all, most) = (all + 1, most.max(table[at].1));
        }
    }
    match most * 10 {
        _ if colours <= 16 => Like::Text,
        m if m * 4 < all * 10 => Like::Photo,
        m if m < all * 6 => Like::Either,
        _ => Like::Text,
    }
}

/// The parts of `now` that are parts of `was` from higher or lower.
fn moved(was: &Picture, now: &Picture, damage: &Rect) -> Vec<(Rect, i32)> {
    let hash = |p: &Picture, y: i32, x: i32, w: i32| {
        let row = p.row(y, x, w);
        // (A plain row is everywhere: it says nothing of where it was.)
        // (Two that only hash alike do no harm: what moved is compared.)
        row.iter().any(|c| *c != row[0]).then(|| row.iter().fold(0u64, |h, c| (h.rotate_left(5) ^ u64::from(*c)).wrapping_mul(0x517c_c1b7_2722_0a95)))
    };
    let strips: Vec<(i32, i32)> = (damage.x / STRIP..=(damage.x + damage.w - 1) / STRIP)
        .map(|s| Rect::new(s * STRIP, damage.y, STRIP, damage.h).within(damage))
        .map(|r| (r.x, r.w))
        .collect();
    let rows = damage.y..damage.y + damage.h;
    let mut votes: HashMap<i32, u32> = HashMap::new();
    for &(x, w) in &strips {
        let mut at: HashMap<u64, Option<i32>> = HashMap::new();
        for y in rows.clone() {
            if let Some(h) = hash(was, y, x, w) {
                at.entry(h).and_modify(|y| *y = None).or_insert(Some(y));
            }
        }
        for y in rows.clone() {
            if now.row(y, x, w) != was.row(y, x, w)
                && let Some(Some(from)) = hash(now, y, x, w).and_then(|h| at.get(&h))
            {
                *votes.entry(y - from).or_default() += 1;
            }
        }
    }
    let Some((by, n)) = votes.into_iter().max_by_key(|(by, n)| (*n, -by.abs())) else { return Vec::new() };
    if by == 0 || n < 16 {
        return Vec::new();
    }
    let mut out: Vec<(Rect, i32)> = Vec::new();
    for &(x, w) in &strips {
        // The longest run of rows that moved, in this strip.
        let (mut best, mut run): ((i32, i32), Option<(i32, u32)>) = ((0, 0), None);
        for y in rows.start..=rows.end {
            let same = y < rows.end && rows.contains(&(y - by)) && now.row(y, x, w) == was.row(y - by, x, w);
            if same {
                let (_, gain) = run.get_or_insert((y, 0));
                *gain += u32::from(now.row(y, x, w) != was.row(y, x, w));
            } else if let Some((from, gain)) = run.take()
                && gain >= 8
                && y - from > best.1
            {
                best = (from, y - from);
            }
        }
        if best.1 == 0 {
            continue;
        }
        match out.last_mut() {
            Some((r, _)) if r.x + r.w == x && (r.y, r.h) == best => r.w += w,
            _ => out.push((Rect::new(x, best.0, w, best.1), by)),
        }
    }
    out
}

fn to_jpeg(p: &Picture, r: &Rect, half: bool, quality: u8) -> Vec<u8> {
    let bytes = |c: u32| [(c >> 16) as u8, (c >> 8) as u8, c as u8];
    let (w, h, rgb): (i32, i32, Vec<u8>) = if half {
        let (w, h) = ((r.w + 1) / 2, (r.h + 1) / 2);
        let two = |at: i32, side: i32| (at * 2, (at * 2 + 1).min(side - 1));
        let rows = (0..h).flat_map(|y| {
            let (a, b) = two(y, r.h);
            let (a, b) = (p.row(r.y + a, r.x, r.w), p.row(r.y + b, r.x, r.w));
            (0..w).flat_map(move |x| {
                let (l, m) = two(x, r.w);
                let four = [a[l as usize], a[m as usize], b[l as usize], b[m as usize]].map(bytes);
                [0, 1, 2].map(|i| (four.iter().map(|c| u32::from(c[i])).sum::<u32>() / 4) as u8)
            })
        });
        (w, h, rows.collect())
    } else {
        (r.w, r.h, (r.y..r.y + r.h).flat_map(|y| p.row(y, r.x, r.w)).flat_map(|c| bytes(*c)).collect())
    };
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality).encode(&rgb, w as u32, h as u32, image::ExtendedColorType::Rgb8).expect("a picture that fits");
    out
}

/// Puts what changed into `has`. Where, or None if it makes no sense.
pub fn apply(has: &mut Picture, mut changes: &[u8]) -> Option<Rect> {
    let (changes, pixels): (Vec<Change>, Vec<u8>) = crate::wire::take(&mut changes).ok()??;
    let bounds = has.bounds();
    let fits = |r: &Rect, on: &Rect| !r.is_empty() && r.within(on) == *r;
    let mut exact = 0;
    for change in &changes {
        if let Change::Exact(r) = change {
            exact = fits(r, &bounds).then_some(exact)? + r.w as usize * r.h as usize;
        }
    }
    let (planes, mut jpegs) = pixels.split_at_checked(exact.checked_mul(4)?)?;
    let mut at = 0;
    let mut all = Rect::default();
    for change in changes {
        match change {
            Change::Moved { to, by } => {
                if !fits(&to, &bounds) || !fits(&Rect { y: to.y.checked_sub(by)?, ..to }, &bounds) {
                    return None;
                }
                has.shift(&to, by);
                all = all.with(&to);
            }
            Change::Exact(r) => {
                for y in r.y..r.y + r.h {
                    let n = r.w as usize;
                    let [g, red, blue, opaque] = [0, 1, 2, 3].map(|i| &planes[i * exact + at..][..n]);
                    for (i, to) in has.row_mut(y, r.x, r.w).iter_mut().enumerate() {
                        *to = u32::from_be_bytes([opaque[i], red[i].wrapping_add(g[i]), g[i], blue[i].wrapping_add(g[i])]);
                    }
                    at += n;
                }
                all = all.with(&r);
            }
            Change::Jpeg { on, half, parts, len } => {
                let (jpeg, rest) = jpegs.split_at_checked(len)?;
                jpegs = rest;
                let size = if half { ((on.w + 1) / 2, (on.h + 1) / 2) } else { (on.w, on.h) };
                if !fits(&on, &bounds) || !parts.iter().all(|r| fits(r, &on)) {
                    return None;
                }
                let rgb = image::load_from_memory_with_format(jpeg, image::ImageFormat::Jpeg).ok()?.into_rgb8();
                if (rgb.width(), rgb.height()) != (size.0 as u32, size.1 as u32) {
                    return None;
                }
                let row = |y: i32| rgb.as_raw()[(y * size.0) as usize * 3..][..size.0 as usize * 3].as_chunks::<3>().0;
                // (Twice as large: a pixel is mostly the nearest, and some of
                // the next on its side.)
                let near = |at: i32, side: i32| (at / 2, (at / 2 + if at % 2 == 1 { 1 } else { -1 }).clamp(0, side - 1));
                for r in &parts {
                    for y in r.y..r.y + r.h {
                        let to = has.row_mut(y, r.x, r.w);
                        if half {
                            let (a, b) = near(y - on.y, size.1);
                            let (a, b) = (row(a), row(b));
                            for (x, to) in (r.x - on.x..).zip(to) {
                                let (l, m) = near(x, size.0);
                                let [p, q, s, t] = [a[l as usize], a[m as usize], b[l as usize], b[m as usize]];
                                let mix = |i: usize| ((u32::from(p[i]) * 9 + (u32::from(q[i]) + u32::from(s[i])) * 3 + u32::from(t[i]) + 8) / 16) as u8;
                                *to = u32::from_be_bytes([0xff, mix(0), mix(1), mix(2)]);
                            }
                        } else {
                            let from = &row(y - on.y)[(r.x - on.x) as usize..];
                            to.iter_mut().zip(from).for_each(|(to, c)| *to = u32::from_be_bytes([0xff, c[0], c[1], c[2]]));
                        }
                    }
                    all = all.with(r);
                }
            }
        }
    }
    Some(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A button lit beside a video goes first, by itself and exactly; the
    /// video's own change doesn't, and neither does part of a new page.
    #[test]
    fn a_small_change_goes_ahead_of_a_video_and_a_page_stays_whole() {
        let (mut sent, mut far, began) = (Sent::default(), Picture::new(1280, 800), Instant::now());
        let at = |ms: u64| began + Duration::from_millis(ms);
        let paint = |p: &mut Picture, r: Rect, f: &dyn Fn(i32, i32) -> u32| (r.y..r.y + r.h).for_each(|y| (r.x..r.x + r.w).for_each(|x| p.row_mut(y, x, 1)[0] = 0xff000000 | f(x, y)));
        let (video, button) = (Rect::new(640, 0, 640, 640), Rect::new(32, 64, 160, 64));
        let film = |p: &mut Picture, n: i32| paint(p, video, &|x, y| ((x * 3 + y * 5 + n * 17) as u32).wrapping_mul(2654435761) >> 8);
        let mut now = Picture::new(1280, 800);
        let all = now.bounds();
        paint(&mut now, all, &|_, _| 0xffffff);
        for n in 0..8 {
            film(&mut now, n);
            assert!(sent.ahead(&now, &all, at(n as u64 * 100)).is_none(), "only the video changed");
            change(&mut sent, &mut far, &now, at(n as u64 * 100));
        }
        film(&mut now, 8);
        paint(&mut now, button, &|_, _| 0x2060d0);
        let first = sent.ahead(&now, &all, at(800)).expect("the button goes ahead");
        assert_eq!(apply(&mut far, &first), Some(button));
        assert!((button.y..button.y + button.h).all(|y| far.row(y, button.x, button.w) == now.row(y, button.x, button.w)));
        assert!(sent.ahead(&now, &all, at(801)).is_none(), "it went already");
        change(&mut sent, &mut far, &now, at(801));
        paint(&mut now, all, &|x, y| (x * y) as u32);
        assert!(sent.ahead(&now, &all, at(900)).is_none(), "a page is one change");
    }

    /// A page with a margin that stays and rows of "text" from `top` on.
    fn page(top: i32) -> Picture {
        let mut p = Picture::new(500, 400);
        for y in 0..400 {
            for x in 0..500 {
                let line = (y + top) as u32;
                let ink = x >= 40 && line % 16 < 10 && (x as u32 ^ line).wrapping_mul(2654435761) >> 29 == 0;
                p.row_mut(y, x, 1)[0] = if ink { 0xff202020 } else { 0xffffffff };
            }
        }
        p
    }

    /// Sends a change. How many bytes it took.
    fn change(sent: &mut Sent, far: &mut Picture, now: &Picture, time: Instant) -> usize {
        let Some(bytes) = sent.change(now, &now.bounds(), time).map(Making::make) else { return 0 };
        sent.made();
        far.resize(now.w, now.h);
        apply(far, &bytes).unwrap();
        crosses(&bytes)
    }

    /// How many bytes it is on the line.
    fn crosses(bytes: &[u8]) -> usize {
        zstd::encode_all(bytes, 3).unwrap().len()
    }

    /// Sends what is due of it better: how many bytes each piece took.
    fn sharpen(sent: &mut Sent, far: &mut Picture, now: &Picture, time: Instant) -> Vec<usize> {
        std::iter::from_fn(|| {
            let (bytes, _) = sent.sharpen(now, time)?;
            apply(far, &bytes).unwrap();
            Some(crosses(&bytes))
        })
        .collect()
    }

    /// How far off the colour that is most off is.
    fn off(a: &Picture, b: &Picture) -> u8 {
        let each = |c: u32| c.to_be_bytes();
        a.px.iter().zip(&b.px).flat_map(|(a, b)| each(*a).into_iter().zip(each(*b))).map(|(a, b)| a.abs_diff(b)).max().unwrap()
    }

    #[test]
    fn a_page_scrolled_sends_what_came_into_it() {
        let (mut sent, mut far) = (Sent::default(), Picture::default());
        let now = Instant::now();
        let first = change(&mut sent, &mut far, &page(0), now);
        for top in [48, 37] {
            let next = page(top);
            let size = change(&mut sent, &mut far, &next, now);
            assert!(far == next, "text is exact at once");
            assert!(size < first / 5, "{size} of {first}");
        }
        assert!(sent.change(&page(37), &far.bounds(), now).is_none(), "nothing changed");
    }

    fn photo(n: u32, w: i32, h: i32) -> Picture {
        let mut p = Picture::new(w, h);
        // (Up and down again: no edges but the window's.)
        let wave = |v: u32| if v & 256 == 0 { v & 255 } else { 255 - (v & 255) };
        for (i, c) in p.px.iter_mut().enumerate() {
            let (x, y) = (i as u32 % w as u32, i as u32 / w as u32);
            let grain = ((x * 7919) ^ (y * 104729)).wrapping_mul(2654435761) >> 29;
            *c = 0xff000000 | wave(x + n) << 16 | (wave(y * 2 + n) & !7 | grain) << 8 | wave(x + y * 3 + n);
        }
        p
    }

    /// A large photograph is all there with the first message, which is small;
    /// text beside it is exact in it; it ends up exact, in pieces no longer
    /// than a click's answer may wait for; and a window made another size
    /// meanwhile has no part left from before.
    #[test]
    fn a_large_picture_comes_whole_and_then_sharp() {
        let (mut sent, mut far) = (Sent::default(), Picture::default());
        let mut time = Instant::now();
        change(&mut sent, &mut far, &Picture::new(1600, 900), time);
        let mut now = photo(0, 1600, 900);
        (0..400).for_each(|y| now.row_mut(y, 0, 500).copy_from_slice(page(0).row(y, 0, 500)));
        let first = change(&mut sent, &mut far, &now, time);
        assert!(first < 100 << 10, "{first}");
        assert!((0..400).all(|y| far.row(y, 0, 480) == now.row(y, 0, 480)), "text is exact at once");
        assert!(far.px.iter().all(|p| *p != 0), "all of it is there");
        time += SOON.0;
        let good = sharpen(&mut sent, &mut far, &now, time);
        assert!(good.len() > 1 && good.iter().all(|n| *n < 128 << 10), "{good:?}");

        let now = photo(3, 1500, 1000);
        change(&mut sent, &mut far, &now, time);
        for after in [SOON.0, LATER.0] {
            assert!(far != now);
            time += after;
            sharpen(&mut sent, &mut far, &now, time);
        }
        assert!(far == now, "{}", off(&far, &now));
        assert!(sent.due().is_none());
    }

    #[test]
    fn a_video_goes_roughly_and_is_exact_once_it_stops() {
        let (mut sent, mut far) = (Sent::default(), Picture::default());
        let mut now = Instant::now();
        // (Too few cells to go as JPEG for being a photograph.)
        let frame = |n| photo(n, 160, 64);
        let mut sizes = Vec::new();
        for n in 0..30 {
            now += Duration::from_millis(33);
            sizes.push(change(&mut sent, &mut far, &frame(n), now));
            assert!(sent.sharpen(&frame(n), now).is_none(), "it still changes");
        }
        assert!(sizes[29] * 3 < sizes[0], "{sizes:?}");
        assert!(far != frame(29));
        for after in [SOON.0, LATER.0] {
            now += after;
            sharpen(&mut sent, &mut far, &frame(29), now);
        }
        assert!(far == frame(29));
        assert!(sent.due().is_none());
    }

    #[test]
    fn what_makes_no_sense_is_refused() {
        let mut far = Picture::new(10, 10);
        let (all, over) = (Rect::new(0, 0, 10, 10), Rect::new(5, 5, 10, 10));
        let jpeg = |on, parts, len| Change::Jpeg { on, half: false, parts, len };
        for bad in [Change::Exact(over), Change::Exact(all), Change::Moved { to: all, by: i32::MIN }, jpeg(all, vec![over], 0), jpeg(over, vec![], 8), jpeg(all, vec![all], usize::MAX)] {
            let mut bytes = Vec::new();
            crate::wire::put(&mut bytes, &vec![bad], &[0; 8]).unwrap();
            assert_eq!(apply(&mut far, &bytes), None);
        }
    }
}
