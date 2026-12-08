//! Core engine for `olo-armadad`: SQLite WAL persistence, two-stage verified
//! resume, fork & headless-session lineage tracking, durable event inbox,
//! deterministic allow rules, daemon-owned job runner with named locks &
//! counted resource slots, remote Agent Screens, Token Pool management,
//! privacy redaction, and multi-user profiles.

pub mod agent_keys;
pub mod agy_auth;
pub mod conversations;
pub mod db;
pub mod endpoints;
pub mod engine;
pub mod harness;
pub mod holds;
pub mod jobs;
pub mod keys;
pub mod pool;
pub mod redact;
pub mod screens;
pub mod temp;
pub mod vault;

pub use agy_auth::AgyAuthManager;
pub use db::{Db, DbError};
pub use engine::ArmadaEngine;
pub use harness::{classify_screen, import_session, matches_allow_rule};
pub use jobs::JobRunner;
pub use redact::redact_text;
pub use screens::ScreenManager;
pub use vault::VaultCrypto;
