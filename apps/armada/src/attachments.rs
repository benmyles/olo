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
//! the line the daemon adds.
//!
//! The bar's: Attach… chooses files (the kit's file panel, many at once), each shown as
//! Mail's composer shows one (its name and size, a way to take it off). Sent, each is put
//! in the agent's own folder first, by the road a paste takes, its progress on the bar;
//! then the message names them, by name alone, and the daemon adds its line saying where
//! each is. One that can't be put sends nothing, and says which and why; one the daemon
//! then refuses is taken away again. A host whose daemon doesn't take a message's files
//! (`DaemonStatus::message_files`) has Attach… off, saying so: files never go another way.

use std::path::PathBuf;

use olo_kit::widgets::{Glyph, GlyphButton};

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

/// What the person did with what is attached.
#[derive(Clone, Debug)]
pub enum AttachMsg {
    /// Attach… pressed: the file panel.
    Choose(AttachFor),
    /// Files chosen, for the draft the bar held when Attach… was pressed (its key).
    Chosen(AttachFor, String, Vec<PathBuf>),
    /// One taken off.
    Remove(AttachFor, usize),
    /// How far putting a message's files on the host is.
    Progress(AttachFor, crate::transfers::Progress),
}

impl Attachments {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    pub fn files(&self) -> &[PathBuf] {
        &self.files
    }

    /// `paths` added after what is attached, each once.
    pub fn add(&mut self, paths: Vec<PathBuf>) {
        for path in paths {
            if !self.files.contains(&path) {
                self.files.push(path);
            }
        }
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
    /// The Attach button, and its width (taken from what is beside it).
    pub(crate) fn attach_button(&mut self, of: AttachFor, cx: &mut Cx<Self>) -> Option<(Element, f32)> {
        let AttachFor::Bar(from) = of;
        let takes = self.status.as_ref().is_some_and(|s| s.message_files);
        let to = self.draft_owner_of(from);
        let harness = to.as_ref().is_some_and(|(_, cli)| *cli != CliKind::Command);
        let busy = self.message_uploading(from);
        let tip = if !takes {
            olo_kit::tr!("This host’s Olo Agent Armada is older: to send files with a message, update it with {}.", olo_kit::words::menu_path(&["Armada", "Set Up This Host Again…"]))
        } else if !harness {
            olo_kit::tr!("A program is given your words alone: files go with a message to an agent.").to_owned()
        } else {
            olo_kit::tr!("Files to send with your message: each is put in the agent’s own folder, and the message tells it where.").to_owned()
        };
        let label = "Attach…";
        let width = olo_kit::widgets::button_width(label, false);
        let button = Button::new(label).enabled(takes && harness && !busy && self.conn.is_some()).tip(tip).on_click(cx.msg(Msg::Attach(AttachMsg::Choose(of))));
        Some((button.into_element(), width))
    }

    /// What is attached, as a row `width` wide above what it goes with (or how far their
    /// putting on the host is, as the message goes): None while nothing is.
    pub(crate) fn attachments_row(&mut self, of: AttachFor, _width: f32, cx: &mut Cx<Self>) -> Option<Element> {
        let AttachFor::Bar(from) = of;
        if let Some(p) = self.message_upload_progress(from) {
            let said = if p.count > 1 { olo_kit::tr!("Putting {} of {} in the agent’s folder: {}…", p.index, p.count, p.name) } else { olo_kit::tr!("Putting {} in the agent’s folder…", p.name) };
            return Some(StringView::new(said).small(true).dim(true).cut(true).height(m::LABEL_ROW).into_element());
        }
        let files = self.message_attached(from).files().to_vec();
        if files.is_empty() {
            return None;
        }
        let mut row = div().w_full().flex().flex_row().flex_wrap().gap(px(m::TIGHT)).items_center();
        for (i, path) in files.iter().enumerate() {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let size = std::fs::metadata(path).map(|m| olo_armada_proto::files::size_said(m.len())).unwrap_or_else(|_| olo_kit::words::tr("can’t be read").to_owned());
            row = row.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .child(StringView::new(format!("{name} ({size})")).small(true))
                    .child(GlyphButton::new(olo_kit::tr!("Remove {}", name), Glyph::Close).id(format!("attached-{i}")).on_click(cx.msg(Msg::Attach(AttachMsg::Remove(of, i))))),
            );
        }
        Some(row.into_element())
    }

    pub(crate) fn attach_message(&mut self, msg: AttachMsg, cx: &mut Cx<Self>) {
        match msg {
            AttachMsg::Choose(of) => {
                let AttachFor::Bar(from) = of;
                let Some((key, _)) = self.draft_owner_of(from) else { return };
                let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
                let to = cx.messenger();
                olo_kit::file_panel::show("Attach Files", olo_kit::file_panel::FilePanel::open(home).multiple(), move |answer| {
                    let chosen = match answer.result {
                        olo_kit::file_panel::PanelResult::Chosen(path) => vec![path],
                        olo_kit::file_panel::PanelResult::Several(paths) => paths,
                        olo_kit::file_panel::PanelResult::Cancelled => return,
                    };
                    to.send(Msg::Attach(AttachMsg::Chosen(of, key, chosen)));
                });
            }
            AttachMsg::Chosen(of, key, paths) => {
                let AttachFor::Bar(from) = of;
                // (To the draft it was chosen for: kept with it where another is in the bar.)
                self.message_attach(from, &key, paths);
                cx.invalidate();
            }
            AttachMsg::Remove(of, i) => {
                let AttachFor::Bar(from) = of;
                self.message_detach(from, i);
                cx.invalidate();
            }
            AttachMsg::Progress(of, progress) => {
                let AttachFor::Bar(from) = of;
                self.message_upload_told(from, progress);
                cx.invalidate();
            }
        }
    }
}
