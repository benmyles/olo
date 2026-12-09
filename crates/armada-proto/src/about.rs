//! What a person had in front of them as they sent a message: where, and what was
//! selected there, by ids (ARMADA-HOST-3 B2; Ben, 2026-12-08: "if i select an item in a
//! column/table and then type something in the bottom message bar it should provide the
//! context of what i had selected to the agent"). The app sends a place and ids, never
//! words: the daemon says the place and each item from its own records, in its own line
//! under who sent it, and uses nothing of the app's `place` words then. Only a person's
//! message carries it: an agent's is ignored. (An older daemon ignores the field, and the
//! app's `place` words stand; a daemon that reads it says so, `DaemonStatus::sent_about`.)

use serde::{Deserialize, Serialize};

/// The longest id a daemon looks up: a longer one is said as no item there. (Only the
/// first five of a message's are looked up; the rest are counted.)
pub const ABOUT_ID_MAX: usize = 200;

/// Where a person sent a message from, and what was selected there ([`crate::Request::Send`]'s
/// `about`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "from", rename_all = "snake_case")]
pub enum SentAbout {
    /// The Agent Pins tab: the daemon names the pins it shows (the project's).
    Pins,
    /// The Status Board, in `view`, with what was selected there.
    Board {
        #[serde(default)]
        view: BoardViewShown,
        /// Its entries, by id.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        entries: Vec<String>,
        /// Jobs, by id.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        jobs: Vec<String>,
        /// Slots, by name.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        slots: Vec<String>,
    },
    /// A place a newer app names that this daemon doesn't know: said as the Status Board,
    /// never refused.
    #[serde(other)]
    Unknown,
}

/// Which of the Status Board's views showed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoardViewShown {
    List,
    Board,
    Fleet,
    Jobs,
    /// One this daemon doesn't know (a newer app's), or none said: the Status Board alone.
    #[default]
    #[serde(other)]
    Unknown,
}

impl SentAbout {
    /// The place in words, as the line before a person's message says where they sent it
    /// from.
    pub fn place(&self) -> &'static str {
        match self {
            SentAbout::Pins => "Olo Agent Armada's Agent Pins tab",
            SentAbout::Board { view: BoardViewShown::List, .. } => "Olo Agent Armada's Status Board (its List)",
            SentAbout::Board { view: BoardViewShown::Board, .. } => "Olo Agent Armada's Status Board (its Board)",
            SentAbout::Board { view: BoardViewShown::Fleet, .. } => "Olo Agent Armada's Status Board (its Fleet)",
            SentAbout::Board { view: BoardViewShown::Jobs, .. } => "Olo Agent Armada's Status Board (its Jobs)",
            SentAbout::Board { view: BoardViewShown::Unknown, .. } | SentAbout::Unknown => "Olo Agent Armada's Status Board",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A newer app's place, or view, is the Status Board, never a message refused; and the
    /// ids of a kind this daemon doesn't know are passed over.
    #[test]
    fn a_newer_apps_place_is_the_status_board() {
        let newer: SentAbout = serde_json::from_str(r#"{"from":"timeline","at":3}"#).unwrap();
        assert_eq!(newer.place(), "Olo Agent Armada's Status Board");
        let view: SentAbout = serde_json::from_str(r#"{"from":"board","view":"gantt","entries":["e1"],"locks":["l"]}"#).unwrap();
        assert_eq!(view, SentAbout::Board { view: BoardViewShown::Unknown, entries: vec!["e1".into()], jobs: Vec::new(), slots: Vec::new() });
        assert_eq!(view.place(), "Olo Agent Armada's Status Board");
    }
}
