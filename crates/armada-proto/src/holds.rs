//! A slot's places, or a lock, held round a command for as long as a connection is open:
//! `oa slot exec` and `oa lock exec`.
//!
//! On the wire: the client sends [`HOLD_HEADER`] and a [`HoldAsk`] on one line, on the
//! daemon's socket (its own, or an agent's). The daemon answers [`HoldSaid`] lines: a
//! [`HoldSaid::Waiting`] while it waits its turn (once, as it is queued), then one
//! [`HoldSaid::Held`], or a last [`HoldSaid::Refused`] or [`HoldSaid::TimedOut`]. Once
//! held, nothing more is said either way: the places are the connection's until it closes,
//! however its client ends (its command done, a signal, SIGKILL), and given back at once.
//!
//! Who holds is the connection's, never a name the client gives: the agent whose socket it
//! came in on (its handle), or the person (`@NAME`), and the process that connected
//! (`SO_PEERCRED`), as `WHO:PID`.
//!
//! The daemon updated in place while a hold is held: the connection closes as it executes
//! its next build. Its client connects again and asks with `reclaim`; the new daemon keeps
//! every place held as it went for [`RECLAIM_SECS`], for the same holder (the same process
//! on the same socket) to take back at once. What isn't taken back by then is given back.

use serde::{Deserialize, Serialize};

/// What turns a connection into a hold.
pub const HOLD_HEADER: &str = "OLO-HOLD";

/// The longest line either side sends on a hold's connection.
pub const MAX_HOLD_LINE: usize = 4096;

/// How long a new daemon keeps the places held as the one before it went, for their
/// holders to take back.
pub const RECLAIM_SECS: u64 = 30;

/// How long a hold is waited for when its ask says none (`timeout_secs: 0`), and the most
/// it may say.
pub const HOLD_WAIT_DEFAULT_SECS: u64 = 3600;
pub const HOLD_WAIT_MAX_SECS: u64 = 86_400;

/// A slot (a count of how many may do a heavy thing at once) or a lock (one at a time).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HoldKind {
    Slot,
    Lock,
}

impl HoldKind {
    pub fn word(self) -> &'static str {
        match self {
            Self::Slot => "slot",
            Self::Lock => "lock",
        }
    }
}

/// What a hold's client asks, after [`HOLD_HEADER`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HoldAsk {
    pub kind: HoldKind,
    pub name: String,
    /// How many of a slot's places, all at once or none (a lock's is one). Served in the
    /// order asked: one asking for four at the head of the queue waits for four, and those
    /// behind it wait behind it, a place free or not.
    #[serde(default = "one")]
    pub places: u32,
    /// How long it may wait (0: [`HOLD_WAIT_DEFAULT_SECS`]).
    #[serde(default)]
    pub timeout_secs: u64,
    /// Asked again after the daemon went while it held (its command still running).
    #[serde(default)]
    pub reclaim: bool,
}

fn one() -> u32 {
    1
}

/// What the daemon says on a hold's connection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "hold", rename_all = "snake_case")]
pub enum HoldSaid {
    /// Queued: `ahead` asks before it, and who holds now.
    Waiting { ahead: usize, held_by: Vec<String> },
    /// Held, as `holder` (the name `slot list` and `lock list` show).
    Held {
        holder: String,
        /// A reclaim's places were kept for it (false: they had gone, and it was queued
        /// again behind those who asked meanwhile).
        #[serde(default)]
        kept: bool,
    },
    /// Not held, and why (a slot there is none of, more places than it has, a person's).
    Refused { why: String },
    /// Waited for as long as it might.
    TimedOut { why: String },
}
