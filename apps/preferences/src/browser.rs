//! Browser reads its memory limits at startup. Other choices apply to
//! open windows. A block here also ends an existing grant.

use crate::{PanelMsg, PanelView, form::Ui, panel, prefs};
use olo_kit::{
    Cx, FontWeight, InteractiveElement as _, LocalWindow, ParentElement as _, Styled as _, div, metrics as m, px,
    settings::light_sites,
    style,
    widgets::{Alert, Button, Column, ColumnListView, ListModel, open_alert},
    words::tr,
};
use olo_protocol::Settings;
use olo_protocol::browser::{BrowserSettings, MemoryLimits, Provider, SearchEngine, Sleep};
use olo_system::session_groups;
use std::{
    fs::{File, TryLockError},
    os::unix::fs::{FileExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU32, Ordering},
    },
};

struct Memory {
    ceiling: u64,
    running: AtomicU32,
    _watch: Option<olo_kit::watch::Watch>,
}

pub struct State {
    memory: Arc<OnceLock<Memory>>,
    sites: Option<Arc<light_sites::List>>,
    rows: Arc<Vec<String>>,
    list: ListModel,
    /// The alert for a site that could not be removed, while it is open.
    site_alert: Option<LocalWindow<Alert>>,
    engines: ListModel,
    /// The id of the search engine whose fields are shown.
    engine: Option<String>,
    /// Its name takes the keyboard, as it was just added.
    name_engine: bool,
}

/// The row stays in the list, so the panel's window says why.
pub fn site_unsaved(v: &mut PanelView, why: light_sites::Unsaved, cx: &mut Cx<PanelView>) {
    let title = v.panel.window_title();
    let panel::State::Browser(state) = &mut v.state else { return };
    if state.site_alert.as_ref().is_some_and(|alert| alert.is_open(cx)) {
        return;
    }
    let reason = match why {
        light_sites::Unsaved::Busy => tr("Browser is still changing the site list. The site stays in the list. Try again in a moment."),
        light_sites::Unsaved::Failed => tr("The site list couldn’t be written to disk. The site stays in the list."),
    };
    let text = format!("{}\n\n{reason}", tr("Preferences couldn’t remove this site."));
    state.site_alert = open_alert(cx, &title, "warning", &text, &["OK"], |_, _| {});
}

fn new_id() -> String {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).expect("random search engine id");
    format!("{:032x}", u128::from_be_bytes(bytes))
}

fn set_engine(b: &mut BrowserSettings, id: &str, set: impl FnOnce(&mut SearchEngine)) {
    if let Some(engine) = b.search_engines.iter_mut().flatten().find(|e| e.id == id) {
        set(engine);
    }
}

/// Remove the selected engine and select its neighbour. If Search used
/// it, Search goes back to the last provider that came with Browser.
fn remove_engine(v: &mut PanelView, cx: &mut Cx<PanelView>) {
    let panel::State::Browser(st) = &mut v.state else { return };
    let Some(id) = st.engine.take() else { return };
    prefs().edit_as("", tr("Remove Search Engine"), |s| {
        let b = &mut s.browser;
        let engines = b.search_engines.get_or_insert_default();
        let Some(at) = engines.iter().position(|e| e.id == id) else { return };
        engines.remove(at);
        st.engine = engines.get(at).or(engines.last()).map(|e| e.id.clone());
        if b.search_engine.as_ref() == Some(&id) {
            b.search_engine = Some(String::new());
        }
    });
    cx.notify();
}

fn running_limit(path: &Path) -> Option<u32> {
    let file = File::options().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY).open(path).ok()?;
    if !file.metadata().ok()?.is_file() || !matches!(file.try_lock_shared(), Err(TryLockError::WouldBlock)) {
        return None;
    }
    let mut reading = [0; 4];
    file.read_exact_at(&mut reading, 0).ok()?;
    Some(u32::from_le_bytes(reading))
}

impl State {
    pub fn new() -> Self {
        let memory = Arc::new(OnceLock::<Memory>::new());
        if cfg!(test) {
            // Let the panel checks include the restart notice.
            let _ = memory.set(Memory { ceiling: 48 << 30, running: AtomicU32::new(512), _watch: None });
        } else {
            let proxy = olo_kit::proxy();
            let reader = memory.clone();
            std::thread::Builder::new()
                .name("Browser memory".into())
                .spawn(move || {
                    let ceiling = session_groups::memory_ceiling(session_groups::own_directory().as_deref());
                    let path = MemoryLimits::path();
                    let weak = Arc::downgrade(&reader);
                    let follow = path.clone();
                    let update = move |_: &[PathBuf]| {
                        if let Some(memory) = weak.upgrade()
                            && let Some(state) = memory.get()
                        {
                            state.running.store(running_limit(&path).unwrap_or_default(), Ordering::Relaxed);
                            proxy.send(crate::Msg::Redraw);
                        }
                    };
                    let watch = olo_kit::watch::watch([follow], update.clone());
                    let _ = reader.set(Memory { ceiling, running: AtomicU32::default(), _watch: watch });
                    update(&[]);
                })
                .expect("thread");
        }
        Self { memory, sites: None, rows: Arc::default(), list: ListModel::new(false), site_alert: None, engines: ListModel::new(false), engine: None, name_engine: false }
    }

    /// The search engines the person added, and the selected one's fields.
    fn engines(&mut self, ui: &mut Ui) {
        let s = ui.s;
        let engines = s.browser.engines();
        // Undo, Revert or another window may have changed the list.
        let at = self.engine.as_ref().and_then(|id| engines.iter().position(|e| e.id == *id));
        if at != self.engines.selected_row() {
            match at {
                Some(row) => {
                    self.engines.select_row(row);
                    let list = self.engines.clone();
                    ui.cx.on_next_frame(move |cx| list.reveal(cx, row));
                }
                None => self.engines.state_mut().selected.clear(),
            }
        }
        let selected = at.map(|i| &engines[i]);
        let ids: Vec<String> = engines.iter().map(|e| e.id.clone()).collect();
        let rows: Vec<[String; 2]> = engines.iter().map(|e| [e.title().to_owned(), e.address.clone()]).collect();
        let columns = vec![Column::new("Name", 140.).no_sort(), Column::new("Address", 240.).no_sort()];
        let list = ColumnListView::new(ui.cx, "browser-engines", &self.engines, columns, rows.len(), move |_: &PanelView, cell, g| {
            if let Some(text) = rows.get(cell.row).and_then(|r| r.get(cell.column)) {
                cell.text(g, text.clone());
            }
        })
        .empty_text("No search engines added.")
        .on_select(ui.on_view(move |v, _: &(), cx| {
            if let panel::State::Browser(st) = &mut v.state {
                st.engine = st.engines.selected_row().and_then(|i| ids.get(i)).cloned();
                cx.notify();
            }
        }));
        let delete = ui.on_view(|v, e: &olo_kit::KeyDownEvent, cx| {
            if matches!(e.keystroke.key.as_str(), "delete" | "backspace") {
                remove_engine(v, cx);
                cx.stop_propagation();
            }
        });
        ui.add(div().h(px(olo_kit::widgets::list_height(3, m::LIST_ROW, true))).child(list).capture_key_down(delete));
        let add = ui.on_click_view(|v, cx| {
            if let panel::State::Browser(st) = &mut v.state {
                let id = new_id();
                let engine = SearchEngine { id: id.clone(), ..Default::default() };
                prefs().edit_as("", tr("Add Search Engine"), |s| s.browser.search_engines.get_or_insert_default().push(engine.clone()));
                st.engine = Some(id);
                st.name_engine = true;
                cx.notify();
            }
        });
        let remove = ui.on_click_view(remove_engine);
        ui.add(
            div()
                .flex()
                .gap(px(m::SPACING))
                .child(Button::new("Add").id("browser-engine-add").on_click(add))
                .child(Button::new("Remove").id("browser-engine-remove").enabled(selected.is_some()).on_click(remove)),
        );
        // The fields stay in place with nothing selected, so the window
        // keeps its height.
        let divider = crate::form::divider_for(&["Name:", "Address:"]);
        let id = selected.map(|e| e.id.clone()).unwrap_or_default();
        let (name_key, address_key) = (format!("browser-engine-name-{id}"), format!("browser-engine-address-{id}"));
        let (name, address) = selected.map_or(("", ""), |e| (&e.name, &e.address));
        ui.enabled_if(selected.is_some(), |ui| {
            let of = id.clone();
            let field = ui.field(&name_key, name, |f| f.name("Name"), move |s, text| set_engine(&mut s.browser, &of, |e| e.name = text));
            ui.add(ui.control_of(&name_key).label("Name:").divider(divider));
            if std::mem::take(&mut self.name_engine) {
                ui.cx.on_next_frame(move |cx| field.focus(cx));
            }
            let of = id.clone();
            ui.text(
                &address_key,
                address,
                |f| f.name("Address").hint("https://example.org/search?q=%s"),
                |c| c.label("Address:").divider(divider),
                move |s, text| set_engine(&mut s.browser, &of, |e| e.address = text),
            );
        });
        let unfinished = selected.is_some_and(|e| !e.address.trim().is_empty() && e.host().is_none());
        let note = ui.collect(|ui| {
            if unfinished {
                ui.problem_note("Start the address with https:// and type %s where the search words go.");
            } else {
                ui.note("Type %s in the address where the search words go. The engine then appears in Search provider.");
            }
        });
        // Two lines for either, so the window keeps its height while an
        // address is typed.
        ui.add(div().min_h(px(2. * style::PLAIN_SIZE * style::LINE_HEIGHT)).children(note));
    }

    fn memory(&self, ui: &mut Ui) {
        let Some(state) = self.memory.get() else {
            ui.note("Reading memory use…");
            return;
        };
        let saved = ui.s.browser.page_limit_mib;
        let limits = MemoryLimits::new(state.ceiling, saved);
        let mut sizes = vec![0, 512, 1024, 2048, 4096, 8192, 16384];
        sizes.retain(|&mib| mib < limits.maximum_mib);
        sizes.push(limits.maximum_mib);
        // Keep a choice made on another computer visible until it changes.
        let current = saved.unwrap_or_default();
        let selected = sizes.binary_search(&current).unwrap_or_else(|at| {
            sizes.insert(at, current);
            at
        });
        let display = |mib| MemoryLimits::display(mib, style::decimal);
        let options = sizes.iter().map(|&mib| if mib == 0 { tr("Automatic").into() } else { display(mib).into() }).collect();
        ui.menu_with_probe("browser-page-limit", (options, selected), |f| f.label("Limit per page"), move |s| s.browser.page_limit_mib = saved, move |s, i| s.browser.page_limit_mib = Some(sizes[i]));
        let running = state.running.load(Ordering::Relaxed);
        let next = display(limits.page_mib);
        ui.note(if running != 0 && running != limits.page_mib {
            olo_kit::tr!("The limit is {} per page until Browser restarts, then {}.", display(running), next)
        } else if current > limits.maximum_mib {
            olo_kit::tr!("This computer allows {} per page, so that is the limit.", next)
        } else {
            olo_kit::tr!("The limit is {} per page.", next)
        });
        ui.note("If a page uses more, Browser stops it and you can reload it. Even the highest limit leaves room for other apps.");
    }

    fn sites(&mut self, ui: &mut Ui) {
        if !cfg!(test) && self.sites.is_none() {
            let proxy = olo_kit::proxy();
            self.sites = Some(light_sites::List::open(&olo_xdg::data_dir().join("Browser"), light_sites::Keeps::Desktop, move |_| {
                proxy.send(crate::Msg::Redraw);
            }));
        }
        if let Some(rows) = self.sites.as_ref().and_then(|s| s.hosts())
            && !Arc::ptr_eq(&rows, &self.rows)
        {
            // Browser may have added a row above the selection. Keep the
            // same site selected, or its neighbour if it went away.
            if let Some(host) = self.list.selected_row().and_then(|i| self.rows.get(i)) {
                if rows.is_empty() {
                    self.list.state_mut().selected.clear();
                } else {
                    let next = rows.binary_search(host).unwrap_or_else(|i| i.min(rows.len() - 1));
                    self.list.select_row(next);
                    let list = self.list.clone();
                    ui.cx.on_next_frame(move |cx| list.reveal(cx, next));
                }
            }
            self.rows = rows;
        }
        let selected = self.list.selected_row().and_then(|i| self.rows.get(i)).cloned();
        let enabled = selected.is_some();
        let sites = self.sites.clone();
        let window = ui.cx.messenger();
        let remove = move || {
            if let (Some(sites), Some(host)) = (&sites, &selected) {
                let window = window.clone();
                sites.remove(host.clone(), move |why| {
                    window.send(PanelMsg::SiteUnsaved(why));
                });
            }
        };
        let rows = self.rows.clone();
        let columns = vec![Column::new("Sites left as they are", 24.).no_sort().fits_title()];
        let list = ColumnListView::new(ui.cx, "browser-light-sites", &self.list, columns, rows.len(), move |_: &PanelView, cell, g| {
            cell.name_with(g, rows[cell.row].clone(), style::ui_font(FontWeight::NORMAL), cell.text_color);
        })
        .empty_text("No sites yet.")
        .on_select(ui.on_view(|_, _: &(), cx| cx.notify()));
        let delete = remove.clone();
        ui.add(div().h(px(olo_kit::widgets::list_height(4, m::LIST_ROW, true))).child(list).capture_key_down(ui.on_view(move |_, e: &olo_kit::KeyDownEvent, cx| {
            if matches!(e.keystroke.key.as_str(), "delete" | "backspace") {
                delete();
                cx.stop_propagation();
            }
        })));
        ui.add(div().flex().child(Button::new("Remove").enabled(enabled).on_click(move |_, _| remove())));
        ui.note("If a darkened site looks wrong, turn off Darken This Site in Browser’s View menu. The site then appears in this list.");
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    General,
    Appearance,
    Tabs,
    Privacy,
    Permissions,
    Downloads,
}

impl Page {
    pub fn ui(self, ui: &mut Ui, state: &mut State) {
        let s = ui.s;
        let b = &s.browser;
        match self {
            Self::General => {
                ui.bbox("Address Bar", |ui| {
                    let names = b.providers().map(|p| match p {
                        // A person's own name for an engine is never translated.
                        Provider::Custom(engine) => engine.title().to_owned().into(),
                        p => olo_kit::words::of_text(p.name()),
                    });
                    let selected = b.providers().position(|p| p == b.provider()).unwrap_or_default();
                    let (search, engine) = (b.search, b.search_engine.clone());
                    ui.menu_with_probe(
                        "browser-provider",
                        (names.collect(), selected),
                        |f| f.label("Search provider"),
                        move |s| (s.browser.search, s.browser.search_engine) = (search, engine.clone()),
                        |s, i| {
                            let now = s.browser.clone();
                            if let Some(provider) = now.providers().nth(i) {
                                s.browser.choose(provider);
                            }
                        },
                    );
                    ui.note("Browser sends what you type to this provider only when you choose Search.");
                    ui.check_wrapped("Suggest tabs, bookmarks and history as I type", b.local_suggestions, |s, on| s.browser.local_suggestions = on);
                });
                ui.bbox("Your Search Engines", |ui| state.engines(ui));
            }
            Self::Appearance => ui.bbox("Dark Pages", |ui| {
                ui.check_wrapped("Darken light pages when the desktop is dark", b.auto_dark.unwrap_or(true), |s, on| s.browser.auto_dark = Some(on));
                ui.note("Pages with their own dark version use it. Browser darkens the others and leaves photos and video as they are.");
                state.sites(ui);
            }),
            Self::Tabs => {
                ui.bbox("Memory", |ui| state.memory(ui));
                ui.bbox("Inactive Tabs", |ui| {
                    let times = [(Sleep::OneMinute, "1 minute"), (Sleep::FiveMinutes, "5 minutes"), (Sleep::FifteenMinutes, "15 minutes")];
                    ui.choose("browser-sleep", &times, &b.sleep, |f| f.label("Put tabs to sleep after"), |s, time| s.browser.sleep = time);
                    ui.note("Tabs with sound, a camera or unsaved changes stay awake. You can also choose Keep Awake from the Tabs menu.");
                    ui.check_wrapped("Free memory after 20 minutes in the background", b.release_sleepers, |s, on| s.browser.release_sleepers = on);
                    ui.note("Browser reloads these pages when you return. If memory runs low, it can free sleeping tabs sooner.");
                });
            }
            Self::Privacy => {
                ui.bbox("History", |ui| {
                    ui.check_wrapped("Add pages I visit to History", b.visits, |s, on| s.browser.visits = on);
                    ui.note("Open tabs stay in your session. Private windows leave no history or session.");
                });
                ui.bbox("Olo Passwords", |ui| {
                    ui.check_wrapped("Offer saved logins and verification codes", b.accounts, |s, on| s.browser.accounts = on);
                    ui.check_wrapped("Ask to save or update passwords", b.save_logins, |s, on| s.browser.save_logins = on);
                });
            }
            Self::Permissions => ui.bbox("Block on All Sites", |ui| {
                ui.check("Camera", b.blocks.camera, |s, on| s.browser.blocks.camera = on);
                ui.check("Microphone", b.blocks.microphone, |s, on| s.browser.blocks.microphone = on);
                ui.check("Location", b.blocks.location, |s, on| s.browser.blocks.location = on);
                ui.check("Notifications", b.blocks.notifications, |s, on| s.browser.blocks.notifications = on);
                ui.check("Clipboard access", b.blocks.clipboard, |s, on| s.browser.blocks.clipboard = on);
                ui.check("Screen sharing", b.blocks.display, |s, on| s.browser.blocks.display = on);
                ui.note("Clearing a block lets sites ask for permission. To change one site’s access, open Site Permissions in Browser.");
            }),
            Self::Downloads => ui.bbox("Downloads", |ui| {
                ui.note("Browser asks where to save each file. The file panel starts in your Downloads folder.");
                ui.check_wrapped("Show Downloads when a transfer starts", b.show_downloads, |s, on| s.browser.show_downloads = on);
                ui.check_wrapped("Notify me when a download finishes", b.download_notifications, |s, on| s.browser.download_notifications = on);
            }),
        }
    }

    /// Defaults leaves the search engines the person added. Revert puts
    /// them back too.
    pub fn reset(self, settings: &mut Settings, from: &Settings, to_defaults: bool) {
        let b = &mut settings.browser;
        let old = &from.browser;
        match self {
            Self::General => {
                b.search = old.search;
                b.search_engine.clone_from(&old.search_engine);
                if !to_defaults {
                    b.search_engines.clone_from(&old.search_engines);
                }
                b.local_suggestions = old.local_suggestions;
            }
            Self::Appearance => b.auto_dark = old.auto_dark,
            Self::Tabs => {
                b.page_limit_mib = old.page_limit_mib;
                b.sleep = old.sleep;
                b.release_sleepers = old.release_sleepers;
            }
            Self::Privacy => {
                b.visits = old.visits;
                b.accounts = old.accounts;
                b.save_logins = old.save_logins;
            }
            Self::Permissions => b.blocks = old.blocks,
            Self::Downloads => {
                b.show_downloads = old.show_downloads;
                b.download_notifications = old.download_notifications;
            }
        }
    }
}
