//! Every Olo app's menus, the same where they can be (the Olo Book,
//! "Menus"; Ben, 2026-11-13: "in all the olo apps make it so that if
//! there is one or more recommended settings apps/panels that are related
//! then those should also be launchable from that app's menus. also
//! standardize the olo apps menus … so that kb shortcuts are consistent
//! and always available and the menu locations/options where applicable
//! are consistent").
//!
//! A window's bar starts with its first menu (File, or what the app
//! holds when it isn't files: Terminal, Disk, Screen), which starts as
//! BeOS's did, with About, then the app's settings in Preferences and
//! Keyboard Shortcuts ([`Menu::app_items`]), and ends with Close and Quit
//! ([`Menu::close_quit`]). Then Edit (Undo, Redo, Cut, Copy, Paste,
//! Select All, Find…, Find Again, in that order), View, and the app's
//! own. The kit runs About, Keyboard Shortcuts and the settings items
//! itself, from the bar, its keys, the palette and agents alike
//! ([`run`]); the window review checks each window's bar against this
//! ([`review`]: `tsession review`, the layout lint).

use olo_interface::WindowCx;

use crate::menu::{Menu, MenuItem};

/// About the app: its name and Olo's version.
pub const ABOUT: &str = "about-app";
/// The shortcuts sheet (the palette's): the front app's keys, then the
/// desktop's.
pub const SHORTCUTS: &str = "keyboard-shortcuts";
/// `pref:PANEL`, or `pref:PANEL/TAB`: Preferences at that panel (and tab).
pub const PREF: &str = "pref:";
/// The app's first settings item ([`Menu::app_items`]), with ⌘, (the
/// keyboard profile's `app.settings`): its command is this and its
/// panel, `app-settings:sound` ([`settings_command`]), so each window's
/// item opens its own (one slot for the process, written by whichever
/// menu was made last, had ⌘, in one window open another's panel:
/// Astra's and Neon's reviews, 2026-11-28).
pub const SETTINGS: &str = "app-settings";

/// The first settings item's command for `target`.
pub fn settings_command(target: &str) -> String {
    format!("{SETTINGS}:{target}")
}

/// The panel a first settings item's command opens ([`settings_command`]).
pub fn settings_target(command: &str) -> Option<&str> {
    command.strip_prefix(SETTINGS)?.strip_prefix(':')
}

/// The command `known` keys a menu item's command by: a first settings
/// item's is [`SETTINGS`]'s (the profile's `app.settings`), whatever its
/// panel.
pub fn keyed_as(command: &str) -> &str {
    if settings_target(command).is_some() { SETTINGS } else { command }
}

/// Whether the keyboard profile has keys for the menu command `command`
/// (`olo_protocol::app_keys`), as its menus look them up (`keyed_as`: a
/// window's own ⌘, by the one entry every app's has). (By the command
/// alone, every app's first settings item said its keys weren't there:
/// the live lint, 2026-11-29.)
pub fn in_profile(command: &str) -> bool {
    olo_kit_base::keys::known(keyed_as(command), false).is_some()
}

/// The panel ⌘, opens in the window `cx`: its own bar's first enabled
/// settings item's (none, if its bar has none enabled), and only for a
/// window with no bar the app's, as its last bar had it
/// (`barless_settings`). (A two-part chord bound to Settings comes as the
/// bare command, and opened another window's panel; a dimmed Settings…
/// opened its panel, or another window's, all the same: Astra's and
/// Neon's reviews, 2026-11-29.)
pub fn settings_now(cx: &mut WindowCx) -> Option<String> {
    match crate::menu::bar_settings(cx) {
        Some(own) => own,
        None => barless_settings(),
    }
}

/// The panel the first enabled settings item of `menus` opens (in a
/// submenu too), if any: what a window's bar offers for ⌘,, and what it
/// leaves the app's windows with no bar ([`note_bar`]).
pub fn first_settings(menus: &[Menu]) -> Option<String> {
    fn first(items: &[MenuItem]) -> Option<String> {
        items.iter().find_map(|item| match item {
            MenuItem::Action(a) if a.enabled => settings_target(&a.command).map(str::to_owned),
            MenuItem::Submenu(m) => first(&m.items),
            _ => None,
        })
    }
    menus.iter().find_map(|m| first(&m.items))
}

/// The panel ⌘, opens from a window with no menu bar of its own (a
/// dialog, an alert): the first settings item of the last menu bar a
/// window of the app put up, as ⌘Q quits from any of its windows
/// (`menu::app_quits`). None until one has.
static BARLESS_SETTINGS: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// A window put up `menus` as its bar: its first enabled settings item, if
/// it has one, is what ⌘, opens in the app's windows with no bar of their
/// own ([`first_settings`]: a dimmed one isn't offered, there either).
pub fn note_bar(menus: &[Menu]) {
    if let Some(first) = first_settings(menus) {
        *BARLESS_SETTINGS.lock().unwrap_or_else(|e| e.into_inner()) = Some(first);
    }
}

/// What ⌘, opens in a window with no bar of its own ([`note_bar`]).
pub fn barless_settings() -> Option<String> {
    BARLESS_SETTINGS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The app's name as people know it ("Activity Monitor"), from its id.
pub fn app_name() -> String {
    let id = olo_kit_base::keys::app_id();
    let bin = id.replacen("olo.", "olo-", 1);
    match olo_xdg::apps::OUR_APPS.iter().find(|(b, ..)| *b == bin) {
        Some((_, name, _)) => (*name).to_owned(),
        None => {
            // (Not one listed: its id, made a name, "olo.wifi-heal" Wifi Heal.)
            let rest = id.strip_prefix("olo.").unwrap_or(id);
            rest.split('-').map(|w| w[..1.min(w.len())].to_uppercase() + &w[1.min(w.len())..]).collect::<Vec<_>>().join(" ")
        }
    }
}

/// The app's icon (an icon name).
fn app_icon() -> String {
    let bin = olo_kit_base::keys::app_id().replacen("olo.", "olo-", 1);
    olo_xdg::apps::OUR_APPS.iter().find(|(b, ..)| *b == bin).map_or_else(|| "application".to_owned(), |(.., icon)| (*icon).to_owned())
}

/// What a settings item says: "Sound Settings…" for `sound`, the panel's
/// name as Preferences shows it; in the person's language, the whole
/// item where a catalog has it ("Ton-Einstellungen…"), else the panel's
/// name in "{} Settings…". (Made with `format!` and handed on, it was
/// never looked up: English in every language, 2026-11-24.)
pub fn settings_label(target: &str) -> String {
    let whole = settings_english(target);
    match crate::words::lookup(&whole) {
        Some(said) => said.to_owned(),
        None => crate::tr!("{} Settings…", crate::words::of_text(panel_name(target))).to_string(),
    }
}

/// [`settings_label`] as the app wrote it, in English (the menus' check
/// reads it).
pub fn settings_english(target: &str) -> String {
    format!("{} Settings…", panel_name(target))
}

/// The name Preferences gives the panel of `target` ("sound",
/// "security/Passwords"), as a word before "Settings" says it: a plural
/// name in the singular, as a noun before another goes ("Notification
/// Settings…", not "Notifications Settings…": both looks at the first
/// menu, 2026-11-27, and the catalogs had it so already).
fn panel_name(target: &str) -> &str {
    let panel = target.split_once('/').map_or(target, |(p, _)| p);
    let name = olo_xdg::apps::PREFERENCE_PANELS.iter().find(|(arg, ..)| *arg == panel).map_or(panel, |(_, name, _)| *name);
    singular(name)
}

/// A plural panel name as the singular a modifier takes; any other as it
/// is. By the panels' own names (`olo_xdg::apps::PREFERENCE_PANELS`), not
/// by a rule an "s" would break.
fn singular(name: &str) -> &str {
    const PLURALS: &[(&str, &str)] = &[
        ("Backgrounds", "Background"),
        ("Default Apps", "Default App"),
        ("Integrations", "Integration"),
        ("Notifications", "Notification"),
        ("Services", "Service"),
        ("Themes", "Theme"),
        ("Windows", "Window"),
        ("Workspaces", "Workspace"),
    ];
    PLURALS.iter().find(|(plural, _)| *plural == name).map_or(name, |(_, one)| one)
}

/// The shortcuts sheet's keys, as the profile writes them (app_server's:
/// they work anywhere, so the item shows them without taking them).
fn shortcuts_keys() -> Option<String> {
    let p = olo_kit_base::keys::profile();
    olo_protocol::shortcuts::entry("shortcut-help")?.keys(&p).first().map(|c| c.label(p.platform))
}

impl Menu {
    /// An item opening Preferences' panel `target` ("sound",
    /// "security/Passwords") with `command`: "Sound Settings…" in the
    /// person's language ([`settings_label`]), its English kept for the
    /// menus' check.
    pub fn settings_item(self, target: &str, command: impl Into<crate::SharedString>) -> Menu {
        self.item(settings_label(target), command).english(settings_english(target))
    }

    /// The first menu's start: About in a group of its own (what the app
    /// is, apart from how it is set up: Opus 5.5's look at Token Pool's
    /// menus, 2026-11-25, "separate `About <App>` onto its own top group
    /// above `Settings…` + `Keyboard Shortcuts`"; BeOS's and the Mac's
    /// way too), then the app's `settings`, each a Preferences panel
    /// ("sound", or with a tab, "security/Passwords"), then Keyboard
    /// Shortcuts, and a separator. (Settings above the shortcuts, as in
    /// that look's own words; they had been under them. Ben, 2026-11-27:
    /// "settings above kb shortcuts in every app's first menu makes
    /// sense to me".)
    ///
    /// The first settings item has ⌘, (as on a Mac: Opus 5.5's look at
    /// the first menu, 2026-11-27, "put ⌘, in the existing column (on the
    /// first settings item only, if an app ever has two)"): its command is
    /// [`SETTINGS`], which opens its panel. Keyboard Shortcuts… opens the
    /// shortcuts sheet, a window, so its words end as such a command's do.
    pub fn app_items(self, settings: &[&str]) -> Menu {
        // (In the person's language, the app's name as its catalog has
        // it; the English kept for the menus' check.)
        let name = app_name();
        let about = crate::tr!("About {}", crate::words::of_text(&name)).to_string();
        let mut m = self.item(about, ABOUT).english(format!("About {name}")).separator();
        for (n, s) in settings.iter().enumerate() {
            if n == 0 {
                m = m.item(settings_label(s), settings_command(s)).english(settings_english(s)).key(",");
            } else {
                m = m.item(settings_label(s), format!("{PREF}{s}")).english(settings_english(s));
            }
        }
        // (The catalogs have "Keyboard Shortcuts": its words in the
        // person's language with the ellipsis after them.)
        let shortcuts = olo_kit_base::words::fill("{}…", &[&crate::words::of_text("Keyboard Shortcuts")]);
        m = m.item(shortcuts, SHORTCUTS).english("Keyboard Shortcuts…");
        if let Some(keys) = shortcuts_keys() {
            m = m.keys(keys);
        }
        m.separator()
    }

    /// Find's items, the same in every window that finds in what it
    /// shows (a text, a document, a terminal's lines): Find… (`find`,
    /// ⌘F), Find Again (`find-again`, ⌘G) and Find Previous
    /// (`find-previous`, ⇧⌘G), the last two while there's something to
    /// find again (`again`). Their keys are the keyboard profile's. A
    /// window whose ⌘F only puts the caret in a filter field has Find…
    /// alone. (The window review holds a window with one of Find Again
    /// and Find Previous to having both.)
    pub fn find_items(self, again: bool) -> Menu {
        self.item("Find…", "find").key("f").item("Find Again", "find-again").key("g").enabled(again).item("Find Previous", "find-previous").shift_key("g").enabled(again)
    }

    /// Find Selection (`find-selection`, ⌘E), after [`Menu::find_items`]
    /// where what's selected can be looked for.
    pub fn find_selection(self, selected: bool) -> Menu {
        self.item("Find Selection", "find-selection").key("e").enabled(selected)
    }

    /// The first menu's end: a separator, Close (⌘W) and Quit (⌘Q).
    pub fn close_quit(self) -> Menu {
        self.separator().item("Close", "close").key("w").item("Quit", "quit").key("q")
    }

    /// The first menu's end for a window of a program that stays running
    /// (the notification service's history, Deskbar's): a separator and
    /// Close, no Quit.
    pub fn close_item(self) -> Menu {
        self.separator().item("Close", "close").key("w")
    }
}

/// Runs `command` if it's one of the kit's (About, Keyboard Shortcuts, a
/// Preferences panel), in the window it was chosen in: whether it was.
pub fn run(command: &str, cx: &mut WindowCx) -> bool {
    match command {
        ABOUT => {
            about(cx);
            true
        }
        SHORTCUTS => {
            spawn("olo-palette --shortcuts");
            true
        }
        // (Its own panel, the item chosen or its ⌘, pressed in the window
        // whose bar it's in.)
        c if let Some(target) = settings_target(c) => {
            open_settings(target);
            true
        }
        // (⌘, asked for by its command, as a two-part chord's second
        // part comes: `settings_now`.)
        SETTINGS => {
            if let Some(target) = settings_now(cx) {
                open_settings(&target);
            }
            true
        }
        c if c.starts_with(PREF) => {
            open_settings(&c[PREF.len()..]);
            true
        }
        _ => false,
    }
}

/// Opens Preferences at `target`: a panel ("sound"), or a panel and its
/// tab ("network/Wi-Fi"), as a `pref:` item names them.
pub fn open_settings(target: &str) {
    let (panel, tab) = target.split_once('/').map_or((target, None), |(p, t)| (p, Some(t)));
    let tab = tab.map(|t| format!(" --tab '{}'", t.replace('\'', "'\\''"))).unwrap_or_default();
    spawn(&format!("olo-preferences '{}'{tab}", panel.replace('\'', "'\\''")));
}

fn spawn(command: &str) {
    if let Err(e) = olo_xdg::spawn_detached(command) {
        tracing::warn!("{command}: {e}");
    }
}

/// About the app, over its window: its icon and name, and Olo's version;
/// About Olo Desktop… opens Preferences' About.
fn about(cx: &mut WindowCx) {
    let message = format!("Part of Olo Desktop, version {}.", env!("CARGO_PKG_VERSION"));
    crate::widgets::open_alert(cx, &app_name(), &app_icon(), &message, &["About Olo Desktop…", "OK"], |chosen, _| {
        if *chosen == Some(0) {
            spawn("olo-preferences about");
        }
    });
}

/// Each standard command, the menu it's in ("" the first, whatever its
/// title) and what its label starts with.
const STANDARD: &[(&str, &str, &str)] = &[
    ("new", "", "New"),
    ("open", "", "Open"),
    ("save", "", "Save"),
    ("save-as", "", "Save As…"),
    ("close", "", "Close"),
    ("quit", "", "Quit"),
    (ABOUT, "", "About "),
    (SHORTCUTS, "", "Keyboard Shortcuts"),
    ("undo", "Edit", "Undo"),
    ("redo", "Edit", "Redo"),
    ("cut", "Edit", "Cut"),
    ("copy", "Edit", "Copy"),
    ("paste", "Edit", "Paste"),
    ("select-all", "Edit", "Select All"),
    ("find", "Edit", "Find…"),
    ("find-again", "Edit", "Find Again"),
    ("find-previous", "Edit", "Find Previous"),
    ("find-selection", "Edit", "Find Selection"),
    ("zoom-in", "View", "Zoom In"),
    ("zoom-out", "View", "Zoom Out"),
];

/// What's wrong with a window's bar `menus` by the Olo Book's "Menus":
/// (kind, what) for each. None for a window without a bar.
pub fn review(menus: &[Menu]) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let Some(first) = menus.first() else { return found };
    let mut say = |text: String| found.push(("menus".to_owned(), text));
    fn actions(m: &Menu) -> Vec<&crate::menu::Action> {
        fn walk<'a>(items: &'a [MenuItem], out: &mut Vec<&'a crate::menu::Action>) {
            for item in items {
                match item {
                    MenuItem::Action(a) => out.push(a),
                    MenuItem::Submenu(s) => walk(&s.items, out),
                    MenuItem::Separator => {}
                }
            }
        }
        let mut out = Vec::new();
        walk(&m.items, &mut out);
        out
    }
    // The first menu: About first, Quit last (Close, for a window of a
    // program that stays running).
    let top: Vec<&crate::menu::Action> = first.items.iter().filter_map(|i| if let MenuItem::Action(a) = i { Some(a) } else { None }).collect();
    if top.first().is_none_or(|a| a.command != ABOUT) {
        say(format!("{}: About isn't its first item (Menu::app_items)", first.title));
    }
    if top.last().is_none_or(|a| a.command != "quit" && a.command != "close") {
        say(format!("{}: Quit isn't its last item (Menu::close_quit)", first.title));
    }
    // Each standard command in its menu, called what it is.
    for (i, menu) in menus.iter().enumerate() {
        for a in actions(menu) {
            let Some((_, home, label)) = STANDARD.iter().find(|(c, ..)| *c == a.command.as_ref()) else {
                let settings = a.command.starts_with(PREF) || settings_target(&a.command).is_some();
                if settings && i != 0 {
                    say(format!("{} ▸ {}: settings go in the first menu", menu.title, a.label));
                }
                let english = if a.english.is_empty() { &a.label } else { &a.english };
                if settings && !english.ends_with(" Settings…") {
                    say(format!("{} ▸ {}: a settings item says “… Settings…”", menu.title, a.label));
                }
                continue;
            };
            // (In the language chosen, as the menus are made: Ablage ▸
            // Schließen is File ▸ Close.)
            let right_menu = if home.is_empty() { i == 0 } else { menu.title == crate::words::of(*home) };
            if !right_menu {
                let want = if home.is_empty() { "the first menu" } else { home };
                say(format!("{} ▸ {}: belongs in {want}", menu.title, a.label));
            }
            // (By the words the app wrote, in English: a command's name is
            // the code's, and each language says an item its own way,
            // "Nueva ventana" for New Window, so a label in another can't
            // be held to the standard word's translation.)
            let english = if a.english.is_empty() { &a.label } else { &a.english };
            if !english.starts_with(*label) {
                say(format!("{} ▸ {}: say “{}”", menu.title, a.label, crate::words::of(*label)));
            }
        }
    }
    // Find Again and Find Previous come together: what goes on to the
    // next goes back to the one before, in every app.
    let has = |command: &str| menus.iter().any(|m| actions(m).iter().any(|a| a.command == command));
    if has("find-again") != has("find-previous") {
        say("Find Again and Find Previous come together (Menu::find_items)".to_owned());
    }
    // Every item with keys is in the keyboard profile's table
    // (`olo_protocol::app_keys`): one that isn't can't be given other
    // keys in Preferences, isn't on the shortcuts sheet, and keeps its
    // keys whatever the profile (⌘ on a Windows profile). Phone's and
    // Weather's menus had seven such each, said only in a dev build's
    // log (2026-11-20).
    // (Asked of a program that has said which app it is: the layout
    // lint draws windows with no app round them, whose own keys nothing
    // could look up; the live lint and `tsession review` ask the app.)
    let app = !olo_kit_base::keys::app_id().is_empty();
    for menu in menus.iter().filter(|_| app) {
        for a in actions(menu) {
            if a.shortcut.is_some() && !in_profile(&a.command) {
                say(format!("{} ▸ {}: its keys aren’t in the keyboard profile (olo_protocol::app_keys, command “{}”)", menu.title, a.label, a.command));
            }
        }
    }
    // Their submenus, as every menu's groups are (HACKING, "Menus in
    // groups").
    for menu in menus {
        for text in crate::menu::review_groups(menu) {
            say(text);
        }
    }
    // No two of a window's items pressed with the same keys.
    let mut seen: Vec<(&str, &str)> = Vec::new();
    for menu in menus {
        for a in actions(menu).into_iter().filter(|a| a.enabled) {
            let Some(keys) = a.keys.as_ref().map(|k| k.as_ref()).filter(|_| a.shortcut.is_some()) else { continue };
            match seen.iter().find(|(k, _)| *k == keys) {
                Some((_, other)) if *other != a.label.as_ref() => say(format!("{keys} is both {other} and {}", a.label)),
                Some(_) => {}
                None => seen.push((keys, a.label.as_ref())),
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn standard() -> Vec<Menu> {
        vec![
            Menu::new("File").app_items(&["sound"]).item("New", "new").key("n").close_quit(),
            Menu::new("Edit").item("Undo", "undo").key("z").item("Copy", "copy").key("c").item("Find…", "find").key("f"),
            Menu::new("View").item("Zoom In", "zoom-in"),
        ]
    }

    #[test]
    fn a_standard_bar_is_clean() {
        let mut menus = standard();
        crate::menu::resolve(&mut menus, false);
        assert_eq!(review(&menus), Vec::<(String, String)>::new());
    }

    #[test]
    fn settings_say_their_panel() {
        assert_eq!(settings_label("sound"), "Sound Settings…");
        assert_eq!(settings_label("security/Passwords"), "Security Settings…");
        // (A plural name before "Settings" goes singular.)
        assert_eq!(settings_label("notifications"), "Notification Settings…");
        assert_eq!(settings_english("windows"), "Window Settings…");
        assert_eq!(settings_english("default-apps"), "Default App Settings…");
    }

    /// A window's own ⌘, (`app-settings:PANEL`) is in the keyboard
    /// profile as its menu looks it up, as the review asks of every item
    /// with keys (the live lint, 2026-11-29: by its command alone, every
    /// app's first settings item said its keys weren't there).
    #[test]
    fn a_windows_settings_item_is_in_the_keyboard_profile() {
        assert!(in_profile(&settings_command("performance")), "a window's own first panel");
        assert!(in_profile(SETTINGS) && in_profile("copy"));
        assert!(!in_profile("no-such-command"));
    }

    /// The first menu's settings: the first with ⌘, (its command the
    /// kit's, opening its panel), any other as it was; Keyboard
    /// Shortcuts… ends as a command opening a window does.
    #[test]
    fn the_first_settings_item_has_the_settings_key() {
        let mut menus = vec![Menu::new("File").app_items(&["sound", "notifications"]).close_quit()];
        crate::menu::resolve(&mut menus, false);
        let items: Vec<&crate::menu::Action> = menus[0].items.iter().filter_map(|i| if let MenuItem::Action(a) = i { Some(a) } else { None }).collect();
        let first = items.iter().find(|a| settings_target(&a.command).is_some()).expect("the first settings item");
        assert_eq!(first.english, "Sound Settings…");
        assert!(first.shortcut.is_some_and(|s| s.key == crate::keys::evdev(",")), "{:?}", first.shortcut);
        assert!(first.keys.as_ref().is_some_and(|k| k.ends_with(',')), "{:?}", first.keys);
        let second = items.iter().find(|a| a.command == "pref:notifications").expect("the second");
        assert!(second.shortcut.is_none() && second.english == "Notification Settings…");
        // Each window's first item opens its own panel: one menu made
        // after another names its own, not the other's.
        assert_eq!(settings_target(&first.command), Some("sound"));
        let mut other = vec![Menu::new("File").app_items(&["notifications"]).close_quit()];
        crate::menu::resolve(&mut other, false);
        let others: Vec<&crate::menu::Action> = other[0].items.iter().filter_map(|i| if let MenuItem::Action(a) = i { Some(a) } else { None }).collect();
        let theirs = others.iter().find(|a| settings_target(&a.command).is_some()).expect("its first settings item");
        assert_eq!((settings_target(&theirs.command), settings_target(&first.command)), (Some("notifications"), Some("sound")));
        assert!(theirs.shortcut.is_some_and(|s| s.key == crate::keys::evdev(",")), "{:?}", theirs.shortcut);
        let shortcuts = items.iter().find(|a| a.command == SHORTCUTS).expect("Keyboard Shortcuts…");
        assert_eq!((shortcuts.label.as_ref(), shortcuts.english.as_ref()), ("Keyboard Shortcuts…", "Keyboard Shortcuts…"));
        assert_eq!(review(&menus), Vec::<(String, String)>::new());
    }

    #[test]
    fn what_it_finds() {
        let menus = vec![
            Menu::new("File").item("New", "new").item("Find", "find").item("Close", "close").item("Print…", "print"),
            Menu::new("View").item("Copy", "copy").item("Sound Preferences…", "pref:sound"),
        ];
        let found: Vec<String> = review(&menus).into_iter().map(|(_, t)| t).collect();
        assert!(found.iter().any(|t| t.contains("About isn't its first")), "{found:?}");
        assert!(found.iter().any(|t| t.contains("Quit isn't its last")), "{found:?}");
        assert!(found.iter().any(|t| t == "File ▸ Find: belongs in Edit"), "{found:?}");
        assert!(found.iter().any(|t| t == "File ▸ Find: say “Find…”"), "{found:?}");
        assert!(found.iter().any(|t| t == "View ▸ Copy: belongs in Edit"), "{found:?}");
        assert!(found.iter().any(|t| t.contains("settings go in the first menu")), "{found:?}");
        assert!(found.iter().any(|t| t.contains("a settings item says")), "{found:?}");
    }

    #[test]
    fn the_same_keys_twice() {
        let mut menus = vec![Menu::new("File").app_items(&[]).item("Rescan", "rescan").key("r").close_quit(), Menu::new("Image").item("Rotate Right", "rotate-right").key("r")];
        crate::menu::resolve(&mut menus, false);
        let found: Vec<String> = review(&menus).into_iter().map(|(_, t)| t).collect();
        assert!(found.iter().any(|t| t.contains("is both Rescan and Rotate Right")), "{found:?}");
    }
}
