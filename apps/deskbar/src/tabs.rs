//! Tabs: the tabs of the application in front, listed under the
//! applications (Preferences ▸ Deskbar, `DeskbarSettings::tabs`). An app
//! whose tabs are down its side hands them over (`TabStrip::to_deskbar`;
//! Terminal, where Preferences ▸ Terminal lets it), and its windows give
//! up their column of them. Every window of the application in front
//! that handed its tabs over is listed: the one in front open, the
//! others folded to their heading, each opened by its arrow.
//!
//! A tab's row shows its title and a red dot while something in it is
//! unread; a group's chip heads its tabs. The tab each window shows sits
//! recessed, in bold, tinted with its group's colour where the window
//! tints it (`WindowTabs::tint`). A
//! click shows it and brings its window forward; the middle button or
//! its × closes it; the right button opens the app's own menu for it
//! (`olo_kit_base::commands::TabDo::Menu`), fetched off the UI thread.
//! What is done goes to the app on its commands socket, naming the list
//! it was done to (`WindowTabs::version`): a list changed since is
//! refused there.
//!
//! The list stops above the Trash at the foot of the column, and past
//! that scrolls under the wheel.

use super::*;
use olo_kit::commands::{self as kit_commands, TabAsk, TabDo, TabMenuItem};
use olo_kit::widgets::strip::{CHIP_HEIGHT, chip, chip_width};
use olo_protocol::WindowTabs;

/// Tracker's Trash sits in the screen's corner under a Deskbar column,
/// a desktop cell (`folder_view::items::ICON_CELL`, 100 points) from its
/// edge (`metrics::SPACING`): the tabs end above it, with a row's room.
const TRASH_ROOM: f32 = 100.0 + olo_kit::metrics::SPACING + ROW_H;
/// A tab's ×, and the + of a window's heading: square, at the row's end.
const MARK: f32 = 16.0;
/// How far the wheel moves the list a notch.
const WHEEL_ROW: f32 = ROW_H;

/// One window whose tabs are listed, and whether they show.
pub(super) struct Listed {
    window: WindowInfo,
    tabs: WindowTabs,
    open: bool,
}

/// What is asked of a tab, and of which window.
#[derive(Clone, Copy)]
struct Target {
    id: u64,
    pid: u32,
    surface: u32,
    version: u64,
}

impl Target {
    fn of(w: &WindowInfo, tabs: &WindowTabs) -> Option<Target> {
        Some(Target { id: w.id, pid: u32::try_from(w.pid?).ok()?, surface: w.surface?, version: tabs.version })
    }

    fn ask(self, index: usize, act: TabDo) -> TabAsk {
        TabAsk { surface: self.surface, version: self.version, index: index as u32, act, command: None }
    }

    /// Done off the UI thread: tab `index` shown or closed, or a new
    /// tab; shown, its window brought forward.
    fn act(self, index: usize, act: TabDo) {
        let ask = self.ask(index, act);
        std::thread::spawn(move || {
            let done = kit_commands::tab(self.pid, ask).is_some_and(|a| a.ok);
            if done && matches!(act, TabDo::Show | TabDo::New) {
                request(Request::Activate { id: self.id });
            }
        });
    }
}

/// `items` as a menu of Deskbar's own, chosen from by their commands.
pub(super) fn menu_of(title: &str, items: &[TabMenuItem]) -> Menu {
    let mut menu = Menu::new(title.to_owned());
    for item in items {
        menu = match item {
            TabMenuItem::Item { label, command, enabled, checked } => menu.item(label.clone(), command.clone()).enabled(*enabled).checked(*checked),
            TabMenuItem::Separator => menu.separator(),
            TabMenuItem::Submenu { title, items } => menu.submenu(menu_of(title, items)),
        };
    }
    menu
}

/// A command from a tab's menu, chosen in Deskbar: given to the tab's
/// window, as from its own menus (off the UI thread).
pub(super) fn choose(pid: u32, surface: u32, command: String) {
    std::thread::spawn(move || {
        // (By the app's own handler for the menu it gave.)
        let ask = TabAsk { surface, version: 0, index: 0, act: TabDo::Choose, command: Some(command.clone()) };
        if !kit_commands::tab(pid, ask).is_some_and(|a| a.ok) {
            tracing::info!(command, "a tab's menu command wasn't taken");
        }
    });
}

impl Deskbar {
    /// The windows whose tabs the Tabs section lists in the Deskbar of
    /// display `display`: those of the application in front (or last in
    /// front, while none is) that handed theirs over, the one in front
    /// first. Only on the display the one in front is on: with several,
    /// one list, beside the window.
    pub(super) fn tab_windows(&self, display: Option<&str>) -> Vec<Listed> {
        let Some(front) = self.last_focused.and_then(|id| self.windows.iter().find(|w| w.id == id)) else { return Vec::new() };
        if front.output.is_some() && front.output.as_deref() != display {
            return Vec::new();
        }
        let key = team_key(front);
        let mut listed: Vec<Listed> = self
            .windows
            .iter()
            .filter(|w| team_key(w) == key)
            .filter_map(|w| {
                let tabs = w.tabs.clone().filter(|t| !t.tabs.is_empty())?;
                let open = self.tab_folds.get(&w.id).copied().unwrap_or(w.id == front.id);
                Some(Listed { window: w.clone(), tabs, open })
            })
            .collect();
        listed.sort_by_key(|l| (l.window.id != front.id, l.window.id));
        listed
    }

    /// The height of display `output`, in points.
    fn display_height(&self, output: Option<&str>) -> Option<f32> {
        let o = self.outputs.iter().find(|o| Some(o.name.as_str()) == output)?;
        let mode = o.current_mode.as_ref()?;
        let tall = if o.rotation % 180 == 90 { mode.width } else { mode.height };
        Some(tall as f32 / o.scale.max(0.5) as f32)
    }

    /// The Tabs section from `y` down in a column: its rows, tips and
    /// clicks. Where the next thing starts (`y` when nothing is listed).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tab_section(&self, d: &mut Drawing, output: Option<&str>, y: f32, bottom: bool, pointer: &Pointer, view: &ViewRef<BarView>, model: &Model) -> f32 {
        let listed = self.tab_windows(output);
        if listed.is_empty() {
            return y;
        }
        let several = listed.len() > 1;
        // What it would take whole: a heading a window, its tabs when
        // open, a group's chip before its first tab.
        let rows = |l: &Listed| -> f32 {
            if !l.open {
                return 0.0;
            }
            let chips = l.tabs.tabs.iter().enumerate().filter(|(i, t)| t.group.is_some() && (*i == 0 || l.tabs.tabs[i - 1].group != t.group)).count();
            chips as f32 * HEADING_H + l.tabs.tabs.len() as f32 * ROW_H
        };
        let whole: f32 = listed.iter().map(|l| HEADING_H + rows(l)).sum();
        // As tall as it can be: above the Trash under a column at the
        // top; at the bottom, half the screen (the tray and the tile are
        // under it there).
        let screen = self.display_height(output).unwrap_or(800.0);
        let room = (if bottom { screen / 2.0 } else { screen - TRASH_ROOM - y }).max(HEADING_H + 3.0 * ROW_H);
        let shown = whole.min(room).floor();
        let scroll = self.tabs_scroll.clamp(0.0, (whole - shown).max(0.0));
        let area = rect(0.0, y, WIDTH, shown);
        d.paint(move |g| {
            let p = theme::palette();
            style::fill_rect(g, area, c(p.panel_background));
        });
        // The wheel, anywhere over it, while it's cut short.
        let wheel = {
            let m = model.clone();
            let most = (whole - shown).max(0.0);
            move |e: &ScrollWheelEvent, _: &mut WindowCx| {
                let dy = f32::from(e.delta.pixel_delta(px(WHEEL_ROW)).y);
                if most > 0.0 && dy.abs() >= 1.0 {
                    m.update(|d| d.tabs_scroll = (scroll - dy).clamp(0.0, most).round());
                }
            }
        };
        let clip = olo_kit::ContentMask { bounds: area };
        let mut at = y - scroll;
        let mut place = |h: f32| {
            let r = rect(0.0, at, WIDTH, h);
            at += h;
            r
        };
        for l in &listed {
            let head = place(HEADING_H);
            self.tab_heading(d, l, head, area, several, clip.clone(), pointer, view, model, wheel.clone());
            if !l.open {
                continue;
            }
            let Some(target) = Target::of(&l.window, &l.tabs) else { continue };
            for (i, tab) in l.tabs.tabs.iter().enumerate() {
                let group = tab.group.and_then(|g| l.tabs.groups.get(g as usize).map(|grp| (g, grp.clone())));
                if let Some((g, grp)) = &group
                    && (i == 0 || l.tabs.tabs[i - 1].group != Some(*g))
                {
                    let r = place(HEADING_H);
                    let (name, color): (SharedString, olo_kit::Hsla) = (fitted(&grp.name, WIDTH - 2.0 * ICON_INSET), olo_kit::rgb(grp.color).into());
                    let clip = clip.clone();
                    d.paint(move |g| {
                        g.with_content_mask(Some(clip.clone()), |g| {
                            let w = chip_width(&name);
                            let top = ((f32::from(r.center().y) - CHIP_HEIGHT / 2.0) * g.scale_factor()).round() / g.scale_factor();
                            chip(g, rect(ICON_INSET, top, w, CHIP_HEIGHT), &name, color, true, false);
                            agent::record(g, agent::Node { role: "Label", name: Some(name.clone()), bounds: r, enabled: true, ..Default::default() });
                        })
                    });
                }
                let r = place(ROW_H);
                self.tab_row(d, l, target, i, group.map(|(_, grp)| olo_kit::rgb(grp.color).into()), r, area, clip.clone(), pointer, view, wheel.clone());
            }
        }
        // Its edge, where the list stops short of the whole: a line in
        // the rows' own shade.
        if whole > shown {
            d.paint(move |g| {
                let p = theme::palette();
                style::hline_above(g, area.left(), area.right(), area.bottom(), shade(&p, p.panel_background, 1.4));
            });
        }
        y + shown
    }

    /// A window's heading in the Tabs section: "Tabs", or with several
    /// windows each one's title, its arrow and, folded, how many tabs;
    /// at its right end the + for a new tab.
    #[allow(clippy::too_many_arguments)]
    fn tab_heading(
        &self,
        d: &mut Drawing,
        l: &Listed,
        r: Bounds<Pixels>,
        area: Bounds<Pixels>,
        several: bool,
        clip: olo_kit::ContentMask<Pixels>,
        pointer: &Pointer,
        view: &ViewRef<BarView>,
        model: &Model,
        wheel: impl Fn(&ScrollWheelEvent, &mut WindowCx) + Clone + 'static,
    ) {
        let id = l.window.id;
        let key = format!("tabs-window:{id}");
        let new_key = format!("tabs-new:{id}");
        let (hovered, new_hovered) = (several && pointer.hot(&key), pointer.hot(&new_key));
        let name: SharedString = if several { l.window.title.clone().into() } else { olo_kit::words::tr("Tabs").into() };
        let open = l.open;
        let count = (!open).then(|| l.tabs.tabs.len().to_string());
        let new_r = l.tabs.new_tab.then(|| rect(f32::from(r.right()) - ICON_INSET - MARK, f32::from(r.center().y) - MARK / 2.0, MARK, MARK));
        let latch_r = several.then(|| {
            let right = new_r.map_or(f32::from(r.right()) - ICON_INSET, |n| f32::from(n.left()) - FOLD_GAP);
            rect(right - ICON, f32::from(r.center().y) - ICON / 2.0, ICON, ICON)
        });
        let said = match (several, open) {
            (false, _) => name.to_string(),
            (true, true) => olo_kit::tr!("{}. Click to put its tabs away.", name),
            (true, false) if l.tabs.tabs.len() == 1 => olo_kit::tr!("{}: 1 tab. Click to show it.", name),
            (true, false) => olo_kit::tr!("{}: {} tabs. Click to show them.", name, l.tabs.tabs.len()),
        };
        {
            let (name, said) = (name.clone(), said.clone());
            d.paint(move |g| {
                g.with_content_mask(Some(clip.clone()), |g| {
                    let p = theme::palette();
                    let ground = p.panel_background;
                    if hovered {
                        style::fill_rect(g, r, style::tint(ground, 0.8));
                    }
                    // (A rule over it: where the applications end, or the
                    // window before's tabs.)
                    style::hline(g, r.left(), r.right(), r.top(), shade(&p, ground, 1.14));
                    let ink = if hovered { c(p.panel_text) } else { c(olo_kit::palette::mix(p.panel_text, p.panel_background, 0.45)) };
                    let mut room = f32::from(r.right()) - ICON_INSET - ICON_INSET;
                    if let Some(n) = new_r {
                        if new_hovered {
                            g.paint_quad(olo_kit::quad(style::snap(g, expand(n, 1.0)), px(2.0), style::tint(ground, 0.7), px(0.0), olo_kit::transparent_black(), olo_kit::BorderStyle::Solid));
                        }
                        style::plus_mark(g, n.center(), 9.0, 1.5, if new_hovered { c(p.panel_text) } else { ink });
                        agent::record(g, agent::Node { role: "Button", name: Some(olo_kit::words::tr("New Tab").into()), bounds: n, enabled: true, clickable: true, ..Default::default() });
                        room = f32::from(n.left()) - 4.0 - ICON_INSET;
                    }
                    if let Some(latch) = latch_r {
                        style::latch(g, latch, open, ink);
                        room = f32::from(latch.left()) - 4.0 - ICON_INSET;
                        if let Some(count) = &count {
                            let drawn = style::label(g, latch.left() - px(4.0), r.center().y, Align::Right, count.clone(), style::SMALL_SIZE, style::ui_font(FontWeight::NORMAL), ink);
                            room -= f32::from(drawn.size.width) + 6.0;
                        }
                    }
                    style::label_fit(g, px(ICON_INSET), r.center().y, Align::Left, name.clone(), style::SMALL_SIZE, style::ui_font(FontWeight::BOLD), ink, px(room));
                    agent::record(
                        g,
                        agent::Node {
                            role: if several { "Button" } else { "Label" },
                            name: Some(said.clone().into()),
                            value: several.then(|| if open { "expanded" } else { "collapsed" }.into()),
                            bounds: r,
                            enabled: true,
                            clickable: several,
                            ..Default::default()
                        },
                    );
                })
            });
        }
        let Some(shown) = intersect(r, area) else { return };
        let (m, w2) = (model.clone(), wheel.clone());
        d.hits.push(
            hit(view, &key, shown, several.then_some(said))
                .on_any_button(move |e, _| {
                    if several && button(e) == MouseButton::Left {
                        m.update(|d| {
                            d.tab_folds.insert(id, !open);
                        });
                    }
                })
                .on_scroll_wheel(w2),
        );
        if let (Some(n), Some(target)) = (new_r.and_then(|n| intersect(expand(n, 2.0), area)), Target::of(&l.window, &l.tabs)) {
            d.hits.push(
                hit(view, &new_key, n, Some(olo_kit::words::tr("New Tab").into()))
                    .on_any_button(move |e, cx| {
                        if button(e) == MouseButton::Left {
                            target.act(0, TabDo::New);
                            cx.stop_propagation();
                        }
                    })
                    .on_scroll_wheel(wheel),
            );
        }
    }

    /// Tab `i` of window `l` at `r`.
    #[allow(clippy::too_many_arguments)]
    fn tab_row(
        &self,
        d: &mut Drawing,
        l: &Listed,
        target: Target,
        i: usize,
        group: Option<olo_kit::Hsla>,
        r: Bounds<Pixels>,
        area: Bounds<Pixels>,
        clip: olo_kit::ContentMask<Pixels>,
        pointer: &Pointer,
        view: &ViewRef<BarView>,
        wheel: impl Fn(&ScrollWheelEvent, &mut WindowCx) + Clone + 'static,
    ) {
        let tab = &l.tabs.tabs[i];
        let key = format!("tab:{}:{i}", l.window.id);
        let close_key = format!("tab-close:{}:{i}", l.window.id);
        let (open, close_hot) = (pointer.open(&key), pointer.hot(&close_key));
        let hovered = pointer.hot(&key) || close_hot;
        let active = l.tabs.active as usize == i;
        // (Tinted with its group's colour where its window tints it.)
        let tint = group.filter(|_| active && l.tabs.tint);
        let close_r = rect(f32::from(r.right()) - ICON_INSET - MARK + 4.0, f32::from(r.center().y) - MARK / 2.0, MARK, MARK);
        let (title, unread, faded) = (SharedString::from(tab.title.clone()), tab.unread, tab.faded.is_some());
        let said: Vec<String> = [tab.status.clone(), tab.faded.clone(), unread.then(|| olo_kit::words::tr("unread").to_owned())].into_iter().flatten().collect();
        let tip_text = if said.is_empty() { tab.title.clone() } else { format!("{}: {}", tab.title, said.join(", ")) };
        {
            let said = said.join(", ");
            d.paint(move |g| {
                g.with_content_mask(Some(clip.clone()), |g| {
                    let p = theme::palette();
                    let ground = p.panel_background;
                    let tinted = tint.map(|color| olo_kit::widgets::strip::tinted(shade(&p, ground, 1.1), c(p.panel_text), color));
                    if open {
                        style::fill_rect(g, r, c(p.menu_selected_background));
                    } else if active {
                        // The tab its window shows sits recessed, as the
                        // application in front does.
                        style::fill_rect(g, r, tinted.map_or_else(|| shade(&p, ground, 1.1), |(fill, _)| fill));
                        style::hline(g, r.left(), r.right(), r.top(), shade(&p, ground, 1.25));
                    } else if hovered {
                        style::fill_rect(g, r, style::tint(ground, 0.8));
                    }
                    style::hline_above(g, r.left(), r.right(), r.bottom(), shade(&p, ground, 1.14));
                    // (A group shows in its chip over its tabs and, on the
                    // tab chosen, its tint: no bar of its colour by each.)
                    let text_x = ICON_INSET;
                    let ink = if open {
                        c(p.menu_selected_item_text)
                    } else if faded {
                        style::disabled_text(&p)
                    } else if let Some((_, ink)) = tinted {
                        ink
                    } else {
                        c(p.panel_text)
                    };
                    // At its right end: its × under the pointer, its red
                    // dot while something in it is unread (left of the ×
                    // when both).
                    let mut right = f32::from(r.right()) - NOTE_DOT_INSET;
                    if hovered {
                        if close_hot {
                            g.paint_quad(olo_kit::quad(style::snap(g, close_r), px(2.0), style::tint(ground, 0.65), px(0.0), olo_kit::transparent_black(), olo_kit::BorderStyle::Solid));
                        }
                        style::close_mark(g, close_r.center(), 7.0, ink);
                        agent::record(g, agent::Node { role: "Button", name: Some(olo_kit::words::tr("Close Tab").into()), bounds: close_r, enabled: true, clickable: true, ..Default::default() });
                        right = f32::from(close_r.left()) - 2.0;
                    }
                    if unread {
                        let at = style::snap_centred(g, point(px(right - NOTE_DOT / 2.0), r.center().y), NOTE_DOT, NOTE_DOT);
                        let radius = f32::from(at.size.width) / 2.0;
                        if open {
                            g.paint_sector(at.center(), px(0.0), px(radius + 1.0), 0.0, std::f32::consts::TAU, ink);
                        }
                        g.paint_sector(at.center(), px(0.0), px(radius), 0.0, std::f32::consts::TAU, c(p.unread));
                        right -= NOTE_DOT + NOTE_DOT_GAP;
                    }
                    let font = style::ui_font(if active { FontWeight::BOLD } else { FontWeight::NORMAL });
                    style::label_fit(g, px(text_x), r.center().y, Align::Left, title.clone(), style::PLAIN_SIZE, font, ink, px((right - text_x - 2.0).max(0.0)));
                    agent::record(
                        g,
                        agent::Node {
                            role: "Tab",
                            name: Some(title.clone()),
                            value: (!said.is_empty()).then(|| said.clone().into()),
                            bounds: r,
                            enabled: true,
                            clickable: true,
                            selected: Some(active),
                            ..Default::default()
                        },
                    );
                })
            });
        }
        let Some(shown) = intersect(r, area) else { return };
        let (v, k) = (*view, key.clone());
        let at = shown;
        d.hits.push(
            hit(view, &key, shown, Some(tip_text))
                .on_any_button(move |e, cx| match button(e) {
                    MouseButton::Left => target.act(i, TabDo::Show),
                    MouseButton::Middle => target.act(i, TabDo::Close),
                    // Its menu, the app's own: asked for off the UI thread,
                    // opened when it comes.
                    MouseButton::Right => {
                        let ask = target.ask(i, TabDo::Menu);
                        let k = k.clone();
                        v.update(cx, move |_, cx| {
                            cx.work(
                                move || kit_commands::tab(target.pid, ask).map(|a| a.menu).unwrap_or_default(),
                                move |items| BarMsg::TabMenu { key: k, at, pid: target.pid, surface: target.surface, items },
                            )
                        });
                    }
                    _ => {}
                })
                .on_scroll_wheel(wheel.clone()),
        );
        if hovered && let Some(x) = intersect(close_r, area) {
            d.hits.push(
                hit(view, &close_key, x, Some(olo_kit::words::tr("Close Tab").into()))
                    .on_any_button(move |e, cx| {
                        if matches!(button(e), MouseButton::Left | MouseButton::Middle) {
                            target.act(i, TabDo::Close);
                            cx.stop_propagation();
                        }
                    })
                    .on_scroll_wheel(wheel),
            );
        }
    }
}

/// A group's name as its chip fits in `room`: cut short with an
/// ellipsis where whole it wouldn't (a Rex host's long name ran past
/// Deskbar's edge).
fn fitted(name: &str, room: f32) -> SharedString {
    if chip_width(&name.to_owned().into()) <= room {
        return name.to_owned().into();
    }
    let mut kept: Vec<char> = name.chars().collect();
    while kept.pop().is_some() {
        let short: SharedString = format!("{}\u{2026}", kept.iter().collect::<String>().trim_end()).into();
        if chip_width(&short) <= room {
            return short;
        }
    }
    "\u{2026}".into()
}

/// What of `r` shows in `area`, if any.
fn intersect(r: Bounds<Pixels>, area: Bounds<Pixels>) -> Option<Bounds<Pixels>> {
    let top = r.top().max(area.top());
    let bottom = r.bottom().min(area.bottom());
    (bottom > top).then(|| Bounds::from_corners(point(r.left(), top), point(r.right(), bottom)))
}
