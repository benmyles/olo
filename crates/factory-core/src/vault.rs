//! Encrypted-at-rest Passwords Vault sealing (XChaCha20-Poly1305) and
//! scoped per-Agent-Screen vault projection (`manifest.json` + live `op` shim).
//!
//! Design:
//! - Every tree has a **Lead Vault** whose secrets are sealed with XChaCha20-Poly1305
//!   using a 256-bit key kept owner-only (`0600`) at `$STATE_DIR/vault.key`.
//! - AAD binds each ciphertext strictly to `(tree_id, item_id)` so rows cannot be
//!   transplanted across trees or items.
//! - Each subagent gets its own scoped vault view consisting solely of active,
//!   non-expired grants issued by the tree lead or operator (optionally restricted
//!   to specific field keys).
//! - Any Remote Agent Screen assigned to an agent receives the exact same credential
//!   scope via a metadata-only `0600` manifest AND a `<screen_dir>/bin/op` shim that
//!   queries `olo-factoryd` live over the Unix socket — so revoking or expiring a grant
//!   removes screen access immediately without ever leaving plaintext secrets on disk.

use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, KeyInit, Payload},
};
use olo_factory_proto::{VaultFieldPayload, VaultItemSummary};
use zeroize::Zeroizing;

const KEY_FILE: &str = "vault.key";
const NONCE_LEN: usize = 24;

/// AEAD sealer backed by a `0600` 32-byte key in `$STATE_DIR/vault.key`.
pub struct VaultCrypto {
    key: Zeroizing<[u8; 32]>,
}

impl VaultCrypto {
    pub fn open(state_dir: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(state_dir).map_err(|e| format!("create vault state dir: {e}"))?;
        let key_path = state_dir.join(KEY_FILE);
        if key_path.exists() {
            let bytes = std::fs::read(&key_path).map_err(|e| format!("read vault key: {e}"))?;
            if bytes.len() != 32 {
                return Err(format!("invalid vault key length {} (expected 32)", bytes.len()));
            }
            let mut key = Zeroizing::new([0u8; 32]);
            key.copy_from_slice(&bytes);
            return Ok(Self { key });
        }
        let mut key = Zeroizing::new([0u8; 32]);
        getrandom::fill(&mut *key).map_err(|e| format!("generate vault key: {e}"))?;
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&key_path).map_err(|e| format!("create vault key file: {e}"))?;
            f.write_all(&*key).map_err(|e| format!("write vault key: {e}"))?;
            f.sync_all().map_err(|e| format!("sync vault key: {e}"))?;
        }
        Ok(Self { key })
    }

    /// Seal credential fields with fresh random 192-bit nonce and `(tree_id, item_id)` AAD.
    pub fn seal_fields(&self, tree_id: &str, item_id: &str, fields: &[VaultFieldPayload]) -> Result<Vec<u8>, String> {
        let plain = Zeroizing::new(serde_json::to_vec(fields).map_err(|e| format!("serialize vault fields: {e}"))?);
        let mut nonce_bytes = [0u8; NONCE_LEN];
        getrandom::fill(&mut nonce_bytes).map_err(|e| format!("generate vault nonce: {e}"))?;
        let aad = format!("olo-factory-vault:v1:{tree_id}:{item_id}");
        let cipher = XChaCha20Poly1305::new((&*self.key).into());
        let ct = cipher.encrypt(&XNonce::from(nonce_bytes), Payload { msg: plain.as_slice(), aad: aad.as_bytes() }).map_err(|_| "vault encryption failed".to_owned())?;
        let mut out = Vec::with_capacity(NONCE_LEN + ct.len());
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(&ct);
        Ok(out)
    }

    /// Unseal credential fields, verifying `(tree_id, item_id)` AAD.
    pub fn unseal_fields(&self, tree_id: &str, item_id: &str, sealed: &[u8]) -> Result<Vec<VaultFieldPayload>, String> {
        if sealed.len() <= NONCE_LEN {
            return Err("corrupt vault ciphertext".into());
        }
        let mut nonce_bytes = [0u8; NONCE_LEN];
        nonce_bytes.copy_from_slice(&sealed[..NONCE_LEN]);
        let aad = format!("olo-factory-vault:v1:{tree_id}:{item_id}");
        let cipher = XChaCha20Poly1305::new((&*self.key).into());
        let plain = Zeroizing::new(
            cipher.decrypt(&XNonce::from(nonce_bytes), Payload { msg: &sealed[NONCE_LEN..], aad: aad.as_bytes() }).map_err(|_| "vault decryption failed (wrong key or tampered item)".to_owned())?,
        );
        serde_json::from_slice(&plain).map_err(|e| format!("parse decrypted vault fields: {e}"))
    }
}

/// Write a metadata-only `0600` vault manifest plus a live `op` bridge shim into a
/// Remote Agent Screen directory so apps/agents inside that screen see ONLY the credentials
/// currently accessible to the screen's assigned agent — never storing plaintext secrets on disk.
pub fn sync_screen_vault_dir(screen_dir: &Path, screen_id: &str, assigned_agent: Option<&str>, socket_path: &Path, items: &[VaultItemSummary]) -> Result<(), String> {
    let vault_dir = screen_dir.join("vault");
    let bin_dir = screen_dir.join("bin");
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&vault_dir).map_err(|e| format!("create screen vault dir: {e}"))?;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&bin_dir).map_err(|e| format!("create screen bin dir: {e}"))?;

    let manifest = serde_json::json!({
        "screen_id": screen_id,
        "assigned_agent": assigned_agent,
        "item_count": items.len(),
        "items": items,
    });
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(|e| format!("serialize screen vault manifest: {e}"))?;
    let manifest_path = vault_dir.join("manifest.json");
    let tmp_path = vault_dir.join(".manifest.json.tmp");
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp_path).map_err(|e| format!("write screen vault manifest: {e}"))?;
        f.write_all(&manifest_bytes).map_err(|e| format!("write screen vault manifest: {e}"))?;
        f.sync_all().map_err(|e| format!("sync screen vault manifest: {e}"))?;
    }
    std::fs::rename(&tmp_path, &manifest_path).map_err(|e| format!("rename screen vault manifest: {e}"))?;

    // Per-screen secret token (`0600`) that binds `<screen_dir>/bin/op` strictly to this screen.
    let token = ensure_screen_vault_token(&vault_dir)?;

    // Write the scoped `<screen_dir>/bin/op` bridge shim that delegates to `of screen-op`.
    let shim_path = bin_dir.join("op");
    let sock_q = shell_quote(&socket_path.to_string_lossy());
    let scr_q = shell_quote(screen_id);
    let tok_q = shell_quote(&token);
    let script = format!("#!/bin/sh\nexport OLO_FACTORY_SOCK={sock_q}\nexport OLO_FACTORY_SCREEN_TOKEN={tok_q}\nexec of screen-op {scr_q} \"$@\"\n");
    std::fs::write(&shim_path, script).map_err(|e| format!("write screen op shim: {e}"))?;
    std::fs::set_permissions(&shim_path, std::fs::Permissions::from_mode(0o755)).map_err(|e| format!("chmod screen op shim: {e}"))?;
    Ok(())
}

/// Read or create a `0600` 32-byte random hex token under `<screen_dir>/vault/token`.
pub fn ensure_screen_vault_token(vault_dir: &Path) -> Result<String, String> {
    let tok_path = vault_dir.join("token");
    if let Ok(existing) = std::fs::read_to_string(&tok_path) {
        let t = existing.trim();
        if t.len() >= 32 {
            return Ok(t.to_owned());
        }
    }
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw).map_err(|e| format!("generate screen vault token: {e}"))?;
    let mut hex = String::with_capacity(64);
    for b in raw {
        hex.push_str(&format!("{b:02x}"));
    }
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tok_path).map_err(|e| format!("write screen vault token: {e}"))?;
        f.write_all(hex.as_bytes()).map_err(|e| format!("write screen vault token: {e}"))?;
        f.sync_all().map_err(|e| format!("sync screen vault token: {e}"))?;
    }
    Ok(hex)
}

/// Constant-time check that `provided` matches `<screen_dir>/vault/token`.
pub fn verify_screen_vault_token(screen_dir: &Path, provided: &str) -> bool {
    let Ok(expected) = std::fs::read_to_string(screen_dir.join("vault").join("token")) else {
        return false;
    };
    let a = expected.trim().as_bytes();
    let b = provided.trim().as_bytes();
    if a.is_empty() || a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}
