//! What Deskbar hears of another computer that a workspace belongs to, and
//! what it asks of it (docs/designs/remote-workspaces.md): a line of JSON
//! each, between `olo-remote --follow` here and `olo-outside --follow` there.

use olo_protocol::deskbar::Widget;
use serde::{Deserialize, Serialize};

use crate::meters::{Reading, Sources};

#[derive(Debug, Serialize, Deserialize)]
pub enum Ask {
    /// What runs there may have changed: say it again. (A lost connection
    /// is also tried again at once.)
    Look,
    /// Read what these widgets measure from now on, and nothing else.
    Read(Vec<Widget>),
    /// An action of a notification was chosen, by the number and the name
    /// its program gave it.
    Chose(u32, String),
    /// A notification went from the screen.
    Gone(u32),
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Say {
    Line(Line),
    Apps(Vec<App>),
    Running(Vec<Running>),
    Sources(Sources),
    /// By the widgets' numbers.
    Readings(Vec<(u32, Reading)>),
    Note(Note),
    /// The program took back its notification.
    NoteGone(u32),
}

/// How the connection is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Line {
    #[default]
    Connecting,
    Up,
    /// There was one, or there never was, and why.
    Lost(String),
}

/// An application installed there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct App {
    /// Its program's file name for one of Olo's, else its desktop entry's.
    pub id: String,
    pub name: String,
    pub icon: String,
    pub categories: Vec<String>,
    /// What starts it, a word each.
    pub command: Vec<String>,
}

/// A program whose session goes on there, shown or not.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Running {
    pub session: String,
    /// Its file's name.
    pub program: String,
    pub titles: Vec<String>,
    /// Someone shows it now.
    pub shown: bool,
    /// How many seconds nobody has.
    pub left: u64,
}

impl Running {
    /// What its windows are called, or what it is where they say nothing.
    pub fn called(&self) -> String {
        let titles: Vec<&str> = self.titles.iter().map(String::as_str).filter(|t| !t.is_empty()).collect();
        if titles.is_empty() { self.program.clone() } else { titles.join(", ") }
    }
}

/// A notification of a program there.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    /// The same number again is the same one, changed.
    pub id: u32,
    pub app: String,
    pub icon: String,
    pub title: String,
    pub body: String,
    /// Each action's name and label ("default": a click on it).
    pub actions: Vec<(String, String)>,
    pub urgent: bool,
}
