//! A job's log, read or followed as it is written: `oa job log JOB_ID [--tail N] [--follow]`.
//!
//! On the wire: the client sends [`JOB_LOG_HEADER`] and a [`JobLogAsk`] on one line, on the
//! daemon's socket (its own, or an agent's). The daemon answers one [`JobLogSaid`] line, then
//! the log's bytes as they are, and closes: at once, or, following, once the job has ended
//! and its last bytes are sent. Nothing is read or sent between writes to the log.
//!
//! Who may read a job's log: a person; the agent that asked for the job, one above that
//! agent, or its tree's lead (as an agent's screen is).

use serde::{Deserialize, Serialize};

use crate::JobRecord;

/// What turns a connection into a job's log.
pub const JOB_LOG_HEADER: &str = "OLO-JOBLOG";

/// The most of a log sent where its last lines are asked for: from no further back.
pub const TAIL_MAX_BYTES: u64 = 4 << 20;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobLogAsk {
    pub job_id: String,
    /// Only its last lines (where the log has them within [`TAIL_MAX_BYTES`]).
    #[serde(default)]
    pub tail_lines: Option<u32>,
    /// Go on sending as it is written, until the job has ended.
    #[serde(default)]
    pub follow: bool,
}

/// The daemon's first line: the job as it stands, or why its log isn't sent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobLogSaid {
    #[serde(default)]
    pub job: Option<JobRecord>,
    #[serde(default)]
    pub refused: Option<String>,
}
