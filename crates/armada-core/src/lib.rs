//! Core engine for `olo-armadad`: SQLite WAL persistence, two-stage verified
//! resume, fork & headless-session lineage tracking, durable event inbox,
//! deterministic allow rules, daemon-owned job runner with named locks &
//! counted resource slots, remote Agent Screens, Token Pool management,
//! privacy redaction, and multi-user profiles.

pub mod agent_keys;
pub mod agy_auth;
pub mod codex_flag;
pub mod conversations;
pub mod db;
pub mod endpoints;
pub mod folder_brings;
pub mod engine;
pub mod harness;
pub mod holds;
pub mod jobs;
pub mod keys;
pub mod pool;
pub mod redact;
pub mod screens;
pub mod skills;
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

/// Whether the daemon of home `home` and state folder `state_dir` (as it was given them) is
/// the account's own: its state folder the account's default, `HOME/.local/state/olo-armada`,
/// compared as real paths (a link to it, a trailing slash or the home spelled out is it). A
/// test's, a live case's, the lint's or a developer's daemon, on a state folder of its own,
/// is not, and writes nothing into the home it runs in (Olo's skills, [`skills`]).
pub fn account_own_daemon(home: &std::path::Path, state_dir: &std::path::Path) -> bool {
    same_place(state_dir, &home.join(".local/state/olo-armada"))
}

/// Whether `a` and `b` are one place, as real paths (one not there yet, by its words, a
/// trailing slash or `.` set aside).
pub(crate) fn same_place(a: &std::path::Path, b: &std::path::Path) -> bool {
    let real = |p: &std::path::Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.components().collect());
    real(a) == real(b)
}
