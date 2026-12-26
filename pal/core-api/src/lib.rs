//! Core OS abstraction traits and structured platform-independent types.
//!
//! This crate has zero operating-system dependencies. Platform-independent
//! crates never import a platform backend directly; they import the facade
//! crate (`olo-pal-core`), which selects the backend via `#[cfg(target_os)]`
//! and hides backend types behind `#[repr(transparent)]` wrappers.

pub mod capabilities;
pub mod crash;
pub mod error;
pub mod fs;
pub mod hardware;
pub mod ipc;
pub mod net;
pub mod process;
pub mod pty;
pub mod sched;
pub mod telemetry;
pub mod watch;

pub use error::{PalError, PalResult};
