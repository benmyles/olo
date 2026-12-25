//! Airplane mode: every radio (Wi-Fi, Bluetooth, a modem) turned off or
//! back on at once, through the kernel's rfkill (`/dev/rfkill`, which
//! logind gives the person at the computer), as a laptop's airplane key
//! asks (a ThinkPad's F8 sends `KEY_RFKILL`). NetworkManager and BlueZ
//! follow it. Read from sysfs.

use olo_pal_sys::{
    PalError,
    network::{NetworkManager, NetworkManagerTrait as _},
};

/// The radios reported by the platform hardware layer: (name, type,
/// soft-blocked, hard-blocked).
pub fn radios() -> Vec<(String, String, bool, bool)> {
    use olo_pal_core::hardware::{RadioSwitchProvider, RadioSwitchProviderTrait as _, RfkillKind};
    RadioSwitchProvider::list_switches()
        .unwrap_or_default()
        .into_iter()
        .map(|s| {
            let kind = match s.kind {
                RfkillKind::Wifi => "wlan",
                RfkillKind::Bluetooth => "bluetooth",
                RfkillKind::Wwan => "wwan",
                RfkillKind::Other => "other",
            };
            (s.name, kind.to_owned(), s.soft_blocked, s.hard_blocked)
        })
        .collect()
}

/// Whether airplane mode is on: there are radios, and every one is off
/// (None without radios).
pub fn airplane() -> Option<bool> {
    let r = radios();
    (!r.is_empty()).then(|| r.iter().all(|(_, _, soft, hard)| *soft || *hard))
}

/// Turn every radio off (`on`), or back on.
pub fn set_airplane(on: bool) -> std::io::Result<()> {
    NetworkManager::set_airplane_mode(on).map_err(|err| match err {
        PalError::Io(e) => e,
        other => std::io::Error::other(other),
    })
}

/// Airplane mode on if it was off, off if it was on: whether it's on now.
pub fn toggle_airplane() -> std::io::Result<bool> {
    let on = !airplane().unwrap_or(false);
    set_airplane(on)?;
    Ok(on)
}

#[cfg(test)]
mod tests {
    /// This computer's radios (`cargo test -p olo-system rfkill -- --ignored --nocapture`).
    #[test]
    #[ignore]
    fn live() {
        eprintln!("{:?} airplane {:?}", super::radios(), super::airplane());
    }
}
