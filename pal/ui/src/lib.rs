//! Platform-independent export layer for Olo's windowing, graphics, and
//! compositor PAL.
//!
//! Selects the active backend via `#[cfg(target_os)]` and wraps every backend
//! type in `#[repr(transparent)]` with private inner storage.

#[cfg(all(target_os = "linux", not(olo_pal_stub)))]
use olo_pal_ui_linux as backend;
#[cfg(not(all(target_os = "linux", not(olo_pal_stub))))]
use olo_pal_ui_stub as backend;

pub use olo_pal_core_api::{PalError, PalResult};

pub mod graphics {
    use std::path::PathBuf;
    use olo_pal_core_api::PalResult;
    pub use olo_pal_ui_api::graphics::{
        BootGpuInfo, GpuSelector as GpuSelectorTrait, HwCodecKind, HwDecoderCaps,
        HwVideoDecoderProvider as HwVideoDecoderProviderTrait,
    };
    use crate::backend::graphics as imp;

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct GpuSelector(imp::GpuSelector);
    impl GpuSelectorTrait for GpuSelector {
        #[inline] fn boot_gpu() -> PalResult<Option<BootGpuInfo>> { imp::GpuSelector::boot_gpu() }
        #[inline] fn nvidia_beside_another() -> bool { imp::GpuSelector::nvidia_beside_another() }
        #[inline] fn nvidia_drives_no_displays() -> bool { imp::GpuSelector::nvidia_drives_no_displays() }
        #[inline] fn mesa_egl_vendor_file() -> Option<PathBuf> { imp::GpuSelector::mesa_egl_vendor_file() }
        #[inline] fn render_nodes() -> PalResult<Vec<PathBuf>> { imp::GpuSelector::render_nodes() }
        #[inline] fn is_nvidia_render_node(node: &std::path::Path) -> bool { imp::GpuSelector::is_nvidia_render_node(node) }
        #[inline] fn nvidia_compute_usable() -> Result<(), String> { imp::GpuSelector::nvidia_compute_usable() }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct HwVideoDecoderProvider(imp::HwVideoDecoderProvider);
    impl HwVideoDecoderProviderTrait for HwVideoDecoderProvider {
        #[inline] fn discover_decoders() -> PalResult<Vec<HwDecoderCaps>> { imp::HwVideoDecoderProvider::discover_decoders() }
    }
}

pub mod windowing {
    use olo_pal_core_api::PalResult;
    pub use olo_pal_ui_api::windowing::{
        ClipboardBackend as ClipboardBackendTrait, ClipboardItem,
        DisplayEnvironment as DisplayEnvironmentTrait, DisplayServerKind,
    };
    use crate::backend::windowing as imp;

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct ClipboardBackend(imp::ClipboardBackend);
    impl ClipboardBackendTrait for ClipboardBackend {
        #[inline] fn read(mime_types: &[&str]) -> PalResult<Option<ClipboardItem>> { imp::ClipboardBackend::read(mime_types) }
        #[inline] fn write(items: &[ClipboardItem]) -> PalResult<()> { imp::ClipboardBackend::write(items) }
    }

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct DisplayEnvironment(imp::DisplayEnvironment);
    impl DisplayEnvironmentTrait for DisplayEnvironment {
        #[inline] fn kind() -> DisplayServerKind { imp::DisplayEnvironment::kind() }
        #[inline] fn display_name() -> Option<String> { imp::DisplayEnvironment::display_name() }
        #[inline] fn keyboard_layout() -> PalResult<Option<String>> { imp::DisplayEnvironment::keyboard_layout() }
    }
}

pub mod compositor {
    use olo_pal_core_api::PalResult;
    pub use olo_pal_ui_api::compositor::{
        CompositorHostBackend as CompositorHostBackendTrait, InputDeviceDescriptor,
        InputDeviceKind, OutputDescriptor, OutputMode,
    };
    use crate::backend::compositor as imp;

    #[repr(transparent)]
    #[derive(Debug, Default, Clone, Copy)]
    pub struct CompositorHostBackend(imp::CompositorHostBackend);
    impl CompositorHostBackendTrait for CompositorHostBackend {
        #[inline] fn list_outputs() -> PalResult<Vec<OutputDescriptor>> { imp::CompositorHostBackend::list_outputs() }
        #[inline] fn has_tablet_mode_switch() -> PalResult<bool> { imp::CompositorHostBackend::has_tablet_mode_switch() }
        #[inline] fn dpcd_backlight_enabled() -> bool { imp::CompositorHostBackend::dpcd_backlight_enabled() }
        #[inline] fn is_thinkpad() -> bool { imp::CompositorHostBackend::is_thinkpad() }
    }
}

#[cfg(test)]
mod tests {
    use super::{compositor::CompositorHostBackend, graphics::GpuSelector, windowing::DisplayEnvironment};

    #[test]
    fn ui_zst_wrappers_are_zero_sized() {
        assert_eq!(std::mem::size_of::<GpuSelector>(), 0);
        assert_eq!(std::mem::size_of::<DisplayEnvironment>(), 0);
        assert_eq!(std::mem::size_of::<CompositorHostBackend>(), 0);
    }
}
