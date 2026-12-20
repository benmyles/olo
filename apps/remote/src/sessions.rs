//! What `olo-remote` asks `olo-outside` of the programs running there: a
//! line each way for each question, over one connection.

use serde::{Deserialize, Serialize};

pub use olo_system::far::Running;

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
