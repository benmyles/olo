//! Native Linux persistent PTY multiplexer for `olo-armadad`.
//!
//! Every PTY runs an in-process `olo_rex_vt::GhosttyTerminal` fed directly from
//! the PTY master fd — giving lossless `GHOSTSNP` snapshots on client attach,
//! strictly ordered keystroke delivery (never shuffled on slow links),
//! zero-polling text extraction for agent state classification, `/proc`
//! process-tree CPU/RAM telemetry, an init for each run that keeps every process of it
//! below itself and ends them with it ([`init`], [`tree`]), and `SIGURG` hot-upgrade FD
//! handoff so daemon upgrades never kill running agents. (No sandbox: an agent can do
//! whatever the host account can.)

pub mod init;
pub mod proc_stats;
pub mod pty;
pub mod session;
pub mod tree;

pub use init::{SuperviseAnswer, SuperviseAsk};
pub use proc_stats::{ProcSnapshot, collect_tree_stats};
pub use pty::{HandoffEntry, PtyError, PtySpawnConfig, SpawnedPty, set_cloexec};
pub use session::{CopySlot, PtyEvent, PtyManager, PtySession, ScreenLook};
