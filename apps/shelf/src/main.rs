//! The Shelf: the applications and folders the person keeps, the
//! applications running and the Trash, along an edge of a display, for
//! starting apps and going to them (docs/SHELF.md). Off until it is
//! turned on in Preferences ▸ Shelf. Deskbar keeps its menu, tray and
//! clock, and can leave its list of applications to the Shelf
//! (`DeskbarSettings::list_apps`).
//!
//! On olo-kit: the app's looper (`Hub`) keeps the connection to
//! app_server and opens the Shelf on the main display, and on each other
//! display a strip a point deep along the same edge (`catch::Catcher`):
//! the pointer pushed against it a moment moves the Shelf there. The
//! Shelf's window (`view::ShelfView`, on a looper of its own) is told every
//! change of the windows and the workspaces as an event says it, and
//! draws only then and while something moves under the pointer. At rest
//! nothing runs.

mod apps;
mod catch;
mod file;
mod layout;
#[cfg(test)]
#[path = "../../../tools/dev/test_dir.rs"]
mod test_dir;
mod view;

use std::time::Duration;

use olo_kit::WindowHandle;
use olo_protocol::{Client, DisplayWorkspace, Event, OutputInfo, Reply, Request, WindowInfo};

use crate::{
    catch::Catcher,
    file::{Edge, ShelfFile},
    view::ShelfView,
};

const APP_ID: &str = "olo.shelf";

/// What the app's looper is told.
pub enum AppMsg {
    Outputs(Vec<OutputInfo>),
    Windows(Vec<WindowInfo>),
    Workspaces(Vec<DisplayWorkspace>),
    /// The Shelf's window closed under it (its display went).
    Closed(olo_kit::WindowId),
    /// The Shelf's file as the Shelf has it now (changed by its menu, by
    /// Preferences or by hand): along another edge, it opens again.
    File(Box<ShelfFile>),
    /// The pointer pushed against this display's edge: the Shelf goes
    /// there.
    Catch(String),
}

/// The app's looper: what app_server says, kept to hand the Shelf's
/// window when it opens later, that window, and the strips that bring it
/// to the other displays.
struct Hub {
    file: ShelfFile,
    shelf: Option<(String, WindowHandle<ShelfView>)>,
    catchers: Vec<(String, WindowHandle<Catcher>)>,
    /// The display the pointer last took the Shelf to, while it is there.
    chosen: Option<String>,
    outputs: Vec<OutputInfo>,
    /// The windows, once app_server has listed them: a Shelf window
    /// opened before then is told when it has (it keeps no room from windows
    /// until it knows which of its apps run).
    windows: Option<Vec<WindowInfo>>,
    showing: Vec<DisplayWorkspace>,
}

impl Hub {
    fn message(&mut self, msg: AppMsg) {
        match msg {
            AppMsg::Outputs(o) => {
                self.outputs = o;
                self.place();
            }
            AppMsg::Windows(w) => {
                self.windows = Some(w.clone());
                self.tell(view::Msg::Windows(w));
            }
            AppMsg::Workspaces(s) => {
                self.showing.clone_from(&s);
                self.tell(view::Msg::Workspaces(s));
            }
            // (Not one closed here to move it to another display.)
            AppMsg::Closed(id) => {
                if self.shelf.as_ref().is_some_and(|(_, d)| d.id() == id) {
                    self.shelf = None;
                    self.place();
                }
            }
            AppMsg::File(f) => {
                // (Turned off in Preferences: the Shelf goes.)
                if !f.shown {
                    olo_kit::quit();
                    return;
                }
                let moved = f.edge != self.file.edge;
                self.file = *f;
                if moved {
                    self.close_all();
                    self.place();
                }
            }
            AppMsg::Catch(output) => {
                self.chosen = Some(output);
                self.place();
            }
        }
    }

    fn tell(&self, msg: view::Msg) {
        if let Some((_, shelf)) = &self.shelf {
            shelf.messenger().send(msg);
        }
    }

    fn close_all(&mut self) {
        if let Some((_, old)) = self.shelf.take() {
            old.close();
        }
        for (_, c) in self.catchers.drain(..) {
            c.close();
        }
    }

    /// The Shelf on the display the pointer took it to, else on the main
    /// one: opened there, or moved there; and a strip along the same edge
    /// of every other display whose edge is open (`displays`).
    fn place(&mut self) {
        let Some((on, others)) = displays(&self.outputs, self.file.edge, self.chosen.as_deref()) else { return };
        if self.chosen.as_ref().is_some_and(|c| *c != on) {
            self.chosen = None;
        }
        if self.shelf.as_ref().is_none_or(|(at, _)| *at != on) {
            if let Some((_, old)) = self.shelf.take() {
                old.close();
            }
            // (The Shelf reads its file again as it opens: it may have
            // changed since this one started.)
            let file = self.file.clone();
            let shelf = olo_kit::open_window(view::window_options(&file, Some(on.clone())), move |cx| ShelfView::new(file, cx));
            if let Some(w) = &self.windows {
                shelf.messenger().send(view::Msg::Windows(w.clone()));
            }
            shelf.messenger().send(view::Msg::Workspaces(self.showing.clone()));
            self.shelf = Some((on.clone(), shelf));
        }
        self.catchers.retain(|(at, c)| {
            let keep = others.contains(at);
            if !keep {
                c.close();
            }
            keep
        });
        for o in others {
            if !self.catchers.iter().any(|(at, _)| *at == o) {
                let c = catch::open(self.file.edge, o.clone());
                self.catchers.push((o, c));
            }
        }
    }
}

/// Which display the Shelf goes on, and which other displays get a strip
/// along the same edge. Only displays whose edge is open in the middle,
/// where the Shelf sits, take part (`outer`): the pointer passes through
/// an edge two displays share, so it can't be pushed against it there,
/// and the Shelf there would sit between them (macOS also keeps a side Dock
/// on the outermost display). The Shelf goes
/// on `chosen`, the display the pointer last took it to, if that display
/// takes part; otherwise on the main display, or the first. If every
/// display shares the edge, all of them take part.
fn displays(outputs: &[OutputInfo], edge: Edge, chosen: Option<&str>) -> Option<(String, Vec<String>)> {
    let shown: Vec<&OutputInfo> = outputs.iter().filter(|o| o.mirror_of.is_none()).collect();
    let open: Vec<&OutputInfo> = shown.iter().copied().filter(|o| outer(o, edge, &shown)).collect();
    let open = if open.is_empty() { shown } else { open };
    let on = open.iter().find(|o| Some(o.name.as_str()) == chosen).or_else(|| open.iter().find(|o| o.main)).or(open.first())?.name.clone();
    let others = open.iter().map(|o| o.name.clone()).filter(|n| *n != on).collect();
    Some((on, others))
}

/// A display's place on the desktop, in points: x, y, width, height.
fn rect(o: &OutputInfo) -> Option<[i32; 4]> {
    let m = o.current_mode.as_ref()?;
    let (w, h) = if o.rotation % 180 == 90 { (m.height, m.width) } else { (m.width, m.height) };
    let scale = if o.scale > 0.0 { o.scale } else { 1.0 };
    Some([o.position.0, o.position.1, (f64::from(w) / scale).round() as i32, (f64::from(h) / scale).round() as i32])
}

/// Whether the middle of `o`'s `edge`, where the Shelf sits, is open: no
/// other display of `all` meets it there. A display that meets only part
/// of the edge leaves the rest open (a built-in screen below one end of
/// an external one doesn't take the external one's Shelf). (Within a
/// point: at a fractional scale a display's size in points is rounded.)
fn outer(o: &OutputInfo, edge: Edge, all: &[&OutputInfo]) -> bool {
    let Some([x, y, w, h]) = rect(o) else { return true };
    let meets = |a: i32, b: i32| (a - b).abs() <= 1;
    let (mid_x, mid_y) = (x + w / 2, y + h / 2);
    !all.iter().filter(|p| p.name != o.name).filter_map(|p| rect(p)).any(|[px, py, pw, ph]| match edge {
        Edge::Bottom => meets(py, y + h) && (px..px + pw).contains(&mid_x),
        Edge::Left => meets(px + pw, x) && (py..py + ph).contains(&mid_y),
        Edge::Right => meets(px, x + w) && (py..py + ph).contains(&mid_y),
    })
}

/// Follows app_server: the displays, the windows and the workspaces,
/// listed once and then as events say they changed; connected again if
/// app_server restarts.
fn watch_server(proxy: olo_kit::Proxy) {
    std::thread::Builder::new()
        .name("shelf-events".into())
        .spawn(move || {
            loop {
                if let Ok(mut c) = Client::connect() {
                    if let Ok(Reply::Outputs { outputs }) = c.request(&Request::Outputs) {
                        proxy.send(AppMsg::Outputs(outputs));
                    }
                    if let Ok(Reply::Windows { windows }) = c.request(&Request::ListWindows) {
                        proxy.send(AppMsg::Windows(windows));
                    }
                    if let Ok(Reply::Workspaces { displays, .. }) = c.request(&Request::Workspaces) {
                        proxy.send(AppMsg::Workspaces(displays));
                    }
                    use olo_protocol::EventKind as K;
                    if let Ok(events) = c.into_events_of(&[K::Windows, K::Workspace, K::Outputs]) {
                        for e in events.flatten() {
                            match e {
                                Event::WindowsChanged { windows } => proxy.send(AppMsg::Windows(windows)),
                                Event::WorkspaceChanged { displays, .. } => proxy.send(AppMsg::Workspaces(displays)),
                                Event::OutputsChanged { outputs } => proxy.send(AppMsg::Outputs(outputs)),
                                _ => {}
                            }
                        }
                    }
                }
                // (app_server gone: tried again in a second.)
                std::thread::sleep(Duration::from_secs(1));
            }
        })
        .expect("thread");
}

fn main() {
    olo_crash::install();
    let args: Vec<String> = std::env::args().skip(1).collect();
    // One Shelf: started again, the running one is told and nothing more.
    if olo_kit::instance::forward(APP_ID, &args) {
        return;
    }
    // Its file read before the window opens (its edge, and its depth
    // from the icons' size): the first start keeps the starter apps.
    let file = match file::load() {
        Some(f) => f,
        None => {
            // (Started with no file of its own, from Preferences ▸ Shelf
            // or by hand: the person asked for it.)
            let f = ShelfFile { shown: true, kept: apps::starters(), ..ShelfFile::default() };
            if let Err(e) = file::save(&f) {
                tracing::warn!("couldn't write {}: {e}", file::path().display());
            }
            f
        }
    };
    // Shown, the Shelf starts at login; turned off in Preferences ▸ Shelf,
    // it doesn't (and one started at login ends here). Its login item
    // follows the file, mended here if it was lost or left behind.
    if file::starts_at_login() != file.shown
        && let Err(e) = file::set_login(file.shown)
    {
        tracing::warn!("couldn't change the Shelf's login item: {e}");
    }
    if !file.shown {
        return;
    }
    olo_kit::run(APP_ID, move |app| {
        let proxy = olo_kit::proxy();
        olo_kit::instance::listen(APP_ID, proxy.clone());
        watch_server(proxy);
        let mut hub = Hub { file, shelf: None, catchers: Vec::new(), chosen: None, outputs: Vec::new(), windows: None, showing: Vec::new() };
        olo_kit::message_handler(app, move |message, _| {
            if let Ok(m) = message.downcast::<AppMsg>() {
                hub.message(*m);
            }
        });
        // The Shelf stays with no window open (between a display going and
        // another coming).
        olo_kit::stay_resident();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A display as app_server lists it: `w` × `h` pixels at `scale`.
    fn display(name: &str, at: (i32, i32), (w, h): (i32, i32), scale: f64, main: bool) -> OutputInfo {
        let mode = serde_json::json!({ "width": w, "height": h, "refresh": 60000 });
        serde_json::from_value(serde_json::json!({
            "name": name, "make": "", "model": "", "physical_size_mm": [0, 0], "modes": [mode],
            "current_mode": mode, "scale": scale, "position": [at.0, at.1], "main": main,
        }))
        .unwrap()
    }

    #[test]
    fn a_side_shelf_stays_off_an_edge_two_displays_share() {
        // The main display on the left, another (2×, so as big in points)
        // right of it.
        let two = [display("DP-1", (0, 0), (1920, 1080), 1.0, true), display("DP-2", (1920, 0), (3840, 2160), 2.0, false)];
        let at = |edge, chosen| displays(&two, edge, chosen).unwrap();
        // Along the right, the main display's edge is shared: the Shelf goes
        // to the other one's, and no strip waits where the pointer can't
        // be pushed.
        assert_eq!(at(Edge::Right, None), ("DP-2".into(), vec![]));
        assert_eq!(at(Edge::Right, Some("DP-1")), ("DP-2".into(), vec![]));
        assert_eq!(at(Edge::Left, None), ("DP-1".into(), vec![]));
        // Along the bottom, both edges are outer: the main one's, and a
        // strip on the other's, which brings the Shelf there.
        assert_eq!(at(Edge::Bottom, None), ("DP-1".into(), vec!["DP-2".into()]));
        assert_eq!(at(Edge::Bottom, Some("DP-2")), ("DP-2".into(), vec!["DP-1".into()]));
        // Stacked, the top display's bottom edge is the other's top.
        let stacked = [display("DP-1", (0, 0), (1920, 1080), 1.0, true), display("DP-2", (0, 1080), (1920, 1080), 1.0, false)];
        assert_eq!(displays(&stacked, Edge::Bottom, None).unwrap(), ("DP-2".into(), vec![]));
        // A built-in screen below the right end of an external one: the
        // external one's bottom edge is open in the
        // middle, so the Shelf stays on it, the main display.
        let under_one_end = [display("HDMI-A-1", (0, 0), (3840, 2160), 1.5, true), display("eDP-1", (2082, 1440), (3024, 1890), 1.75, false)];
        assert_eq!(displays(&under_one_end, Edge::Bottom, None).unwrap(), ("HDMI-A-1".into(), vec!["eDP-1".into()]));
        // Turned a quarter, a display is as wide as it was tall.
        let mut turned = [display("DP-1", (0, 0), (1920, 1080), 1.0, true), display("DP-2", (1080, 0), (1920, 1080), 1.0, false)];
        turned[0].rotation = 90;
        assert_eq!(displays(&turned, Edge::Right, None).unwrap(), ("DP-2".into(), vec![]));
    }
}
