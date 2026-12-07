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
//! - An agent's screens run in its sandbox, and what is filled into them is what that
//!   agent may use, asked again at each fill: a grant taken back or ended holds at once.

use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, KeyInit, Payload},
};
use olo_armada_proto::VaultFieldPayload;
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
        let aad = format!("olo-armada-vault:v1:{tree_id}:{item_id}");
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
        let aad = format!("olo-armada-vault:v1:{tree_id}:{item_id}");
        let cipher = XChaCha20Poly1305::new((&*self.key).into());
        let plain = Zeroizing::new(
            cipher.decrypt(&XNonce::from(nonce_bytes), Payload { msg: &sealed[NONCE_LEN..], aad: aad.as_bytes() }).map_err(|_| "vault decryption failed (wrong key or tampered item)".to_owned())?,
        );
        serde_json::from_slice(&plain).map_err(|e| format!("parse decrypted vault fields: {e}"))
    }
}
