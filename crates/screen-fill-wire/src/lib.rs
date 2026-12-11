//! The secret-free part of guarded fills, shared by the helper, compositor
//! and Armada. A report counts dispatched characters, including a prefix
//! when a later character was refused.

use serde::{Deserialize, Serialize};

pub const REFUSED_EXIT: i32 = 3;
pub const MAX_INPUT_BYTES: usize = 4096;
pub const CAPABILITY: &str = "olo-screen-fill-v2";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Find {
    pub window: u64,
    pub role: Option<String>,
    pub name: Option<String>,
}

impl Find {
    pub fn parse(args: &[String]) -> Result<Self, Refusal> {
        let (mut window, mut role, mut name) = (None, None, None);
        let mut args = args.iter();
        while let Some(flag) = args.next() {
            let value = args.next().filter(|s| !s.starts_with("--") && !s.trim().is_empty()).ok_or(Refusal::FindRequired)?;
            match flag.as_str() {
                "--window" if window.is_none() => window = Some(value.parse().map_err(|_| Refusal::FindRequired)?),
                "--role" if role.is_none() => role = Some(value.clone()),
                "--name" if name.is_none() => name = Some(value.clone()),
                "--match" if role.is_none() && name.is_none() => {
                    let (r, n) = value.split_once(':').ok_or(Refusal::FindRequired)?;
                    role = Some(r.into());
                    name = Some(n.into());
                }
                _ => return Err(Refusal::FindRequired),
            }
        }
        let find = Self { window: window.ok_or(Refusal::FindRequired)?, role, name };
        find.validate()?;
        Ok(find)
    }

    pub fn validate(&self) -> Result<(), Refusal> {
        let labels = [self.role.as_deref(), self.name.as_deref()];
        if self.window == 0 || labels.iter().all(Option::is_none) || labels.into_iter().flatten().any(|s| s.trim().is_empty() || s.len() > 1024 || s.chars().any(char::is_control)) {
            return Err(Refusal::FindRequired);
        }
        Ok(())
    }
}

/// The labels a person sees before confirming. The guard comes from this
/// screen's compositor and can only be used with the same live focus.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub window: u64,
    pub title: String,
    pub role: String,
    pub name: String,
    pub guard: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub confirmed: usize,
    pub reason: Option<Refusal>,
}

impl Report {
    pub fn refused(reason: Refusal) -> Self {
        Self { confirmed: 0, reason: Some(reason) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    FindRequired,
    NoMatch,
    Ambiguous,
    FieldNotFocused,
    WindowNotFocused,
    FocusChanged,
    KeyboardGrabbed,
    PopupOpen,
    Locked,
    NoTextInput,
    Unsupported,
    InvalidInput,
    DeliveryUnknown,
}

impl Refusal {
    pub fn words(self) -> &'static str {
        match self {
            Self::FindRequired => "Give --window ID and a field to find with --name, --role or --match.",
            Self::NoMatch => "No shown editable field matches.",
            Self::Ambiguous => "More than one field matches.",
            Self::FieldNotFocused => "The matching field does not have the keyboard.",
            Self::WindowNotFocused => "The chosen window does not have the keyboard.",
            Self::FocusChanged => "The screen or keyboard focus changed. Check the field again.",
            Self::KeyboardGrabbed => "Another input handler holds the keyboard.",
            Self::PopupOpen => "Press Esc to close the pop-up, then fill again.",
            Self::Locked => "The screen is locked.",
            Self::NoTextInput => "The chosen window has no active Wayland text input.",
            Self::Unsupported => "This host does not support guarded fills. Update Olo and Set Up Agent Screens again.",
            Self::InvalidInput => "The fill needs valid text within its size limit.",
            Self::DeliveryUnknown => "The screen stopped answering. The last character may have reached the window.",
        }
    }
}
