//! A side strip's tabs handed to Deskbar ([`TabStrip::to_deskbar`]): the
//! window gives up its column of tabs and Deskbar lists them under the
//! applications, for the application in front (Preferences ▸ Deskbar,
//! `DeskbarSettings::shows_tabs`; the app's own setting too, Terminal's
//! `TermLook::side_tabs_kept`).
//!
//! The strip tells app_server its tabs (`Request::SetWindowTabs`) each
//! time they change, from a thread of its own that sends only the latest
//! list of a window. What the person does to one in Deskbar comes back on
//! the app's commands socket (`{"tab":TabAsk}`) and is given to the
//! strip's handler as the same [`StripAction`] a click on the strip would
//! be. So the app needs no code of its own for it: a right-click's menu is
//! the one the app opens for its strip, caught as it opens
//! (`menu::capture`) and handed back for Deskbar to show.
//!
//! What was handed over is kept with the window (`window_state`), which
//! goes with it. After app_server restarts (an upgrade, a reload) every
//! window hands its tabs over again (the settings watch fires then).
//!
//! [`TabStrip::to_deskbar`]: super::strip::TabStrip::to_deskbar

use std::{
    collections::HashMap,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::Duration,
};

use olo_interface::{WindowCx, point, px};
use olo_kit_base::commands::{TabAnswer, TabAsk, TabDo, TabMenuItem};
use olo_protocol::{Client, Request, WindowTabs};

use super::strip::{ActionFn, StripAction};

/// How long an answer to Deskbar may take (each window's looper is asked).
const WAIT: Duration = Duration::from_millis(400);

/// What a window handed over: its surface, the list (with its version)
/// and the strip's handler, which Deskbar's asks go to.
#[derive(Default)]
pub(crate) struct Handed {
    surface: Option<u32>,
    tabs: Option<WindowTabs>,
    on_action: Option<ActionFn>,
    /// What the app does with an entry of the tab menu last asked for
    /// ([`TabDo::Choose`]).
    chosen: Option<crate::menu::OnChoose>,
    /// [`EPOCH`] when it was sent: an app_server since is told again.
    epoch: u64,
}

/// Raised each time app_server may have forgotten what it was told (it
/// restarted): every window hands its tabs over again.
static EPOCH: AtomicU64 = AtomicU64::new(0);

/// The versions windows' lists are numbered by: seeded by the time, so a
/// Terminal started again doesn't reuse what Deskbar saw of the last.
fn next_version() -> u64 {
    static NEXT: OnceLock<AtomicU64> = OnceLock::new();
    NEXT.get_or_init(|| {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos() as u64;
        AtomicU64::new((nanos >> 10).max(1))
    })
    .fetch_add(1, Ordering::Relaxed)
}

/// Hand window `cx`'s tabs to Deskbar (`tabs`, its version unset), or,
/// with none, take them back. Sent only when the list changed, the window
/// has another surface, or app_server restarted since.
pub(crate) fn hand_over(cx: &mut WindowCx, tabs: Option<WindowTabs>, on_action: Option<ActionFn>) {
    watch_restarts();
    let surface = cx.surface_id();
    let h = cx.window_state::<Handed>();
    let epoch = EPOCH.load(Ordering::Relaxed);
    match (tabs, surface) {
        (Some(mut tabs), Some(surface)) => {
            h.on_action = on_action;
            let same = h.surface == Some(surface) && h.epoch == epoch && h.tabs.as_ref().is_some_and(|t| WindowTabs { version: 0, ..t.clone() } == tabs);
            if same {
                return;
            }
            tabs.version = next_version();
            (h.surface, h.tabs, h.epoch) = (Some(surface), Some(tabs.clone()), epoch);
            send(surface, Some(tabs));
        }
        _ => {
            h.on_action = None;
            h.chosen = None;
            h.tabs = None;
            if let Some(surface) = h.surface.take() {
                send(surface, None);
            }
        }
    }
}

/// `{"tab":…}` on the commands socket: the tab of the window with that
/// surface acted on as its strip would be, if its list is still the one
/// the asker saw.
pub(crate) fn act(ask: TabAsk) -> TabAnswer {
    olo_interface::ask_windows(WAIT, move |cx| {
        let h = cx.window_state::<Handed>();
        if h.surface != Some(ask.surface) {
            return None;
        }
        // (An entry of the menu asked for: by the app's handler for it,
        // whatever the list has become since.)
        if ask.act == TabDo::Choose {
            let (Some(chosen), Some(command)) = (h.chosen.clone(), ask.command.clone()) else { return Some(TabAnswer::default()) };
            chosen(&command, cx);
            return Some(TabAnswer { ok: true, menu: Vec::new() });
        }
        let (Some(tabs), Some(on_action)) = (h.tabs.as_ref(), h.on_action.clone()) else { return Some(TabAnswer::default()) };
        if tabs.version != ask.version {
            return Some(TabAnswer::default());
        }
        let i = ask.index as usize;
        let known = i < tabs.tabs.len();
        let new_tab = tabs.new_tab;
        Some(match ask.act {
            TabDo::Show if known => {
                on_action(&StripAction::Select(i), cx);
                TabAnswer { ok: true, menu: Vec::new() }
            }
            TabDo::Close if known => {
                on_action(&StripAction::Close(i), cx);
                TabAnswer { ok: true, menu: Vec::new() }
            }
            TabDo::New if new_tab => {
                on_action(&StripAction::New, cx);
                TabAnswer { ok: true, menu: Vec::new() }
            }
            TabDo::Menu if known => {
                // (Where it would open doesn't matter: it's caught.)
                let menu = crate::menu::capture(|| on_action(&StripAction::Menu(i, point(px(0.0), px(0.0))), cx));
                match menu {
                    Some((m, chosen)) => {
                        cx.window_state::<Handed>().chosen = Some(chosen);
                        TabAnswer { ok: true, menu: rows(&m) }
                    }
                    None => TabAnswer::default(),
                }
            }
            _ => TabAnswer::default(),
        })
    })
    .into_iter()
    .next()
    .unwrap_or_default()
}

/// A menu's rows as Deskbar opens them again. (Its keys are left out:
/// they're the window's, not Deskbar's.)
fn rows(menu: &crate::menu::Menu) -> Vec<TabMenuItem> {
    use crate::menu::MenuItem;
    menu.items
        .iter()
        .map(|item| match item {
            MenuItem::Action(a) => TabMenuItem::Item { label: a.label.to_string(), command: a.command.to_string(), enabled: a.enabled && !a.informational, checked: a.checked },
            MenuItem::Separator => TabMenuItem::Separator,
            MenuItem::Submenu(m) => TabMenuItem::Submenu { title: m.title.to_string(), items: rows(m) },
        })
        .collect()
}

/// What to tell app_server of a window.
struct Note {
    surface: u32,
    tabs: Option<WindowTabs>,
}

/// Tells app_server, from a thread of its own: only the last list of a
/// window counts, so a burst of changes (an agent's title spinning) is
/// one request.
fn send(surface: u32, tabs: Option<WindowTabs>) {
    static TX: OnceLock<Mutex<mpsc::Sender<Note>>> = OnceLock::new();
    let tx = TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Note>();
        let _ = std::thread::Builder::new().name("deskbar tabs".into()).spawn(move || {
            let pid = std::process::id();
            while let Ok(first) = rx.recv() {
                // (A moment for the rest of a burst to come.)
                std::thread::sleep(Duration::from_millis(30));
                let mut latest: HashMap<u32, Option<WindowTabs>> = HashMap::new();
                latest.insert(first.surface, first.tabs);
                while let Ok(n) = rx.try_recv() {
                    latest.insert(n.surface, n.tabs);
                }
                let Ok(mut client) = Client::connect() else { continue };
                for (surface, tabs) in latest {
                    if let Err(e) = client.request(&Request::SetWindowTabs { pid, surface, tabs }) {
                        tracing::debug!("couldn't hand the tabs to Deskbar: {e}");
                    }
                }
            }
        });
        Mutex::new(tx)
    });
    let _ = tx.lock().unwrap_or_else(|e| e.into_inner()).send(Note { surface, tabs });
}

/// Once, at the first hand-over: when app_server restarts, every window
/// hands its tabs over again, now and once more a moment later, when its
/// windows are surely back. The settings watch is what hears of a
/// restart: once connected again it hands over the settings as they are,
/// the same as last time. A real change of the settings comes different,
/// and sends nothing (an app_server that restarts with other settings
/// than it had is told at the window's next change).
fn watch_restarts() {
    static WATCHING: OnceLock<()> = OnceLock::new();
    WATCHING.get_or_init(|| {
        let last: Mutex<Option<olo_protocol::Settings>> = Mutex::new(None);
        olo_kit_base::settings::watch(move |now| {
            let before = last.lock().unwrap_or_else(|e| e.into_inner()).replace(now.clone());
            // (The first call is the settings as they are now: nothing
            // forgotten yet. A different one is a change, not a restart.)
            if before.as_ref() != Some(&now) {
                return;
            }
            for wait in [Duration::ZERO, Duration::from_secs(2)] {
                std::thread::sleep(wait);
                EPOCH.fetch_add(1, Ordering::Relaxed);
                olo_interface::ask_windows(WAIT, |cx| {
                    let h = cx.window_state::<Handed>();
                    let (Some(tabs), Some(surface)) = (h.tabs.clone(), h.surface) else { return None::<()> };
                    h.epoch = EPOCH.load(Ordering::Relaxed);
                    send(surface, Some(tabs));
                    None
                });
            }
        });
    });
}
