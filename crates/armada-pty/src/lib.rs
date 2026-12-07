//! Native Linux persistent PTY multiplexer for `olo-armadad`.
//!
//! Every PTY runs an in-process `olo_rex_vt::GhosttyTerminal` fed directly from
//! the PTY master fd — giving lossless `GHOSTSNP` snapshots on client attach,
//! strictly ordered keystroke delivery (never shuffled on slow links),
//! zero-polling text extraction for agent state classification, `/proc`
//! process-tree CPU/RAM telemetry, kernel-enforced `PR_SET_NO_NEW_PRIVS=1`
//! privilege separation, a bubblewrap sandbox with Landlock from inside, and `SIGURG` hot-upgrade
//! FD handoff so daemon upgrades never kill running agents.

pub mod init;
pub mod proc_stats;
pub mod pty;
pub mod sandbox;
pub mod session;

pub use init::{SuperviseAnswer, SuperviseAsk};
pub use proc_stats::{ProcSnapshot, collect_tree_stats};
pub use pty::{HandoffEntry, PtyError, PtySpawnConfig, SpawnedPty, set_cloexec};
pub use sandbox::{Launch, Sandbox, sandboxed};
pub use session::{PtyEvent, PtyManager, PtySession};
