//! Self-contained bundled fonts & SVG icons for standalone single-binary
//! `olo-armada` releases on any Linux Wayland x86_64 desktop and macOS ARM64.
//!
//! Registered once at startup into `olo_xdg`, so typography and icons are
//! pixel-identical even with zero `/usr/share/olo` files on disk.

static BUNDLED_FONTS: &[&[u8]] = &[
    include_bytes!("../../../data/fonts/NotoSans[wght].ttf"),
    include_bytes!("../../../data/fonts/NotoSansMono[wght].ttf"),
    include_bytes!("../../../data/fonts/NotoSansSymbols[wght].ttf"),
    include_bytes!("../../../data/fonts/NotoSansSymbols2-Regular.ttf"),
];

static BUNDLED_ICONS: &[(&str, &[u8])] = &[
    ("agent-armada", include_bytes!("../../../data/icons/svg/agent-armada.svg")),
    ("terminal", include_bytes!("../../../data/icons/svg/terminal.svg")),
    ("passwords", include_bytes!("../../../data/icons/svg/passwords.svg")),
    ("activity", include_bytes!("../../../data/icons/svg/activity.svg")),
    ("network", include_bytes!("../../../data/icons/svg/network.svg")),
    ("warning", include_bytes!("../../../data/icons/svg/warning.svg")),
    ("stop", include_bytes!("../../../data/icons/svg/stop.svg")),
    ("key", include_bytes!("../../../data/icons/svg/key.svg")),
    ("folder", include_bytes!("../../../data/icons/svg/folder.svg")),
    ("preferences", include_bytes!("../../../data/icons/svg/preferences.svg")),
    ("screenshot", include_bytes!("../../../data/icons/svg/screenshot.svg")),
    // (Activity's kinds: a file, a pin, what wants the person, a job; and its empty wells'.)
    ("archive", include_bytes!("../../../data/icons/svg/archive.svg")),
    ("document", include_bytes!("../../../data/icons/svg/document.svg")),
    ("page-view", include_bytes!("../../../data/icons/svg/page-view.svg")),
    ("notifications", include_bytes!("../../../data/icons/svg/notifications.svg")),
    ("process", include_bytes!("../../../data/icons/svg/process.svg")),
];

/// Register all embedded fonts and SVG icons for standalone operation.
pub fn register_bundled() {
    olo_xdg::register_embedded_fonts(BUNDLED_FONTS);
    olo_xdg::register_embedded_icons(BUNDLED_ICONS);
}
