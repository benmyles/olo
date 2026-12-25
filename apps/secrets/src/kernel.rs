//! The store's key kept for the login in the session keyring via
//! `olo-pal-sys`, so olo-secrets started again (an upgrade, a crash)
//! opens the store without prompting again.

use olo_pal_sys::auth::{SessionKeyBridge, SessionKeyBridgeTrait as _};
use zeroize::Zeroizing;

fn description(store: &std::path::Path) -> String {
    format!("olo-secrets:{}", store.display())
}

/// The key kept for the store at `store`, if there is one.
pub fn get(store: &std::path::Path) -> Option<Zeroizing<[u8; 32]>> {
    let bytes = SessionKeyBridge::read_login_key(&description(store)).ok()??;
    if bytes.len() != 32 {
        return None;
    }
    let mut key = Zeroizing::new([0u8; 32]);
    key.copy_from_slice(&bytes);
    Some(key)
}

/// Keep `key` for the store at `store` (replacing one kept before).
pub fn put(store: &std::path::Path, key: &[u8; 32]) -> bool {
    SessionKeyBridge::store_login_key(&description(store), key, 0).is_ok()
}

/// The key the login password gave (pam_olo_keyring put it in this
/// login's session keyring), taken: read once, then gone from there.
pub fn take_login_key() -> Option<Zeroizing<[u8; 32]>> {
    let bytes = SessionKeyBridge::take_login_key(olo_login_key::KEY_NAME).ok()??;
    if bytes.len() != 32 {
        return None;
    }
    let mut key = Zeroizing::new([0u8; 32]);
    key.copy_from_slice(&bytes);
    Some(key)
}

/// Forget the key kept for the store at `store` (the tests' own clearing
/// up: nothing else lets a key go before the session ends).
#[cfg(test)]
fn forget(store: &std::path::Path) {
    let _ = SessionKeyBridge::remove_login_key(&description(store));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept_and_forgotten() {
        const CHILD: &str = "OLO_SECRETS_TEST_KEYRING_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "kernel::tests::kept_and_forgotten", "--nocapture", "--test-threads=1"])
                .env(CHILD, "1")
                .stderr(std::process::Stdio::inherit())
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && said.contains("1 passed"), "{said}");
            return;
        }

        // Even the first lookup must use the child's own session keyring.
        if let Err(error) = SessionKeyBridge::join_private_session_keyring() {
            eprintln!("not tried: cannot create a private session keyring: {error}");
            return;
        }
        let dir = crate::test_dir::new("key-");
        let store = dir.path().join("secrets.store");
        assert!(super::get(&store).is_none());
        assert!(super::put(&store, &[7; 32]));
        assert_eq!(super::get(&store).as_deref(), Some(&[7u8; 32]));
        assert!(super::put(&store, &[8; 32]));
        assert_eq!(super::get(&store).as_deref(), Some(&[8u8; 32]));
        super::forget(&store);
        assert!(super::get(&store).is_none());

        // The store key survives a restart. The login key must be consumed on its first read.
        let login = [9u8; 32];
        SessionKeyBridge::store_login_key(olo_login_key::KEY_NAME, &login, 0).unwrap();
        assert_eq!(super::take_login_key().as_deref(), Some(&login));
        assert!(super::take_login_key().is_none(), "the login key was still there after use");
    }
}
