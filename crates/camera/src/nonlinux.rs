//! Non-Linux fallback for `olo-camera` (no V4L2 subsystem).
//!
//! Real camera queries return no devices / `Error::None`; synthetic
//! `OLO_CAMERA_FAKE=1` test streams remain available.

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

/// The stand-in's id and key.
pub const FAKE: &str = "fake";

/// A camera, as listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Info {
    pub id: String,
    pub key: String,
    pub name: String,
}

/// The cameras there are.
pub fn cameras() -> Vec<Info> {
    Source::from_env().cameras()
}

/// Where cameras come from: the computer, or stand-ins for tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Real,
    One,
    Folder(PathBuf),
}

impl Source {
    pub fn from_env() -> Source {
        match std::env::var_os("OLO_CAMERA_FAKE") {
            None => Source::Real,
            Some(v) if v.is_empty() || v == "0" => Source::Real,
            Some(v) if v.as_encoded_bytes().starts_with(b"/") => Source::Folder(v.into()),
            Some(_) => Source::One,
        }
    }

    pub fn cameras(&self) -> Vec<Info> {
        match self {
            Source::One => vec![Info { id: FAKE.into(), key: FAKE.into(), name: "Test Camera".into() }],
            Source::Real | Source::Folder(_) => Vec::new(),
        }
    }

    pub fn open(&self, id: Option<&str>, want: (u32, u32)) -> Result<Camera, Error> {
        match self {
            Source::One => {
                let info = Info { id: FAKE.into(), key: FAKE.into(), name: "Test Camera".into() };
                if let Some(req) = id && req != FAKE && req != info.name {
                    return Err(Error::NotFound(format!("no camera {req}")));
                }
                let width = want.0.max(64);
                let height = want.1.max(64);
                Ok(Camera {
                    info,
                    format: FAKE.into(),
                    width,
                    height,
                    started: Instant::now(),
                    shown: 0,
                })
            }
            Source::Real | Source::Folder(_) => Err(Error::None),
        }
    }

    pub fn sizes(&self, _info: &Info) -> Vec<(u32, u32)> {
        if *self != Source::Real {
            vec![(1920, 1080), (1280, 720), (640, 480)]
        } else {
            Vec::new()
        }
    }

    pub fn watch(&self, _changed: impl Fn() -> bool + Send + 'static) -> std::io::Result<()> {
        match self {
            Source::One => Ok(()),
            Source::Real | Source::Folder(_) => Err(std::io::Error::from(std::io::ErrorKind::Unsupported)),
        }
    }
}

/// Why a camera couldn't be opened, or stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    None,
    NotFound(String),
    Busy { name: String },
    Denied { name: String, node: String },
    Unreadable { name: String, sends: Vec<String> },
    Bandwidth { name: String },
    Gone { name: String },
    Other { name: String, said: String },
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::None => f.write_str("no camera"),
            Error::NotFound(said) => f.write_str(said),
            Error::Busy { name } => write!(f, "{name}: another program is using it"),
            Error::Denied { name, node } => write!(f, "{name}: not allowed to open {node}"),
            Error::Unreadable { name, sends } => write!(f, "{name}: it sends only {}, which can't be read", sends.join(", ")),
            Error::Bandwidth { name } => write!(f, "{name}: not enough USB bandwidth"),
            Error::Gone { name } => write!(f, "{name} was disconnected"),
            Error::Other { name, said } => write!(f, "{name}: {said}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<Error> for String {
    fn from(e: Error) -> String {
        e.to_string()
    }
}

/// A frame: BGRA, top row first, `width` × `height`.
#[derive(Debug, Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// A camera streaming.
pub struct Camera {
    pub info: Info,
    pub format: String,
    pub width: u32,
    pub height: u32,
    started: Instant,
    shown: u64,
}

pub fn open(id: Option<&str>, want: (u32, u32)) -> Result<Camera, Error> {
    Source::from_env().open(id, want)
}

impl Camera {
    pub fn frame(&mut self) -> Result<Frame, Error> {
        let target = Duration::from_millis(self.shown * 33);
        if let Some(wait) = target.checked_sub(self.started.elapsed()) {
            std::thread::sleep(wait);
        }
        self.shown += 1;
        let len = (self.width as usize) * (self.height as usize) * 4;
        let mut bgra = vec![0u8; len];
        for px in bgra.chunks_exact_mut(4) {
            px[0] = 0x40;
            px[1] = 0x40;
            px[2] = 0x40;
            px[3] = 0xff;
        }
        Ok(Frame { width: self.width, height: self.height, bgra })
    }
}
