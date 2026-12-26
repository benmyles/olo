//! Structured hardware discovery and sensor reading (power supplies,
//! backlights, LEDs, thermal/fan/power sensors, GPUs, block devices, radio
//! switches, ambient sensors, and fan control).
//!
//! Replaces direct `/sys/class/*` and `/sys/bus/*` traversal in platform-independent crates.

use std::{path::PathBuf, time::Duration};

use serde::{Deserialize, Serialize};

use crate::PalResult;

/// Battery charging state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BatteryState {
    Charging,
    Discharging,
    Full,
    NotCharging,
    Unknown,
}

/// Combined system battery snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BatteryInfo {
    pub percent: u32,
    pub state: BatteryState,
    pub mains_online: Option<bool>,
    pub time_to_empty: Option<Duration>,
    pub time_to_full: Option<Duration>,
    pub cycle_count: Option<u32>,
    pub health_percent: Option<u32>,
    pub charge_limit_percent: Option<u32>,
    pub power_watts: Option<f32>,
    pub energy_wh: Option<f32>,
    pub full_wh: Option<f32>,
    pub design_wh: Option<f32>,
    pub voltage_v: Option<f32>,
    pub model_name: Option<String>,
}

/// Opaque backlight identifier (never exposes sysfs paths).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BacklightId(pub String);

/// Backlight controller priority class.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum BacklightKind {
    Firmware,
    Platform,
    Raw,
    Keyboard,
}

/// Discovered display or keyboard backlight device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BacklightDevice {
    pub id: BacklightId,
    pub kind: BacklightKind,
    pub connector: Option<String>,
    pub is_builtin: bool,
    pub current: u32,
    pub max: u32,
}

/// Hardware sensor reading kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SensorKind {
    TemperatureCelsius,
    FanRpm,
    PowerWatts,
    VoltageVolts,
    CurrentAmps,
}

/// Single hardware sensor reading.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SensorReading {
    pub key: String,
    pub chip: String,
    pub label: String,
    pub kind: SensorKind,
    pub value: f64,
    pub critical_threshold: Option<f64>,
}

/// GPU vendor classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GpuVendor {
    Intel,
    Amd,
    Nvidia,
    Apple,
    Other(u16),
}

/// Runtime power state of a GPU device.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum GpuPowerState {
    Active,
    Suspended,
    #[default]
    Unknown,
}

/// Structured GPU hardware metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuDeviceInfo {
    pub id: String,
    pub name: String,
    pub vendor: GpuVendor,
    pub pci_vendor_id: u16,
    pub pci_device_id: u16,
    pub is_boot_gpu: bool,
    pub drives_displays: bool,
    pub power_state: GpuPowerState,
    pub card_node: Option<PathBuf>,
    pub render_node: Option<PathBuf>,
}

/// Point-in-time GPU load and memory sample.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GpuLoadSample {
    pub id: String,
    pub power_state: GpuPowerState,
    pub busy_percent: Option<f64>,
    pub vram_used_bytes: Option<u64>,
    pub vram_total_bytes: Option<u64>,
    pub temperature_celsius: Option<f64>,
    pub power_watts: Option<f64>,
}

/// Structured block device metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockDeviceInfo {
    pub name: String,
    pub model: Option<String>,
    pub size_bytes: u64,
    pub rotational: bool,
    pub removable: bool,
}

/// Wireless radio switch category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RfkillKind {
    Wifi,
    Bluetooth,
    Wwan,
    Other,
}

/// Radio soft/hard kill state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RfkillState {
    pub name: String,
    pub kind: RfkillKind,
    pub soft_blocked: bool,
    pub hard_blocked: bool,
}

/// Ambient light sensor sample in lux.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AmbientLight {
    pub lux: f64,
}

/// Accelerometer-derived orientation sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Orientation {
    Normal,
    BottomUp,
    LeftUp,
    RightUp,
}

/// Hardware fan control mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FanControlMode {
    Auto,
    Level(u8),
    FullSpeed,
}

/// Detailed hardware fan status.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FanStatus {
    pub rpm: Option<u32>,
    pub level: Option<String>,
    pub manual_control_enabled: bool,
}

/// Stateless power-supply discovery (ZST).
pub trait PowerSupplyProvider {
    fn battery() -> PalResult<Option<BatteryInfo>>;
    fn mains_online() -> PalResult<Option<bool>>;
}

/// Stateless backlight inspection (ZST).
pub trait BacklightProvider {
    fn list_display_backlights() -> PalResult<Vec<BacklightDevice>>;
    fn keyboard_backlight() -> PalResult<Option<BacklightDevice>>;
    fn read_brightness(id: &BacklightId) -> PalResult<u32>;
}

/// Stateless hardware sensor reading (ZST).
pub trait SensorProvider {
    fn read_all() -> PalResult<Vec<SensorReading>>;
}

/// Raw DRM connector EDID block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DrmConnectorEdid {
    pub connector: String,
    pub enabled: bool,
    pub edid: Vec<u8>,
}

/// Runtime power-management state reported by the NVIDIA driver.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NvidiaRuntimePm {
    pub runtime_d3_status: Option<String>,
    pub dynamic_power_management: Option<String>,
}

/// Stateless GPU topology and load inspection (ZST).
pub trait GpuHardwareProvider {
    fn list_gpus() -> PalResult<Vec<GpuDeviceInfo>>;
    fn sample_load(id: &str) -> PalResult<GpuLoadSample>;
    fn list_connector_edids() -> PalResult<Vec<DrmConnectorEdid>>;
    fn char_device_driver(major: u32, minor: u32) -> PalResult<Option<String>>;
    fn nvidia_runtime_pm(pci_id: &str) -> PalResult<Option<NvidiaRuntimePm>>;
    /// List available GPU render device nodes in deterministic order.
    fn list_render_nodes() -> PalResult<Vec<PathBuf>>;
    /// Open the GPU render device node matching the given OS device number (`rdev`).
    fn open_render_node_by_dev(dev: u64) -> PalResult<std::fs::File>;
    /// Preferred render node for the boot or primary display-driving GPU.
    fn boot_render_node() -> PalResult<Option<PathBuf>>;
    /// Vendor-specific NVIDIA GPU device nodes, if present.
    fn nvidia_device_nodes() -> PalResult<Vec<PathBuf>>;
    /// Directory containing GPU device nodes, if applicable for hotplug watching.
    fn drm_device_dir() -> PalResult<Option<PathBuf>>;
}

/// Stateless block device enumeration (ZST).
pub trait BlockDeviceProvider {
    fn list_block_devices() -> PalResult<Vec<BlockDeviceInfo>>;
}

/// Stateless radio kill-switch query (ZST).
pub trait RadioSwitchProvider {
    fn list_switches() -> PalResult<Vec<RfkillState>>;
}

/// Stateless ambient light & orientation sensors (ZST).
pub trait AmbientSensorProvider {
    fn ambient_light() -> PalResult<Option<AmbientLight>>;
    fn orientation() -> PalResult<Option<Orientation>>;
}

/// Stateless thermal/fan control for laptop EC drivers (ThinkPad `acpi_ibm`, ASUS, etc.).
pub trait ThermalFanControl {
    fn is_supported() -> bool;
    fn current_rpm() -> PalResult<Option<u32>>;
    fn status() -> PalResult<Option<FanStatus>>;
    fn set_mode(mode: FanControlMode) -> PalResult<()>;
}

/// Stateless ACPI/platform power profile query (ZST).
pub trait PlatformProfileProvider {
    fn current_profile() -> PalResult<Option<String>>;
    fn available_profiles() -> PalResult<Vec<String>>;
}
