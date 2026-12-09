//! A pin fed by a script (Ben's request 46): its owner's command, which the daemon runs every
//! so many seconds while someone has the pin in front of them, the pin's data becoming what
//! it prints. Set by its owner alone (`oa pin source`); paused, resumed, run now and stopped
//! by its owner, its project's lead or a person. It runs as that agent's job does, in every
//! respect but a job's record: no log, no events of its runs, and it takes no slot.

use serde::{Deserialize, Serialize};

/// The least seconds between two runs of a source, while someone has its pin in front of
/// them.
pub const SOURCE_EVERY_LEAST_SECS: u32 = 2;
/// The least seconds between two runs of a source that runs while nobody looks (`always`).
pub const SOURCE_ALWAYS_EVERY_LEAST_SECS: u32 = 60;
/// The most seconds between two runs a source may ask for: a day.
pub const SOURCE_EVERY_MOST_SECS: u32 = 86_400;
/// How long a run may take, at least and at most: its period, where that is between. (At a
/// 2 s deadline a source failed whenever the host was busy: one step here took 2.4 s under
/// the builds' load.)
pub const SOURCE_DEADLINE_LEAST_SECS: u32 = 10;
pub const SOURCE_DEADLINE_MOST_SECS: u32 = 30;
/// How long a run ended at its deadline (or let go) is given to end on `SIGTERM` before all
/// of it is killed, and how long that is waited for after.
pub const SOURCE_GRACE_SECS: u64 = 2;

/// How long the daemon may hold its answer to a run asked for now (`SourceAsk::Run`: `oa
/// pin source --run`, Update Now) whose deadline is `deadline_secs`: the run's time, then
/// its grace thrice (told to end, killed, its end waited for). Its answer says how the run
/// went, so a run that takes its deadline is answered after it.
pub const fn source_run_held_secs(deadline_secs: u32) -> u64 {
    deadline_secs as u64 + 3 * SOURCE_GRACE_SECS
}

/// The longest any run asked for now holds its answer: what a client waits for its answer
/// beyond its own time for any answer ([`crate::Request::held_before_answer`]). (The app
/// waited 30 s on this computer and 35 s over SSH, and took a run that took its 30 s as
/// its host's trouble, the daemon's word of how it failed read by nobody.)
pub const SOURCE_RUN_HELD_MOST_SECS: u64 = source_run_held_secs(SOURCE_DEADLINE_MOST_SECS);
/// The most sources a project's pins may have, and of them the most that run while nobody
/// looks.
pub const SOURCES_A_PROJECT: usize = 8;
pub const SOURCES_ALWAYS_A_PROJECT: usize = 2;
/// A source whose output hasn't changed for this long, while nobody's place in its project
/// has changed either (a window left on its pins, minimized or unwatched), runs only every
/// [`SOURCE_RESTING_EVERY_SECS`] until one of them changes.
pub const SOURCE_RESTS_AFTER_SECS: u32 = 600;
pub const SOURCE_RESTING_EVERY_SECS: u32 = 60;
/// The most words a source's command may have, and the most bytes of them all.
pub const SOURCE_WORDS_MOST: usize = 64;
pub const SOURCE_COMMAND_MOST_BYTES: usize = 4096;
/// The most characters of a failed run's last line that are kept.
pub const SOURCE_LINE_MOST: usize = 200;

/// A pin's source, as its owner set it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinSource {
    /// The command and its arguments, run as they are (no shell).
    pub command: Vec<String>,
    /// The folder it runs in.
    pub cwd: String,
    /// Seconds between the starts of two runs, while it runs.
    pub every_secs: u32,
    /// What it prints laid over the pin's data, key by key, rather than taking its place.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub merge: bool,
    /// Run while nobody has the pin in front of them too, every
    /// [`SOURCE_ALWAYS_EVERY_LEAST_SECS`] at the least.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub always: bool,
    /// Paused: who paused it (an agent's handle, or "@" and a person's), and it runs only when
    /// someone asks for a run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_by: Option<String>,
    /// When it was set, and by whom (its owner).
    pub set_at: i64,
    pub set_by: String,
}

impl PinSource {
    /// Its command as words a person reads: each word, quoted where it would not read as
    /// one. The same wherever it is said (Activity, `oa pin source`, the app's menu and
    /// alert), so what runs as the account reads one way.
    pub fn command_said(&self) -> String {
        self.command
            .iter()
            .map(|w| if !w.is_empty() && w.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=:,@%+".contains(c)) { w.clone() } else { format!("'{}'", w.replace('\'', "'\\''")) })
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// How a pin's source has gone: what a person and its owner are told of it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinSourceState {
    /// When its last run ended, well or not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<i64>,
    /// Since when its runs have failed: none, its last run went well (or none has run).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failing_since: Option<i64>,
    /// How its last run failed, in words, with its last line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<String>,
    /// How often it runs now, where that isn't as it was set, and why: a source no one has
    /// in front of them doesn't run; one resting runs every minute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub every_now_secs: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why_now: Option<String>,
    /// In an answer alone, on a pin with no source now: why the source it had was taken off
    /// as it was asked (the pin given to another owner, whose command it isn't). Never kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taken_off: Option<String>,
}

/// What is asked of a pin's source (`Request::PinSource`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum SourceAsk {
    /// Its command set, replacing any: its owner's alone. `cwd` none: the owner's working
    /// folder.
    Set {
        command: Vec<String>,
        #[serde(default)]
        cwd: Option<String>,
        every_secs: u32,
        #[serde(default)]
        merge: bool,
        #[serde(default)]
        always: bool,
    },
    /// Paused: it runs only when a run is asked for.
    Pause,
    Resume,
    /// Run once now (waited for, and answered with the pin as it then is); a run under way is
    /// waited for instead of starting a second.
    Run,
    /// Taken off the pin: the pin keeps its data, and nothing updates it.
    Off,
    /// A newer `oa`'s ask: refused, in words.
    #[serde(other)]
    Unknown,
}
