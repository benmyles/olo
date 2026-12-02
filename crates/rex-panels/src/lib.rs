//! The Host and Rex Server pages of Olo Rex Client, for both programs
//! that show them.
//!
//! Host management is in Preferences ▸ Olo Rex Client (Ben, 2026-12-02:
//! "all the host management etc for olo rex client should have moved
//! under preferences too everything should be in there"), which is
//! another program than the one that holds the connections. These two
//! pages are the largest of it, and hand-tuned over many reviews (every
//! line of a host's things, a server's services, people and log, each
//! stage of a change put to the person). They are not drawn twice: the
//! drawing is here, made from records ([`records`]) that the app keeps
//! and says to its pane as they are, over its manage socket
//! (`olo-rex-manage`: the `host` and `server` pages). What a button asks
//! ([`host_panel::HostDo`], [`server_panel::ServerDo`]) goes back the
//! same way and is done by the app, as its own windows' buttons were.
//!
//! - [`records`]: how a far host stands and what it has of Olo's, which
//!   host is shown and what is being done to it, a host's Rex server as
//!   root last found it.
//! - [`host_panel`], [`server_panel`]: the pages, drawn from them.
//! - [`parts`]: the lights, wells and command lines they are made of.
//!
//! A window that shows a page keeps its lists' rows ([`Holds`]): a list
//! draws its cells from its window's view as it is when they are wanted.

pub mod host_panel;
pub mod parts;
pub mod records;
pub mod server_panel;

/// What a window that shows these pages keeps for their lists.
pub trait Holds: olo_kit::View {
    /// The Host page's screens ([`host_panel::screen_lines`]), as they
    /// were when the page was last drawn.
    fn host_screen_lines(&self) -> &[host_panel::ScreenLine];
    /// The Server page's people ([`server_panel::person_rows`]).
    fn server_rows(&self) -> &[server_panel::PersonRow];
}
