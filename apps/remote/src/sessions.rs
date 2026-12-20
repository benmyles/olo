//! What `olo-remote` asks `olo-outside` of the programs running there: a
//! line each way for each question, over one connection.

use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
pub enum Ask {
    /// All of them.
    List,
    /// Closes the windows of one, by its session's name, as the person
    /// would.
    Close(String),
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Answer {
    List(Vec<Running>),
    /// Whether it has ended. (It may be asking something: what to do with
    /// unsaved work.)
    Closed(bool),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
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
