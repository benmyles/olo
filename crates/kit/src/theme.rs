//! Following app_server's look: the palette (the theme as the person
//! has it, light or dark) every window draws from, its icon set, the keyboard profile (for menus'
//! keys, `olo_kit_base::keys`), and the person's choice of how text is
//! drawn on each display (Preferences ▸ Display,
//! `olo_protocol::panels`), and where windows go on each display (what a
//! window that fits what it shows fits in: [`usable_area_in`]). A thread
//! listens for app_server's events (it sleeps until one comes); when the
//! look changes, every window draws itself again. Outside Olo (no `$OLO_SOCKET`), the default look, or
//! the one `$OLO_LOOK` (a theme's id) and `$OLO_THEME` (`light`, `dark`)
//! name.

use std::{sync::Arc, time::Duration};

use olo_protocol::{Appearance, Client, Event, EventKind, OutputInfo, Reply, Request, UsableArea};
use olo_sync::RwLock;
use olo_theme::{Palette, ThemeMode};

static PALETTE: RwLock<Option<Arc<Palette>>> = RwLock::new(None);

/// Where windows go on each display, as app_server last said
/// (`Request::UsableAreas`, `Event::UsableAreasChanged`): empty until it
/// has, or from an app_server that doesn't say.
static USABLE: RwLock<Vec<UsableArea>> = RwLock::new(Vec::new());

/// The room for windows on the display whose bounds (in the desktop's
/// points) are `display`: all of it but Deskbar's column and its gap (all
/// of its width with Deskbar folded away) and the panels' zones, as
/// app_server last said. None until it has said.
pub(crate) fn usable_area_in(display: olo_interface::Bounds<olo_interface::Pixels>) -> Option<olo_protocol::Frame> {
    let (x, y) = (f32::from(display.origin.x), f32::from(display.origin.y));
    let (w, h) = (f32::from(display.size.width), f32::from(display.size.height));
    // (The one whose middle is on that display: an area is always within
    // its own.)
    let on = |a: &olo_protocol::Frame| {
        let (mx, my) = (a.x as f32 + a.width as f32 / 2.0, a.y as f32 + a.height as f32 / 2.0);
        (x..x + w).contains(&mx) && (y..y + h).contains(&my)
    };
    USABLE.read().unwrap_or_else(|e| e.into_inner()).iter().map(|u| u.area).find(on)
}

/// Where windows go, asked on `client` (None: an app_server that doesn't
/// say).
fn usable_areas(client: &mut Client) -> Option<Vec<UsableArea>> {
    match client.request(&Request::UsableAreas).ok()? {
        Reply::UsableAreas { areas } => Some(areas),
        _ => None,
    }
}

/// Where windows go now, kept: if it changed, the windows that fit what
/// they show fit it again (their frames, each on its looper).
fn apply_usable(areas: Vec<UsableArea>) {
    {
        let mut kept = USABLE.write().unwrap_or_else(|e| e.into_inner());
        if *kept == areas {
            return;
        }
        *kept = areas;
    }
    olo_interface::all_windows(|cx| cx.send_root::<crate::app::Frame>(crate::app::FrameMessage::Displays));
}

/// The palette windows draw in. From any thread: a looper reads it as it
/// draws, and is told to draw again when it changes.
pub fn palette() -> Arc<Palette> {
    if let Some(palette) = PALETTE.read().unwrap_or_else(|e| e.into_inner()).as_ref() {
        return palette.clone();
    }
    // (Asked before the program has started following the look: the
    // look it starts with.)
    let palette = Arc::new(initial().palette());
    PALETTE.write().unwrap_or_else(|e| e.into_inner()).get_or_insert(palette).clone()
}

pub(crate) fn set_palette(palette: Arc<Palette>) -> bool {
    let mut slot = PALETTE.write().unwrap_or_else(|e| e.into_inner());
    if slot.as_ref().is_some_and(|p| **p == *palette) {
        return false;
    }
    *slot = Some(palette);
    true
}

fn settings() -> Option<olo_protocol::Settings> {
    let mut client = Client::connect().ok()?;
    match client.request(&Request::GetSettings).ok()? {
        Reply::Settings { settings } => Some(settings),
        _ => None,
    }
}

/// The words' language chosen again from Olo's setting (`words::choose`);
/// as it was, where the window server can't be asked.
pub(crate) fn choose_language() {
    let setting = settings().map(|s| s.language);
    if setting.is_some() || std::env::var_os("OLO_LANGUAGE").is_some_and(|v| !v.is_empty()) {
        olo_kit_base::words::start(setting.as_deref().unwrap_or(""));
    }
}

fn outputs() -> Option<Vec<OutputInfo>> {
    let mut client = Client::connect().ok()?;
    match client.request(&Request::Outputs).ok()? {
        Reply::Outputs { outputs } => Some(outputs),
        _ => None,
    }
}

fn initial() -> Appearance {
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let settings = live_socket().and_then(|_| settings());
    if let Some(s) = &settings {
        olo_kit_base::keys::set(&s.keyboard.profile);
        crate::tip::set_delay(s.tip_delay_ms);
        crate::when::set_twenty_four_hour(s.clock.twenty_four_hour);
    }
    // (The words' language with the look: before any window is made.)
    olo_kit_base::words::start(settings.as_ref().map_or("", |s| s.language.as_str()));
    // (Outside Olo, for tests and screenshots: `$OLO_LOOK` names the theme.)
    let mut a = settings.map(|s| s.appearance).unwrap_or_else(|| Appearance { look: env("OLO_LOOK").unwrap_or_else(|| olo_theme::looks::DEFAULT.into()), ..Appearance::default() });
    if let Some(mode) = env("OLO_THEME") {
        a.effective_theme = if mode == "dark" { ThemeMode::Dark } else { ThemeMode::Light };
    }
    a
}

/// app_server's socket, to take the look from: none in the kit's own
/// tests, which run in a shell under the person's desktop and would take
/// its settings (its keyboard profile made ⌘W's test fail whenever
/// another test had set the look up first).
fn live_socket() -> Option<std::path::PathBuf> {
    if cfg!(test) { None } else { olo_protocol::socket_path() }
}

/// Sets the look up and follows app_server's.
pub(crate) fn init() {
    let appearance = initial();
    olo_xdg::themes::set(appearance.icons());
    set_palette(Arc::new(appearance.palette()));
    if let Some(outputs) = live_socket().and_then(|_| outputs()) {
        apply_outputs(&outputs);
    }
    if live_socket().is_none() {
        return;
    }
    std::thread::Builder::new()
        .name("theme-watch".into())
        .spawn(move || {
            loop {
                // (Re)connected, perhaps to a restarted app_server: catch
                // up, then follow.
                if let Some(s) = settings() {
                    look(s);
                }
                if let Some(o) = outputs()
                    && apply_outputs(&o)
                {
                    olo_interface::refresh_all_windows();
                }
                // (Where windows go, followed only where app_server says:
                // one from before it would refuse the kind, and the look
                // would go unfollowed.)
                // (From one that doesn't say, none: a restarted older one's
                // displays aren't the last one's.)
                // (Asked and followed on one connection: asked of an
                // app_server that went and followed on its replacement,
                // the kind went unasked and where windows go stayed
                // unknown: Astra's review, 2026-11-29.)
                if let Ok(mut client) = Client::connect() {
                    let usable = usable_areas(&mut client);
                    let follows_usable = usable.is_some();
                    apply_usable(usable.unwrap_or_default());
                    let kinds: &[EventKind] = if follows_usable { &[EventKind::Settings, EventKind::Outputs, EventKind::UsableAreas] } else { &[EventKind::Settings, EventKind::Outputs] };
                    if let Ok(events) = client.into_events_of(kinds) {
                        for event in events {
                            match event {
                                Ok(Event::SettingsChanged { settings }) => look(settings),
                                // (Displays come, go and move often: drawn
                                // again, everything afresh, only when text is
                                // to be drawn otherwise.)
                                Ok(Event::OutputsChanged { outputs }) => {
                                    if apply_outputs(&outputs) {
                                        olo_interface::refresh_all_windows();
                                    }
                                }
                                Ok(Event::UsableAreasChanged { areas }) => apply_usable(areas),
                                _ => continue,
                            }
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        })
        .ok();
}

/// The settings as they are now: the windows draw again if the look
/// changed.
fn look(settings: olo_protocol::Settings) {
    olo_kit_base::keys::set(&settings.keyboard.profile);
    // (How long a tip waits: the desktop's, for every program at once.)
    crate::tip::set_delay(settings.tip_delay_ms);
    // (And whether a tab's red dot fades once read, and over how long.)
    crate::widgets::strip::set_dot_fade(settings.unread_dot_fade());
    // (And the clock's 12 or 24 hours: every time said again in them.)
    let clock = crate::when::set_twenty_four_hour(settings.clock.twenty_four_hour);
    let a = settings.appearance;
    tracing::debug!("look: {:?}", a.effective_theme);
    // (The icons can change with the colours as they are: the person
    // gave the theme another set.)
    let (colours, icons) = (set_palette(Arc::new(a.palette())), olo_xdg::themes::set(a.icons()));
    // (Another language: every window says its words again.)
    let words = std::env::var_os("OLO_LANGUAGE").is_none_or(|v| v.is_empty()) && olo_kit_base::words::set(&settings.language);
    if colours || icons || words || clock {
        olo_interface::refresh_all_windows();
    }
}

/// The person's choices of how text is drawn on each display, for the
/// windows on them: whether any changed.
fn apply_outputs(outputs: &[OutputInfo]) -> bool {
    use olo_interface::{SubpixelLayout, TextRendering};
    use olo_protocol::panels::{Source, Subpixel, TextMode};
    let mut changed = false;
    for o in outputs {
        let chosen = o.panel.as_ref().filter(|p| p.text_from == Source::Setting).and_then(|p| p.text);
        let rendering = chosen.map(|t| match t {
            TextMode::Unhinted => TextRendering::Unhinted,
            TextMode::Subpixel(Subpixel::Bgr) => TextRendering::Subpixel(SubpixelLayout::Bgr),
            TextMode::Subpixel(_) => TextRendering::Subpixel(SubpixelLayout::Rgb),
            TextMode::Hinted | TextMode::Auto => TextRendering::Hinted,
        });
        changed |= olo_interface::set_display_text_rendering(&o.name, rendering);
        // (Windows on it may draw HDR pictures as HDR.)
        olo_interface::set_display_hdr(&o.name, o.hdr == Some(true));
    }
    changed
}

/// Switch Light / Dark / Night theme directly when running standalone outside
/// Olo Desktop (no `$OLO_SOCKET`), redrawing every open window immediately.
pub fn set_standalone_mode(mode: ThemeMode) {
    let mut a = Appearance::default();
    a.effective_theme = mode;
    if set_palette(Arc::new(a.palette())) {
        olo_interface::refresh_all_windows();
    }
}

/// Whether the process is running standalone outside an Olo Desktop session.
pub fn is_standalone() -> bool {
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
    #[cfg(target_os = "linux")]
    {
        std::env::var_os("OLO_SOCKET").is_none_or(|v| v.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use olo_interface::{Bounds, point, px, size};

    /// A window's display (its bounds, in the desktop's points) finds its
    /// own room for windows among what app_server said: the area whose
    /// middle is on it; none for a display it said nothing of.
    #[test]
    fn a_display_finds_its_own_usable_area() {
        let area = |x, w| olo_protocol::Frame { x, y: 0, width: w, height: 800 };
        *USABLE.write().unwrap() = vec![UsableArea { output: "eDP-1".into(), area: area(0, 1104) }, UsableArea { output: "DP-1".into(), area: area(1280, 1920) }];
        let display = |x: f32, w: f32| Bounds::new(point(px(x), px(0.0)), size(px(w), px(800.0)));
        assert_eq!(usable_area_in(display(0.0, 1280.0)), Some(area(0, 1104)));
        assert_eq!(usable_area_in(display(1280.0, 1920.0)), Some(area(1280, 1920)));
        assert_eq!(usable_area_in(display(-1920.0, 1920.0)), None);
        USABLE.write().unwrap().clear();
    }
}
