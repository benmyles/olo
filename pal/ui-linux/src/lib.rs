//! Linux implementation of `olo-pal-ui-api` (DRM/PCI GPU selection,
//! `/dev/dri/renderD*`, EGL vendor discovery, DRM connectors, input/DMI quirks).

#![cfg(target_os = "linux")]

use olo_pal_core_api::PalError;

fn unsupported<T>(feature: &'static str) -> olo_pal_core_api::PalResult<T> {
    Err(PalError::Unsupported(feature))
}

pub mod graphics {
    use std::{fs, path::{Path, PathBuf}};
    use olo_pal_core_api::PalResult;
    use olo_pal_ui_api::graphics::{
        BootGpuInfo, GpuSelector as GpuSelectorTrait, HwDecoderCaps,
        HwVideoDecoderProvider as HwVideoDecoderProviderTrait,
    };

    fn read_str(path: impl AsRef<Path>) -> Option<String> {
        fs::read_to_string(path).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
    }

    fn read_hex_u16(path: &Path) -> Option<u16> {
        let s = read_str(path)?;
        u16::from_str_radix(s.trim_start_matches("0x").trim_start_matches("0X"), 16).ok()
    }

    fn render_node_for(pci_dir: &Path) -> Option<PathBuf> {
        let drm = pci_dir.join("drm");
        fs::read_dir(drm).ok()?.flatten().find_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.starts_with("renderD").then(|| PathBuf::from("/dev/dri").join(name))
        })
    }

    fn card_node_for(pci_dir: &Path) -> Option<PathBuf> {
        let drm = pci_dir.join("drm");
        fs::read_dir(drm).ok()?.flatten().find_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            (name.starts_with("card") && !name.contains('-')).then(|| PathBuf::from("/dev/dri").join(name))
        })
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct GpuSelector;

    impl GpuSelectorTrait for GpuSelector {
        fn boot_gpu() -> PalResult<Option<BootGpuInfo>> {
            let Ok(rd) = fs::read_dir("/sys/bus/pci/devices") else { return Ok(None) };
            let mut fallback = None;
            for entry in rd.flatten() {
                let dir = entry.path();
                if !read_str(dir.join("class")).is_some_and(|c| c.starts_with("0x03")) {
                    continue;
                }
                let Some(vendor_id) = read_hex_u16(&dir.join("vendor")) else { continue };
                let device_id = read_hex_u16(&dir.join("device")).unwrap_or(0);
                let info = BootGpuInfo {
                    pci_id: entry.file_name().to_string_lossy().into_owned(),
                    vendor_id,
                    device_id,
                    render_node: render_node_for(&dir),
                    card_node: card_node_for(&dir),
                    is_nvidia: vendor_id == 0x10de,
                };
                if read_str(dir.join("boot_vga")).as_deref() == Some("1") {
                    return Ok(Some(info));
                }
                if fallback.is_none() {
                    fallback = Some(info);
                }
            }
            Ok(fallback)
        }

        fn nvidia_beside_another() -> bool {
            let Ok(Some(boot)) = Self::boot_gpu() else { return false };
            if boot.is_nvidia || boot.vendor_id == 0 || boot.render_node.is_none() {
                return false;
            }
            fs::read_dir("/sys/bus/pci/devices").into_iter().flatten().flatten().any(|e| {
                let d = e.path();
                read_str(d.join("class")).is_some_and(|c| c.starts_with("0x03"))
                    && read_hex_u16(&d.join("vendor")) == Some(0x10de)
            })
        }

        fn nvidia_drives_no_displays() -> bool {
            let Ok(rd) = fs::read_dir("/sys/bus/pci/devices") else { return false };
            let mut cards = 0usize;
            for entry in rd.flatten() {
                let dir = entry.path();
                if !read_str(dir.join("class")).is_some_and(|c| c.starts_with("0x03"))
                    || read_hex_u16(&dir.join("vendor")) != Some(0x10de)
                {
                    continue;
                }
                let Ok(drm) = fs::read_dir(dir.join("drm")) else { return false };
                let mut found_card = false;
                for d in drm.flatten() {
                    let name = d.file_name().to_string_lossy().into_owned();
                    if name.starts_with("card") && !name.contains('-') {
                        found_card = true;
                        let prefix = format!("{name}-");
                        let has_connector = fs::read_dir("/sys/class/drm")
                            .into_iter()
                            .flatten()
                            .flatten()
                            .any(|c| c.file_name().to_string_lossy().starts_with(&prefix));
                        if has_connector {
                            return false;
                        }
                    }
                }
                if !found_card {
                    return false;
                }
                cards += 1;
            }
            cards > 0
        }

        fn mesa_egl_vendor_file() -> Option<PathBuf> {
            ["/etc/glvnd/egl_vendor.d/50_mesa.json", "/usr/share/glvnd/egl_vendor.d/50_mesa.json"]
                .iter()
                .map(PathBuf::from)
                .find(|p| p.is_file())
        }

        fn render_nodes() -> PalResult<Vec<PathBuf>> {
            let mut out = Vec::new();
            let Ok(rd) = fs::read_dir("/dev/dri") else { return Ok(out) };
            for entry in rd.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with("renderD") {
                    out.push(entry.path());
                }
            }
            out.sort();
            Ok(out)
        }

        fn is_nvidia_render_node(node: &Path) -> bool {
            let Some(name) = node.file_name().and_then(|n| n.to_str()) else { return false };
            read_str(Path::new("/sys/class/drm").join(name).join("device/vendor")).as_deref() == Some("0x10de")
        }

        fn nvidia_compute_usable() -> Result<(), String> {
            let read = |p: PathBuf| fs::read_to_string(p).unwrap_or_default().trim().to_owned();
            for module in ["nvidia_drm", "nvidia_modeset", "nvidia_uvm", "nvidia_peermem", "nvidia"] {
                if read(Path::new("/sys/module").join(module).join("initstate")) == "going" {
                    return Err("NVIDIA's driver is being unloaded".into());
                }
            }
            let mut cards = 0;
            for dir in fs::read_dir("/sys/bus/pci/devices").into_iter().flatten().flatten().map(|e| e.path()) {
                if read(dir.join("vendor")) != "0x10de" || !read(dir.join("class")).starts_with("0x03") {
                    continue;
                }
                if !fs::read_link(dir.join("driver")).is_ok_and(|l| l.file_name().is_some_and(|n| n == "nvidia")) {
                    continue;
                }
                if read(dir.join("power/runtime_status")) == "error" {
                    return Err("NVIDIA's graphics card stopped answering (its power management failed): restarting the computer starts it again".into());
                }
                cards += 1;
            }
            if cards == 0 {
                return Err("no NVIDIA graphics card with its driver here".into());
            }
            Ok(())
        }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct HwVideoDecoderProvider;

    impl HwVideoDecoderProviderTrait for HwVideoDecoderProvider {
        fn discover_decoders() -> PalResult<Vec<HwDecoderCaps>> {
            let mut out = Vec::new();
            for node in GpuSelector::render_nodes()? {
                let name = node.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let vendor_id = read_hex_u16(&Path::new("/sys/class/drm").join(&name).join("device/vendor")).unwrap_or(0);
                out.push(HwDecoderCaps { device_node: node, vendor_id, supported_codecs: Vec::new() });
            }
            Ok(out)
        }
    }
}

pub mod windowing {
    use olo_pal_core_api::PalResult;
    use olo_pal_ui_api::windowing::{
        ClipboardBackend as ClipboardBackendTrait, ClipboardItem,
        DisplayEnvironment as DisplayEnvironmentTrait, DisplayServerKind,
    };
    use crate::unsupported;

    #[derive(Debug, Default, Clone, Copy)]
    pub struct ClipboardBackend;
    impl ClipboardBackendTrait for ClipboardBackend {
        fn read(_mime_types: &[&str]) -> PalResult<Option<ClipboardItem>> { unsupported("ui::windowing::ClipboardBackend::read") }
        fn write(_items: &[ClipboardItem]) -> PalResult<()> { unsupported("ui::windowing::ClipboardBackend::write") }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct DisplayEnvironment;
    impl DisplayEnvironmentTrait for DisplayEnvironment {
        fn kind() -> DisplayServerKind {
            if std::env::var_os("WAYLAND_DISPLAY").is_some() {
                DisplayServerKind::Wayland
            } else {
                DisplayServerKind::Headless
            }
        }
        fn display_name() -> Option<String> {
            std::env::var("WAYLAND_DISPLAY").ok().filter(|s| !s.is_empty())
        }
        fn keyboard_layout() -> PalResult<Option<String>> {
            Ok(std::env::var("XKB_DEFAULT_LAYOUT").ok().filter(|s| !s.is_empty()))
        }
    }
}

pub mod compositor {
    use std::fs;
    use olo_pal_core_api::PalResult;
    use olo_pal_ui_api::compositor::{
        CompositorHostBackend as CompositorHostBackendTrait, OutputDescriptor,
    };

    #[derive(Debug, Default, Clone, Copy)]
    pub struct CompositorHostBackend;

    impl CompositorHostBackendTrait for CompositorHostBackend {
        fn list_outputs() -> PalResult<Vec<OutputDescriptor>> {
            let mut out = Vec::new();
            let Ok(rd) = fs::read_dir("/sys/class/drm") else { return Ok(out) };
            for entry in rd.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let Some((_, connector)) = name.split_once('-') else { continue };
                let dir = entry.path();
                let connected = fs::read_to_string(dir.join("status")).is_ok_and(|s| s.trim() == "connected");
                let enabled = fs::read_to_string(dir.join("enabled")).is_ok_and(|s| s.trim() == "enabled");
                out.push(OutputDescriptor {
                    connector: connector.to_owned(),
                    connected,
                    enabled,
                    modes: Vec::new(),
                });
            }
            out.sort_by(|a, b| a.connector.cmp(&b.connector));
            Ok(out)
        }

        fn has_tablet_mode_switch() -> PalResult<bool> {
            let Ok(text) = fs::read_to_string("/proc/bus/input/devices") else { return Ok(false) };
            for block in text.split("\n\n") {
                for line in block.lines() {
                    if let Some(hex) = line.strip_prefix("B: SW=") {
                        let low = hex.split_whitespace().last().unwrap_or("0");
                        if u64::from_str_radix(low, 16).is_ok_and(|bits| (bits & (1 << 1)) != 0) {
                            return Ok(true);
                        }
                    }
                }
            }
            Ok(false)
        }

        fn dpcd_backlight_enabled() -> bool {
            fs::read_to_string("/proc/cmdline")
                .is_ok_and(|c| c.split_whitespace().any(|a| a == "xe.enable_dpcd_backlight=3" || a == "i915.enable_dpcd_backlight=3"))
        }

        fn is_thinkpad() -> bool {
            fs::read_to_string("/sys/class/dmi/id/product_version")
                .is_ok_and(|s| s.contains("ThinkPad"))
        }
    }
}
