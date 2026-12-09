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

/// The longest ask a bridge reads (a job's id is a few dozen bytes).
pub const MAX_ASK: usize = 4096;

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
    /// Where in the log the bytes sent begin (its last lines asked for): 0, all of it. An
    /// older daemon says nothing, 0.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub from: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// A terminal's escapes taken out of bytes as they come, for `oa job log` and the app's
/// Save Log As… alike (a sequence may be cut between two reads): CSI, OSC, the strings
/// (DCS, APC, PM and SOS, to their `ESC \`), those with intermediates (`ESC ( B`) and the
/// two-byte ones. A carriage return a newline doesn't follow (a
/// progress bar's) ends a line, so each state it drew is a line of its own.
#[derive(Default)]
pub struct Stripper {
    state: Strip,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Strip {
    #[default]
    Text,
    Return,
    Escape,
    /// After `ESC` and an intermediate (0x20 to 0x2f): till its final byte.
    EscInter,
    Csi,
    Osc,
    OscEscape,
    /// A string's (`ESC P`, `ESC _`, `ESC ^`, `ESC X`): till `ESC \`.
    Str,
    StrEscape,
}

impl Stripper {
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(bytes.len());
        for &b in bytes {
            if self.state == Strip::Return {
                out.push(b'\n');
                self.state = Strip::Text;
                if b == b'\n' {
                    continue;
                }
            }
            self.state = match (self.state, b) {
                (Strip::Text, 0x1b) => Strip::Escape,
                (Strip::Text, b'\r') => Strip::Return,
                (Strip::Text, _) => {
                    out.push(b);
                    Strip::Text
                }
                (Strip::Escape, b'[') => Strip::Csi,
                (Strip::Escape, b']') => Strip::Osc,
                (Strip::Escape, b'P' | b'_' | b'^' | b'X') => Strip::Str,
                (Strip::Escape | Strip::EscInter, 0x20..=0x2f) => Strip::EscInter,
                (Strip::Escape | Strip::EscInter, _) => Strip::Text,
                (Strip::Csi, 0x40..=0x7e) => Strip::Text,
                (Strip::Csi, _) => Strip::Csi,
                (Strip::Osc, 0x07) => Strip::Text,
                (Strip::Osc, 0x1b) => Strip::OscEscape,
                (Strip::Osc, _) => Strip::Osc,
                (Strip::OscEscape, b'\\') => Strip::Text,
                (Strip::OscEscape, _) => Strip::Osc,
                (Strip::Str, 0x1b) => Strip::StrEscape,
                (Strip::Str, _) => Strip::Str,
                (Strip::StrEscape, b'\\') => Strip::Text,
                (Strip::StrEscape, _) => Strip::Str,
                (Strip::Return, _) => unreachable!("taken above"),
            };
        }
        out
    }
}
