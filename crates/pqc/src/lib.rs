//! Post-quantum cryptography for Olo (NSA CNSA 2.0 / NIST FIPS 203 & 204):
//!
//! - [`tls`] (`tls` feature): `rustls` `CryptoProvider`s backed by `aws-lc-rs`
//!   that prefer hybrid/pure ML-KEM key exchange (`X25519MLKEM768`,
//!   `MLKEM1024`) and 256-bit AEAD suites (`TLS13_AES_256_GCM_SHA384`,
//!   `TLS13_CHACHA20_POLY1305_SHA256`), a strict PQ-only provider for
//!   Olo-to-Olo QUIC links, and ephemeral NIST FIPS 204 **ML-DSA-87**
//!   self-signed X.509 v3 certificate generation.
//! - [`kem`] (`kem` feature): pure-Rust FIPS 203 **ML-KEM-1024** +
//!   HKDF-SHA-384 + 256-bit **XChaCha20-Poly1305** authenticated sessions for
//!   Olo's local Secret Service and keyring prompt exchanges.

#[cfg(feature = "tls")]
pub mod tls;

#[cfg(feature = "kem")]
pub mod kem;
