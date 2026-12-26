//! In-memory mock backend for `olo-pal-sys-api`.

use std::{collections::BTreeMap, sync::OnceLock};

use olo_pal_core_api::PalResult;
use olo_pal_sys_api::{
    auth::SessionKeyBridge as SessionKeyBridgeTrait,
    capabilities::{SysCapabilities, SysCapabilityProvider as SysCapabilityProviderTrait},
    devices::{CameraDevice, CameraProvider as CameraProviderTrait, CameraUsbId, DiagnosticItem, DiagnosticProvider as DiagnosticProviderTrait, FidoDevice, SecurityKeyProvider as SecurityKeyProviderTrait},
    power::{LidState, PowerAction, PowerControl as PowerControlTrait},
};
use olo_sync::Mutex;

#[derive(Debug, Default)]
pub struct MockSysState {
    pub capabilities: SysCapabilities,
    pub lid_state: Option<LidState>,
    pub login_keys: BTreeMap<String, Vec<u8>>,
    pub cameras: Vec<CameraDevice>,
    pub fido_keys: Vec<FidoDevice>,
    pub diagnostics: Vec<DiagnosticItem>,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct MockSysCapabilityProvider;
impl SysCapabilityProviderTrait for MockSysCapabilityProvider {
    fn capabilities() -> SysCapabilities {
        with_state(|s| s.capabilities)
    }
}

static STATE: OnceLock<Mutex<MockSysState>> = OnceLock::new();

pub fn with_state<R>(f: impl FnOnce(&mut MockSysState) -> R) -> R {
    let mut g = STATE.get_or_init(|| Mutex::new(MockSysState::default())).lock().unwrap_or_else(|e| e.into_inner());
    f(&mut g)
}

#[derive(Debug, Default, Clone, Copy)]
pub struct MockPowerControl;
impl PowerControlTrait for MockPowerControl {
    fn can_perform(_action: PowerAction) -> PalResult<bool> { Ok(true) }
    fn perform(_action: PowerAction) -> PalResult<()> { Ok(()) }
    fn lid_state() -> PalResult<LidState> { Ok(with_state(|s| s.lid_state.unwrap_or(LidState::Open))) }
    fn set_backlight_percent(_device_id: &str, _percent: f32) -> PalResult<()> { Ok(()) }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct MockSessionKeyBridge;
impl SessionKeyBridgeTrait for MockSessionKeyBridge {
    fn store_login_key(key_name: &str, key: &[u8], _ttl_secs: u32) -> PalResult<()> {
        with_state(|s| { s.login_keys.insert(key_name.to_owned(), key.to_vec()); });
        Ok(())
    }
    fn store_login_key_for_user(key_name: &str, key: &[u8], _uid: u32, _gid: u32, _ttl_secs: u32) -> PalResult<()> {
        with_state(|s| { s.login_keys.insert(key_name.to_owned(), key.to_vec()); });
        Ok(())
    }
    fn read_login_key(key_name: &str) -> PalResult<Option<Vec<u8>>> {
        Ok(with_state(|s| s.login_keys.get(key_name).cloned()))
    }
    fn take_login_key(key_name: &str) -> PalResult<Option<Vec<u8>>> {
        Ok(with_state(|s| s.login_keys.remove(key_name)))
    }
    fn remove_login_key(key_name: &str) -> PalResult<()> {
        with_state(|s| { s.login_keys.remove(key_name); });
        Ok(())
    }
    fn join_private_session_keyring() -> PalResult<()> { Ok(()) }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct MockCameraProvider;
impl CameraProviderTrait for MockCameraProvider {
    fn list_cameras() -> PalResult<Vec<CameraDevice>> { Ok(with_state(|s| s.cameras.clone())) }
    fn usb_interface(_node: &std::path::Path) -> PalResult<Option<CameraUsbId>> { Ok(None) }
    fn read_usb_descriptors(_usb: &CameraUsbId) -> PalResult<Option<Vec<u8>>> { Ok(None) }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct MockSecurityKeyProvider;
impl SecurityKeyProviderTrait for MockSecurityKeyProvider {
    fn list_keys() -> PalResult<Vec<FidoDevice>> { Ok(with_state(|s| s.fido_keys.clone())) }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct MockDiagnosticProvider;
impl DiagnosticProviderTrait for MockDiagnosticProvider {
    fn platform_checks() -> PalResult<Vec<DiagnosticItem>> { Ok(with_state(|s| s.diagnostics.clone())) }
}
