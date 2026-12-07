//! A terminal's SSH keys from its typist's desktop: the keys channel.
//!
//! Each run of the app opens one keys channel to each host it is connected to, beside its
//! push stream, named by the writer id it types into terminals with
//! ([`crate::Request::PtyInput`]'s `writer`). When ssh or git in a terminal asks the
//! terminal's SSH agent for keys, the daemon asks the desktop of whoever last typed in that
//! terminal, over that person's channel; the desktop answers from Olo Passwords (on Olo) or
//! its own SSH agent (1Password's, elsewhere). Nobody typed there, or their app has no
//! channel: the terminal has the vault's keys alone.
//!
//! On the wire: the client sends [`KEYS_HEADER`] and its writer id (the local socket:
//! `KEYS <writer>`; the QUIC bridge: `AUTH <token> KEYS <writer>`; over SSH: the stdio
//! bridge's `--mode keys --writer <writer>`). The daemon answers one [`KeysReady`] line,
//! then sends a [`KeysAsk`] line for each request and reads a [`KeysAnswer`] line for each;
//! lines are JSON, each at most [`MAX_KEYS_LINE`] bytes.

use serde::{Deserialize, Serialize};

/// What opens a keys channel.
pub const KEYS_HEADER: &str = "KEYS";

/// The longest line either side sends on a keys channel: an agent message of at most
/// 256 KiB, in base64, with room for the rest.
pub const MAX_KEYS_LINE: usize = 360 * 1024;

/// The longest agent message relayed (OpenSSH's own agent's limit).
pub const MAX_AGENT_MESSAGE: usize = 256 * 1024;

/// A writer id is a name of the app's own making: at most this long, of `[A-Za-z0-9-]`.
pub const MAX_WRITER_LEN: usize = 64;

/// Whether `writer` is a writer id a channel may be opened for.
pub fn writer_ok(writer: &str) -> bool {
    !writer.is_empty() && writer.len() <= MAX_WRITER_LEN && writer.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// The daemon's first line on a keys channel: it is the channel for that writer now, as
/// its `generation`-th (a later channel for the same writer replaces it).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeysReady {
    pub ready: u64,
}

/// A terminal's SSH agent asks the typist's desktop: `msg` is an agent-protocol message
/// (base64, without its length), only ever `REQUEST_IDENTITIES` or `SIGN_REQUEST`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeysAsk {
    pub id: u64,
    /// The terminal (`tree/handle`), for the desktop to say whose keys are asked for.
    pub terminal: String,
    pub msg: String,
}

/// The desktop's answer to [`KeysAsk`] `id`: the agent's reply message (base64), or none:
/// it has nothing to answer with (keys off for this host, nobody to ask), which the
/// terminal's agent takes as no keys, or a refusal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeysAnswer {
    pub id: u64,
    #[serde(default)]
    pub answer: Option<String>,
}
