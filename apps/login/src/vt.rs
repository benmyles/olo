//! The seat's terminals: the one the login screen and the sessions it
//! starts are on, made the one showing.

/// Terminal `n` shown (and waited for).
pub fn activate(n: u32) {
    use olo_pal_sys::capabilities::{SysCapabilityProvider, SysCapabilityProviderTrait as _};
    use olo_pal_sys::power::{VirtualTerminalControl, VirtualTerminalControlTrait as _};
    if !SysCapabilityProvider::capabilities().virtual_terminals {
        return;
    }
    if let Err(e) = VirtualTerminalControl::activate_vt(n) {
        eprintln!("olo-login: activate vt {n}: {e}");
    }
}
