//! What `olo-outside` and `olo-remote` say to each other: JSON messages, a
//! window's picture as bytes after its own. Everything the host says goes
//! through one zstd stream, which finds again what it sent before.

use std::io::{self, Read, Write};

use olo_remote_clip::Clip;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::pixels::Rect;

/// Raised with any change to what crosses.
pub const VERSION: u32 = 8;
/// The longest message taken, and the largest picture, in pixels a side.
const LONGEST: usize = 600 << 20;
pub const LARGEST: i32 = 16384;

/// What the host says.
#[derive(Debug, Serialize, Deserialize)]
pub enum Told {
    Hello {
        version: u32,
        /// Its session, to come back to it.
        session: String,
    },
    /// Every window it has was said: others are gone.
    Those,
    Window(u32, Top),
    Popup(u32, Popup),
    /// A popup moved, as its program asked.
    Moved(u32, Popup),
    /// A window's picture: what changed of it ([`crate::pixels`]) follows. One
    /// of another size keeps what both sizes have.
    Frame(Frame),
    /// The program hid it (its picture is gone), or it is gone itself.
    Hidden(u32),
    Closed(u32),
    Cursor(Cursor),
    /// Where the caret is, if it's in a field that shows what's typed; and
    /// the last input whose letter is drawn.
    Caret(Option<Caret>, u64),
    /// It heard [`Said::Here`]: the line carries.
    Here,
    /// The program has taken the input up to this number.
    Answered(u64),
    /// The program asks for something of its window.
    Ask(u32, Ask),
    /// Of copying and pasting; a piece of what's pasted follows its own.
    Clip(Clip),
    /// The program ended, and said this.
    Bye(Option<String>),
    /// What its windows show, as [`Said::Trees`] asked under this number:
    /// each window's widgets, as its program tells the accessibility bus.
    Trees(u64, Vec<(u32, olo_kit::commands::WindowTree)>),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Top {
    pub title: String,
    pub app_id: String,
    pub parent: Option<u32>,
    pub least: (i32, i32),
    pub most: (i32, i32),
    /// The program leaves the frame to the desktop.
    pub framed: bool,
}

/// Where a popup goes, as `xdg_positioner` says it: its desktop decides.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Popup {
    pub parent: u32,
    pub size: (i32, i32),
    pub anchor: Rect,
    pub edge: u32,
    pub gravity: u32,
    pub adjust: u32,
    pub offset: (i32, i32),
    /// It takes the keyboard, and goes at a press elsewhere.
    pub grabs: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Frame {
    pub id: u32,
    pub number: u64,
    /// Its picture's size in pixels, and the window's in points.
    pub pixels: (i32, i32),
    pub size: (i32, i32),
    /// The window proper, without the shadow the program draws.
    pub inner: Rect,
    /// The size it was asked to be as it drew this (0: as it likes).
    pub asked: (i32, i32),
    /// Where it takes the pointer (none said: everywhere).
    pub input: Option<Vec<Rect>>,
    /// It's only better than it was, and not all of that is here yet: not to
    /// be shown for itself.
    pub more: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Cursor {
    Hidden,
    /// `wp_cursor_shape_device_v1`'s number.
    Shape(u32),
    /// Its size and hot spot in pixels, its scale; BGRA follows.
    Picture { size: (i32, i32), hot: (i32, i32), scale: i32 },
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum Ask {
    Move,
    Resize(u32),
    Menu(i32, i32),
    Maximize(bool),
    Fullscreen(bool),
    Minimize,
}

/// What the viewer says. Input is numbered, for [`Told::Answered`].
#[derive(Debug, Serialize, Deserialize)]
pub enum Said {
    Hello { version: u32, scale: f64, screen: (i32, i32) },
    Scale(f64),
    Keymap(String),
    /// The window's size and state; a side that is 0 is the program's to choose.
    Sized { id: u32, size: (i32, i32), active: bool, maximized: bool, fullscreen: bool, tiled: bool },
    /// Where its desktop put a popup.
    Placed(u32, Rect),
    Close(u32),
    /// A popup's desktop put it away.
    Dismissed(u32),
    Focus(Option<u32>),
    Key { number: u64, code: u32, down: bool, again: bool },
    Modifiers { held: u32, latched: u32, locked: u32, group: u32 },
    /// The pointer's place in a window, or that it left.
    Pointer(Option<(u32, f64, f64)>),
    Button { number: u64, code: u32, down: bool },
    Scroll(Scroll),
    /// A picture came and was read.
    Took(u64),
    Here,
    Clip(Clip),
    /// An agent asks what the windows show: answered by [`Told::Trees`].
    Trees(u64),
}

/// A caret in a window, in its points.
#[derive(Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct Caret {
    pub id: u32,
    pub at: Rect,
    /// What's drawn between there and where it is: a program may say where
    /// it was before its last letter (Firefox).
    pub past: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Scroll {
    pub by: (f64, f64),
    /// In 120ths of a wheel's notch.
    pub notches: (i32, i32),
    pub stopped: (bool, bool),
    /// `wl_pointer.axis_source`.
    pub source: Option<u32>,
}

/// Writes a message and what follows it.
pub fn put(to: &mut impl Write, what: &impl Serialize, after: &[u8]) -> io::Result<()> {
    let said = serde_json::to_vec(what)?;
    to.write_all(&(said.len() as u32).to_le_bytes())?;
    to.write_all(&(after.len() as u32).to_le_bytes())?;
    to.write_all(&said)?;
    to.write_all(after)
}

/// The next message, or None at the end.
pub fn take<T: DeserializeOwned>(from: &mut impl Read) -> io::Result<Option<(T, Vec<u8>)>> {
    let mut head = [0; 8];
    match from.read(&mut head[..1])? {
        0 => return Ok(None),
        _ => from.read_exact(&mut head[1..])?,
    }
    let [a, b] = [0, 4].map(|i| u32::from_le_bytes([head[i], head[i + 1], head[i + 2], head[i + 3]]) as usize);
    if a > 1 << 24 || b > LONGEST {
        return Err(io::Error::other("what came isn't a message"));
    }
    let read = |from: &mut dyn Read, n: usize| -> io::Result<Vec<u8>> {
        // (As it comes, not all at once on the sender's word.)
        let mut bytes = Vec::new();
        if from.take(n as u64).read_to_end(&mut bytes)? < n {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(bytes)
    };
    let said = read(from, a)?;
    let after = read(from, b)?;
    Ok(Some((serde_json::from_slice(&said)?, after)))
}
