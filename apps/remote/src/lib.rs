//! What both ends of a window from outside Olo share: what they say to each
//! other ([`wire`]) and how a picture goes as what changed of it
//! ([`pixels`]); and what is asked of the programs left running there
//! ([`sessions`]). docs/designs/remote-windows.md has the design.

pub mod pixels;
pub mod sessions;
pub mod wire;
