//! Linux `/sys/class/*`, `/sys/bus/*`, `/sys/block`, and `/proc/acpi/*` hardware backends.

use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use olo_pal_core_api::{
    PalError, PalResult,
    hardware::{
        AmbientLight, AmbientSensorProvider as AmbientSensorProviderTrait, BacklightDevice,
        BacklightId, BacklightKind, BacklightProvider as BacklightProviderTrait, BatteryInfo,
        BatteryState, BlockDeviceInfo, BlockDeviceProvider as BlockDeviceProviderTrait,
        DrmConnectorEdid, FanControlMode, FanStatus, GpuDeviceInfo,
        GpuHardwareProvider as GpuHardwareProviderTrait, GpuLoadSample, GpuPowerState, GpuVendor,
        NvidiaRuntimePm, Orientation, PlatformProfileProvider as PlatformProfileProviderTrait,
        PowerSupplyProvider as PowerSupplyProviderTrait,
        RadioSwitchProvider as RadioSwitchProviderTrait, RfkillKind, RfkillState, SensorKind,
        SensorProvider as SensorProviderTrait, SensorReading,
        ThermalFanControl as ThermalFanControlTrait,
    },
};

fn read_str(path: impl AsRef<Path>) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

fn read_u64(dir: &Path, name: &str) -> Option<u64> {
    read_str(dir.join(name))?.parse().ok()
}

fn read_hex_u16(path: &Path) -> Option<u16> {
    let s = read_str(path)?;
    u16::from_str_radix(s.trim_start_matches("0x").trim_start_matches("0X"), 16).ok()
}

fn parse_battery_state(s: &str) -> BatteryState {
    match s {
        "Charging" => BatteryState::Charging,
        "Discharging" => BatteryState::Discharging,
        "Full" => BatteryState::Full,
        "Not charging" => BatteryState::NotCharging,
        _ => BatteryState::Unknown,
    }
}

fn supplies() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = fs::read_dir("/sys/class/power_supply")
        .map(|rd| rd.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    dirs.sort();
    dirs
}

fn is_system_battery(dir: &Path) -> bool {
    read_str(dir.join("type")).as_deref() == Some("Battery")
        && read_str(dir.join("scope")).is_none_or(|s| s == "System")
        && read_u64(dir, "present").is_none_or(|n| n == 1)
}

fn mains_online_from(dirs: &[PathBuf]) -> Option<bool> {
    let mut saw_mains = false;
    for d in dirs {
        if read_str(d.join("type")).as_deref() == Some("Mains") {
            saw_mains = true;
            if read_u64(d, "online") == Some(1) {
                return Some(true);
            }
        }
    }
    saw_mains.then_some(false)
}

#[derive(Debug, Default, Clone, Copy)]
pub struct PowerSupplyProvider;

impl PowerSupplyProviderTrait for PowerSupplyProvider {
    fn mains_online() -> PalResult<Option<bool>> {
        Ok(mains_online_from(&supplies()))
    }

    fn battery() -> PalResult<Option<BatteryInfo>> {
        let all = supplies();
        let bats: Vec<&PathBuf> = all.iter().filter(|d| is_system_battery(d)).collect();
        if bats.is_empty() {
            return Ok(None);
        }
        let mut energy_now = 0u64;
        let mut energy_full = 0u64;
        let mut energy_design = 0u64;
        let mut power_uw = 0u64;
        let mut states = Vec::new();
        let mut cycle_count = None;
        let mut charge_limit = None;
        let mut fallback_cap = None;
        let mut voltage_uv = None;
        let mut model_name = None;

        for b in &bats {
            if let Some(s) = read_str(b.join("status")) {
                states.push(parse_battery_state(&s));
            }
            if voltage_uv.is_none() {
                voltage_uv = read_u64(b, "voltage_now");
            }
            if model_name.is_none() {
                model_name = read_str(b.join("model_name"));
            }
            if let Some(en) = read_u64(b, "energy_now") {
                energy_now += en;
                energy_full += read_u64(b, "energy_full").unwrap_or(0);
                energy_design += read_u64(b, "energy_full_design").unwrap_or(0);
                power_uw += read_u64(b, "power_now").unwrap_or(0);
            } else if let Some(cn) = read_u64(b, "charge_now") {
                let v = read_u64(b, "voltage_now").or_else(|| read_u64(b, "voltage_min_design")).unwrap_or(0);
                if v > 0 {
                    energy_now += (cn as u128 * v as u128 / 1_000_000) as u64;
                    energy_full += (read_u64(b, "charge_full").unwrap_or(0) as u128 * v as u128 / 1_000_000) as u64;
                    energy_design += (read_u64(b, "charge_full_design").unwrap_or(0) as u128 * v as u128 / 1_000_000) as u64;
                    power_uw += (read_u64(b, "current_now").unwrap_or(0) as u128 * v as u128 / 1_000_000) as u64;
                }
            }
            if fallback_cap.is_none() {
                fallback_cap = read_u64(b, "capacity").map(|c| c.min(100) as u32);
            }
            if cycle_count.is_none() {
                cycle_count = read_u64(b, "cycle_count").filter(|&c| c > 0).map(|c| c as u32);
            }
            if charge_limit.is_none() {
                charge_limit = read_u64(b, "charge_control_end_threshold").filter(|&c| c > 0 && c <= 100).map(|c| c as u32);
            }
        }

        let percent = if energy_full > 0 {
            ((energy_now as f64 / energy_full as f64) * 100.0).round().clamp(0.0, 100.0) as u32
        } else {
            fallback_cap.unwrap_or(0)
        };
        let mains = mains_online_from(&all);
        let mut state = if states.contains(&BatteryState::Charging) {
            BatteryState::Charging
        } else if states.contains(&BatteryState::Discharging) {
            BatteryState::Discharging
        } else if states.contains(&BatteryState::NotCharging) {
            BatteryState::NotCharging
        } else if states.contains(&BatteryState::Full) {
            BatteryState::Full
        } else {
            BatteryState::Unknown
        };
        if matches!(state, BatteryState::Full | BatteryState::NotCharging) && mains == Some(false) {
            state = BatteryState::Discharging;
        }
        let power_watts = (power_uw > 0).then(|| power_uw as f32 / 1_000_000.0);
        let time_to_empty = (state == BatteryState::Discharging && power_uw > 0)
            .then(|| Duration::from_secs_f64((energy_now as f64 / power_uw as f64) * 3600.0));
        let time_to_full = (state == BatteryState::Charging && power_uw > 0 && energy_full > energy_now)
            .then(|| Duration::from_secs_f64(((energy_full - energy_now) as f64 / power_uw as f64) * 3600.0));
        let health_percent = (energy_design > 0 && energy_full > 0)
            .then(|| ((energy_full as f64 / energy_design as f64) * 100.0).round().clamp(0.0, 100.0) as u32);

        Ok(Some(BatteryInfo {
            percent,
            state,
            mains_online: mains,
            time_to_empty,
            time_to_full,
            cycle_count,
            health_percent,
            charge_limit_percent: charge_limit,
            power_watts,
            energy_wh: (energy_now > 0).then(|| energy_now as f32 / 1_000_000.0),
            full_wh: (energy_full > 0).then(|| energy_full as f32 / 1_000_000.0),
            design_wh: (energy_design > 0).then(|| energy_design as f32 / 1_000_000.0),
            voltage_v: voltage_uv.filter(|&v| v > 0).map(|v| v as f32 / 1_000_000.0),
            model_name,
        }))
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct BacklightProvider;

impl BacklightProviderTrait for BacklightProvider {
    fn list_display_backlights() -> PalResult<Vec<BacklightDevice>> {
        let mut out = Vec::new();
        let Ok(rd) = fs::read_dir("/sys/class/backlight") else { return Ok(out) };
        for entry in rd.flatten() {
            let dir = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(max) = read_u64(&dir, "max_brightness").filter(|&m| m > 0) else { continue };
            let current = read_u64(&dir, "brightness").unwrap_or(0) as u32;
            let kind = match read_str(dir.join("type")).as_deref() {
                Some("firmware") => BacklightKind::Firmware,
                Some("platform") => BacklightKind::Platform,
                _ => BacklightKind::Raw,
            };
            let connector = fs::canonicalize(&dir)
                .ok()
                .and_then(|real| real.parent()?.file_name()?.to_str().map(str::to_owned))
                .and_then(|parent| {
                    let (card, conn) = parent.strip_prefix("card")?.split_once('-')?;
                    card.parse::<u32>().ok()?;
                    Some(conn.to_owned())
                });
            let is_builtin = connector
                .as_deref()
                .is_some_and(|c| c.starts_with("eDP") || c.starts_with("LVDS") || c.starts_with("DSI"));
            out.push(BacklightDevice {
                id: BacklightId(name),
                kind,
                connector,
                is_builtin,
                current,
                max: max as u32,
            });
        }
        out.sort_by(|a, b| (a.kind, &a.id.0).cmp(&(b.kind, &b.id.0)));
        Ok(out)
    }

    fn keyboard_backlight() -> PalResult<Option<BacklightDevice>> {
        let Ok(rd) = fs::read_dir("/sys/class/leds") else { return Ok(None) };
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.contains("kbd_backlight") {
                continue;
            }
            let dir = entry.path();
            let Some(max) = read_u64(&dir, "max_brightness").filter(|&m| m > 0) else { continue };
            let current = read_u64(&dir, "brightness").unwrap_or(0) as u32;
            return Ok(Some(BacklightDevice {
                id: BacklightId(name),
                kind: BacklightKind::Keyboard,
                connector: None,
                is_builtin: true,
                current,
                max: max as u32,
            }));
        }
        Ok(None)
    }

    fn read_brightness(id: &BacklightId) -> PalResult<u32> {
        let bl = Path::new("/sys/class/backlight").join(&id.0).join("brightness");
        if let Some(v) = read_str(&bl).and_then(|s| s.parse::<u32>().ok()) {
            return Ok(v);
        }
        let led = Path::new("/sys/class/leds").join(&id.0).join("brightness");
        read_str(&led)
            .and_then(|s| s.parse::<u32>().ok())
            .ok_or(PalError::NotFound)
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SensorProvider;

impl SensorProviderTrait for SensorProvider {
    fn read_all() -> PalResult<Vec<SensorReading>> {
        let mut out = Vec::new();
        let Ok(rd) = fs::read_dir("/sys/class/hwmon") else { return Ok(out) };
        for entry in rd.flatten() {
            let dir = entry.path();
            let chip = read_str(dir.join("name")).unwrap_or_else(|| entry.file_name().to_string_lossy().into_owned());
            let Ok(files) = fs::read_dir(&dir) else { continue };
            for f in files.flatten() {
                let fname = f.file_name().to_string_lossy().into_owned();
                let Some(stem) = fname.strip_suffix("_input") else { continue };
                let Some(raw) = read_str(f.path()).and_then(|s| s.parse::<f64>().ok()) else { continue };
                let label = read_str(dir.join(format!("{stem}_label"))).unwrap_or_else(|| stem.to_owned());
                let (kind, value, critical_threshold) = if stem.starts_with("temp") {
                    let crit = read_str(dir.join(format!("{stem}_crit"))).and_then(|s| s.parse::<f64>().ok()).map(|v| v / 1000.0);
                    (SensorKind::TemperatureCelsius, raw / 1000.0, crit)
                } else if stem.starts_with("fan") {
                    (SensorKind::FanRpm, raw, None)
                } else if stem.starts_with("power") {
                    (SensorKind::PowerWatts, raw / 1_000_000.0, None)
                } else if stem.starts_with("in") {
                    (SensorKind::VoltageVolts, raw / 1000.0, None)
                } else if stem.starts_with("curr") {
                    (SensorKind::CurrentAmps, raw / 1000.0, None)
                } else {
                    continue;
                };
                out.push(SensorReading {
                    key: format!("{chip}/{label}"),
                    chip: chip.clone(),
                    label,
                    kind,
                    value,
                    critical_threshold,
                });
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct GpuHardwareProvider;

impl GpuHardwareProviderTrait for GpuHardwareProvider {
    fn list_gpus() -> PalResult<Vec<GpuDeviceInfo>> {
        let mut out = Vec::new();
        let Ok(rd) = fs::read_dir("/sys/class/drm") else { return Ok(out) };
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with("card") || name.contains('-') {
                continue;
            }
            let dev = entry.path().join("device");
            let Some(vendor_id) = read_hex_u16(&dev.join("vendor")) else { continue };
            let device_id = read_hex_u16(&dev.join("device")).unwrap_or(0);
            let vendor = match vendor_id {
                0x8086 => GpuVendor::Intel,
                0x1002 => GpuVendor::Amd,
                0x10de => GpuVendor::Nvidia,
                0x106b => GpuVendor::Apple,
                other => GpuVendor::Other(other),
            };
            let id = fs::canonicalize(&dev)
                .ok()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .unwrap_or(name.clone());
            let is_boot_gpu = read_str(dev.join("boot_vga")).as_deref() == Some("1");
            let power_state = match read_str(dev.join("power/runtime_status")).as_deref() {
                Some("active") => GpuPowerState::Active,
                Some("suspended") => GpuPowerState::Suspended,
                _ => GpuPowerState::Unknown,
            };
            let drives_displays = fs::read_dir("/sys/class/drm")
                .into_iter()
                .flatten()
                .flatten()
                .any(|c| {
                    let cn = c.file_name().to_string_lossy().into_owned();
                    cn.starts_with(&format!("{name}-"))
                        && read_str(c.path().join("status")).as_deref() == Some("connected")
                });
            let card_node = {
                let p = PathBuf::from("/dev/dri").join(&name);
                p.exists().then_some(p)
            };
            let render_node = fs::read_dir(dev.join("drm"))
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with("renderD") && n[7..].chars().all(|c| c.is_ascii_digit()))
                .min()
                .map(|n| PathBuf::from("/dev/dri").join(n));
            out.push(GpuDeviceInfo {
                id,
                name,
                vendor,
                pci_vendor_id: vendor_id,
                pci_device_id: device_id,
                is_boot_gpu,
                drives_displays,
                power_state,
                card_node,
                render_node,
            });
        }
        out.sort_by(|a, b| b.is_boot_gpu.cmp(&a.is_boot_gpu).then_with(|| a.id.cmp(&b.id)));
        Ok(out)
    }

    fn sample_load(id: &str) -> PalResult<GpuLoadSample> {
        let dev = Path::new("/sys/bus/pci/devices").join(id);
        if !dev.exists() {
            return Err(PalError::NotFound);
        }
        let power_state = match read_str(dev.join("power/runtime_status")).as_deref() {
            Some("active") => GpuPowerState::Active,
            Some("suspended") => GpuPowerState::Suspended,
            _ => GpuPowerState::Unknown,
        };
        if power_state == GpuPowerState::Suspended {
            return Ok(GpuLoadSample { id: id.to_owned(), power_state, ..Default::default() });
        }
        let busy_percent = read_str(dev.join("gpu_busy_percent")).and_then(|s| s.parse::<f64>().ok());
        let vram_used_bytes = read_u64(&dev, "mem_info_vram_used");
        let vram_total_bytes = read_u64(&dev, "mem_info_vram_total");
        Ok(GpuLoadSample {
            id: id.to_owned(),
            power_state,
            busy_percent,
            vram_used_bytes,
            vram_total_bytes,
            temperature_celsius: None,
            power_watts: None,
        })
    }

    fn list_connector_edids() -> PalResult<Vec<DrmConnectorEdid>> {
        let mut out = Vec::new();
        let Ok(rd) = fs::read_dir("/sys/class/drm") else { return Ok(out) };
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some((_, connector)) = name.split_once('-') else { continue };
            let dir = entry.path();
            let Ok(edid) = fs::read(dir.join("edid")) else { continue };
            if edid.is_empty() {
                continue;
            }
            let enabled = read_str(dir.join("enabled")).as_deref() == Some("enabled");
            out.push(DrmConnectorEdid { connector: connector.to_owned(), enabled, edid });
        }
        out.sort_by(|a, b| a.connector.cmp(&b.connector));
        Ok(out)
    }

    fn char_device_driver(major: u32, minor: u32) -> PalResult<Option<String>> {
        let link = PathBuf::from(format!("/sys/dev/char/{major}:{minor}/device/driver"));
        match fs::read_link(link) {
            Ok(target) => Ok(target.file_name().map(|n| n.to_string_lossy().into_owned())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(PalError::from_io(e)),
        }
    }

    fn nvidia_runtime_pm(pci_id: &str) -> PalResult<Option<NvidiaRuntimePm>> {
        let power_path = format!("/proc/driver/nvidia/gpus/{pci_id}/power");
        let power = fs::read_to_string(&power_path).ok();
        let params = fs::read_to_string("/proc/driver/nvidia/params").ok();
        if power.is_none() && params.is_none() {
            return Ok(None);
        }
        let runtime_d3_status = power.as_deref().and_then(|t| {
            t.lines().find_map(|l| l.strip_prefix("Runtime D3 status:").map(|v| v.trim().to_owned()))
        });
        let dynamic_power_management = params.as_deref().and_then(|t| {
            t.lines().find_map(|l| l.strip_prefix("DynamicPowerManagement:").map(|v| v.trim().to_owned()))
        });
        Ok(Some(NvidiaRuntimePm { runtime_d3_status, dynamic_power_management }))
    }

    fn list_render_nodes() -> PalResult<Vec<PathBuf>> {
        let Ok(rd) = fs::read_dir("/dev/dri") else {
            return Ok(Vec::new());
        };
        let mut nodes: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("renderD")))
            .collect();
        nodes.sort();
        Ok(nodes)
    }

    fn open_render_node_by_dev(dev: u64) -> PalResult<std::fs::File> {
        use std::os::unix::fs::MetadataExt as _;
        for path in Self::list_render_nodes()? {
            if fs::metadata(&path).is_ok_and(|m| m.rdev() == dev) {
                return fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&path)
                    .map_err(PalError::from_io);
            }
        }
        Err(PalError::NotFound)
    }

    fn boot_render_node() -> PalResult<Option<PathBuf>> {
        let gpus = Self::list_gpus()?;
        let chosen = gpus.iter().find(|g| g.is_boot_gpu).or_else(|| {
            let mut display_gpus = gpus.iter().filter(|g| g.drives_displays);
            let first = display_gpus.next()?;
            display_gpus.next().is_none().then_some(first)
        });
        if let Some(node) = chosen.and_then(|g| g.render_node.clone()).filter(|p| p.exists()) {
            return Ok(Some(node));
        }
        Ok(Self::list_render_nodes()?.into_iter().next())
    }

    fn nvidia_device_nodes() -> PalResult<Vec<PathBuf>> {
        let Ok(rd) = fs::read_dir("/dev") else {
            return Ok(Vec::new());
        };
        let mut out: Vec<PathBuf> = rd
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_str()
                    .and_then(|n| n.strip_prefix("nvidia"))
                    .is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
            })
            .map(|e| e.path())
            .collect();
        out.sort();
        Ok(out)
    }

    fn drm_device_dir() -> PalResult<Option<PathBuf>> {
        let p = PathBuf::from("/dev/dri");
        Ok(p.is_dir().then_some(p))
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct BlockDeviceProvider;

impl BlockDeviceProviderTrait for BlockDeviceProvider {
    fn list_block_devices() -> PalResult<Vec<BlockDeviceInfo>> {
        let mut out = Vec::new();
        let Ok(rd) = fs::read_dir("/sys/block") else { return Ok(out) };
        for entry in rd.flatten() {
            let dir = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let sectors = read_u64(&dir, "size").unwrap_or(0);
            let rotational = read_u64(&dir.join("queue"), "rotational") == Some(1);
            let removable = read_u64(&dir, "removable") == Some(1);
            let model = read_str(dir.join("device/model"));
            out.push(BlockDeviceInfo {
                name,
                model,
                size_bytes: sectors.saturating_mul(512),
                rotational,
                removable,
            });
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct RadioSwitchProvider;

impl RadioSwitchProviderTrait for RadioSwitchProvider {
    fn list_switches() -> PalResult<Vec<RfkillState>> {
        let mut out = Vec::new();
        let Ok(rd) = fs::read_dir("/sys/class/rfkill") else { return Ok(out) };
        for entry in rd.flatten() {
            let dir = entry.path();
            let name = read_str(dir.join("name")).unwrap_or_else(|| entry.file_name().to_string_lossy().into_owned());
            let kind = match read_str(dir.join("type")).as_deref() {
                Some("wlan") => RfkillKind::Wifi,
                Some("bluetooth") => RfkillKind::Bluetooth,
                Some("wwan") => RfkillKind::Wwan,
                _ => RfkillKind::Other,
            };
            let soft_blocked = read_u64(&dir, "soft") == Some(1);
            let hard_blocked = read_u64(&dir, "hard") == Some(1);
            out.push(RfkillState { name, kind, soft_blocked, hard_blocked });
        }
        Ok(out)
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct AmbientSensorProvider;

impl AmbientSensorProviderTrait for AmbientSensorProvider {
    fn ambient_light() -> PalResult<Option<AmbientLight>> {
        let Ok(rd) = fs::read_dir("/sys/bus/iio/devices") else { return Ok(None) };
        for entry in rd.flatten() {
            let dir = entry.path();
            if let Some(lux) = read_str(dir.join("in_illuminance_input")).and_then(|s| s.parse::<f64>().ok()) {
                return Ok(Some(AmbientLight { lux }));
            }
            if let Some(raw) = read_str(dir.join("in_illuminance_raw")).and_then(|s| s.parse::<f64>().ok()) {
                let scale = read_str(dir.join("in_illuminance_scale")).and_then(|s| s.parse::<f64>().ok()).unwrap_or(1.0);
                return Ok(Some(AmbientLight { lux: raw * scale }));
            }
        }
        Ok(None)
    }

    fn orientation() -> PalResult<Option<Orientation>> {
        let Ok(rd) = fs::read_dir("/sys/bus/iio/devices") else { return Ok(None) };
        for entry in rd.flatten() {
            let dir = entry.path();
            let (Some(x), Some(y)) = (
                read_str(dir.join("in_accel_x_raw")).and_then(|s| s.parse::<f64>().ok()),
                read_str(dir.join("in_accel_y_raw")).and_then(|s| s.parse::<f64>().ok()),
            ) else {
                continue;
            };
            let orient = if x.abs() > y.abs() {
                if x > 0.0 { Orientation::LeftUp } else { Orientation::RightUp }
            } else if y > 0.0 {
                Orientation::BottomUp
            } else {
                Orientation::Normal
            };
            return Ok(Some(orient));
        }
        Ok(None)
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct ThermalFanControl;

impl ThermalFanControlTrait for ThermalFanControl {
    fn is_supported() -> bool {
        Path::new("/proc/acpi/ibm/fan").exists()
            && read_str("/sys/module/thinkpad_acpi/parameters/fan_control").as_deref() == Some("Y")
    }

    fn current_rpm() -> PalResult<Option<u32>> {
        Ok(Self::status()?.and_then(|s| s.rpm))
    }

    fn status() -> PalResult<Option<FanStatus>> {
        let text = match fs::read_to_string("/proc/acpi/ibm/fan") {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(PalError::from_io(e)),
        };
        let mut rpm = None;
        let mut level = None;
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("speed:") {
                rpm = rest.trim().parse::<u32>().ok();
            } else if let Some(rest) = line.strip_prefix("level:") {
                level = Some(rest.trim().to_owned());
            }
        }
        let manual_control_enabled =
            read_str("/sys/module/thinkpad_acpi/parameters/fan_control").as_deref() == Some("Y");
        Ok(Some(FanStatus { rpm, level, manual_control_enabled }))
    }

    fn set_mode(mode: FanControlMode) -> PalResult<()> {
        let cmd = match mode {
            FanControlMode::Auto => "level auto\n".to_owned(),
            FanControlMode::Level(n) => format!("level {}\n", n.min(7)),
            FanControlMode::FullSpeed => "level full-speed\n".to_owned(),
        };
        fs::write("/proc/acpi/ibm/fan", cmd.as_bytes()).map_err(PalError::from_io)
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct PlatformProfileProvider;

impl PlatformProfileProviderTrait for PlatformProfileProvider {
    fn current_profile() -> PalResult<Option<String>> {
        Ok(read_str("/sys/firmware/acpi/platform_profile"))
    }

    fn available_profiles() -> PalResult<Vec<String>> {
        Ok(read_str("/sys/firmware/acpi/platform_profile_choices")
            .map(|s| s.split_whitespace().map(str::to_owned).collect())
            .unwrap_or_default())
    }
}
