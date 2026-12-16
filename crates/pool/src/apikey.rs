//! Generic API-key providers: static bearer keys with a key/quota endpoint
//! read over HTTPS, no OAuth refresh and no first-party client capture.
//! Everything provider-specific comes from the [`ProviderDescriptor`].

use std::time::Duration;

use reqwest::Client;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{
    model::{Credential, Provider},
    upstream::{self, Failure, Upstreams},
};

fn endpoint(up: &Upstreams, p: &Provider) -> Result<String, Failure> {
    let d = p.descriptor().filter(|d| d.auth == crate::provider::AuthKind::ApiKey).ok_or_else(|| Failure::NotSent(format!("{} is not an API-key provider.", p.client())))?;
    let base = up.base_for(*p);
    if base.is_empty() {
        return Err(Failure::NotSent(format!("{} has no endpoint.", p.client())));
    }
    Ok(format!("{}{}", base.trim_end_matches('/'), d.usage_path.unwrap_or("/v1/key")))
}

/// Read a key's own quota/limit report (`GET /v1/key` on OpenRouter).
pub(crate) async fn usage_report(client: &Client, up: &Upstreams, p: &Provider, c: &Credential) -> Result<Value, Failure> {
    let _work = crate::ownership::admit(*p).map_err(Failure::NotSent)?;
    let url = endpoint(up, p)?;
    let r = client.get(url).bearer_auth(&c.access).timeout(Duration::from_secs(20)).send().await.map_err(|e| Failure::Other(format!("Reading the quota: {e}")))?;
    if !r.status().is_success() {
        return Err(upstream::http_failure("Reading the quota", r).await);
    }
    upstream::read_json_bounded(r, "Reading the quota", 2 << 20).await
}

/// Validate a pasted API key before storing it: a 401/403 is refused with
/// a message fit for the dialog; any other failure is reported as itself.
pub async fn validate_key(client: &Client, up: &Upstreams, p: &Provider, key: &str) -> Result<Value, Failure> {
    let url = endpoint(up, p)?;
    let r = client.get(url).bearer_auth(key.trim()).timeout(Duration::from_secs(20)).send().await.map_err(|e| Failure::Other(format!("Checking the key: {e}")))?;
    if matches!(r.status().as_u16(), 401 | 403) {
        return Err(Failure::Refused(format!("{} refused this key.", p.client())));
    }
    if !r.status().is_success() {
        return Err(upstream::http_failure("Checking the key", r).await);
    }
    upstream::read_json_bounded(r, "Checking the key", 2 << 20).await
}

/// Stable fingerprint of a secret for duplicate detection without keeping
/// or comparing the key in the clear.
pub fn key_fingerprint(key: &str) -> [u8; 32] {
    Sha256::digest(key.trim().as_bytes()).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_is_stable_and_hides_the_key() {
        let a = key_fingerprint("sk-or-v1-secret");
        assert_eq!(a, key_fingerprint(" sk-or-v1-secret "));
        assert_ne!(a, key_fingerprint("sk-or-v1-other"));
        assert!(!format!("{a:?}").contains("secret"));
    }
}
