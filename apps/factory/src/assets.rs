//! Self-contained bundled fonts & SVG icons for standalone single-binary
//! `olo-factory` releases on any Linux Wayland x86_64 desktop and macOS ARM64.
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
    ("agent-factory", include_bytes!("../../../data/icons/svg/agent-factory.svg")),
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
];

/// Register all embedded fonts and SVG icons for standalone operation.
pub fn register_bundled() {
    olo_xdg::register_embedded_fonts(BUNDLED_FONTS);
    olo_xdg::register_embedded_icons(BUNDLED_ICONS);
}
