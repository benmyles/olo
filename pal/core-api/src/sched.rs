//! Thread scheduling, I/O priority, and process hardening primitives.
//!
//! Capabilities unavailable on a target OS (for example `uclamp` or Linux
//! `ioprio_set` on BSD) return `PalError::Unsupported` so callers degrade cleanly.

use serde::{Deserialize, Serialize};

use crate::{
    PalResult,
    process::{Pid, Signal, Tid},
};

/// Scheduling class for a thread or process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SchedulePolicy {
    Normal,
    Batch,
    Idle,
    Fifo { priority: u32 },
    RoundRobin { priority: u32 },
    Deadline,
}

/// I/O scheduling class.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IoPriorityClass {
    RealTime { level: u8 },
    BestEffort { level: u8 },
    Idle,
}

/// Thread utilization clamp hint (0..=1024 on Linux; advisory/unsupported on BSD).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct UtilClamp {
    pub min: Option<u32>,
    pub max: Option<u32>,
}

/// Resource limit kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceKind {
    OpenFiles,
    CoreSize,
    RealtimePrio,
}

/// Soft and hard resource limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceLimit {
    pub soft: u64,
    pub hard: u64,
}

/// Thread and process scheduling control (ZST).
pub trait ThreadScheduler {
    fn set_nice(pid: Pid, nice: i32) -> PalResult<()>;
    fn set_policy(tid: Tid, policy: SchedulePolicy, reset_on_fork: bool) -> PalResult<()>;
    fn get_policy(tid: Tid) -> PalResult<SchedulePolicy>;
    fn set_util_clamp(tid: Tid, clamp: UtilClamp) -> PalResult<()>;
    fn get_util_clamp(tid: Tid) -> PalResult<UtilClamp>;
    fn set_io_priority(pid: Pid, prio: IoPriorityClass) -> PalResult<()>;
    /// Read the raw OS I/O priority value for `pid` (0 on platforms without I/O priorities).
    fn get_io_priority(pid: Pid) -> PalResult<i32>;
    /// Restore a raw OS I/O priority value previously returned by `get_io_priority`.
    fn set_io_priority_raw(pid: Pid, raw: i32) -> PalResult<()>;
    /// Configure deadline scheduling (Linux `SCHED_DEADLINE`; `Unsupported` elsewhere).
    fn set_deadline(tid: Tid, runtime_ns: u64, deadline_ns: u64, period_ns: u64, reset_on_fork: bool) -> PalResult<()>;
}

/// Process allocator tuning and heap compaction hints (ZST).
pub trait AllocatorControl {
    /// Return unused heap pages to the OS (`malloc_trim(0)` on glibc; `false` elsewhere).
    fn trim_heap() -> bool;
    /// Tune allocator thresholds for streaming large buffers (`mallopt` on glibc; `false` elsewhere).
    fn tune_streaming_heap(mmap_threshold: usize, trim_threshold: usize) -> bool;
}

/// Process security hardening and descriptor hygiene (ZST).
pub trait ProcessHardening {
    fn set_dumpable(dumpable: bool) -> PalResult<()>;
    fn is_dumpable() -> PalResult<bool>;
    fn set_parent_death_signal(signal: Signal) -> PalResult<()>;
    fn clear_parent_death_signal() -> PalResult<()>;
    fn mark_fds_cloexec_from(first_fd: u32) -> PalResult<()>;
    fn close_fds_from(first_fd: u32) -> PalResult<()>;
    fn close_fds_from_except(first_fd: u32, keep_fd: u32) -> PalResult<()>;
    fn get_rlimit(kind: ResourceKind) -> PalResult<ResourceLimit>;
    fn set_rlimit(kind: ResourceKind, limit: ResourceLimit) -> PalResult<()>;
}
