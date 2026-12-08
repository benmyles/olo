//! Files a person sends with what they write: one control with two users, the message bar
//! (`message_row.rs`: Ben, 2026-12-08, "make sure i can attach files with an attach
//! button on it and by drag and drop") and a pin's `attach` block (ARMADA-HOST-3 C: "if
//! an agent wants something from me, like a screenshot, it can add a button for me to
//! attach that").
//!
//! Each user keeps an [`Attachments`] of its own (the bar one for each agent's draft, put
//! by and back with its text), draws [`ArmadaApp::attach_button`] and
//! [`ArmadaApp::attachments_row`] where it has room for them, and takes what is attached
//! when the person sends or presses. ARMADA-HOST-2 B fills it: the button (the kit's file
//! panel, many files at once), a drop on the control, a paste of files or a picture; each
//! file shown as the kit shows an attachment (its name, size, upload's progress, a way to
//! take it off); and its road to the agent's folder, the agent told where each file is in
//! the line the daemon adds. Until then the control draws nothing and nothing attaches.

use std::path::PathBuf;

use super::*;
use crate::message_row::MessageFrom;

/// Whose files: the bar of a tab (a pin's block joins it in ARMADA-HOST-3 C).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachFor {
    Bar(MessageFrom),
}

/// What is attached and not yet sent.
#[derive(Clone, Debug, Default)]
pub struct Attachments {
    files: Vec<PathBuf>,
}

impl Attachments {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// All of it, taken: as it is sent, or put by with a draft.
    pub fn take(&mut self) -> Attachments {
        std::mem::take(self)
    }

    /// What was taken to be sent and wasn't, back, before what was attached since: what
    /// a person attached is lost no more than what they wrote (each user's rule: the bar's
    /// `give_back`, and a pin's block when it sends).
    pub fn give_back(&mut self, earlier: Attachments) {
        let since = std::mem::replace(&mut self.files, earlier.files);
        self.files.extend(since);
    }
}

impl ArmadaApp {
    /// The Attach button, and its width (taken from what is beside it): None until
    /// ARMADA-HOST-2 B fills it.
    pub(crate) fn attach_button(&mut self, _of: AttachFor, _cx: &mut Cx<Self>) -> Option<(Element, f32)> {
        None
    }

    /// What is attached, as a row `width` wide above what it goes with: None while
    /// nothing is (and until ARMADA-HOST-2 B fills it).
    pub(crate) fn attachments_row(&mut self, _of: AttachFor, _width: f32, _cx: &mut Cx<Self>) -> Option<Element> {
        None
    }
}
