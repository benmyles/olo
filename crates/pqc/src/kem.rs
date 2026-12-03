//! Pure-Rust NIST FIPS 203 **ML-KEM-1024** + **HKDF-SHA-384** + 256-bit
//! **XChaCha20-Poly1305** authenticated local session encryption (CNSA 2.0).
//!
//! Used by Olo's Secret Service (`olo-secrets` ↔ `olo-system`) and keyring
//! prompt exchange (`olo-polkit-agent` ↔ `olo-secrets`) to replace legacy
//! 1024/1536-bit Diffie-Hellman + AES-128-CBC with zero C dependencies.

use chacha20poly1305::{KeyInit as _, XChaCha20Poly1305, aead::Aead as _};
use ml_kem::{B32, Ciphertext, Decapsulate as _, EncapsulationKey, KeyExport as _, MlKem1024, Seed};
use zeroize::Zeroizing;

/// Size in bytes of an ML-KEM-1024 encapsulation (public) key.
pub const EK_LEN: usize = 1568;
/// Size in bytes of an ML-KEM-1024 ciphertext.
pub const CT_LEN: usize = 1568;
/// Size in bytes of an XChaCha20-Poly1305 nonce.
pub const NONCE_LEN: usize = 24;

/// Initiator side of an ML-KEM-1024 key exchange (generates keypair, sends
/// `ek`, receives `ct`, decapsulates shared 256-bit AEAD key).
pub struct Initiator {
    dk: ml_kem::DecapsulationKey<MlKem1024>,
    ek: Vec<u8>,
}

impl Initiator {
    /// Generate a fresh ephemeral ML-KEM-1024 keypair from OS entropy.
    pub fn generate() -> Result<Self, &'static str> {
        let mut seed_bytes = Zeroizing::new([0u8; 64]);
        getrandom::fill(seed_bytes.as_mut()).map_err(|_| "system randomness unavailable")?;
        let seed = Seed::from(*seed_bytes);
        let dk = ml_kem::DecapsulationKey::<MlKem1024>::from_seed(seed);
        let ek = dk.encapsulation_key().to_bytes().as_slice().to_vec();
        Ok(Self { dk, ek })
    }

    /// The ML-KEM-1024 encapsulation (public) key bytes to send to the peer.
    pub fn encapsulation_key(&self) -> &[u8] {
        &self.ek
    }

    /// Decapsulate the peer's ciphertext and derive the 256-bit session key
    /// bound to `domain`.
    pub fn finish(&self, ciphertext: &[u8], domain: &[u8]) -> Result<SessionKey, &'static str> {
        let ct: Ciphertext<MlKem1024> = ciphertext.try_into().map_err(|_| "invalid ML-KEM-1024 ciphertext length")?;
        let mut shared = Zeroizing::new([0u8; 32]);
        shared.copy_from_slice(self.dk.decapsulate(&ct).as_slice());
        derive_key(&shared, domain)
    }
}

/// Responder side: validate peer's ML-KEM-1024 encapsulation key, encapsulate
/// fresh randomness, and return `(ciphertext, SessionKey)` bound to `domain`.
pub fn respond(ek_bytes: &[u8], domain: &[u8]) -> Result<(Vec<u8>, SessionKey), &'static str> {
    let ek_arr = ek_bytes.try_into().map_err(|_| "invalid ML-KEM-1024 public key length")?;
    let ek = EncapsulationKey::<MlKem1024>::new(&ek_arr).map_err(|_| "invalid ML-KEM-1024 public key")?;
    let mut m_bytes = Zeroizing::new([0u8; 32]);
    getrandom::fill(m_bytes.as_mut()).map_err(|_| "system randomness unavailable")?;
    let m = B32::from(*m_bytes);
    let (ct, ss) = ek.encapsulate_deterministic(&m);
    let mut shared = Zeroizing::new([0u8; 32]);
    shared.copy_from_slice(ss.as_slice());
    let key = derive_key(&shared, domain)?;
    Ok((ct.as_slice().to_vec(), key))
}

fn derive_key(shared: &[u8; 32], domain: &[u8]) -> Result<SessionKey, &'static str> {
    let mut key = Zeroizing::new([0u8; 32]);
    hkdf::Hkdf::<sha2::Sha384>::new(None, shared).expand(domain, key.as_mut()).map_err(|_| "HKDF-SHA-384 failed")?;
    Ok(SessionKey(key))
}

/// A 256-bit symmetric session key established via ML-KEM-1024 + HKDF-SHA-384,
/// wiped automatically on drop.
pub struct SessionKey(Zeroizing<[u8; 32]>);

impl SessionKey {
    /// Seal `plaintext` with a fresh 24-byte random nonce and XChaCha20-Poly1305.
    /// Returns `(nonce, ciphertext_with_tag)`.
    pub fn seal(&self, plaintext: &[u8]) -> Result<(Vec<u8>, Vec<u8>), &'static str> {
        let mut nonce = [0u8; NONCE_LEN];
        getrandom::fill(&mut nonce).map_err(|_| "system randomness unavailable")?;
        let key: &[u8; 32] = &self.0;
        let cipher = XChaCha20Poly1305::new(key.into());
        let sealed = cipher.encrypt((&nonce).into(), plaintext).map_err(|_| "XChaCha20-Poly1305 encryption failed")?;
        Ok((nonce.to_vec(), sealed))
    }

    /// Authenticate and decrypt `ciphertext` under `nonce`. Returns `None` if
    /// the nonce length is wrong or the Poly1305 tag does not match.
    pub fn open(&self, nonce: &[u8], ciphertext: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        let nonce: &[u8; NONCE_LEN] = nonce.try_into().ok()?;
        let key: &[u8; 32] = &self.0;
        let cipher = XChaCha20Poly1305::new(key.into());
        let plain = cipher.decrypt(nonce.into(), ciphertext).ok()?;
        Some(Zeroizing::new(plain))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mlkem1024_roundtrip_and_tamper_rejection() {
        let domain = b"olo-test-mlkem1024-v1";
        let init = Initiator::generate().unwrap();
        assert_eq!(init.encapsulation_key().len(), EK_LEN);

        let (ct, resp_key) = respond(init.encapsulation_key(), domain).unwrap();
        assert_eq!(ct.len(), CT_LEN);
        let init_key = init.finish(&ct, domain).unwrap();

        for secret in [&b""[..], b"s", b"correct horse battery staple", &[0x5a; 4096]] {
            let (nonce, sealed) = resp_key.seal(secret).unwrap();
            assert_eq!(init_key.open(&nonce, &sealed).unwrap().as_slice(), secret);

            // Tampered ciphertext must fail authentication.
            let mut bad = sealed.clone();
            bad[0] ^= 0x01;
            assert!(init_key.open(&nonce, &bad).is_none());

            // Wrong domain yields an incompatible key.
            let wrong_domain = init.finish(&ct, b"other-domain").unwrap();
            assert!(wrong_domain.open(&nonce, &sealed).is_none());
        }

        // Malformed public key & ciphertext lengths rejected cleanly.
        assert!(respond(&[0u8; 32], domain).is_err());
        assert!(init.finish(&[0u8; 32], domain).is_err());
    }
}
