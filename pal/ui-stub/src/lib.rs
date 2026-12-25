//! Fallback `Unsupported` backend for `olo-pal-ui-api`. Zero OS dependencies.

use olo_pal_core_api::{PalError, PalResult};

fn unsupported<T>(feature: &'static str) -> PalResult<T> {
    Err(PalError::Unsupported(feature))
}

pub mod graphics {
    use std::path::PathBuf;
    use olo_pal_core_api::PalResult;
    use olo_pal_ui_api::graphics::{BootGpuInfo, HwDecoderCaps};

    #[derive(Debug, Default, Clone, Copy)]
    pub struct GpuSelector;
    impl olo_pal_ui_api::graphics::GpuSelector for GpuSelector {
        fn boot_gpu() -> PalResult<Option<BootGpuInfo>> { Ok(None) }
        fn nvidia_beside_another() -> bool { false }
        fn nvidia_drives_no_displays() -> bool { false }
        fn mesa_egl_vendor_file() -> Option<PathBuf> { None }
        fn render_nodes() -> PalResult<Vec<PathBuf>> { Ok(Vec::new()) }
        fn is_nvidia_render_node(_node: &std::path::Path) -> bool { false }
        fn nvidia_compute_usable() -> Result<(), String> { Err("no NVIDIA graphics card on this platform".into()) }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct HwVideoDecoderProvider;
    impl olo_pal_ui_api::graphics::HwVideoDecoderProvider for HwVideoDecoderProvider {
        fn discover_decoders() -> PalResult<Vec<HwDecoderCaps>> { Ok(Vec::new()) }
    }
}

pub mod windowing {
    use olo_pal_core_api::PalResult;
    use olo_pal_ui_api::windowing::{ClipboardItem, DisplayServerKind};
    use crate::unsupported;

    #[derive(Debug, Default, Clone, Copy)]
    pub struct ClipboardBackend;
    impl olo_pal_ui_api::windowing::ClipboardBackend for ClipboardBackend {
        fn read(_mime_types: &[&str]) -> PalResult<Option<ClipboardItem>> { unsupported("ui::windowing::ClipboardBackend::read") }
        fn write(_items: &[ClipboardItem]) -> PalResult<()> { unsupported("ui::windowing::ClipboardBackend::write") }
    }

    #[derive(Debug, Default, Clone, Copy)]
    pub struct DisplayEnvironment;
    impl olo_pal_ui_api::windowing::DisplayEnvironment for DisplayEnvironment {
        fn kind() -> DisplayServerKind { DisplayServerKind::Headless }
        fn display_name() -> Option<String> { None }
        fn keyboard_layout() -> PalResult<Option<String>> { Ok(None) }
    }
}

pub mod compositor {
    use olo_pal_core_api::PalResult;
    use olo_pal_ui_api::compositor::OutputDescriptor;

    #[derive(Debug, Default, Clone, Copy)]
    pub struct CompositorHostBackend;
    impl olo_pal_ui_api::compositor::CompositorHostBackend for CompositorHostBackend {
        fn list_outputs() -> PalResult<Vec<OutputDescriptor>> { Ok(Vec::new()) }
        fn has_tablet_mode_switch() -> PalResult<bool> { Ok(false) }
        fn dpcd_backlight_enabled() -> bool { false }
        fn is_thinkpad() -> bool { false }
    }
}
