//! Olo's terminal, as a pane of it is drawn and typed into: what Olo Rex Client and Olo
//! Agent Armada both show a terminal on a far host with (Ben, 2026-12-04: "terminals on
//! the remote host with Rex's low-latency code shared and all terminal themes").
//!
//! - [`terminal_pane`]: the renderer (rows cached by Ghostty's row ids, box drawing on
//!   device pixels, Kitty images, smooth scrolling) and its metrics;
//! - [`frame`]: what of a terminal one paint draws, captured once;
//! - [`predict`]: typed letters drawn at once where the host's echo is slow to come back
//!   (what mosh does, kept to what can be made sure of);
//! - [`themes`]: the terminals' colours, Olo's, as a look and the person's choice give them;
//! - [`copy_mode`], [`links`]: text selected by keys, and the links in a pane;
//! - [`mouse`]: where the wheel goes, and what a program that has the mouse is told;
//! - [`settings`]: what of an app's settings all of it reads.
//!
//! These were Olo Rex Client's own modules until 2026-12-04; it uses them from here
//! under the names they had (`crate::frame`, `crate::predict`…).

pub mod copy_mode;
pub mod frame;
pub mod links;
pub mod mouse;
pub mod predict;
pub mod settings;
pub mod terminal_pane;
pub mod themes;
