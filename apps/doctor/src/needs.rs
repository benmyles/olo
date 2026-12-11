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

/// The same, by the names Arch Linux and the systems made from it
/// (CachyOS, EndeavourOS) give them, as the Installer installs them
/// there. No GPU's Vulkan driver: the system chose that for its hardware
/// (CachyOS's chwd; on Arch, its installation guide).
pub const ARCH_PACKAGES: &[&str] = &[
    "wayland",
    "mesa",
    "vulkan-icd-loader",
    "libglvnd",
    "seatd",
    "libdisplay-info",
    "libinput",
    "libwacom",
    "pixman",
    "lua",
    "libgudev",
    "kmod",
    "pipewire",
    "libpipewire",
    "wireplumber",
    "xdg-desktop-portal",
    "polkit",
    "networkmanager",
    "bluez",
    "upower",
    "accountsservice",
    "noto-fonts-cjk",
];
