//! The GPU the computer started on, read from sysfs alone (a GPU asleep
//! stays asleep). Olo's apps draw with it (blade's `direct`), NVIDIA's
//! driver is kept out of what Olo starts when it is another GPU
//! (`olo_kit_base::gpu`), and Doctor and the GPU lists name it first.
//!
//! The kernel's `boot_vga` says which card the firmware showed its
//! screen on, but only for a card whose PCI class is VGA (`0x0300`).
//! Many laptops' integrated GPUs aren't: AMD's Radeon 890M is a
//! "Display controller" (`0x0380`) and has no `boot_vga` at all, while
//! the NVIDIA card beside it says `0`. Where no card says `1`, the GPU
//! is the one with the laptop's own panel connected, or else the only
//! one that isn't NVIDIA's (2026-12-11: every kit app on such a laptop
//! drew with Mesa's software renderer, 46 threads and about a core
//! each, because none was known).

use std::path::{Path, PathBuf};

/// NVIDIA's PCI vendor id.
pub const NVIDIA: u16 = 0x10de;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gpu {
    /// Its device folder in sysfs, resolved ("/sys/devices/pci0000:00/…/0000:c5:00.0").
    pub device: PathBuf,
    /// Its PCI vendor id: 0 for a GPU that isn't on PCI.
    pub vendor: u16,
    /// Its kernel driver ("amdgpu", "xe", "nvidia"), if one is bound.
    pub driver: Option<String>,
}

impl Gpu {
    pub fn is_nvidia(&self) -> bool {
        self.vendor == NVIDIA || self.driver.as_deref() == Some("nvidia")
    }

    /// Its render node ("/dev/dri/renderD129"), if its driver made one.
    pub fn render_node(&self) -> Option<PathBuf> {
        std::fs::read_dir(self.device.join("drm"))
            .ok()?
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .find(|n| n.strip_prefix("renderD").is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit())))
            .map(|n| Path::new("/dev/dri").join(n))
    }

    /// Whether `device` (a sysfs device folder, by any of its paths) is this GPU.
    pub fn is(&self, device: &Path) -> bool {
        device.canonicalize().is_ok_and(|d| d == self.device)
    }
}

struct Candidate {
    gpu: Gpu,
    /// What its `boot_vga` says: None where it has none.
    boot_vga: Option<bool>,
    /// It has a DRM card: something draws or shows with it.
    card: bool,
    /// The computer's own panel (eDP, LVDS, DSI) is connected to it.
    panel: bool,
}

/// The GPU the computer started on, under `sys` (a `/sys`). In order:
/// the one card that says so (`boot_vga`); the only card there is; and
/// of the cards that can't say (no `boot_vga`; one that says `0` is
/// known not to be it), the only one, the one the computer's own panel
/// is connected to, or the only one that isn't NVIDIA's. None where
/// that leaves a guess between two, or two cards both say so.
pub fn started_on(sys: &Path) -> Option<Gpu> {
    let all = candidates(sys);
    let mut says = all.iter().filter(|c| c.boot_vga == Some(true));
    match (says.next(), says.next()) {
        (Some(c), None) => return Some(c.gpu.clone()),
        (Some(_), Some(_)) => return None,
        _ => {}
    }
    let cards: Vec<&Candidate> = all.iter().filter(|c| c.card).collect();
    let only = |of: &mut dyn Iterator<Item = &&Candidate>| match (of.next(), of.next()) {
        (Some(c), None) => Some(c.gpu.clone()),
        _ => None,
    };
    if let Some(gpu) = only(&mut cards.iter()) {
        return Some(gpu);
    }
    let cards: Vec<&Candidate> = cards.into_iter().filter(|c| c.boot_vga.is_none()).collect();
    only(&mut cards.iter()).or_else(|| only(&mut cards.iter().filter(|c| c.panel))).or_else(|| only(&mut cards.iter().filter(|c| !c.gpu.is_nvidia())))
}

/// Every display device: PCI's (class `0x03`), with a DRM card or not,
/// and every other device with a DRM card (an SoC's GPU), each once.
fn candidates(sys: &Path) -> Vec<Candidate> {
    let read = |p: PathBuf| std::fs::read_to_string(p).ok();
    let mut devices: Vec<PathBuf> = Vec::new();
    for entry in std::fs::read_dir(sys.join("bus/pci/devices")).into_iter().flatten().flatten() {
        if read(entry.path().join("class")).is_some_and(|c| c.trim().starts_with("0x03")) {
            devices.extend(entry.path().canonicalize());
        }
    }
    for entry in std::fs::read_dir(sys.join("class/drm")).into_iter().flatten().flatten() {
        let name = entry.file_name();
        // ("card0", not "card0-eDP-1", a connector.)
        if name.to_string_lossy().strip_prefix("card").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) {
            devices.extend(entry.path().join("device").canonicalize());
        }
    }
    devices.sort();
    devices.dedup();
    let class_drm: Vec<PathBuf> = std::fs::read_dir(sys.join("class/drm")).into_iter().flatten().flatten().filter_map(|e| e.path().join("device").canonicalize().ok()).collect();
    devices
        .into_iter()
        .map(|device| {
            let cards: Vec<PathBuf> = std::fs::read_dir(device.join("drm"))
                .into_iter()
                .flatten()
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().strip_prefix("card").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())))
                .map(|e| e.path())
                .collect();
            let panel = cards.iter().any(|card| {
                std::fs::read_dir(card).into_iter().flatten().flatten().any(|connector| {
                    let name = connector.file_name().to_string_lossy().into_owned();
                    let kind = name.split('-').nth(1).unwrap_or_default();
                    matches!(kind, "eDP" | "LVDS" | "DSI") && read(connector.path().join("status")).is_some_and(|s| s.trim() == "connected")
                })
            });
            let vendor = read(device.join("vendor")).and_then(|v| u16::from_str_radix(v.trim().trim_start_matches("0x"), 16).ok()).unwrap_or(0);
            let driver = std::fs::read_link(device.join("driver")).ok().and_then(|d| d.file_name().map(|n| n.to_string_lossy().into_owned()));
            let boot_vga = read(device.join("boot_vga")).map(|b| b.trim() == "1");
            let card = !cards.is_empty() || class_drm.contains(&device);
            Candidate { gpu: Gpu { device, vendor, driver }, boot_vga, card, panel }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Sys(PathBuf);

    impl Sys {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("olo-boot-gpu-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("bus/pci/devices")).unwrap();
            Sys(dir)
        }

        /// A PCI GPU: its class, vendor, driver, `boot_vga` (None: no
        /// such file), its DRM card's number and connectors with their status.
        #[allow(clippy::too_many_arguments)]
        fn gpu(&self, address: &str, class: &str, vendor: &str, driver: &str, boot_vga: Option<&str>, card: u32, connectors: &[(&str, &str)]) -> PathBuf {
            let device = self.0.join("devices/pci0000:00").join(address);
            std::fs::create_dir_all(device.join(format!("drm/card{card}"))).unwrap();
            std::fs::create_dir_all(device.join(format!("drm/renderD{}", 128 + card))).unwrap();
            std::fs::write(device.join("class"), class).unwrap();
            std::fs::write(device.join("vendor"), vendor).unwrap();
            if let Some(b) = boot_vga {
                std::fs::write(device.join("boot_vga"), b).unwrap();
            }
            std::fs::create_dir_all(self.0.join("bus/pci/drivers").join(driver)).unwrap();
            std::os::unix::fs::symlink(self.0.join("bus/pci/drivers").join(driver), device.join("driver")).unwrap();
            std::os::unix::fs::symlink(&device, self.0.join("bus/pci/devices").join(address)).unwrap();
            for (name, status) in connectors {
                let c = device.join(format!("drm/card{card}/card{card}-{name}"));
                std::fs::create_dir_all(&c).unwrap();
                std::fs::write(c.join("status"), status).unwrap();
            }
            device.canonicalize().unwrap()
        }
    }

    impl Drop for Sys {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// This laptop (2026-12-11): an AMD Radeon 890M, a "Display
    /// controller" with no `boot_vga`, drives the panel; an RTX 4060
    /// beside it says `0`. The AMD GPU, not none (none sent every kit
    /// app to the software renderer).
    #[test]
    fn a_display_controller_with_no_boot_vga_driving_the_panel() {
        let sys = Sys::new("amd-nvidia");
        let nvidia = sys.gpu("0000:c4:00.0", "0x030000", "0x10de", "nvidia", Some("0\n"), 1, &[("HDMI-A-1", "disconnected\n")]);
        let amd = sys.gpu("0000:c5:00.0", "0x038000", "0x1002", "amdgpu", None, 2, &[("DP-1", "disconnected\n"), ("eDP-1", "connected\n")]);
        let gpu = started_on(&sys.0).unwrap();
        assert_eq!((gpu.device.as_path(), gpu.driver.as_deref(), gpu.is_nvidia()), (amd.as_path(), Some("amdgpu"), false));
        assert_eq!(gpu.render_node(), Some("/dev/dri/renderD130".into()));
        assert!(!gpu.is(&nvidia));
        // The lid closed and a monitor on NVIDIA's HDMI: still the only one that isn't NVIDIA's.
        std::fs::write(amd.join("drm/card2/card2-eDP-1/status"), "disconnected\n").unwrap();
        std::fs::write(nvidia.join("drm/card1/card1-HDMI-A-1/status"), "connected\n").unwrap();
        assert!(started_on(&sys.0).unwrap().is(&amd));
    }

    /// What `boot_vga` says wins; two that say it, or two cards with
    /// nothing to tell them apart, are never guessed between.
    #[test]
    fn boot_vga_first_and_never_a_guess() {
        let sys = Sys::new("vga");
        let intel = sys.gpu("0000:00:02.0", "0x030000", "0x8086", "xe", Some("1\n"), 0, &[("eDP-1", "connected\n")]);
        let nvidia = sys.gpu("0000:01:00.0", "0x030000", "0x10de", "nvidia", Some("0\n"), 1, &[]);
        assert!(started_on(&sys.0).unwrap().is(&intel));
        // A desktop whose firmware started on NVIDIA's card.
        std::fs::write(intel.join("boot_vga"), "0\n").unwrap();
        std::fs::write(nvidia.join("boot_vga"), "1\n").unwrap();
        assert!(started_on(&sys.0).unwrap().is(&nvidia));
        std::fs::write(intel.join("boot_vga"), "1\n").unwrap();
        assert_eq!(started_on(&sys.0), None);
        // Both say `0`: neither, though one isn't NVIDIA's and has the panel.
        std::fs::write(intel.join("boot_vga"), "0\n").unwrap();
        std::fs::write(nvidia.join("boot_vga"), "0\n").unwrap();
        assert_eq!(started_on(&sys.0), None);

        let sys = Sys::new("two-amd");
        sys.gpu("0000:03:00.0", "0x030000", "0x1002", "amdgpu", Some("0\n"), 0, &[("DP-1", "connected\n")]);
        sys.gpu("0000:04:00.0", "0x030000", "0x1002", "amdgpu", Some("0\n"), 1, &[("DP-2", "connected\n")]);
        assert_eq!(started_on(&sys.0), None);
    }
}
