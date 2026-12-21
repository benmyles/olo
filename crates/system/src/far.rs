//! What Deskbar hears of another computer that a workspace belongs to, and
//! what it asks of it (docs/designs/remote-workspaces.md): a line of JSON
//! each, between `olo-remote --follow` here and `olo-outside --follow` there.

pub use olo_protocol::far::{App, FarFile};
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
    /// Give that computer this one's build of Olo's programs (in
    /// `~/olo-host`), and connect again. Done by the follower here, and
    /// never sent there.
    SetUp,
    /// Stop doing so. That computer keeps what it had.
    StopSetUp,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Say {
    /// Said first, by the build of Olo's programs there (`~/olo-host/BUILD`;
    /// empty for one that wasn't packed).
    Hello { build: String },
    Line(Line),
    Apps(Vec<App>),
    Running(Vec<Running>),
    Sources(Sources),
    /// By the widgets' numbers.
    Readings(Vec<(u32, Reading)>),
    Note(Note),
    /// The program took back its notification.
    NoteGone(u32),
    /// Its home folder, and what its desktop folder (`~/Desktop`) holds.
    Desktop { home: String, files: Vec<FarFile> },
    /// Giving it Olo's programs failed, and why ([`Ask::SetUp`]).
    SetUpFailed(String),
}

/// How the connection is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Line {
    #[default]
    Connecting,
    Up,
    /// There was one, or there never was, and why.
    Lost(String),
    /// Olo's programs aren't there (`~/olo-host`); `package`: this computer
    /// has them to give ([`Ask::SetUp`]).
    NotSetUp { package: bool },
    /// What's there is another build than this computer's.
    OtherBuild { package: bool },
    /// They're being given to it: how many bytes of how many have gone.
    SettingUp { sent: u64, of: u64 },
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
