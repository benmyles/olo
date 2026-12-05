//! What of an app's settings a terminal's drawing reads: the size of its text and which
//! of Olo's terminal themes it is in. Each app keeps these where it keeps its own
//! (Rex: its pane in Preferences; Agent Armada: its own file) and says them through
//! [`TermChoices`].

use serde::{Deserialize, Serialize};

/// Whether a terminal follows the look's mode, or stays light or dark.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SchemeChoice {
    #[default]
    Auto,
    Light,
    Dark,
}

/// The size the terminals' text comes at, in points.
pub const TEXT_SIZE: f32 = olo_protocol::REX_TEXT_SIZE;
/// The least and the most Bigger and Smaller take it to: the pane's own
/// (`olo_protocol::REX_TEXT_SIZES`).
pub const TEXT_SIZES: (f32, f32) = (olo_protocol::REX_TEXT_SIZES[0], olo_protocol::REX_TEXT_SIZES[olo_protocol::REX_TEXT_SIZES.len() - 1]);
/// Around a terminal's text, in points (across, down).
pub const PADDING: (f32, f32) = (olo_kit_base::metrics::WINDOW_INSET, 6.0);
/// The least contrast a terminal's text is drawn with against what is
/// behind it.
pub const MINIMUM_CONTRAST: f32 = 4.5;

/// The person's choices for their terminals, as an app keeps them.
pub trait TermChoices {
    /// The text's size, in points.
    fn font_size(&self) -> f32;
    fn scheme_choice(&self) -> SchemeChoice;
    /// The colours for light and for dark, by their id among Olo's
    /// (`olo_theme::looks::terminal`); none: the look's own, followed.
    fn light_theme_id(&self) -> Option<&str>;
    fn dark_theme_id(&self) -> Option<&str>;
}

/// The choices alone, for an app that has no more of them than these.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TermLook {
    pub font_size: f32,
    pub scheme_choice: SchemeChoice,
    pub light_theme_id: Option<String>,
    pub dark_theme_id: Option<String>,
}

impl Default for TermLook {
    fn default() -> Self {
        TermLook { font_size: TEXT_SIZE, scheme_choice: SchemeChoice::Auto, light_theme_id: None, dark_theme_id: None }
    }
}

impl TermChoices for TermLook {
    fn font_size(&self) -> f32 {
        self.font_size
    }

    fn scheme_choice(&self) -> SchemeChoice {
        self.scheme_choice
    }

    fn light_theme_id(&self) -> Option<&str> {
        self.light_theme_id.as_deref()
    }

    fn dark_theme_id(&self) -> Option<&str> {
        self.dark_theme_id.as_deref()
    }
}
