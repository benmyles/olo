//! The Shelf's window: a layer surface along an edge of a display (the
//! bottom, the left or the right), as long as the edge and as deep as an
//! icon magnified, drawn in one canvas. Only the panel, the strip between
//! it and the edge and the magnified icons take the pointer (an input
//! region), so the clear band beside passes clicks to the windows under
//! it. The pointer's hit testing is done here, from the same layout the
//! drawing makes (`layout`, worked out along the bottom and turned onto
//! a side), so magnification can't make the icons and the pointer
//! disagree.
//!
//! What it shows, along its edge: the apps kept, the apps running that
//! no one keeps, then the folders kept and the Trash, with a separator
//! before each group. An icon dragged along the Shelf moves; dragged off
//! it, it follows the pointer (a drag of the system's, with the icon's
//! picture) and is taken out where it is let go.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, OnceLock},
    time::Duration,
};

use olo_folder_view::launchers;
use olo_kit::{
    Bounds, Corner, Cx, DragAction, DropAccept, DropOffer, Dropped, Element, InteractiveElement as _, LayerShellLayer, Menu, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, OutgoingDrag,
    Painter, ParentElement as _, Pixels, Point, Styled as _, TipPlace, View, agent, canvas, div, dnd, icons, menu, point, px, size,
    style::{self, c, shade},
    theme, tip,
};
use olo_protocol::{DisplayWorkspace, Request, WindowInfo};
use olo_xdg::desktop_entry::DesktopEntry;

use crate::{
    apps::{self, FileApp, Item, Known, Space},
    file::{self, Edge, Magnification, ShelfFile, Speed},
    layout::{self, Cell, Shape, Turn},
};

/// What an icon's menu (and an agent) can do to it, by command.
const TILE_COMMANDS: [&str; 10] = ["open", "new-window", "keep", "unkeep", "quit", "empty-trash", "spacer-after", "full-width", "half-width", olo_kit::tracker::COMMAND];
/// The type an icon dragged off the Shelf is offered as: its key. Only
/// the Shelf takes it (back onto itself).
const LIFTED: &str = "application/x-olo-shelf-icon";
/// The most files a kept folder's menu lists, newest first.
const FOLDER_FILES: usize = 20;
/// How far a press moves before it is a drag.
const DRAG_START: f32 = 6.0;
/// An app is "starting" from its click until a window of it shows, for
/// this long at most.
const STARTING: Duration = Duration::from_secs(10);
/// How long the dot under a starting app takes to brighten and dim
/// again, in seconds.
const PULSE: f64 = 1.0;

/// What the Shelf's window is told.
pub enum Msg {
    Windows(Vec<WindowInfo>),
    Workspaces(Vec<DisplayWorkspace>),
    /// The installed applications, read again (one installed or removed).
    Entries(Arc<Vec<DesktopEntry>>),
    EntriesChanged,
    /// `shelf.json` changed on disk, and what it says now.
    FileChanged,
    Reloaded(Option<ShelfFile>),
    /// The launchers and AppImages the Shelf keeps, read.
    Resolved(Vec<(PathBuf, Option<FileApp>)>),
    /// The launches Olo keeps as allowed changed (`launcher::trust_file`).
    Trusted,
    /// A click on `key`'s icon, with Ctrl or Super held (`again`): a new
    /// window.
    Clicked {
        key: String,
        again: bool,
    },
    /// The app `key` started `n`-th has had long enough to show a window.
    StartDue(String, u64),
    /// The pointer left `n` moves ago: time to hide.
    HideDue(u64),
    /// What Open With offers for files dragged over the Shelf is worked
    /// out.
    Warmed,
    /// The icons moved under a still pointer (the edge's length or the
    /// display's scale changed, icons came or went): the tip moves with
    /// its icon, or to the icon now under the pointer.
    Relaid,
    /// A menu went.
    MenuClosed,
    /// Whether there's anything in the Trash, as looked at.
    Trash(bool),
    TrashChanged,
    /// A kept folder's newest files, read for its menu.
    FolderRead(String, Vec<FolderFile>),
    /// An icon dragged off the Shelf was let go: where (None: off the
    /// Shelf, or anywhere that didn't take it).
    Lifted(Option<DragAction>),
}

/// A file in a kept folder's menu.
#[derive(Clone, Debug)]
pub struct FolderFile {
    path: PathBuf,
    name: String,
    icon: &'static str,
}

/// A value easing from one to another on the windows' clock
/// (`olo_kit::moment_now`, `Painter::moment`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ease {
    from: f32,
    pub to: f32,
    at: Duration,
    took: Duration,
}

impl Ease {
    fn at(v: f32) -> Ease {
        Ease { from: v, to: v, at: Duration::ZERO, took: Duration::ZERO }
    }

    fn value(&self, now: Duration) -> f32 {
        if self.took.is_zero() || now >= self.at + self.took {
            return self.to;
        }
        let t = (now.saturating_sub(self.at).as_secs_f32() / self.took.as_secs_f32()).clamp(0.0, 1.0);
        // (Eased out: quick to start, settling at the end.)
        let t = 1.0 - (1.0 - t) * (1.0 - t);
        self.from + (self.to - self.from) * t
    }

    fn moving(&self, now: Duration) -> bool {
        !self.took.is_zero() && now < self.at + self.took && self.from != self.to
    }

    /// Toward `to` from where it is now, taking `took`.
    fn toward(&mut self, to: f32, took: Duration) {
        if self.to == to {
            return;
        }
        let now = olo_kit::moment_now();
        *self = Ease { from: self.value(now), to, at: now, took };
    }

    fn key(&self) -> [u32; 4] {
        [self.from.to_bits(), self.to.to_bits(), self.at.as_millis() as u32, self.took.as_millis() as u32]
    }
}

/// What an icon on the Shelf is.
#[derive(Clone, Debug, PartialEq, Hash)]
pub enum Kind {
    App,
    /// A kept folder: its place among them, and where it is.
    Folder(usize, PathBuf),
    Trash,
    /// A gap among the kept apps, the person's own, an icon wide or
    /// half that: nothing is drawn in it but an outline while it is
    /// pressed, moved or open in its menu.
    Spacer(Space),
}

/// The Shelf's groups, in their order along it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Section {
    Kept,
    Running,
    Folders,
    Trash,
}

/// An icon on the Shelf: a kept app, a running one no one keeps, a kept
/// folder, the Trash, or a spacer among the kept apps.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Tile {
    pub key: String,
    pub kind: Kind,
    /// Its place among the kept apps.
    pub kept: Option<usize>,
    pub name: String,
    pub icon: String,
    /// Its windows' app id ("" when it has none).
    pub app_id: String,
    pub windows: Vec<u64>,
    /// One of its windows has the keyboard.
    pub front: bool,
    /// Every one of its windows is minimized.
    pub hidden: bool,
    pub unread: bool,
    pub starting: bool,
}

impl Tile {
    fn running(&self) -> bool {
        !self.windows.is_empty()
    }

    fn section(&self) -> Section {
        match self.kind {
            Kind::App | Kind::Spacer(_) if self.kept.is_some() => Section::Kept,
            Kind::App => Section::Running,
            Kind::Folder(..) => Section::Folders,
            Kind::Trash => Section::Trash,
            Kind::Spacer(_) => Section::Kept,
        }
    }

    /// One that isn't an app: a kept folder or the Trash.
    fn place(key: String, kind: Kind, name: String, icon: &str) -> Tile {
        Tile { key, kind, kept: None, name, icon: icon.to_owned(), app_id: String::new(), windows: Vec::new(), front: false, hidden: false, unread: false, starting: false }
    }

    /// What agents read of it beside its name: its state, and the key
    /// its commands take (`View::command`).
    fn said(&self) -> String {
        match self.kind {
            Kind::Folder(..) => return format!("folder; key {}", self.key),
            Kind::Trash => return format!("{}; key {}", if self.icon == "trash-full" { "full" } else { "empty" }, self.key),
            Kind::Spacer(Space::Full) => return format!("spacer; key {}", self.key),
            Kind::Spacer(Space::Half) => return format!("small spacer; key {}", self.key),
            Kind::App => {}
        }
        let mut s = vec![if self.starting {
            "starting"
        } else if self.hidden {
            "running, minimized"
        } else if self.running() {
            "running"
        } else {
            "not running"
        }];
        if self.unread {
            s.push("unread");
        }
        if self.kept.is_some() {
            s.push("kept");
        }
        format!("{}; key {}", s.join(", "), self.key)
    }
}

/// What's in a cell of the panel.
#[derive(Clone, Copy, Debug, PartialEq, Hash)]
enum Slot {
    Tile(usize),
    Separator,
    Gap,
}

/// A press on an icon that may become a click or a drag.
#[derive(Clone, Debug)]
struct Press {
    key: String,
    at: Point<Pixels>,
}

/// An icon being dragged along the Shelf, to put it elsewhere (off the
/// Shelf, it is lifted: `ShelfView::lift`).
#[derive(Clone, Debug, PartialEq)]
struct Drag {
    key: String,
    /// Where the pointer is, along the Shelf and toward its edge.
    x: f32,
    y: f32,
    /// Where it goes if let go now: a place among the kept apps or the
    /// kept folders (None: back where it was).
    to: Option<(Section, usize)>,
    /// Over the Trash: let go, it is taken off the Shelf.
    trash: bool,
}

/// What something dragged over the Shelf would do.
#[derive(Clone, Debug, PartialEq, Hash)]
enum Dropping {
    /// Kept, at this place among the kept apps.
    Keep(usize),
    /// Kept, at this place among the kept folders.
    Folder(usize),
    /// Moved to the Trash (files), or taken off the Shelf (an icon of
    /// its own).
    Trash,
    /// Opened with the app of this icon.
    Open(String),
    /// One of its own icons, back where it was.
    Stay,
}

impl Dropping {
    /// The gap it opens on the panel.
    fn gap(&self) -> Option<(Section, usize)> {
        match self {
            Dropping::Keep(i) => Some((Section::Kept, *i)),
            Dropping::Folder(i) => Some((Section::Folders, *i)),
            _ => None,
        }
    }

    /// The icon it lights.
    fn lit(&self) -> Option<&str> {
        match self {
            Dropping::Open(k) => Some(k),
            Dropping::Trash => Some("trash"),
            _ => None,
        }
    }

    /// Its drop target's name, as `View::dropped` gets it back.
    fn target(&self) -> String {
        match self {
            Dropping::Keep(i) => format!("keep:{i}"),
            Dropping::Folder(i) => format!("folder:{i}"),
            Dropping::Trash => "trash".to_owned(),
            Dropping::Open(key) => format!("open:{key}"),
            Dropping::Stay => "stay".to_owned(),
        }
    }
}

pub struct ShelfView {
    file: ShelfFile,
    /// The edge its surface is along (the file's, as it opened: along
    /// another, the app opens the Shelf again).
    edge: Edge,
    /// Something is in the Trash.
    trash_full: bool,
    /// An icon dragged off the Shelf, while the system's drag has it.
    lifted: Option<String>,
    /// The files listed in a kept folder's open menu.
    folder_files: Vec<PathBuf>,
    entries: Arc<Vec<DesktopEntry>>,
    files: HashMap<PathBuf, Option<FileApp>>,
    windows: Vec<WindowInfo>,
    /// Running apps no one keeps, by key, in the order they started.
    order: Vec<String>,
    showing: Vec<DisplayWorkspace>,
    /// How far along the Shelf the pointer is while it's on it.
    pointer: Option<f32>,
    /// Where it was last, for icons easing back after it left.
    last_x: f32,
    /// The icon under the pointer, whose tip shows.
    hovered: Option<(String, Bounds<Pixels>)>,
    /// That icon was pressed, or its menu opened, since the pointer came
    /// to it: its tip stays away until the pointer leaves it, as
    /// `tip::pressed` has it.
    quiet: bool,
    /// How magnified the icons are (0 to 1).
    mag: Ease,
    /// How far out the Shelf is (1: shown, 0: slid away).
    slide: Ease,
    hide_asked: u64,
    press: Option<Press>,
    drag: Option<Drag>,
    dropping: Option<Dropping>,
    /// The icon whose menu is open ("" for the Shelf's own).
    menu: Option<String>,
    /// Apps started and waiting for a window, by key: which start.
    starting: HashMap<String, u64>,
    starts: u64,
    /// The bitmaps asked for ahead of magnification, by what they were
    /// asked for.
    asked: u64,
    /// The surface as last asked of the compositor: its depth.
    height: f32,
    zone: i32,
    region: Option<Vec<[i32; 4]>>,
    /// A key of what decides where the icons settle, apart from the
    /// pointer, as last drawn (`placing`).
    placed: u64,
    /// The installed applications have been read once, and the windows
    /// listed once.
    entries_read: bool,
    windows_read: bool,
    /// Reads of kept launchers and AppImages under way.
    resolving: usize,
    /// The Shelf has known what it shows (`entries_read`, `windows_read`,
    /// nothing `resolving`): from then on it keeps room from windows.
    settled: bool,
    _watches: Vec<olo_kit::watch::Watch>,
}

impl ShelfView {
    pub fn new(file: ShelfFile, cx: &mut Cx<Self>) -> ShelfView {
        let height = layout::surface_height(file.size(), file.magnified());
        // What is installed, the Shelf's file and the launchers it keeps:
        // read on workers.
        cx.work(olo_xdg::desktop_entry::all_cached, Msg::Entries);
        cx.work(file::load, Msg::Reloaded);
        let messenger = cx.messenger();
        let mut watches = Vec::new();
        if let Some(w) = olo_kit::watch::watch(olo_xdg::desktop_entry::app_dirs(), {
            let m = messenger.clone();
            move |_| {
                m.send(Msg::EntriesChanged);
            }
        }) {
            watches.push(w);
        }
        if let Some(w) = olo_kit::watch::watch([olo_xdg::launcher::trust_file()], {
            let m = messenger.clone();
            move |_| {
                m.send(Msg::Trusted);
            }
        }) {
            watches.push(w);
        }
        if let Some(w) = olo_kit::watch::watch([file::path()], {
            let m = messenger.clone();
            move |_| {
                m.send(Msg::FileChanged);
            }
        }) {
            watches.push(w);
        }
        // (The Trash's folder, made or not yet: the watch waits for it.)
        cx.work(trash_full, Msg::Trash);
        if let Some(w) = olo_kit::watch::watch([olo_files::trash::trash_files()], move |_| {
            messenger.send(Msg::TrashChanged);
        }) {
            watches.push(w);
        }
        let mut v = ShelfView {
            // (None until it knows what it shows: `body`.)
            zone: 0,
            slide: Ease::at(if file.autohide { 0.0 } else { 1.0 }),
            edge: file.edge,
            file,
            trash_full: false,
            lifted: None,
            folder_files: Vec::new(),
            entries: Arc::new(Vec::new()),
            files: HashMap::new(),
            windows: Vec::new(),
            order: Vec::new(),
            showing: Vec::new(),
            pointer: None,
            last_x: 0.0,
            hovered: None,
            quiet: false,
            mag: Ease::at(0.0),
            hide_asked: 0,
            press: None,
            drag: None,
            dropping: None,
            menu: None,
            starting: HashMap::new(),
            starts: 0,
            asked: 0,
            height,
            region: None,
            placed: 0,
            entries_read: false,
            windows_read: false,
            resolving: 0,
            settled: false,
            _watches: watches,
        };
        v.resolve_files(false, cx);
        v
    }

    fn known(&self) -> Known<'_> {
        Known { entries: &self.entries, files: &self.files }
    }

    /// Reads the launchers and AppImages kept, together on a worker: those
    /// not read yet, and with `again` every launcher, when what Olo can
    /// vouch for changed (the person allowed a launch, or an app was
    /// installed or removed).
    fn resolve_files(&mut self, again: bool, cx: &mut Cx<Self>) {
        let paths: Vec<PathBuf> = self
            .file
            .kept
            .iter()
            .filter_map(|item| match item {
                Item::File(p) if !self.files.contains_key(p) || (again && launchers::may_be(p)) => Some(p.clone()),
                _ => None,
            })
            .collect();
        if paths.is_empty() {
            return;
        }
        for p in &paths {
            self.files.entry(p.clone()).or_insert(None);
        }
        self.resolving += 1;
        cx.work(
            move || {
                let permissions = OnceLock::new();
                paths
                    .into_iter()
                    .map(|p| {
                        let app = apps::resolve_file(&p, &permissions);
                        (p, app)
                    })
                    .collect()
            },
            Msg::Resolved,
        );
    }

    /// The id of the installed application whose own desktop entry `path`
    /// is, kept as that entry. Another launcher is kept by its path. By its
    /// path alone, as a drag comes.
    fn installed(&self, path: &std::path::Path) -> Option<String> {
        let id = path.file_stem()?.to_string_lossy().into_owned();
        self.entries.iter().any(|e| e.id == id && e.path == path).then_some(id)
    }

    /// The Shelf's file changed here: kept, written on a thread of its own
    /// (not the window's worker: a change of edge closes this window), and
    /// then told to the app, which opens the Shelf again along a new edge
    /// once the file says it.
    fn save(&mut self, cx: &mut Cx<Self>) {
        let (f, app) = (self.file.clone(), olo_kit::proxy());
        std::thread::spawn(move || {
            if let Err(e) = file::save(&f) {
                tracing::warn!("couldn't keep the Shelf's apps in {}: {e}", file::path().display());
            }
            app.send(crate::AppMsg::File(Box::new(f)));
        });
        self.resolve_files(false, cx);
        cx.invalidate();
    }

    /// The icons, along the Shelf: the kept apps, the running ones no one
    /// keeps, the kept folders and the Trash.
    pub fn tiles(&self) -> Vec<Tile> {
        let known = self.known();
        let mut claimed = vec![false; self.windows.len()];
        let mut out = Vec::new();
        for (i, item) in self.file.kept.iter().enumerate() {
            // (Keyed by its place: spacers are all alike.)
            if let Some(space) = item.space() {
                out.push(Tile { kept: Some(i), ..Tile::place(format!("spacer:{i}"), Kind::Spacer(space), "Spacer".to_owned(), "") });
                continue;
            }
            let key = item.key();
            let mut mine: Vec<&WindowInfo> = Vec::new();
            for (j, w) in self.windows.iter().enumerate() {
                if !claimed[j] && known.is(item, &w.app_id) {
                    claimed[j] = true;
                    mine.push(w);
                }
            }
            let (name, icon) = known.named(item);
            out.push(self.tile(key, Some(i), name, icon, &mine));
        }
        for key in &self.order {
            let mine: Vec<&WindowInfo> = self.windows.iter().enumerate().filter(|(j, w)| !claimed[*j] && apps::team_key(w) == *key).map(|(_, w)| w).collect();
            let Some(first) = mine.first() else { continue };
            let (name, icon) = known.running_named(&first.app_id, &first.title);
            out.push(self.tile(key.clone(), None, name, icon, &mine));
        }
        for (i, path) in self.file.folders.iter().enumerate() {
            let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
            out.push(Tile::place(format!("folder:{}", path.display()), Kind::Folder(i, path.clone()), name, "folder"));
        }
        out.push(Tile::place("trash".to_owned(), Kind::Trash, "Trash".to_owned(), if self.trash_full { "trash-full" } else { "trash-empty" }));
        out
    }

    fn tile(&self, key: String, kept: Option<usize>, name: String, icon: String, windows: &[&WindowInfo]) -> Tile {
        Tile {
            starting: windows.is_empty() && self.starting.contains_key(&key),
            kind: Kind::App,
            key,
            kept,
            name,
            icon,
            app_id: windows.first().map(|w| w.app_id.clone()).unwrap_or_default(),
            windows: windows.iter().map(|w| w.id).collect(),
            front: windows.iter().any(|w| w.focused && !w.minimized),
            hidden: !windows.is_empty() && windows.iter().all(|w| w.minimized),
            unread: windows.iter().any(|w| w.unread),
        }
    }

    /// The panel's cells for `tiles`: an icon being dragged out of its
    /// place, and a gap where it (or something dropped) would go.
    fn slots(&self, tiles: &[Tile]) -> Vec<Slot> {
        let gap = match (&self.drag, &self.dropping) {
            (Some(d), _) => d.to,
            (_, Some(d)) => d.gap(),
            _ => None,
        };
        self.arrange(tiles, gap, self.away())
    }

    /// The icon out of its place: dragged, or lifted off the Shelf.
    fn away(&self) -> Option<&str> {
        self.drag.as_ref().map(|d| d.key.as_str()).or(self.lifted.as_deref())
    }

    /// The panel's cells, a gap at `gap` and the icon `away` left out:
    /// the kept apps, the running ones, then the kept folders and the
    /// Trash, a separator before each group after the first.
    fn arrange(&self, tiles: &[Tile], gap: Option<(Section, usize)>, away: Option<&str>) -> Vec<Slot> {
        let of = |section: Section| -> Vec<Slot> {
            let mut v: Vec<Slot> = tiles.iter().enumerate().filter(|(_, t)| t.section() == section && Some(t.key.as_str()) != away).map(|(i, _)| Slot::Tile(i)).collect();
            if let Some((s, at)) = gap
                && s == section
            {
                v.insert(at.min(v.len()), Slot::Gap);
            }
            v
        };
        let mut out = of(Section::Kept);
        let running = of(Section::Running);
        if !out.is_empty() && !running.is_empty() {
            out.push(Slot::Separator);
        }
        out.extend(running);
        let mut end = of(Section::Folders);
        end.extend(of(Section::Trash));
        if !out.is_empty() {
            out.push(Slot::Separator);
        }
        out.extend(end);
        out
    }

    fn shape(&self, tiles: &[Tile], slots: &[Slot], along: f32) -> Shape {
        let half = |t: &Tile| t.kind == Kind::Spacer(Space::Half);
        let dragged_half = self.drag.as_ref().is_some_and(|d| tiles.iter().any(|t| t.key == d.key && half(t)));
        let cells = slots.iter().map(|s| match s {
            Slot::Tile(t) if half(&tiles[*t]) => Cell::Narrow,
            Slot::Tile(_) => Cell::Icon,
            Slot::Separator => Cell::Separator,
            Slot::Gap if dragged_half => Cell::Narrow,
            Slot::Gap => Cell::Gap,
        });
        Shape { cells: cells.collect(), size: self.file.size(), magnified: self.file.magnified().filter(|_| self.drag.is_none()), width: along, height: self.height }
    }

    /// How far the Shelf is slid toward its edge now, for `shown` (0 to 1)
    /// out.
    fn slide_by(&self, shown: f32) -> f32 {
        (1.0 - shown) * layout::hide_distance(self.file.size())
    }

    fn turn(&self) -> Turn {
        Turn { edge: self.edge, depth: self.height }
    }

    /// A point on the surface, as the layout has it: how far along the
    /// Shelf, and toward its edge.
    fn back(&self, at: Point<Pixels>) -> (f32, f32) {
        self.turn().back(f32::from(at.x), f32::from(at.y))
    }

    /// A rectangle of the layout, on the surface.
    fn bounds(&self, r: [f32; 4]) -> Bounds<Pixels> {
        to_bounds(self.turn().rect(r))
    }

    /// Where something dragged or dropped at `x` along the Shelf goes in
    /// `section` (the kept apps or the kept folders), and the group it is
    /// over (None: past the panel's ends). Worked out on the panel at rest
    /// with a gap open in that section, as it is drawn meanwhile, so the
    /// gap opens under the pointer.
    fn place(&self, tiles: &[Tile], along: f32, x: f32, section: Section) -> (usize, Option<Section>) {
        let slots = self.arrange(tiles, Some((section, 0)), self.away());
        let rest = layout::lay_out(&Shape { magnified: None, ..self.shape(tiles, &slots, along) }, None, 0.0, 0.0);
        let of = |slot: &Slot| match slot {
            Slot::Tile(t) => Some(tiles[*t].section()),
            Slot::Gap => Some(section),
            Slot::Separator => None,
        };
        let mine: Vec<usize> = (0..slots.len()).filter(|i| of(&slots[*i]) == Some(section)).collect();
        let place = mine.iter().filter(|i| rest.cells[**i].x + rest.cells[**i].w <= x).count().min(mine.len().saturating_sub(1));
        let over = rest.at(x).and_then(|i| match slots[i] {
            // (A separator: the group on the pointer's side of its middle.)
            Slot::Separator if x < rest.cells[i].centre() => i.checked_sub(1).and_then(|j| of(&slots[j])),
            Slot::Separator => slots.get(i + 1).and_then(of),
            ref s => of(s),
        });
        (place, over)
    }

    /// The tile under `x` along the Shelf, as it is drawn now (an ease part
    /// of the way: what the pointer is on), or as it will be once still
    /// (`settled`: where a tip goes, over the icon magnified with the
    /// pointer on its middle, `layout::tip_spot`).
    fn tile_at(&self, tiles: &[Tile], along: f32, x: f32, settled: bool) -> Option<(usize, Bounds<Pixels>)> {
        let slots = self.slots(tiles);
        let shape = self.shape(tiles, &slots, along);
        let (i, icon) = if settled {
            layout::tip_spot(&shape, x, self.mag.to, self.slide_by(self.slide.to))?
        } else {
            let now = olo_kit::moment_now();
            let laid = layout::lay_out(&shape, self.pointer.or(Some(x)), self.mag.value(now), self.slide_by(self.slide.value(now)));
            let i = laid.at(x)?;
            (i, laid.cells[i].icon(laid.baseline))
        };
        let Slot::Tile(t) = slots[i] else { return None };
        Some((t, self.bounds(icon)))
    }

    /// Where `key`'s icon will be once still, on the surface.
    fn bounds_of(&self, tiles: &[Tile], along: f32, key: &str) -> Option<Bounds<Pixels>> {
        let slots = self.slots(tiles);
        let laid = layout::lay_out(&self.shape(tiles, &slots, along), self.pointer, self.mag.to, self.slide_by(self.slide.to));
        let i = slots.iter().position(|s| matches!(s, Slot::Tile(t) if tiles[*t].key == key))?;
        Some(self.bounds(laid.cells[i].icon(laid.baseline)))
    }

    /// `key`'s tip, shown (`on`) or put away: beside the icon, on the
    /// screen's side of it away from the edge.
    fn tip(&self, cx: &mut Cx<Self>, key: &str, text: String, at: Bounds<Pixels>, on: bool) {
        let key = format!("shelf:{key}");
        match self.edge {
            Edge::Bottom => tip::hover_above(cx, key, text, at, on),
            Edge::Left => tip::hover_beside(cx, key, text, at, TipPlace::Right, on),
            Edge::Right => tip::hover_beside(cx, key, text, at, TipPlace::Left, on),
        }
    }

    /// The Shelf's length along its edge.
    fn along(&self, cx: &Cx<Self>) -> f32 {
        let s = cx.viewport_size();
        f32::from(if self.edge.side() { s.height } else { s.width })
    }

    fn speed(&self) -> Duration {
        self.file.speed.duration()
    }

    /// Slides the Shelf out (it hides automatically and the pointer came,
    /// a drag came over it, or a menu opened).
    fn show(&mut self, cx: &mut Cx<Self>) {
        self.hide_asked += 1;
        if self.slide.to < 1.0 {
            self.slide.toward(1.0, self.speed());
            cx.invalidate();
        }
    }

    /// Hides the Shelf in a moment, unless something keeps it out by then.
    fn hide_soon(&mut self, cx: &mut Cx<Self>) {
        if !self.file.autohide {
            return;
        }
        self.hide_asked += 1;
        cx.after(self.file.hide_after(), Msg::HideDue(self.hide_asked));
    }

    fn moved(&mut self, at: Point<Pixels>, cx: &mut Cx<Self>) {
        if self.press.is_some() {
            return;
        }
        let (x, _) = self.back(at);
        self.show(cx);
        let along = self.along(cx);
        self.pointer = Some(x);
        self.last_x = x;
        if self.file.magnified().is_some() {
            self.mag.toward(1.0, self.speed());
            cx.invalidate();
        }
        self.hover(along, x, false, cx);
    }

    /// Shows the tip of the icon at `x` along the Shelf, where that icon
    /// settles, and puts away the tip showing if it is another icon's.
    /// When the icons moved under a still pointer (`relaid`), the same
    /// icon's tip moves with it too. (Nothing drawn changes: the tip is
    /// a window of its own.)
    fn hover(&mut self, along: f32, x: f32, relaid: bool, cx: &mut Cx<Self>) {
        let tiles = self.tiles();
        let now = self.tile_at(&tiles, along, x, true).map(|(t, b)| (tiles[t].key.clone(), b, tiles[t].name.clone()));
        let same = now.as_ref().map(|n| &n.0) == self.hovered.as_ref().map(|h| &h.0);
        // (Only then: the place a tip goes doesn't change as the pointer
        // moves along its icon, and a tip moved goes and comes back.)
        let moved = relaid
            && matches!((&now, &self.hovered), (Some((_, a, _)), Some((_, b)))
            if (a.origin.x - b.origin.x).abs() > px(0.5) || (a.origin.y - b.origin.y).abs() > px(0.5) || a.size != b.size);
        if same && (!moved || self.quiet) {
            return;
        }
        self.quiet &= same;
        if let Some((key, at)) = self.hovered.take() {
            self.tip(cx, &key, String::new(), at, false);
        }
        if let Some((key, at, name)) = now {
            // (A spacer has no name to show.)
            if !key.starts_with("spacer:") {
                self.tip(cx, &key, name, at, true);
            }
            self.hovered = Some((key, at));
        }
    }

    /// A key of what decides where the icons settle, apart from the
    /// pointer: the cells and what is in them, the edge's length, the
    /// surface's depth, the icons' size, and how magnified and how far
    /// out the icons will be.
    fn placing(&self, tiles: &[Tile], slots: &[Slot], shape: &Shape) -> u64 {
        let keys: Vec<&str> = slots
            .iter()
            .map(|s| match s {
                Slot::Tile(t) => tiles[*t].key.as_str(),
                Slot::Separator => "|",
                Slot::Gap => "",
            })
            .collect();
        let cells: Vec<u8> = shape.cells.iter().map(|c| *c as u8).collect();
        let sizes = [shape.size, shape.width, shape.height, shape.magnified.unwrap_or(0.0), self.mag.to, self.slide.to].map(f32::to_bits);
        style::key(&(keys, cells, sizes, self.edge as u8))
    }

    fn left(&mut self, cx: &mut Cx<Self>) {
        self.pointer = None;
        self.quiet = false;
        self.mag.toward(0.0, self.speed());
        if let Some((key, at)) = self.hovered.take() {
            self.tip(cx, &key, String::new(), at, false);
        }
        if self.menu.is_none() && self.dropping.is_none() && self.press.is_none() && self.lifted.is_none() {
            self.hide_soon(cx);
        }
        cx.invalidate();
    }

    fn pressed(&mut self, at: Point<Pixels>, cx: &mut Cx<Self>) {
        let tiles = self.tiles();
        let (x, _) = self.back(at);
        if let Some((t, _)) = self.tile_at(&tiles, self.along(cx), x, false) {
            tip::pressed(cx, format!("shelf:{}", tiles[t].key));
            self.quiet = true;
            self.press = Some(Press { key: tiles[t].key.clone(), at });
            cx.invalidate();
        }
    }

    fn dragged(&mut self, at: Point<Pixels>, cx: &mut Cx<Self>) {
        let Some(press) = self.press.clone() else { return };
        let tiles = self.tiles();
        let Some(tile) = tiles.iter().find(|t| t.key == press.key) else { return };
        // (The Trash stays where it is.)
        if tile.kind == Kind::Trash {
            return;
        }
        let (x, y) = self.back(at);
        if self.drag.is_none() {
            if f32::from(at.x - press.at.x).hypot(f32::from(at.y - press.at.y)) < DRAG_START {
                return;
            }
            if let Some((key, at)) = self.hovered.take() {
                self.tip(cx, &key, String::new(), at, false);
            }
            self.mag = Ease::at(0.0);
        }
        let size = self.file.size();
        // Off the Shelf (well away from its panel): lifted off it, to
        // follow the pointer anywhere.
        let panel_top = self.height - layout::FLOAT - layout::panel_height(size);
        let off = y < panel_top - size;
        if off && !matches!(tile.kind, Kind::Spacer(_)) {
            self.lift(press.key, cx);
            return;
        }
        // (A spacer has no picture for the system's drag: off the panel it
        // stays at the Shelf's edge, and let go there it is taken out.)
        let (to, trash) = if off { (None, true) } else { self.going(tile, self.along(cx), x) };
        let drag = Drag { key: press.key.clone(), x, y, to, trash };
        if self.drag.as_ref() != Some(&drag) {
            self.drag = Some(drag);
            cx.invalidate();
        }
    }

    /// Where `tile`, dragged to `x` along the Shelf, goes if let go there,
    /// and whether it is over the Trash. An app goes among the kept apps
    /// (one no one keeps, over the running apps, stays where it is); a
    /// folder among the folders; over another group, nowhere.
    fn going(&self, tile: &Tile, along: f32, x: f32) -> (Option<(Section, usize)>, bool) {
        let section = if tile.section() == Section::Folders { Section::Folders } else { Section::Kept };
        let (place, over) = self.place(&self.tiles(), along, x, section);
        let to = match (section, over) {
            (_, Some(Section::Trash)) => return (None, true),
            (Section::Kept, Some(Section::Running)) if tile.kept.is_none() => None,
            (Section::Kept, Some(Section::Folders)) | (Section::Folders, Some(Section::Kept | Section::Running)) => None,
            _ => Some((section, place)),
        };
        (to, false)
    }

    /// `key`'s icon, dragged off the Shelf: the system's drag has it from
    /// here, its picture under the pointer. Let go off the Shelf, it is
    /// taken out (`Msg::Lifted`); back on it, it goes where it is let go
    /// (`View::dropped`).
    fn lift(&mut self, key: String, cx: &mut Cx<Self>) {
        self.press = None;
        self.drag = None;
        let tiles = self.tiles();
        let Some(tile) = tiles.iter().find(|t| t.key == key) else { return };
        let rest = self.file.size();
        let icon = dnd::picture(cx, &tile.icon, rest, None, point(px(rest / 2.0), px(rest / 2.0)));
        let drag = OutgoingDrag { types: vec![(LIFTED.to_owned(), Arc::from(key.as_bytes()))], copy: false, move_: true, ask: false, icon };
        self.lifted = Some(key);
        dnd::start(cx, drag, Msg::Lifted);
        cx.invalidate();
    }

    fn released(&mut self, at: Point<Pixels>, cx: &mut Cx<Self>) {
        let Some(press) = self.press.take() else { return };
        cx.invalidate();
        if let Some(drag) = self.drag.take() {
            self.put(&drag.key, drag.to, drag.trash, cx);
            if self.pointer.is_none() {
                self.hide_soon(cx);
            }
            return;
        }
        let tiles = self.tiles();
        let (x, _) = self.back(at);
        let on = self.tile_at(&tiles, self.along(cx), x, false).map(|(t, _)| tiles[t].clone());
        let Some(tile) = on.filter(|t| t.key == press.key) else { return };
        match tile.kind {
            // Ctrl or Super held: a new window. The Shelf never has the
            // keyboard, so app_server is asked, off the looper.
            Kind::App => {
                let key = press.key;
                cx.work(command_held, move |again| Msg::Clicked { key, again });
            }
            Kind::Folder(_, path) => {
                let key = tile.key.clone();
                cx.work(move || newest(&path), move |files| Msg::FolderRead(key, files));
            }
            Kind::Trash => in_tracker(olo_files::trash::trash_files()),
            Kind::Spacer(_) => {}
        }
    }

    /// `key`'s icon let go: over the Trash (`trash`), taken out of the
    /// Shelf; else put at `to` (a running app no one kept is kept from
    /// then).
    fn put(&mut self, key: &str, to: Option<(Section, usize)>, trash: bool, cx: &mut Cx<Self>) {
        let tiles = self.tiles();
        let Some(tile) = tiles.iter().find(|t| t.key == key) else { return };
        if trash {
            self.remove(tile, cx);
            return;
        }
        let Some((section, at)) = to else { return };
        match (&tile.kind, section) {
            (Kind::App | Kind::Spacer(_), Section::Kept) => {
                let item = match tile.kept {
                    Some(i) => self.file.kept.remove(i),
                    None => match self.known().item_of(&tile.app_id) {
                        // (Kept once: a copy kept by hand goes.)
                        Some(item) => {
                            self.file.kept.retain(|k| *k != item);
                            item
                        }
                        None => return,
                    },
                };
                let at = at.min(self.file.kept.len());
                self.file.kept.insert(at, item);
            }
            (Kind::Folder(i, _), Section::Folders) => {
                let folder = self.file.folders.remove(*i);
                let at = at.min(self.file.folders.len());
                self.file.folders.insert(at, folder);
            }
            _ => return,
        }
        self.save(cx);
    }

    /// `tile` taken off the Shelf: a kept app or folder (an app no one
    /// keeps stays while it runs; the Trash, always).
    fn remove(&mut self, tile: &Tile, cx: &mut Cx<Self>) {
        match (&tile.kind, tile.kept) {
            (Kind::App | Kind::Spacer(_), Some(i)) => {
                self.file.kept.remove(i);
            }
            (Kind::Folder(i, _), _) => {
                self.file.folders.remove(*i);
            }
            _ => return,
        }
        self.save(cx);
    }

    /// A kept folder's menu: its newest files, then Open in Tracker.
    fn folder_menu(&mut self, key: String, files: Vec<FolderFile>, cx: &mut Cx<Self>) {
        let tiles = self.tiles();
        let Some(tile) = tiles.iter().find(|t| t.key == key) else { return };
        let Some(anchor) = self.bounds_of(&tiles, self.along(cx), &key) else { return };
        let mut m = Menu::new(&tile.name);
        for (i, f) in files.iter().enumerate() {
            m = m.item(f.name.clone(), format!("file:{i}")).icon(f.icon);
        }
        if files.is_empty() {
            m = m.note("Empty");
        }
        m = m.separator().item(olo_kit::tracker::LABEL, olo_kit::tracker::COMMAND);
        self.folder_files = files.into_iter().map(|f| f.path).collect();
        self.popup(key, m, anchor, cx);
    }

    /// A click on `key`'s icon.
    fn clicked(&mut self, key: &str, again: bool, cx: &mut Cx<Self>) {
        let tiles = self.tiles();
        let Some(tile) = tiles.iter().find(|t| t.key == key) else { return };
        if again {
            self.new_window(tile, cx);
        } else if !tile.running() {
            self.launch(tile, cx);
        } else if !tile.front {
            self.bring_forward(tile);
        }
        // (The app in front: nothing, as on macOS.)
    }

    fn item(&self, tile: &Tile) -> Option<Item> {
        if tile.kind != Kind::App {
            return None;
        }
        match tile.kept {
            Some(i) => self.file.kept.get(i).cloned(),
            None => self.known().item_of(&tile.app_id),
        }
    }

    /// What starting an app needs, for a worker: the installed entries and
    /// the launchers and AppImages read.
    fn launcher(&self) -> impl FnOnce(&dyn Fn(Known<'_>)) + Send + 'static {
        let (entries, files) = (self.entries.clone(), self.files.clone());
        move |f| f(Known { entries: &entries, files: &files })
    }

    fn launch(&mut self, tile: &Tile, cx: &mut Cx<Self>) {
        let Some(item) = self.item(tile) else { return };
        // A click on a launcher Olo can't vouch for only asks. Nothing
        // starts unless the person allows it, so the Shelf shows no
        // starting dot.
        let asks = matches!(&item, Item::File(path) if matches!(self.files.get(path), Some(Some(FileApp::Launcher(l))) if l.application_name().is_none()));
        let known = self.launcher();
        std::thread::spawn(move || known(&|k| k.launch(&item)));
        if asks {
            return;
        }
        self.starts += 1;
        self.starting.insert(tile.key.clone(), self.starts);
        cx.after(STARTING, Msg::StartDue(tile.key.clone(), self.starts));
        cx.invalidate();
    }

    fn new_window(&mut self, tile: &Tile, cx: &mut Cx<Self>) {
        if !tile.running() {
            self.launch(tile, cx);
            return;
        }
        if let Some(item) = self.item(tile) {
            let (known, app) = (self.launcher(), tile.app_id.clone());
            std::thread::spawn(move || known(&|k| k.another(&item, &app)));
        }
    }

    /// Brings `tile`'s windows forward together: those on the workspaces
    /// showing, else those on the workspace of the one opened last (and
    /// so to that workspace).
    fn bring_forward(&self, tile: &Tile) {
        let mine: Vec<&WindowInfo> = self.windows.iter().filter(|w| tile.windows.contains(&w.id)).collect();
        let showing = |w: &WindowInfo| self.showing.iter().find(|d| Some(&d.output) == w.output.as_ref()).is_none_or(|d| d.current == w.workspace);
        let mut ids: Vec<u64> = mine.iter().filter(|w| showing(w)).map(|w| w.id).collect();
        if ids.is_empty()
            && let Some(last) = mine.last()
        {
            ids = mine.iter().filter(|w| w.workspace == last.workspace && w.output == last.output).map(|w| w.id).collect();
        }
        if !ids.is_empty() {
            request(Request::ActivateAll { ids });
        }
    }

    /// The menu of `tile`'s icon: an app's windows, New Window, keeping
    /// it, Open in Tracker, and Quit; a folder's Open in Tracker and
    /// keeping it; the Trash's Open and Empty Trash.
    fn tile_menu(&self, tile: &Tile) -> Menu {
        match tile.kind {
            Kind::Folder(..) => {
                return Menu::new(&tile.name).item(olo_kit::tracker::LABEL, olo_kit::tracker::COMMAND).separator().item("Remove from Shelf", "unkeep").separator().submenu(self.shelf_menu());
            }
            Kind::Trash => {
                return Menu::new(&tile.name).item("Open", "open").separator().item("Empty Trash", "empty-trash").enabled(self.trash_full).separator().submenu(self.shelf_menu());
            }
            Kind::Spacer(space) => {
                return Menu::new(&tile.name)
                    .item("Full Width", "full-width")
                    .checked(space == Space::Full)
                    .item("Half Width", "half-width")
                    .checked(space == Space::Half)
                    .separator()
                    .item("Remove Spacer", "unkeep")
                    .separator()
                    .submenu(self.shelf_menu());
            }
            Kind::App => {}
        }
        let mut m = Menu::new(&tile.name);
        let windows: Vec<&WindowInfo> = self.windows.iter().filter(|w| tile.windows.contains(&w.id)).collect();
        for w in &windows {
            let title = if w.title.is_empty() { tile.name.clone() } else { w.title.chars().take(60).collect() };
            m = m.item(title, format!("win:{}", w.id)).checked(w.focused).minimized(w.minimized);
        }
        if !windows.is_empty() {
            m = m.separator();
        }
        let item = self.item(tile);
        // (Not running: Open, as macOS's Dock says.)
        m = match tile.running() {
            true => m.item("New Window", "new-window"),
            false => m.item("Open", "open"),
        }
        .enabled(item.is_some())
        .separator();
        m = match tile.kept {
            // (A spacer after it.)
            Some(_) => m.item("Remove from Shelf", "unkeep").item("Add Spacer", "spacer-after"),
            None => m.item("Keep on Shelf", "keep").enabled(item.is_some()),
        };
        let file = item.as_ref().and_then(|i| self.known().file_of(i));
        m = m.item(olo_kit::tracker::LABEL, olo_kit::tracker::COMMAND).enabled(file.is_some());
        // (The Shelf's own menu, here too: with no app running that it
        // doesn't keep, there's no separator to open it on.)
        m.separator().submenu(self.shelf_menu()).separator().item("Quit", "quit").enabled(tile.running())
    }

    /// The Shelf's own menu (on the panel between icons): how it looks and
    /// behaves.
    fn shelf_menu(&self) -> Menu {
        let f = &self.file;
        let mut sizes = Menu::new("Icon Size");
        for (words, points) in file::SIZES {
            sizes = sizes.item(words, format!("size:{points}")).checked(f.size == points);
        }
        let mut amounts = Menu::new("Magnification");
        for m in Magnification::ALL {
            let (words, cmd) = m.item();
            amounts = amounts.item(words, cmd).checked(f.magnification == m);
        }
        let mut speeds = Menu::new("Animation");
        for s in Speed::ALL {
            let (words, cmd) = s.item();
            speeds = speeds.item(words, cmd).checked(f.speed == s);
        }
        let mut edges = Menu::new("Position on Screen");
        for e in Edge::ALL {
            let (words, cmd) = e.item();
            edges = edges.item(words, cmd).checked(f.edge == e);
        }
        Menu::new("Shelf")
            .submenu(amounts)
            .submenu(sizes)
            .submenu(edges)
            .item("Add Spacer", "add-spacer")
            .separator()
            .item("Hide Automatically", "autohide")
            .checked(f.autohide)
            .submenu(speeds)
            .separator()
            .settings_item("shelf", "shelf-preferences")
    }

    /// Runs a command of the Shelf's own menu; false if it isn't one.
    fn shelf_command(&mut self, cmd: &str, cx: &mut Cx<Self>) -> bool {
        match cmd {
            "autohide" => {
                self.file.autohide = !self.file.autohide;
                if self.file.autohide {
                    self.hide_soon(cx);
                } else {
                    self.show(cx);
                }
            }
            "shelf-preferences" => {
                olo_kit::app_menu::open_settings("shelf");
                return true;
            }
            // (At the kept apps' end: moved from there by a drag.)
            "add-spacer" => self.file.kept.push(Item::Spacer),
            _ => {
                if let Some(e) = Edge::ALL.into_iter().find(|e| e.item().1 == cmd) {
                    self.file.edge = e;
                } else if let Some(points) = cmd.strip_prefix("size:").and_then(|s| s.parse::<u32>().ok()) {
                    self.file.size = points.clamp(32, 64);
                } else if let Some(s) = cmd.strip_prefix("speed:").and_then(|s| Speed::ALL.into_iter().find(|v| v.item().1 == format!("speed:{s}"))) {
                    self.file.speed = s;
                } else if let Some(m) = Magnification::ALL.into_iter().find(|m| m.item().1 == cmd) {
                    self.file.magnification = m;
                } else {
                    return false;
                }
            }
        }
        self.save(cx);
        true
    }

    /// Runs `cmd` of `key`'s icon's menu.
    fn tile_command(&mut self, key: &str, cmd: &str, cx: &mut Cx<Self>) {
        let tiles = self.tiles();
        let Some(tile) = tiles.iter().find(|t| t.key == key).cloned() else { return };
        if let Some(id) = cmd.strip_prefix("win:").and_then(|s| s.parse().ok()) {
            request(Request::Activate { id });
            return;
        }
        if let Some(path) = cmd.strip_prefix("file:").and_then(|s| s.parse::<usize>().ok()).and_then(|i| self.folder_files.get(i).cloned()) {
            std::thread::spawn(move || {
                if let Err(e) = olo_xdg::open::open(&olo_xdg::open::Target::Path(path.clone())) {
                    tracing::warn!("couldn't open {}: {e}", path.display());
                }
            });
            return;
        }
        match (&tile.kind, cmd) {
            (Kind::Folder(_, path), "open" | olo_kit::tracker::COMMAND) => in_tracker(path.clone()),
            (Kind::Trash, "open" | olo_kit::tracker::COMMAND) => in_tracker(olo_files::trash::trash_files()),
            (Kind::Trash, "empty-trash") => {
                std::thread::spawn(|| {
                    if let Err(e) = olo_kit::tracker::empty_trash() {
                        tracing::warn!("couldn't ask Tracker to empty the Trash: {e}");
                    }
                });
            }
            (Kind::Folder(..) | Kind::Spacer(_), "unkeep") => self.remove(&tile, cx),
            (Kind::Spacer(_), "full-width" | "half-width") => {
                if let Some(i) = tile.kept {
                    self.file.kept[i] = if cmd == "full-width" { Space::Full } else { Space::Half }.item();
                    self.save(cx);
                }
            }
            (Kind::App, "spacer-after") => {
                if let Some(i) = tile.kept {
                    self.file.kept.insert(i + 1, Item::Spacer);
                    self.save(cx);
                }
            }
            (Kind::App, _) => self.app_command(&tile, cmd, cx),
            _ => {}
        }
    }

    /// Runs `cmd` of an app's icon's menu.
    fn app_command(&mut self, tile: &Tile, cmd: &str, cx: &mut Cx<Self>) {
        let key = tile.key.as_str();
        match cmd {
            "open" => self.clicked(key, false, cx),
            "new-window" => self.new_window(tile, cx),
            "keep" => {
                if let Some(item) = self.item(tile).filter(|i| !self.file.kept.contains(i)) {
                    self.file.kept.push(item);
                    self.save(cx);
                }
            }
            "unkeep" => {
                if let Some(i) = tile.kept {
                    self.file.kept.remove(i);
                    self.save(cx);
                }
            }
            olo_kit::tracker::COMMAND => {
                if let Some(path) = self.item(tile).and_then(|i| self.known().file_of(&i)) {
                    in_tracker(path);
                }
            }
            "quit" => {
                for id in &tile.windows {
                    request(Request::Close { id: *id });
                }
            }
            _ => {}
        }
    }

    fn open_menu(&mut self, at: Point<Pixels>, cx: &mut Cx<Self>) {
        let tiles = self.tiles();
        let (x, _) = self.back(at);
        let (key, menu, anchor) = match self.tile_at(&tiles, self.along(cx), x, false) {
            Some((t, b)) => {
                tip::pressed(cx, format!("shelf:{}", tiles[t].key));
                self.quiet = true;
                (tiles[t].key.clone(), self.tile_menu(&tiles[t]), b)
            }
            None => (String::new(), self.shelf_menu(), Bounds { origin: at, size: size(px(1.0), px(1.0)) }),
        };
        self.popup(key, menu, anchor, cx);
    }

    /// `menu` of `key`'s icon ("" for the Shelf's own) by `anchor`: above
    /// it along the bottom, beside it on a side.
    fn popup(&mut self, key: String, menu: Menu, anchor: Bounds<Pixels>, cx: &mut Cx<Self>) {
        let view = cx.view_ref();
        let k = key.clone();
        // (Its top-left at the corner, flipped by the compositor where it
        // doesn't fit: up from the bottom, leftward from the right.)
        let corner = if self.edge.side() { Corner::TopRight } else { Corner::BottomLeft };
        let opened = menu::popup_then(
            cx,
            menu,
            anchor,
            corner,
            move |cmd, cx| {
                let (k, cmd) = (k.clone(), cmd.to_owned());
                view.update(cx, move |v, cx| {
                    if !v.shelf_command(&cmd, cx) && !k.is_empty() {
                        v.tile_command(&k, &cmd, cx);
                    }
                });
            },
            move |cx| view.send(cx, Msg::MenuClosed),
        );
        if opened.is_some() {
            self.menu = Some(key);
            cx.invalidate();
        }
    }

    fn set_windows(&mut self, mut windows: Vec<WindowInfo>) {
        // The Shelf doesn't list itself, so its own windows (the question
        // a launcher asks first) are left out.
        windows.retain(|w| w.pid != Some(std::process::id() as i32));
        let known = self.known();
        let unkept = |w: &WindowInfo| !self.file.kept.iter().any(|i| known.is(i, &w.app_id));
        let mut order = self.order.clone();
        for w in windows.iter().filter(|w| unkept(w)) {
            let k = apps::team_key(w);
            if !order.contains(&k) {
                order.push(k);
            }
        }
        order.retain(|k| windows.iter().any(|w| apps::team_key(w) == *k));
        self.order = order;
        self.windows = windows;
        // Started apps whose window showed are no longer starting.
        let running: HashSet<String> = self.tiles().into_iter().filter(|t| t.running()).map(|t| t.key).collect();
        self.starting.retain(|k, _| !running.contains(k));
    }

    /// Asks for the bitmaps magnified icons are drawn from, ahead of the
    /// pointer, once for each set of icons, sizes and scale.
    fn ask_bitmaps(&mut self, tiles: &[Tile], rest: f32) {
        let Some(mag) = self.file.magnified() else { return };
        let scale = olo_kit::scale_factor();
        let key = style::key(&(tiles.iter().map(|t| &t.icon).collect::<Vec<_>>(), rest.to_bits(), mag.to_bits(), scale.to_bits()));
        if key == self.asked {
            return;
        }
        self.asked = key;
        for t in tiles {
            let mut s = rest;
            while s <= mag + 0.01 {
                let _ = icons::bitmap(&t.icon, (s * scale).round() as u32);
                s += layout::MAG_STEP;
            }
        }
    }
}

/// Whether anything is in the Trash. Reads a folder: on a worker.
fn trash_full() -> bool {
    !olo_files::trash::trash_is_empty()
}

/// Shows `path` in Tracker, off the looper.
fn in_tracker(path: PathBuf) {
    std::thread::spawn(move || {
        if let Err(e) = olo_kit::tracker::open(&path) {
            tracing::warn!("couldn't show {} in Tracker: {e}", path.display());
        }
    });
}

/// `folder`'s newest files (hidden ones left out), newest first, for its
/// menu. Reads the folder: on a worker.
fn newest(folder: &std::path::Path) -> Vec<FolderFile> {
    use std::os::unix::fs::MetadataExt as _;
    let Ok(read) = std::fs::read_dir(folder) else { return Vec::new() };
    let mut found: Vec<(std::time::SystemTime, FolderFile)> = read
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                return None;
            }
            let path = e.path();
            // (A link as what it leads to.)
            let meta = std::fs::metadata(&path).or_else(|_| e.metadata()).ok()?;
            let icon = olo_kit::files::kind_for(&path, meta.is_dir(), meta.mode()).icon();
            Some((meta.modified().unwrap_or(std::time::UNIX_EPOCH), FolderFile { path, name, icon }))
        })
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
    found.into_iter().take(FOLDER_FILES).map(|(_, f)| f).collect()
}

/// A spacer's outline: dashed, in the panel's quieter ink, fainter while
/// it would be taken out.
fn spacer_outline(g: &mut Painter, at: Bounds<Pixels>, going: bool) {
    let p = theme::palette();
    let ink = style::secondary_text(&p);
    let ink = if going { ink.opacity(0.4) } else { ink };
    let inset = (f32::from(at.size.width) / 12.0).round();
    let b = Bounds { origin: point(at.left() + px(inset), at.top() + px(inset)), size: size(at.size.width - px(2.0 * inset), at.size.height - px(2.0 * inset)) };
    g.paint_quad(olo_kit::outline(b, ink, olo_kit::BorderStyle::Dashed).corner_radii(px(layout::RADIUS)).border_widths(style::hairline(g)));
}

/// A rectangle (left, top, width, height) as bounds.
fn to_bounds([x, y, w, h]: [f32; 4]) -> Bounds<Pixels> {
    Bounds { origin: point(px(x), px(y)), size: size(px(w), px(h)) }
}

/// Asks app_server for `req`, off the looper.
fn request(req: Request) {
    std::thread::spawn(move || {
        if let Ok(mut c) = olo_protocol::Client::connect() {
            let _ = c.request(&req);
        }
    });
}

/// Whether Ctrl or Super was held as the icon was clicked (app_server's
/// word: the Shelf never has the keyboard). On a worker.
fn command_held() -> bool {
    let asked = olo_protocol::Client::connect().ok().and_then(|mut c| c.request(&Request::HeldModifiers).ok());
    matches!(asked, Some(olo_protocol::Reply::HeldModifiers { ctrl, logo, .. }) if ctrl || logo)
}

/// Everything the drawing shows, handed to it whole.
#[derive(Clone, PartialEq)]
struct Scene {
    tiles: Vec<Tile>,
    slots: Vec<Slot>,
    shape: Shape,
    turn: Turn,
    pointer: Option<f32>,
    mag: Ease,
    slide: Ease,
    hide_distance: f32,
    pressed: Option<String>,
    drag: Option<Drag>,
    /// The icon on the selection's plate: the app files dragged over
    /// would open with, or the Trash something would go to.
    lit: Option<String>,
    menu: Option<String>,
}

impl Scene {
    fn key(&self) -> u64 {
        let p = theme::palette();
        style::key(&(
            &self.tiles,
            &self.slots,
            self.shape.cells.iter().map(|c| *c as u8).collect::<Vec<_>>(),
            [self.shape.size.to_bits(), self.shape.width.to_bits(), self.shape.height.to_bits(), self.shape.magnified.unwrap_or(0.0).to_bits()],
            (self.turn.edge as u8, self.turn.depth.to_bits()),
            self.pointer.map(f32::to_bits),
            (self.mag.key(), self.slide.key()),
            (&self.pressed, self.drag.as_ref().map(|d| (&d.key, d.x.to_bits(), d.y.to_bits())), &self.lit, &self.menu),
            (p.panel_background, p.panel_text, p.unread, p.drop_shadow, p.shine, olo_kit::scale_factor().to_bits()),
        ))
    }

    /// A rectangle of the layout, on the surface.
    fn rect(&self, r: [f32; 4]) -> Bounds<Pixels> {
        to_bounds(self.turn.rect(r))
    }

    /// Icon `b` on device pixels, its size rounded to them and its edge
    /// toward the screen's edge on one, so icons of different sizes stand
    /// on one line at every scale. (Centred in their cells and rounded,
    /// two magnified icons stood a device pixel apart at 1.25×.)
    fn on_baseline(&self, g: &Painter, b: Bounds<Pixels>) -> Bounds<Pixels> {
        let s = g.scale_factor();
        let side = (f32::from(b.size.width) * s).round();
        let across = |centre: Pixels| (f32::from(centre) * s - side / 2.0).round();
        let (x, y) = match self.turn.edge {
            Edge::Bottom => (across(b.center().x), (f32::from(b.bottom()) * s).round() - side),
            Edge::Left => ((f32::from(b.left()) * s).round(), across(b.center().y)),
            Edge::Right => ((f32::from(b.right()) * s).round() - side, across(b.center().y)),
        };
        Bounds { origin: point(px(x / s), px(y / s)), size: size(px(side / s), px(side / s)) }
    }

    fn paint(&self, g: &mut Painter) {
        let p = theme::palette();
        let now = g.moment();
        if self.mag.moving(now) || self.slide.moving(now) {
            g.paint_again_within(0.0);
        }
        let shown = self.slide.value(now);
        if shown <= 0.0 && self.drag.is_none() {
            return;
        }
        let laid = layout::lay_out(&self.shape, self.pointer, self.mag.value(now), (1.0 - shown) * self.hide_distance);
        // The panel: Deskbar's fill and edge, rounded, a soft shadow.
        let [_, sy, _, sh] = laid.panel;
        let panel = style::snap(g, self.rect(laid.panel));
        let radius = px(layout::RADIUS);
        let [r, gr, b, a] = p.drop_shadow;
        let shadow = olo_kit::BoxShadow { color: c([r, gr, b, (u32::from(a) * 2 / 3) as u8]), offset: point(px(0.0), px(1.0)), blur_radius: px(3.0), spread_radius: px(0.0) };
        g.paint_shadows(panel, olo_kit::Corners::all(radius), &[shadow]);
        let edge = shade(&p, p.panel_background, 1.6);
        g.paint_quad(olo_kit::fill(panel, c(p.panel_background)).corner_radii(radius).border_widths(style::hairline(g)).border_color(edge));
        // (The layout review measures the icons from the panel: with
        // magnification off, the panel's top is the surface's top, 6
        // points above them.)
        olo_kit::review::panel(g, panel);
        let rest = laid.size;
        for (cell, slot) in laid.cells.iter().zip(&self.slots) {
            match slot {
                // (Across the panel: upright along the bottom, level on a
                // side. Etched, as a menu's separators and the lines
                // between Deskbar's sections are: a shade line, then a
                // shine line. The shade line alone hardly showed on the
                // dark panel.)
                Slot::Separator => {
                    let line = self.rect([cell.centre(), sy + 8.0, 0.0, sh - 16.0]);
                    let (ink, shine, hair) = (shade(&p, p.panel_background, 1.25), c(p.shine), style::hairline(g));
                    if self.turn.edge.side() {
                        let y = style::snap_coord(g, line.top() - hair);
                        style::hline(g, line.left(), line.right(), y, ink);
                        style::hline(g, line.left(), line.right(), y + hair, shine);
                    } else {
                        let x = style::snap_coord(g, line.left() - hair);
                        style::vline(g, x, line.top(), line.bottom(), ink);
                        style::vline(g, x + hair, line.top(), line.bottom(), shine);
                    }
                }
                Slot::Gap => {}
                Slot::Tile(t) => {
                    let tile = &self.tiles[*t];
                    let icon = self.rect(cell.icon(laid.baseline));
                    // (Its size at rest, on the same foot: drawn while the
                    // bitmap of its size magnified is made.)
                    let at_rest = self.rect([cell.centre() - rest / 2.0, laid.baseline - rest, rest, rest]);
                    let (dx, dy) = self.turn.point(cell.centre(), laid.baseline + (layout::DOT_ROOM / 2.0).floor());
                    self.paint_tile(g, tile, icon, at_rest, point(px(dx), px(dy)));
                }
            }
        }
        // An icon being dragged along the Shelf: under the pointer.
        if let Some(d) = &self.drag
            && let Some(tile) = self.tiles.iter().find(|t| t.key == d.key)
        {
            let y = (d.y - rest / 2.0).clamp(0.0, self.shape.height - rest);
            let w = if tile.kind == Kind::Spacer(Space::Half) { (rest + layout::GAP) / 2.0 - layout::GAP } else { rest };
            let at = style::snap(g, self.rect([d.x - w / 2.0, y, w, rest]));
            if matches!(tile.kind, Kind::Spacer(_)) {
                spacer_outline(g, at, d.trash);
            } else {
                paint_icon(g, at, at, &tile.icon, Look::Plain);
            }
        }
    }

    fn paint_tile(&self, g: &mut Painter, tile: &Tile, icon: Bounds<Pixels>, at_rest: Bounds<Pixels>, dot: Point<Pixels>) {
        let p = theme::palette();
        if matches!(tile.kind, Kind::Spacer(_)) {
            // (Not while only pointed at: an outline coming and going as
            // the pointer crosses the Shelf is noise.)
            let key = Some(tile.key.as_str());
            if self.pressed.as_deref() == key || self.menu.as_deref() == key {
                spacer_outline(g, style::snap(g, icon), false);
            }
            return;
        }
        let icon = self.on_baseline(g, icon);
        // What's dragged over would open with it, or go in it: on the
        // selection's plate.
        if self.lit.as_deref() == Some(tile.key.as_str()) || self.drag.as_ref().is_some_and(|d| d.trash && tile.kind == Kind::Trash) {
            style::selection_plate(g, icon, &p);
        }
        let look = if self.pressed.as_deref() == Some(tile.key.as_str()) || self.menu.as_deref() == Some(tile.key.as_str()) { Look::Pressed } else { Look::Plain };
        paint_icon(g, icon, at_rest, &tile.icon, look);
        // Running: a dot between it and the screen's edge, in the panel's
        // ink, in the quieter ink when all its windows are minimized
        // (never green: health's). Starting: the same dot, pulsing until
        // a window shows. (The icon isn't faded: in Olo a faded icon is
        // disabled, broken or hidden.)
        if tile.running() || tile.starting {
            let mut ink = if tile.hidden { style::secondary_text(&p) } else { c(p.panel_text) };
            if tile.starting {
                let wave = 0.5 - 0.5 * (style::turned(g, PULSE) * std::f32::consts::TAU).cos();
                ink = ink.opacity(0.15 + 0.85 * wave);
                g.paint_again_within(1.0 / 30.0);
            }
            let dot = style::snap_centred(g, dot, layout::DOT, layout::DOT);
            g.paint_sector(dot.center(), px(0.0), px(layout::DOT / 2.0), 0.0, std::f32::consts::TAU, ink);
        }
        // Something unread in it: Deskbar's red dot, at its top right.
        if tile.unread {
            let d = (f32::from(icon.size.width) / 4.0).round().max(8.0);
            let centre = point(icon.right() - px(d / 2.0 - 1.0), icon.top() + px(d / 2.0 - 1.0));
            let dot = style::snap_centred(g, centre, d, d);
            g.paint_sector(dot.center(), px(0.0), px(d / 2.0 + 1.0), 0.0, std::f32::consts::TAU, c(p.panel_background));
            g.paint_sector(dot.center(), px(0.0), px(d / 2.0), 0.0, std::f32::consts::TAU, c(p.unread));
        }
        // (The button is where the icon is drawn, so the icon is inside
        // its button at every scale.)
        let mut node = agent::Node::button(tile.name.clone(), icon);
        node.value = Some(tile.said().into());
        agent::record(g, node);
    }
}

/// How an icon is drawn.
#[derive(Clone, Copy)]
enum Look {
    Plain,
    /// Darkened, as BeOS's Tracker shows an icon pressed.
    Pressed,
}

/// Icon `name` in `b`, from the bitmap made for its size. One magnified
/// whose bitmap is still being made is drawn at its size at rest
/// meanwhile (in `at_rest`), never scaled: a texture pixel to a device
/// pixel.
fn paint_icon(g: &mut Painter, b: Bounds<Pixels>, at_rest: Bounds<Pixels>, name: &str, look: Look) {
    let scale = g.scale_factor();
    let want = (f32::from(b.size.width) * scale).round() as u32;
    let rest_px = (f32::from(at_rest.size.width) * scale).round() as u32;
    let b = if want != rest_px && icons::bitmap(name, want).is_none() && icons::bitmap(name, rest_px).is_some() {
        g.paint_unfinished();
        at_rest
    } else {
        b
    };
    let drawn = match look {
        Look::Plain => icons::paint(g, b, name),
        Look::Pressed => icons::paint_tinted(g, b, name, olo_kit::hsla(0.0, 0.0, 0.62, 1.0)),
    };
    if !drawn {
        icons::paint(g, b, "application");
    }
}

impl View for ShelfView {
    type Message = Msg;

    /// What agents and the command palette ask of the Shelf: an icon's
    /// commands as `CMD:KEY` (`open`, `new-window`, `keep`, `unkeep`,
    /// `quit`, `open-in-tracker`, `empty-trash`; the key as its button's
    /// value says it: `ours:olo-terminal`, `entry:ID`, `file:PATH`,
    /// `app:APP_ID`, `folder:PATH`, `trash`), a window brought forward
    /// (`win:ID`), and the Shelf's own menu's.
    fn command(&mut self, command: &str, cx: &mut Cx<Self>) -> bool {
        if let Some(id) = command.strip_prefix("win:").and_then(|s| s.parse().ok()) {
            request(Request::Activate { id });
            return true;
        }
        for cmd in TILE_COMMANDS {
            if let Some(key) = command.strip_prefix(cmd).and_then(|r| r.strip_prefix(':')) {
                self.tile_command(key, cmd, cx);
                return true;
            }
        }
        self.shelf_command(command, cx)
    }

    fn message(&mut self, msg: Msg, cx: &mut Cx<Self>) {
        match msg {
            Msg::Windows(w) => {
                self.windows_read = true;
                self.set_windows(w);
            }
            Msg::Workspaces(s) => {
                self.showing = s;
                return;
            }
            Msg::Entries(e) => {
                self.entries_read = true;
                self.entries = e;
            }
            Msg::EntriesChanged => {
                cx.work(olo_xdg::desktop_entry::all_cached, Msg::Entries);
                self.resolve_files(true, cx);
                return;
            }
            Msg::Trusted => {
                self.resolve_files(true, cx);
                return;
            }
            Msg::Resolved(read) => {
                self.resolving = self.resolving.saturating_sub(1);
                self.files.extend(read);
            }
            Msg::FileChanged => {
                cx.work(file::load, Msg::Reloaded);
                return;
            }
            // Changed by hand, by Preferences (or by another Shelf): taken
            // as it is. (Along another edge, the app opens the Shelf
            // again there.)
            Msg::Reloaded(f) => {
                let Some(f) = f.filter(|f| *f != self.file) else { return };
                olo_kit::proxy().send(crate::AppMsg::File(Box::new(f.clone())));
                let shown = !f.autohide || self.pointer.is_some();
                self.file = f;
                self.slide = Ease::at(if shown { 1.0 } else { 0.0 });
                self.resolve_files(false, cx);
            }
            Msg::Clicked { key, again } => self.clicked(&key, again, cx),
            Msg::StartDue(key, n) => {
                if self.starting.get(&key) != Some(&n) {
                    return;
                }
                self.starting.remove(&key);
            }
            Msg::HideDue(n) => {
                if n != self.hide_asked || self.pointer.is_some() || self.menu.is_some() || self.press.is_some() || self.dropping.is_some() || !self.file.autohide {
                    return;
                }
                self.slide.toward(0.0, self.speed());
            }
            Msg::Warmed => return,
            // (Not while a press, a drag or a menu has the icons: a tip
            // shown then would come up over the menu, or under the drag.)
            Msg::Relaid => {
                if let Some(x) = self.pointer
                    && self.press.is_none()
                    && self.drag.is_none()
                    && self.menu.is_none()
                    && self.lifted.is_none()
                {
                    let along = self.along(cx);
                    self.hover(along, x, true, cx);
                }
                return;
            }
            Msg::MenuClosed => {
                self.menu = None;
                if self.pointer.is_none() {
                    self.hide_soon(cx);
                }
            }
            Msg::Trash(full) => self.trash_full = full,
            Msg::TrashChanged => {
                cx.work(trash_full, Msg::Trash);
                return;
            }
            Msg::FolderRead(key, files) => {
                self.folder_menu(key, files, cx);
                return;
            }
            // (Let go on the Shelf, `dropped` has put it already.)
            Msg::Lifted(action) => {
                let Some(key) = self.lifted.take() else { return };
                if action.is_none() {
                    let tiles = self.tiles();
                    if let Some(tile) = tiles.iter().find(|t| t.key == key) {
                        self.remove(tile, cx);
                    }
                }
                self.dropping = None;
                if self.pointer.is_none() {
                    self.hide_soon(cx);
                }
            }
        }
        cx.invalidate();
    }

    /// Closed under it (its display went): the app opens another on the
    /// main display.
    fn window_closing(&mut self, cx: &mut Cx<Self>) {
        olo_kit::proxy().send(crate::AppMsg::Closed(cx.window_id()));
    }

    fn takes_drops(&self) -> bool {
        true
    }

    /// Something dragged over the Shelf: one of its own icons, lifted off
    /// it, goes where it would be let go (off the Shelf, over the
    /// Trash); files go to the Trash over it; launchers, and AppImages in
    /// `~/AppImages`, are kept where they'd be dropped, folders among the
    /// folders; other files open with the app under them if Open With offers it for
    /// every one of them.
    fn drop_over(&mut self, offer: Option<&DropOffer>, at: Point<Pixels>, cx: &mut Cx<Self>) -> Option<DropAccept> {
        let Some(offer) = offer else {
            if self.dropping.take().is_some() {
                cx.invalidate();
            }
            if self.pointer.is_none() && self.lifted.is_none() {
                self.hide_soon(cx);
            }
            return None;
        };
        self.show(cx);
        let along = self.along(cx);
        let (x, _) = self.back(at);
        let tiles = self.tiles();
        let on = self.tile_at(&tiles, along, x, false).map(|(t, _)| &tiles[t]);
        let ours = offer.from_us && offer.types.iter().any(|t| t == LIFTED);
        let now = if ours {
            // (Lifted off this Shelf: always taken back, else let go here
            // it would be taken out.)
            let lifted = self.lifted.as_ref().and_then(|k| tiles.iter().find(|t| t.key == *k));
            match lifted.map(|t| (t, self.going(t, along, x))) {
                Some((_, (_, true))) => Some(Dropping::Trash),
                Some((_, (Some((Section::Kept, i)), _))) => Some(Dropping::Keep(i)),
                Some((_, (Some((Section::Folders, i)), _))) => Some(Dropping::Folder(i)),
                _ => Some(Dropping::Stay),
            }
        } else if offer.paths.is_empty() || offer.from_us {
            None
        } else if on.is_some_and(|t| t.kind == Kind::Trash) {
            let trash = olo_files::trash::trash_dir();
            offer.paths.iter().all(|p| p.is_absolute() && !p.starts_with(&trash)).then_some(Dropping::Trash)
        } else if offer.paths.iter().all(|p| apps::keepable(p)) {
            Some(Dropping::Keep(self.place(&tiles, along, x, Section::Kept).0))
        } else if offer.paths.iter().all(|p| p.is_dir()) {
            Some(Dropping::Folder(self.place(&tiles, along, x, Section::Folders).0))
        } else {
            on.and_then(|tile| {
                let item = self.item(tile)?;
                let handler = self.known().handler(&item)?;
                let id = olo_xdg::open::handler_id(&handler);
                let kinds: Vec<String> = offer.paths.iter().map(|p| olo_xdg::open::kind_of(&p.file_name().unwrap_or_default().to_string_lossy(), p.is_dir())).collect();
                let offers: Option<Vec<olo_xdg::open::Offer>> = kinds.iter().map(|k| olo_xdg::open::offer_cached(k)).collect();
                let Some(offers) = offers else {
                    // (Worked out off the looper; asked again as it moves.)
                    cx.work(move || olo_xdg::open::warm(kinds), |_| Msg::Warmed);
                    return None;
                };
                offers.iter().all(|o| o.handlers.iter().any(|h| olo_xdg::open::handler_id(h) == id)).then(|| Dropping::Open(tile.key.clone()))
            })
        };
        if now != self.dropping {
            self.dropping = now.clone();
            cx.invalidate();
        }
        let now = now?;
        let (mime, action) = match now {
            _ if ours => (LIFTED, DragAction::Move),
            Dropping::Trash => ("text/uri-list", DragAction::Move),
            _ => ("text/uri-list", DragAction::Copy),
        };
        Some(DropAccept { target: now.target(), mime: mime.to_owned(), action, allow_copy: false })
    }

    fn dropped(&mut self, dropped: Dropped, cx: &mut Cx<Self>) {
        self.dropping = None;
        // One of its own icons, back on the Shelf: put where it was let go.
        // (Its key comes with it: the drag may have told its end first.)
        if dropped.from_us && dropped.mime == LIFTED {
            let key = String::from_utf8(dropped.data.clone()).ok().filter(|k| !k.is_empty()).or_else(|| self.lifted.clone());
            if let Some(key) = key {
                match dropped.target.split_once(':') {
                    Some(("keep", i)) => self.put(&key, i.parse().ok().map(|i| (Section::Kept, i)), false, cx),
                    Some(("folder", i)) => self.put(&key, i.parse().ok().map(|i| (Section::Folders, i)), false, cx),
                    _ if dropped.target == "trash" => self.put(&key, None, true, cx),
                    _ => {}
                }
            }
            cx.invalidate();
            return;
        }
        let paths = dropped.paths();
        if let Some(at) = dropped.target.strip_prefix("keep:").and_then(|s| s.parse::<usize>().ok()) {
            let mut at = at.min(self.file.kept.len());
            for p in paths.into_iter().filter(|p| apps::keepable(p)) {
                let item = match self.installed(&p) {
                    Some(id) => Item::Entry(id),
                    None => Item::File(p),
                };
                if !self.file.kept.contains(&item) {
                    self.file.kept.insert(at, item);
                    at += 1;
                }
            }
            self.save(cx);
        } else if let Some(at) = dropped.target.strip_prefix("folder:").and_then(|s| s.parse::<usize>().ok()) {
            let mut at = at.min(self.file.folders.len());
            for p in paths {
                if !self.file.folders.contains(&p) {
                    self.file.folders.insert(at, p);
                    at += 1;
                }
            }
            self.save(cx);
        } else if dropped.target == "trash" {
            std::thread::spawn(move || {
                if let Err(e) = olo_kit::tracker::trash(&paths) {
                    tracing::warn!("couldn't ask Tracker to move the dropped files to the Trash: {e}");
                }
            });
        } else if let Some(key) = dropped.target.strip_prefix("open:") {
            let tiles = self.tiles();
            if let Some(handler) = tiles.iter().find(|t| t.key == key).and_then(|t| self.item(t)).and_then(|i| self.known().handler(&i)) {
                std::thread::spawn(move || {
                    if let Err(e) = olo_xdg::open::open_with(&handler, &paths) {
                        tracing::warn!("couldn't open the dropped files with {}: {e}", handler.name());
                    }
                });
            }
        }
        if self.pointer.is_none() {
            self.hide_soon(cx);
        }
        cx.invalidate();
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let along = self.along(cx);
        let tiles = self.tiles();
        let slots = self.slots(&tiles);
        // The surface: deep enough for an icon magnified, keeping its
        // panel's depth from windows unless it hides automatically.
        let height = layout::surface_height(self.file.size(), self.file.magnified());
        if (height - self.height).abs() > 0.5 {
            self.height = height;
            let (w, h) = self.turn().size(along);
            cx.resize_window(size(px(w), px(h)));
        }
        let turn = self.turn();
        let shape = self.shape(&tiles, &slots, along);
        let rest = layout::fitted_size(&shape.cells, shape.size, along);
        // The room the Shelf keeps from windows is the panel's depth, its
        // icons fitted to the edge as they are at rest, with no drag's gap
        // open and no icon lifted out. It keeps none until it knows what
        // it shows, so the first strip it asks for is the one its icons
        // need. app_server moves windows clear of a strip that grows and
        // leaves them where they are when it shrinks, so a strip sized
        // from the chosen icon size and then shrunk to fit a short edge
        // would leave windows that much further from the panel.
        self.settled |= self.entries_read && self.windows_read && self.resolving == 0;
        let zone = if self.file.autohide || !self.settled {
            0
        } else {
            let still = self.shape(&tiles, &self.arrange(&tiles, None, None), along);
            layout::zone(layout::fitted_size(&still.cells, still.size, along)).round() as i32
        };
        if zone != self.zone {
            self.zone = zone;
            cx.set_layer_place(self.edge.anchor(), zone);
        }
        // Where the icons settle changed under a still pointer: the tip
        // follows (`Msg::Relaid`; it opens a window, so not from here).
        let placed = self.placing(&tiles, &slots, &shape);
        if placed != self.placed {
            self.placed = placed;
            if self.pointer.is_some() {
                cx.messenger().send(Msg::Relaid);
            }
        }
        self.ask_bitmaps(&tiles, rest);
        // Where it takes the pointer: hidden, a point's strip along the
        // screen's edge by the panel; out, the panel, the strip between it
        // and the edge and the icons magnified over it. (A drag takes the
        // pointer with it wherever it goes.)
        let target = layout::lay_out(&shape, self.pointer, if self.pointer.is_some() { self.mag.to } else { 0.0 }, self.slide_by(self.slide.to));
        let region = if self.slide.to <= 0.0 {
            let [x, _, w, _] = target.panel;
            [x, height - 1.0, w, 1.0]
        } else {
            target.reach(height)
        };
        let [x, y, w, h] = turn.rect(region);
        let region = vec![[x.floor() as i32, y.floor() as i32, w.ceil() as i32 + 1, h.ceil() as i32 + 1]];
        if self.region.as_ref() != Some(&region) {
            cx.set_input_region(Some(region.iter().map(|[x, y, w, h]| to_bounds([*x as f32, *y as f32, *w as f32, *h as f32])).collect()));
            self.region = Some(region);
        }
        // Its own menu, for agents and the command palette.
        menu::offer(self, cx, |v, _| vec![v.shelf_menu()]);
        let scene = Scene {
            tiles,
            slots,
            shape,
            turn,
            pointer: self.pointer.or_else(|| (self.mag.to > 0.0 || self.mag.moving(olo_kit::moment_now())).then_some(self.last_x)),
            mag: self.mag,
            slide: self.slide,
            // (As the hit testing has it: `slide_by`.)
            hide_distance: layout::hide_distance(self.file.size()),
            pressed: self.press.as_ref().map(|p| p.key.clone()),
            drag: self.drag.clone(),
            lit: self.dropping.as_ref().and_then(|d| d.lit()).map(str::to_owned),
            menu: self.menu.clone(),
        };
        let key = scene.key();
        div().relative().size_full().child(canvas(move |g, _| scene.paint(g)).paint_key(key).absolute().inset_0()).child(
            div()
                .id("shelf")
                .absolute()
                .inset_0()
                .on_mouse_move(cx.listener(|v: &mut ShelfView, e: &MouseMoveEvent, cx| v.moved(e.position, cx)))
                .on_hover(cx.listener(|v: &mut ShelfView, on: &bool, cx| {
                    if !*on {
                        v.left(cx)
                    }
                }))
                .on_mouse_down(MouseButton::Left, cx.listener(|v: &mut ShelfView, e: &MouseDownEvent, cx| v.pressed(e.position, cx)))
                .on_drag_move(cx.listener(|v: &mut ShelfView, e: &MouseMoveEvent, cx| v.dragged(e.position, cx)))
                .on_window_mouse_up(cx.listener(|v: &mut ShelfView, e: &MouseUpEvent, cx| {
                    if e.button == MouseButton::Left {
                        v.released(e.position, cx);
                    }
                }))
                .on_mouse_down(MouseButton::Right, cx.listener(|v: &mut ShelfView, e: &MouseDownEvent, cx| v.open_menu(e.position, cx)))
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(|v: &mut ShelfView, e: &MouseDownEvent, cx| {
                        let tiles = v.tiles();
                        let (x, _) = v.back(e.position);
                        if let Some((t, _)) = v.tile_at(&tiles, v.along(cx), x, false) {
                            v.new_window(&tiles[t], cx);
                        }
                    }),
                ),
        )
    }
}

/// The surface's options: a layer surface along `file`'s edge of
/// `output`.
pub fn window_options(file: &ShelfFile, output: Option<String>) -> olo_kit::WindowOptions {
    let depth = layout::surface_height(file.size(), file.magnified());
    let (w, h) = Turn { edge: file.edge, depth }.size(800.0);
    olo_kit::WindowOptions::new("Shelf", w, h).layer("shelf", LayerShellLayer::Top, file.edge.anchor()).no_panel().layer_options(move |l| {
        // (The Shelf keeps no room until it knows how big its icons are:
        // `ShelfView::body`.)
        l.exclusive_zone = 0;
        l.keyboard = olo_kit::LayerKeyboard::None;
        l.output = output;
    })
}

#[cfg(test)]
mod tests {
    use olo_kit::lint::Lint;

    use super::*;

    /// The Shelf as it draws itself, with nothing under the pointer.
    struct Shelf(Scene);

    impl View for Shelf {
        type Message = ();

        fn body(&mut self, _cx: &mut Cx<Self>) -> Element {
            let scene = self.0.clone();
            let key = scene.key();
            div().relative().size_full().child(canvas(move |g, _| scene.paint(g)).paint_key(key).absolute().inset_0())
        }
    }

    /// With magnification off, the panel's far side is the surface's own
    /// edge, 6 points from its icons. The layout review must measure the
    /// icons from the panel they are in: measured from the surface's
    /// edge, every icon was too near the window's edge at every scale and
    /// along every edge, as `tsession review --all` reported
    /// (2026-12-12). Magnified under the pointer, the icons rose to 8
    /// points from the surface's edge, too near the window's edge for the
    /// review.
    #[test]
    fn the_shelf_passes_the_layout_review_along_each_edge() {
        let mut lint = Lint::new();
        let app = |i: usize, key: &str, name: &str, icon: &str, windows: Vec<u64>| Tile { kept: Some(i), windows, ..Tile::place(key.to_owned(), Kind::App, name.to_owned(), icon) };
        let tiles = vec![
            app(0, "ours:olo-tracker", "Tracker", "tracker", vec![1]),
            app(1, "ours:olo-terminal", "Terminal", "terminal", vec![]),
            app(2, "ours:olo-mail", "Mail", "mail", vec![2]),
            Tile::place("trash".to_owned(), Kind::Trash, "Trash".to_owned(), "trash-empty"),
        ];
        let slots = vec![Slot::Tile(0), Slot::Tile(1), Slot::Tile(2), Slot::Separator, Slot::Tile(3)];
        let (along, size) = (640.0, 48.0);
        // At rest, and magnified with the pointer on Terminal.
        for (edge, magnified) in Edge::ALL.into_iter().flat_map(|e| [(e, None), (e, Some(80.0))]) {
            let depth = layout::surface_height(size, magnified);
            let turn = Turn { edge, depth };
            let scene = Scene {
                tiles: tiles.clone(),
                slots: slots.clone(),
                shape: Shape { cells: vec![Cell::Icon, Cell::Icon, Cell::Icon, Cell::Separator, Cell::Icon], size, magnified, width: along, height: depth },
                turn,
                pointer: magnified.map(|_| along / 2.0 - 30.0),
                mag: Ease::at(if magnified.is_some() { 1.0 } else { 0.0 }),
                slide: Ease::at(1.0),
                hide_distance: layout::hide_distance(size),
                pressed: None,
                drag: None,
                lit: None,
                menu: None,
            };
            let (w, h) = turn.size(along);
            let options = olo_kit::WindowOptions::new("Shelf", w, h).no_panel();
            // (Not "fit": the compositor sizes a layer surface, and the
            // panel floats a few points from its screen's edge.)
            let found: Vec<String> = lint.fractional().window(&options, move |_| Shelf(scene.clone())).into_iter().filter(|f| f.kind != "fit").map(|f| f.to_string()).collect();
            assert!(found.is_empty(), "{edge:?}, magnified {magnified:?}:\n{}", found.join("\n"));
        }
    }
}
