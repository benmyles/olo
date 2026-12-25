//! Crash reporting and system log redirection primitives.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::PalResult;

/// Loaded executable/library mapping entry for crash symbolization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadedModule {
    pub path: PathBuf,
    pub base_address: u64,
}

/// Basic crash environment context gathered at process startup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrashContext {
    pub executable: PathBuf,
    pub load_bias: u64,
    pub crash_dir: PathBuf,
}

/// Crash startup/context helpers (ZST).
pub trait CrashContextProvider {
    fn load_bias() -> PalResult<u64>;
    fn default_crash_dir() -> PathBuf;
    fn is_stderr_null() -> bool;
}

/// Redirects stderr to the OS system log stream when launched detached
/// (Linux `journald` stream socket, BSD `syslog` fallback).
pub trait SystemLogSink {
    fn attach_stderr(program_name: &str) -> PalResult<bool>;
}
