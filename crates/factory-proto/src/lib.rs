//! Shared wire protocol, durable manifests, typed agent states, event inbox,
//! multi-user profiles, and `op://` credential resolution for Olo Agent Factory.
//!
//! 100% platform-neutral (Linux + macOS) so both `olo-factoryd` / `of` and the
//! cross-platform `olo-factory` desktop client share exact types.

pub mod events;
pub mod op_cli;
pub mod state;
pub mod types;
pub mod wire;

pub use events::*;
pub use state::*;
pub use types::*;
pub use wire::*;

/// Current wire protocol revision spoken between `olo-factory`, `of`, and `olo-factoryd`.
pub const PROTOCOL_VERSION: u32 = 1;

/// ALPN identifier for CNSA 2.0 QUIC connections to `olo-factoryd`.
pub const QUIC_ALPN: &[u8] = b"olo-factory/1";

/// Default Linux host user name created by `olo-factoryd` host setup.
pub const DEFAULT_HOST_USER: &str = "olo-agent-factory";

/// Default socket filename inside the daemon state directory.
pub const SOCKET_NAME: &str = "factoryd.sock";

/// Environment variables exported into spawned agents (hints only — `of` always
/// cross-checks caller identity against the live harness session in `olo-factoryd`).
pub const ENV_SOCK: &str = "OLO_FACTORY_SOCK";
pub const ENV_TREE: &str = "OLO_FACTORY_TREE";
pub const ENV_AGENT: &str = "OLO_FACTORY_AGENT";
pub const ENV_SESSION: &str = "OLO_FACTORY_SESSION";

/// Generate a monotonic, time-ordered durable ID (UUIDv7 string).
pub fn new_id() -> String {
    uuid::Uuid::now_v7().to_string()
}

/// Current Unix timestamp in milliseconds.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}
