//! What Olo needs installed from Fedora's own repositories to run: what
//! its programs link or open (dlopen), the services a session talks to,
//! and the fonts it doesn't carry. The Installer installs those missing
//! (through PackageKit); Olo Doctor says when one is missing on a
//! computer Olo is on, and installs it (`checks::needed_packages`).
//!
//! Checked against a minimal Fedora 45 (2026-11-15: a `@core` install,
//! no desktop): it lacked Wayland's server library, which app_server
//! opens as it starts (Smithay's `Display::new`: "NoWaylandLib"); every
//! Workstation has it, so the list never named it. Each library Olo's
//! programs name to open is on this list, or comes with something on it,
//! or is a GPU maker's own (NVIDIA's) or a toolkit's looked for only to
//! know it.

/// The packages, by name.
pub const PACKAGES: &[&str] = &[
    "libwayland-server",
    "libwayland-client",
    "mesa-dri-drivers",
    "mesa-vulkan-drivers",
    "vulkan-loader",
    "mesa-libEGL",
    "mesa-libgbm",
    "libseat",
    "libdisplay-info",
    "libinput",
    "libwacom",
    "pixman",
    "lua-libs",
    "libgudev",
    // (Linked by olo-nvidia and the system kit, through olo-kmod. Every
    // Fedora has it with `kmod`; a plain Fedora 45 container doesn't, and
    // the release's library check failed on it, 2026-11-30.)
    "kmod-libs",
    "pipewire",
    "pipewire-libs",
    "wireplumber",
    "xdg-desktop-portal",
    "polkit",
    "NetworkManager",
    "bluez",
    "upower",
    "accountsservice",
    "google-noto-sans-cjk-vf-fonts",
];

/// The same packages as Ubuntu 26.04 names them, by Fedora's name: what
/// the `olo` .deb depends on (crates/deb), and what Doctor checks there
/// (`checks::needed_packages_ubuntu`). One Fedora package can be several
/// of Ubuntu's.
pub const UBUNTU: &[(&str, &[&str])] = &[
    ("libwayland-server", &["libwayland-server0"]),
    ("libwayland-client", &["libwayland-client0"]),
    ("mesa-dri-drivers", &["libgl1-mesa-dri"]),
    ("mesa-vulkan-drivers", &["mesa-vulkan-drivers"]),
    ("vulkan-loader", &["libvulkan1"]),
    ("mesa-libEGL", &["libegl1", "libegl-mesa0"]),
    ("mesa-libgbm", &["libgbm1"]),
    ("libseat", &["libseat1"]),
    ("libdisplay-info", &["libdisplay-info3"]),
    ("libinput", &["libinput10"]),
    ("libwacom", &["libwacom9"]),
    ("pixman", &["libpixman-1-0"]),
    ("lua-libs", &["liblua5.4-0"]),
    ("libgudev", &["libgudev-1.0-0"]),
    ("kmod-libs", &["libkmod2"]),
    ("pipewire", &["pipewire"]),
    ("pipewire-libs", &["libpipewire-0.3-0t64"]),
    ("wireplumber", &["wireplumber"]),
    ("xdg-desktop-portal", &["xdg-desktop-portal"]),
    ("polkit", &["polkitd"]),
    ("NetworkManager", &["network-manager"]),
    ("bluez", &["bluez"]),
    ("upower", &["upower"]),
    ("accountsservice", &["accountsservice"]),
    ("google-noto-sans-cjk-vf-fonts", &["fonts-noto-cjk"]),
];

/// What Olo's programs link that every Fedora desktop has, so `PACKAGES`
/// doesn't name it, and a minimal Ubuntu doesn't: found by `ldd` on every
/// program, installed from the package in a clean Ubuntu 26.04
/// (2026-12-10: 41 programs, `olo-app-server` among them, wanted
/// `libxkbcommon.so.0`).
pub const UBUNTU_ONLY: &[&str] = &["libxkbcommon0"];

/// Every package Olo needs on Ubuntu 26.04, by Ubuntu's names.
pub fn ubuntu_packages() -> impl Iterator<Item = &'static str> {
    UBUNTU.iter().flat_map(|(_, names)| names.iter().copied()).chain(UBUNTU_ONLY.iter().copied())
}
