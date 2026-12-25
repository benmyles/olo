//! Platform-independent traits and structured types for GUI windowing,
//! clipboard, GPU selection/render nodes, hardware video decoding, screen
//! capture, and compositor hardware host backends.
//!
//! Zero Wayland, DRM, GBM, VAAPI, udev, libinput, or AppKit dependencies.

pub use olo_pal_core_api::{PalError, PalResult};

pub mod graphics {
    use std::path::PathBuf;
    use serde::{Deserialize, Serialize};
    use crate::PalResult;

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct BootGpuInfo {
        pub pci_id: String,
        pub vendor_id: u16,
        pub device_id: u16,
        pub render_node: Option<PathBuf>,
        pub card_node: Option<PathBuf>,
        pub is_nvidia: bool,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
    pub enum HwCodecKind {
        H264,
        Hevc,
        Vp9,
        Av1,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct HwDecoderCaps {
        pub device_node: PathBuf,
        pub vendor_id: u16,
        pub supported_codecs: Vec<HwCodecKind>,
    }

    /// Stateless GPU discovery, discrete-GPU sleep env hints, and EGL vendor selection (ZST).
    pub trait GpuSelector {
        fn boot_gpu() -> PalResult<Option<BootGpuInfo>>;
        fn nvidia_beside_another() -> bool;
        fn nvidia_drives_no_displays() -> bool;
        fn mesa_egl_vendor_file() -> Option<PathBuf>;
        fn render_nodes() -> PalResult<Vec<PathBuf>>;
        fn is_nvidia_render_node(node: &std::path::Path) -> bool;
        fn nvidia_compute_usable() -> Result<(), String>;
    }

    /// Stateless hardware video decoder discovery (ZST).
    pub trait HwVideoDecoderProvider {
        fn discover_decoders() -> PalResult<Vec<HwDecoderCaps>>;
    }
}

pub mod windowing {
    use serde::{Deserialize, Serialize};
    use crate::PalResult;

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ClipboardItem {
        pub mime_type: String,
        pub bytes: Vec<u8>,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub enum DisplayServerKind {
        Wayland,
        Headless,
        Native,
    }

    pub trait ClipboardBackend {
        fn read(mime_types: &[&str]) -> PalResult<Option<ClipboardItem>>;
        fn write(items: &[ClipboardItem]) -> PalResult<()>;
    }

    pub trait DisplayEnvironment {
        fn kind() -> DisplayServerKind;
        fn display_name() -> Option<String>;
        fn keyboard_layout() -> PalResult<Option<String>>;
    }
}

pub mod compositor {
    use serde::{Deserialize, Serialize};
    use crate::PalResult;

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub struct OutputMode {
        pub width_px: u32,
        pub height_px: u32,
        pub refresh_mhz: u32,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct OutputDescriptor {
        pub connector: String,
        pub connected: bool,
        pub enabled: bool,
        pub modes: Vec<OutputMode>,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub enum InputDeviceKind {
        Keyboard,
        Pointer,
        Touchpad,
        Touchscreen,
        TabletSwitch,
        PowerButton,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct InputDeviceDescriptor {
        pub name: String,
        pub kind: InputDeviceKind,
        pub is_builtin: bool,
        pub vendor_id: u16,
        pub product_id: u16,
    }

    /// Hardware output & input discovery contract for `app_server` (ZST).
    pub trait CompositorHostBackend {
        fn list_outputs() -> PalResult<Vec<OutputDescriptor>>;
        fn has_tablet_mode_switch() -> PalResult<bool>;
        fn dpcd_backlight_enabled() -> bool;
        fn is_thinkpad() -> bool;
    }
}
