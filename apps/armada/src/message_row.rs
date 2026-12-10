//! A bar that sends a message to an agent through the daemon: under an agent's terminal,
//! and a second tab's to use ([`MessageRow`], its words, its receipt).
//!
//! The Agent tab shows it under every agent's terminal, always (Ben, 2026-12-08: "let's
//! just always show the send message bar"); what is typed in the terminal itself is said
//! to be the person's by a prompt hook (ARMADA-HOST-1). It has two jobs (Ben, 2026-12-07). **It says
//! who sent it and from where:** a message is marked as the person's
//! (`MessageEnvelope::Human`: the daemon marks a person's message so, whatever is
//! claimed, and the menu that let one claim to be an agent is gone), and the agent is
//! told who and from where, in a line the daemon writes from the connection's own
//! identity and the bar's place ("[Message from ben, sent from Olo Agent Armada's Agent
//! tab]"). **It is the place to write that nothing arriving can disturb:** the terminal's
//! input box is the harness's, and a message arriving there lands in the middle of a
//! half-written line ("when you get messages coming in they mess with what i have
//! partially typed in the tui message area"). The bar's text is the app's own: nothing
//! the daemon or an agent does changes or sends it; each agent has its draft, kept while
//! another agent or tab is shown, across a reconnect and through an in-place reload; it
//! takes several lines (Return sends, Shift+Return starts a new line), growing to
//! [`MOST_LINES`] (or two-fifths of the tab) and then scrolling. A message is given at once where the agent waits,
//! between its steps where it is working, or kept in its inbox where it isn't running;
//! what became of it is said once, from the daemon's receipt, and goes when the person
//! types again. Nothing loses what a person wrote: what is sent leaves the field at once,
//! and comes back if the daemon didn't take it (the connection gone, a refusal, a receipt
//! that says it failed), with what was attached: into the field if that agent's draft is
//! there, else into its draft, before whatever was written since ([`ArmadaApp::give_back`]).
//!
//! **Status has one too** (Ben, 2026-12-08: "if i select an item … and then type something
//! in the bottom message bar it should provide the context of what i had selected to the
//! agent"): to the owner of what is selected there, else the project's lead; a draft a
//! project, whoever it goes to as the selection changes. It sends what is selected (the
//! view and the ids, `SentAbout`) and the daemon tells the agent what that is from its own
//! records, under who sent it; an owner that isn't an agent of the project is said, and
//! the message goes to the lead. With no lead either, Send is off and the hint says why.
//!
//! **And the Agent Pins tab** (Ben, 2026-12-08: "in case i want to send something about the
//! pins that isn't specific to one pin but when i send a message from there it should give
//! you context that i sent from the pins tab"): at the tab's foot, to the project's lead,
//! about the pins as a whole (no pin is chosen for it: `SentAbout::Pins`, and the daemon
//! names the pins the tab shows, from its own records, in its own words for the place); a
//! draft a project. With no lead, or one that is a command, Send is off and the hint says
//! so, in Status's words. Where the tab is short it gives way before a pin's box does
//! ([`PINS_BAR_LEAST`]); the picture drawn for a pin's agent is the pin's box alone, and
//! has none of it.
//!
//! **A harness's own command goes as typed.** One line beginning with "/" ("/compact",
//! "/model sonnet") is given to a harness as its own command, with no line before it (it
//! is one only as the first thing in its input): the daemon decides it, for a person's
//! message alone (`olo_armada_proto::is_own_command`). The status line says so as the line
//! is written, and the receipt after ("Given to builder as its own command.").

use std::collections::HashMap;

use olo_armada_proto::{DeliveryStatus, KeptBecause, SendReceipt};
use olo_kit::ScrollHandle;
use olo_kit::widgets::ScrollView;

use super::*;
use crate::attachments::{AttachFor, Attached, Attachments};

/// The most lines the bar grows to before it scrolls.
const MOST_LINES: usize = 5;
/// How far outside its controls the bar's outline is drawn while files are dragged over it
/// (`olo_kit::dnd::taking`): its line two points wide, two points clear of them, inside the
/// room round the bar.
const DROP_OUT: f32 = 4.0;

/// The least the pins keep over the Agent Pins tab's bar: a pin's title, two lines of it and
/// its foot, in their well.
const PINS_KEEP: f32 = 120.0;

/// The least height of the Agent Pins tab with its bar: under it, the bar gives way and the
/// pins have the tab (its head, [`PINS_KEEP`], the bar a line and the gaps: 180 points; a
/// horizontal third of the smallest screen has less).
pub(crate) const PINS_BAR_LEAST: f32 = m::LABEL_ROW + m::STACK + PINS_KEEP + m::STACK + m::CONTROL_HEIGHT;

/// Which bar: each place that has one keeps its own field and drafts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageFrom {
    /// Under the agent's terminal, to the agent shown.
    Agent,
    /// At Status's foot, to the owner of what is selected there, else the lead.
    Status,
    /// At the Agent Pins tab's foot, to the project's lead, about the pins as a whole.
    Pins,
}

impl MessageFrom {
    /// Where the person sent it from, as the agent is told ("sent from …") by a daemon
    /// that doesn't read `about` (one that does says the place itself, with the view).
    fn place(self) -> &'static str {
        match self {
            MessageFrom::Agent => "Olo Agent Armada's Agent tab",
            MessageFrom::Status => "Olo Agent Armada's Status tab",
            MessageFrom::Pins => "Olo Agent Armada's Agent Pins tab",
        }
    }
}

#[derive(Clone)]
pub enum MessageMsg {
    Typed(MessageFrom),
    Send(MessageFrom),
    /// What became of a message, in words, and whether that is a failure; and what it
    /// held, given back, if the daemon didn't take it.
    Said(MessageFrom, (String, bool), Option<Sending>),
}

/// A message on its way: whose draft it was, its words and what was attached.
#[derive(Clone)]
pub struct Sending {
    key: String,
    text: String,
    attached: Attachments,
}

/// What became of a send, as the worker found it.
enum Outcome {
    /// The daemon took it: what it did with it.
    Receipts(Vec<SendReceipt>),
    /// The daemon answered, and refused it.
    Refused(String),
    /// No answer came (the connection, the bridge, the daemon gone): it may have been
    /// taken or not.
    NoAnswer(String),
}

/// A bar's own: its field, each agent's draft, whose draft the field holds now, and what
/// the status line says of its last message (to take away when the person types again).
/// Files go with it ([`crate::attachments`]): what is attached is part of the draft, put by
/// and back with its text as another agent is shown, and taken as it is sent.
pub struct MessageRow {
    pub field: Child<TextField>,
    scroll: ScrollHandle,
    /// Each agent's draft but the one in the field, by [`MessageTo::key`].
    drafts: HashMap<String, String>,
    holds: Option<String>,
    said: Option<String>,
    attached: Attachments,
    /// Each agent's attached files but those of the draft in the field.
    parked: HashMap<String, Attachments>,
    /// A message's files being put on the host as it goes: how far.
    uploading: Option<crate::transfers::Progress>,
    /// Whom the bar named (its hint) when it was last drawn: whom Send writes to, whoever
    /// is shown, or selected, by the time it is handled.
    named: Option<MessageTo>,
    /// Why nobody is, where it names nobody: its hint's first words.
    nobody: Option<String>,
    /// What is dragged over it now: files it would attach (it outlines itself), or why it
    /// won't take what it is (said in its line).
    dragged: Option<Result<(), String>>,
    /// Why what was last dropped on it wasn't attached, said in its line until the person
    /// types, sends, attaches or drags something else over it.
    refused: Option<String>,
}

impl MessageRow {
    /// With the drafts kept across an in-place reload (`save_state`).
    pub fn new(from: MessageFrom, drafts: HashMap<String, String>, cx: &mut Cx<ArmadaApp>) -> MessageRow {
        let scroll = ScrollHandle::new();
        let field = cx.new_view(|_| TextField::new().name("Message").multiline(true).scrolled_by(&scroll).hint("Message…"));
        cx.subscribe(&field, move |this: &mut ArmadaApp, ev: &TextFieldEvent, cx| match ev {
            TextFieldEvent::Entered => this.message(Msg::Message(MessageMsg::Send(from)), cx),
            TextFieldEvent::Changed | TextFieldEvent::Typed(_) => this.message(Msg::Message(MessageMsg::Typed(from)), cx),
        });
        MessageRow { field, scroll, drafts, holds: None, said: None, attached: Attachments::default(), parked: HashMap::new(), uploading: None, named: None, nobody: None, dragged: None, refused: None }
    }

    /// Every agent's draft, the one in the field too: what an in-place reload keeps.
    pub fn drafts(&self, cx: &Cx<ArmadaApp>) -> HashMap<String, String> {
        let mut drafts = self.drafts.clone();
        let text = self.field.read(cx).text();
        if let Some(holds) = &self.holds
            && !text.is_empty()
        {
            drafts.insert(holds.clone(), text.to_owned());
        }
        drafts
    }
}

/// Who a message goes to: the agent's tree, its handle, and its program (whose turns
/// and steps differ); and on which host, which its draft is kept by. With what it is said
/// to be about (Status's selection).
#[derive(Clone)]
pub struct MessageTo {
    pub host: String,
    pub tree_id: String,
    pub handle: String,
    pub cli: CliKind,
    pub about: Option<olo_armada_proto::SentAbout>,
}

impl MessageTo {
    /// Its draft's key: the same agent on another host is another agent.
    fn key(&self) -> String {
        format!("{}\u{1f}{}\u{1f}{}", self.host, self.tree_id, self.handle)
    }
}

impl ArmadaApp {
    fn message_row(&self, from: MessageFrom) -> &MessageRow {
        match from {
            MessageFrom::Agent => &self.agent_message,
            MessageFrom::Status => &self.status_message,
            MessageFrom::Pins => &self.pins_message,
        }
    }

    fn message_row_mut(&mut self, from: MessageFrom) -> &mut MessageRow {
        match from {
            MessageFrom::Agent => &mut self.agent_message,
            MessageFrom::Status => &mut self.status_message,
            MessageFrom::Pins => &mut self.pins_message,
        }
    }

    /// The draft the bar holds now, by its key: the agent shown's; Status's and the Pins
    /// tab's, the project's.
    fn draft_key(&self, from: MessageFrom) -> Option<String> {
        let host = self.connected_host_id.clone().unwrap_or_default();
        match from {
            MessageFrom::Agent => self.current_agent().map(|agent| MessageTo { host, tree_id: agent.tree_id, handle: agent.handle, cli: agent.cli, about: None }.key()),
            MessageFrom::Status | MessageFrom::Pins => self.active_tree.as_ref().map(|tree| format!("{host}\u{1f}{tree}\u{1f}")),
        }
    }

    /// What the bar says of its field while the field is so: a harness's own command
    /// ("/compact") is given as typed, with nothing before it. Worked out as the status
    /// line is drawn, from the field and whom it writes to, so it is there exactly while it
    /// is true: set as the toast, it stood over the line after the words had changed and
    /// went with any other words said.
    pub(crate) fn command_hint(&self, from: MessageFrom, cx: &Cx<Self>) -> Option<String> {
        let text = self.message_row(from).field.read(cx).text().trim().to_owned();
        let to = self.message_row(from).named.as_ref().filter(|to| to.cli != CliKind::Command && olo_armada_proto::is_own_command(&text))?;
        let command = text.split_whitespace().next().unwrap_or_default();
        Some(olo_kit::tr!("“{}” goes to {} as its own command, as typed.", command, to.handle).to_owned())
    }

    /// The agent whose draft the field holds: the one the bar named (its hint) when it was
    /// last drawn, whoever is shown by the time a Send is handled.
    /// Whose draft the bar holds (its key) and what that agent runs.
    pub(crate) fn draft_owner_of(&self, from: MessageFrom) -> Option<(String, CliKind)> {
        let row = self.message_row(from);
        Some((row.holds.clone()?, row.named.as_ref()?.cli))
    }

    /// What is attached to the draft in the bar.
    pub(crate) fn message_attached(&self, from: MessageFrom) -> &Attachments {
        &self.message_row(from).attached
    }

    /// `files` attached to the draft of `key`: the bar's, where it holds that one; else
    /// kept with it.
    pub(crate) fn message_attach(&mut self, from: MessageFrom, key: &str, files: Vec<Attached>) {
        let row = self.message_row_mut(from);
        if row.holds.as_deref() == Some(key) {
            row.attached.add(files, usize::MAX);
        } else {
            row.parked.entry(key.to_owned()).or_default().add(files, usize::MAX);
        }
    }

    /// The `i`th file attached to the draft in the bar, taken off.
    pub(crate) fn message_detach(&mut self, from: MessageFrom, i: usize) {
        self.message_row_mut(from).attached.remove(i);
    }

    pub(crate) fn message_uploading(&self, from: MessageFrom) -> bool {
        self.message_row(from).uploading.is_some()
    }

    pub(crate) fn message_upload_progress(&self, from: MessageFrom) -> Option<crate::transfers::Progress> {
        self.message_row(from).uploading.clone()
    }

    pub(crate) fn message_upload_told(&mut self, from: MessageFrom, progress: crate::transfers::Progress) {
        let row = self.message_row_mut(from);
        // (Told only while it goes: a late word after its end isn't a new one.)
        if row.uploading.is_some() {
            row.uploading = Some(progress);
        }
    }

    /// The field holds the draft of `key` (the agent the bar writes to; Status's project):
    /// what was written to another is put by, and this one's put back (Telegram's way with a
    /// chat's).
    fn message_draft_for(&mut self, from: MessageFrom, key: String, cx: &mut Cx<Self>) {
        if self.message_row(from).holds.as_deref() == Some(key.as_str()) {
            return;
        }
        let text = self.message_row(from).field.read(cx).text().to_owned();
        let row = self.message_row_mut(from);
        let draft = match row.holds.replace(key.clone()) {
            Some(was) => {
                if !text.is_empty() {
                    row.drafts.insert(was.clone(), text);
                }
                let files = row.attached.take();
                if !files.is_empty() {
                    row.parked.insert(was, files);
                }
                Some(row.drafts.remove(&key).unwrap_or_default())
            }
            // (The first agent shown: what is in the field stays, unless it has a draft
            // kept for it, through a reload.)
            None => row.drafts.remove(&key),
        };
        row.attached = row.parked.remove(&key).unwrap_or_default();
        if let Some(draft) = draft {
            self.message_row(from).field.update(cx, move |f, cx| {
                f.set_text(draft, cx);
                f.caret_to_end(cx);
            });
        }
    }

    /// The bar: the field (its hint naming the agent and who writes), Send; `avail_w`
    /// wide, the page's own width ([`ArmadaApp::page_insets`] off the width the page is
    /// told), no taller than `most_h` (a line at least); `short`, in a tab whose cards fold to
    /// a line, with no line over it. With how tall it is. (Given the told width, 16 points
    /// more than the page's own where the tabs' panel is round it, it counted its lines that
    /// much wider than its field is drawn beside the well's bar: a line short, and the well
    /// scrolled it out of sight, found-6.)
    pub(crate) fn build_message_row(&mut self, cx: &mut Cx<Self>, from: MessageFrom, avail_w: f32, most_h: f32, short: bool) -> (Element, f32) {
        let Some(key) = self.draft_key(from) else { return (div().into_element(), 0.0) };
        self.message_draft_for(from, key, cx);
        let (to, not_here, command, selected) = match from {
            MessageFrom::Agent => (
                self.current_agent().map(|agent| MessageTo { host: self.connected_host_id.clone().unwrap_or_default(), tree_id: agent.tree_id, handle: agent.handle, cli: agent.cli, about: None }),
                None,
                false,
                0,
            ),
            MessageFrom::Status => {
                let crate::board::StatusTo { to, not_here, command, selected } = self.status_addressed();
                (to, not_here, command, selected)
            }
            // (The lead: it is about the pins as a whole, which the daemon names.)
            MessageFrom::Pins => {
                let host = self.connected_host_id.clone().unwrap_or_default();
                let lead = self.project_lead().map(|a| MessageTo { host, tree_id: a.tree_id.clone(), handle: a.handle.clone(), cli: a.cli, about: Some(olo_armada_proto::SentAbout::Pins) });
                (lead, None, false, 0)
            }
        };
        // (With nobody to write to, why: the hint's words, longest first; Attach… says the
        // first too, and so does a drop of files.)
        let nobody = to.is_none().then(|| match self.project_command_lead() {
            Some(lead) => vec![
                olo_kit::tr!("{}, the project’s lead, is a command, not an agent: it takes no messages.", lead.handle).to_owned(),
                olo_kit::tr!("{} is a command: it takes no messages", lead.handle).to_owned(),
            ],
            None => {
                let launch = olo_kit::words::menu_path(&["Project", "Launch Lead Agent…"]);
                vec![olo_kit::tr!("No lead to message in this project: {} starts one.", launch).to_owned(), olo_kit::tr!("No lead to message in this project").to_owned()]
            }
        });
        let row = self.message_row_mut(from);
        row.named = to.clone();
        row.nobody = nobody.as_ref().map(|hints| hints[0].clone());
        let handle = to.as_ref().map_or("", |to| to.handle.as_str());
        let me = self.config.user.handle.clone();
        let refused = to.as_ref().is_some_and(|to| self.agents.iter().any(|a| a.tree_id == to.tree_id && a.handle == to.handle && a.refused.is_some()));
        // (The text's room: the field less Send, the Attach button where there is one, the
        // gaps, its margins and the well's sides (two device lines each, as the kit's scroll
        // view draws them). Not the well's bar: the well scrolls, and shows its bar, only
        // where the lines are more than it has room for, and is as tall as it can be then.
        // Counted with the bar, a message whose last line ended in its 14 points had a line
        // more than its words, empty; counted without it while the bar could come, the
        // field, as tall as its lines at the width it had the frame before, ran a line past
        // the well every other frame, and the bar came and went with it.)
        let scale = cx.scale_factor();
        let side = 2.0 * style::line_pixels(scale) / scale;
        let attach = self.attach_button(AttachFor::Bar(from), cx);
        let send_w = olo_kit::widgets::button_width("Send", false) + attach.as_ref().map_or(0.0, |(_, w)| w + m::TIGHT);
        let text_w = (avail_w - send_w - m::TIGHT - 2.0 * m::TIGHT - 2.0 * side).max(80.0);
        // Its hint, the longest that fits whole: to whom, and that it goes with the
        // sender's name (Ben: every road "supply the context of who sent it"). (Shown in a
        // field with nothing in it: a line, never scrolled.)
        let fits = |text: &String| f32::from(style::text_width(SharedString::from(text.clone()), style::PLAIN_SIZE, style::ui_font(FontWeight::NORMAL))) <= text_w;
        // (Status's names what is selected only where the daemon tells the agent what it
        // is; with nobody to write to, why.)
        let about_said = selected > 0 && self.status.as_ref().is_some_and(|s| s.sent_about);
        let pins_said = from == MessageFrom::Pins && self.status.as_ref().is_some_and(|s| s.sent_about);
        // (A lead that is a command is there, and takes no messages: no lead to start.)
        let hints = if let Some(nobody) = nobody {
            nobody
        } else if pins_said {
            vec![olo_kit::tr!("Message {} about the pins: it’s told which this tab shows…", handle), olo_kit::tr!("Message {} about the pins…", handle), olo_kit::tr!("Message {}…", handle)]
        } else if about_said {
            vec![olo_kit::tr!("Message {} about what’s selected: it’s told what that is…", handle), olo_kit::tr!("Message {} about what’s selected…", handle), olo_kit::tr!("Message {}…", handle)]
        } else if me.is_empty() {
            vec![olo_kit::tr!("Message {}…", handle)]
        } else {
            vec![olo_kit::tr!("Message {} as {}: it’s told who wrote and from where…", handle, me), olo_kit::tr!("Message {} as {}…", handle, me), olo_kit::tr!("Message {}…", handle)]
        };
        let hint = hints.iter().find(|hint| fits(hint)).or(hints.last()).cloned().unwrap_or_default();
        let row = self.message_row(from);
        row.field.update(cx, |f, cx| f.set_hint(hint, cx));
        // (Where the keyboard is now: the field's own `is_focused` is where its body last found
        // it, and the window's body is built before the field's, so the ring stayed round a bar
        // a press on the terminal had taken the keyboard from.)
        let focused = row.field.is_focused(cx);
        let field = row.field.read(cx);
        let has_text = !field.text().trim().is_empty();
        // (As tall as its lines, to a few, then scrolled. One line is a control's height,
        // Send's, its top and bottom on Send's at every scale; each line more adds a line. Its
        // first line stands on Send's baseline: a button centres its capitals, on the device
        // pixel nearest; a field of lines sets each as a paragraph, its ascent and descent
        // (as shaped) centred in the line, on the pixel at or above
        // (`style::paragraph_baseline`). So the room above it, inside the well's sides, is
        // what puts the one on the other, in whole device pixels. A fixed half gap above and
        // below made one line half a point taller than Send at 2×, its words a pixel above
        // Send's; sides taken as two points put them a pixel below at 1.5×, where they are
        // two device pixels.)
        let size = style::PLAIN_SIZE;
        let line_h = f32::from(TextField::line_height_for(scale, size));
        let room_for = (((most_h - m::CONTROL_HEIGHT) / line_h).floor().max(0.0) as usize + 1).min(MOST_LINES);
        let rows = field.rows_at(px(text_w)).max(1);
        let scrolls = rows > room_for;
        let lines = rows.min(room_for);
        let label_baseline = ((m::CONTROL_HEIGHT / 2.0 + size * style::CAP_HEIGHT / 2.0) * scale).round();
        // (The line as the field shapes it: its ascent and descent as drawn, not the
        // font's nominal ones.)
        let shaped = {
            let run = olo_kit::TextRun {
                len: 1,
                font: style::ui_font(olo_kit::FontWeight::NORMAL),
                color: olo_kit::Hsla::default(),
                background_color: None,
                underline: None,
                strikethrough: None,
                size: None,
            };
            olo_kit::thread_text_system().shape_line(SharedString::from("H"), px(size), &[run], None)
        };
        let middle = (line_h + f32::from(shaped.ascent) - f32::from(shaped.descent)) / 2.0;
        let line_baseline = ((middle * scale * 64.0).round() / 64.0).floor();
        let room = (m::CONTROL_HEIGHT - 2.0 * side - line_h).max(0.0);
        let above = ((label_baseline - line_baseline) / scale - side).clamp(0.0, room);
        let field_h = (lines - 1) as f32 * line_h + m::CONTROL_HEIGHT;
        let p = theme::palette();
        // (The room above and below the lines is the well's, outside what scrolls: inside
        // it, a line scrolled up left its feet showing above the first line shown.)
        // (And the window's body built again when the keyboard comes into the field or leaves
        // it, so the ring follows it.)
        let field_box = div().px(px(m::TIGHT)).on_focus_changed(cx.listener(|_: &mut ArmadaApp, _: &bool, cx| cx.invalidate())).child(&row.field);
        let well = ScrollView::new(&row.scroll).vertical(scrolls).auto_hide(true).focused(focused).background(p.document_background).margin(above, room - above).child(field_box);
        let me = if me.is_empty() { olo_kit::tr!("you").to_owned() } else { me };
        // (With nobody to write to, why: the hint's own words, whole.)
        let tip = if to.is_none() {
            hints[0].clone()
        } else if to.as_ref().is_some_and(|to| to.cli == CliKind::Codex) {
            olo_kit::tr!(
                "{} is told it’s from {}, sent from this tab: typed in now if it’s waiting, after its turn if it’s working, kept in its inbox if it isn’t running. What you write here is yours alone: nothing arriving in the terminal changes it. Shift+Return starts a new line.",
                handle,
                me
            )
        } else {
            olo_kit::tr!(
                "{} is told it’s from {}, sent from this tab: typed in now if it’s waiting, after its step if it’s working, kept in its inbox if it isn’t running. What you write here is yours alone: nothing arriving in the terminal changes it. Shift+Return starts a new line.",
                handle,
                me
            )
        };
        // (Files alone are a message too: the agent is told whose they are and where.)
        let has_files = !row.attached.files().is_empty() && row.uploading.is_none();
        let send = Button::new("Send").enabled(to.is_some() && (has_text || has_files)).tip(tip).on_click(cx.msg(Msg::Message(MessageMsg::Send(from))));
        // (Where auto mode refused the agent it is to, and the person turns to it, the
        // keyboard in it or words or files in it: a line over it, that a message won't let
        // it go on and the go-ahead typed in its terminal will (Ben, 2026-12-08, "Type in Its
        // Terminal"). Gone as the refusal is put away, its next turn begun. In a short tab,
        // never: the refused card's line says it there, where it has room; this one ran Send
        // past the tab's foot in a horizontal third.)
        // (Status's, where the owner of what is selected isn't an agent of the project, or
        // is a command: that the message goes to the lead instead, while the person writes
        // it. With nobody to write to, why Send is off, the hint gone as they write.)
        let typing = !short && (focused || has_text || has_files);
        let over = match (&not_here, &to) {
            _ if refused && typing => Some(olo_kit::tr!("{} is stopped by auto mode: a message won’t let it go on. Type the go-ahead in its terminal.", handle)),
            (Some(owner), Some(lead)) if typing && command => Some(olo_kit::tr!("{} is a command and takes no messages: this goes to its lead, {}.", owner, lead.handle)),
            (Some(owner), Some(lead)) if typing => Some(olo_kit::tr!("{} isn’t an agent of this project: this goes to its lead, {}.", owner, lead.handle)),
            (_, None) if typing && (has_text || has_files) => hints.first().cloned(),
            _ => None,
        };
        // (What is dragged over it that it won't take, or what was dropped on it and wasn't
        // attached: why, over the rest, while it is so.)
        let over = match (&row.dragged, &row.refused) {
            (Some(Err(why)), _) | (_, Some(why)) => Some(why.clone()),
            _ => over,
        };
        let taking = matches!(row.dragged, Some(Ok(())));
        let over_h = over.as_ref().map_or(0.0, |words| {
            let width = f32::from(style::text_width(SharedString::from(words.clone()), style::SMALL_SIZE, style::ui_font(FontWeight::NORMAL)));
            let room = (avail_w - m::LABEL_ROW - m::TIGHT).max(1.0);
            (width / room).ceil().max(1.0) * m::LABEL_ROW + m::TIGHT
        });
        let stopped = over.map(|words| {
            div()
                .flex()
                .flex_row()
                .items_start()
                .gap(px(m::TIGHT))
                .w_full()
                .child(div().flex().items_center().h(px(m::LABEL_ROW)).child(status_mark_el(StatusMark::Warning, p.panel_background)))
                .child(div().flex_1().min_w_0().child(StringView::new(words).small(true).wrap(true)))
        });
        let attachments = self.attachments_row(AttachFor::Bar(from), avail_w, cx);
        let attached_h = if attachments.is_some() { m::LABEL_ROW + m::TIGHT } else { 0.0 };
        let line = div().flex().flex_row().items_end().gap(px(m::TIGHT)).w_full().children(attach.map(|(button, _)| button)).child(div().flex_1().min_w_0().h(px(field_h)).child(well)).child(send);
        if matches!(from, MessageFrom::Agent) {
            self.message_lines = lines;
        }
        // (Files dropped anywhere on it are attached: on its field, on Attach… or Send, on what
        // is attached, in the gaps between. While what it takes is dragged over it, it outlines
        // itself, as the kit's drop targets do, a little outside its controls; what it won't
        // take, it says why in its line, at once and, dropped, until the person goes on.)
        let bar = div()
            .relative()
            .flex()
            .flex_col()
            .gap(px(m::TIGHT))
            .w_full()
            .flex_shrink_0()
            .children(stopped)
            .children(attachments)
            .child(line)
            .children(taking.then(|| olo_kit::dnd::taking(DROP_OUT)))
            .on_drop(cx.msg_with(move |paths: &olo_kit::ExternalPaths| Msg::Attach(crate::attachments::AttachMsg::Dropped(AttachFor::Bar(from), paths.paths().to_vec()))))
            .on_hover(cx.listener(move |app: &mut ArmadaApp, over: &bool, cx| {
                let offer = over.then(|| cx.drop_offer().cloned()).flatten();
                app.bar_dragged_over(from, offer, cx);
            }));
        (bar.into_element(), field_h + over_h + attached_h)
    }

    /// Why the bar takes no files now, in its words (None: it takes them): Attach… is off
    /// for it and its tip says it, and so does the bar's line for files dropped on it.
    pub(crate) fn bar_refuses_files(&self, from: MessageFrom) -> Option<String> {
        let row = self.message_row(from);
        let Some(to) = &row.named else { return Some(row.nobody.clone().unwrap_or_default()) };
        if self.conn.is_none() {
            return Some(olo_kit::tr!("Not connected to olo-armadad.").to_owned());
        }
        if !self.status.as_ref().is_some_and(|s| s.message_files) {
            return Some(olo_kit::tr!("This host’s Olo Agent Armada is older: to send files with a message, update it with {}.", olo_kit::words::menu_path(&["Armada", "Set Up This Host Again…"])));
        }
        if to.cli == CliKind::Command {
            return Some(olo_kit::tr!("A program is given your words alone: files go with a message to an agent.").to_owned());
        }
        if self.message_uploading(from) {
            return Some(olo_kit::tr!("The last message’s files are still being put in the agent’s folder. Attach more once they are.").to_owned());
        }
        None
    }

    /// What is dragged over the bar as its pointer comes over it (`offer`: what is dragged,
    /// none for the pointer alone) or leaves (none): files it would attach outline it, and
    /// anything else is said, with why, in its line. (A drag of this program's own isn't
    /// handed to it: none is shown.)
    pub(crate) fn bar_dragged_over(&mut self, from: MessageFrom, offer: Option<olo_kit::DropOffer>, cx: &mut Cx<Self>) {
        let dragged = offer.filter(|offer| !offer.from_us).map(|offer| {
            if offer.paths.is_empty() && olo_kit::dropped::contents_type(&offer.types).is_none() {
                return Err(olo_kit::tr!("Only files and pictures can be attached, not text or links.").to_owned());
            }
            self.bar_refuses_files(from).map_or(Ok(()), Err)
        });
        let row = self.message_row_mut(from);
        if dragged.is_some() {
            row.refused = None;
        }
        if row.dragged != dragged {
            row.dragged = dragged;
            cx.invalidate();
        }
    }

    /// What was dropped on the bar and wasn't attached, why (`why`), said in its line; none:
    /// it all was. What is dragged over it is over by then.
    pub(crate) fn bar_dropped(&mut self, from: MessageFrom, why: Option<String>) {
        let row = self.message_row_mut(from);
        row.dragged = None;
        row.refused = why;
    }

    /// The Agent Pins tab: its pins over the bar at its foot, to the project's lead (a
    /// fifth of the tab at most, the pins keeping [`PINS_KEEP`]); where the tab is shorter
    /// than [`PINS_BAR_LEAST`], the pins alone.
    pub(crate) fn build_pins_page(&mut self, cx: &mut Cx<Self>, avail_w: f32, avail_h: f32) -> Element {
        self.pins_bar_drawn = avail_h >= PINS_BAR_LEAST;
        if !self.pins_bar_drawn {
            return self.build_pins_tab(cx, avail_w, avail_h);
        }
        let most_h = (avail_h * 0.2).min(avail_h - PINS_BAR_LEAST + m::CONTROL_HEIGHT).max(m::CONTROL_HEIGHT);
        let (bar, bar_h) = self.build_message_row(cx, MessageFrom::Pins, avail_w - self.page_insets(), most_h, avail_h < 280.0);
        let pins = self.build_pins_tab(cx, avail_w, (avail_h - bar_h - m::STACK).max(0.0));
        div().size_full().flex().flex_col().gap(px(m::STACK)).child(div().flex_1().min_h_0().w_full().child(pins)).child(bar).into_element()
    }

    pub(crate) fn message_msg(&mut self, msg: MessageMsg, cx: &mut Cx<Self>) {
        match msg {
            MessageMsg::Typed(from) => {
                if from == MessageFrom::Agent {
                    self.typed(olo_armada_proto::presence::TypingInto::Bar, cx);
                }
                // (What became of the last message goes as the person types again, and why a
                // drop wasn't attached.)
                self.message_row_mut(from).refused = None;
                if let Some(said) = self.message_row_mut(from).said.take()
                    && self.toast.as_ref().is_some_and(|(text, _)| *text == said)
                {
                    self.toast = None;
                }
                // (The status line's hint of a harness's own command follows the field:
                // [`Self::command_hint`].)
                cx.invalidate();
            }
            MessageMsg::Send(from) => {
                self.message_row_mut(from).refused = None;
                if from == MessageFrom::Agent && self.typing_now.as_ref().is_some_and(|(into, ..)| *into == olo_armada_proto::presence::TypingInto::Bar) {
                    self.stopped_typing(cx);
                }
                self.send_message(from, cx);
            }
            MessageMsg::Said(from, said, back) => {
                self.message_row_mut(from).uploading = None;
                if let Some(back) = back {
                    self.give_back(from, back, cx);
                }
                self.message_row_mut(from).said = Some(said.0.clone());
                self.toast = Some(said);
                cx.invalidate();
            }
        }
    }

    /// The bar's words to its agent, as the person's from this place; what became of them
    /// comes back from the daemon's receipt.
    fn send_message(&mut self, from: MessageFrom, cx: &mut Cx<Self>) {
        let text = self.message_row(from).field.read(cx).text().trim().to_owned();
        if text.is_empty() && self.message_row(from).attached.files().is_empty() {
            return;
        }
        // (To the agent the bar named, whose draft it is: a row pressed and Send pressed
        // before the bar was drawn again sent one agent's words to the other.)
        let (Some(to), Some(key)) = (self.message_row(from).named.clone(), self.message_row(from).holds.clone()) else { return };
        let Some(conn) = self.conn.clone().filter(|_| self.connected_host_id.clone().unwrap_or_default() == to.host) else {
            self.toast = Some((olo_kit::tr!("Not connected to olo-armadad.").to_owned(), true));
            cx.invalidate();
            return;
        };
        self.message_row(from).field.update(cx, |f, cx| f.set_text("", cx));
        // (What was attached goes with it, put in the agent's folder first, and is kept with
        // the words until the daemon has taken them.)
        let attached = self.message_row_mut(from).attached.take();
        let files: Vec<Attached> = attached.files().to_vec();
        if !files.is_empty() {
            let name = files[0].name.clone();
            self.message_row_mut(from).uploading = Some(crate::transfers::Progress { name, index: 1, count: files.len(), done: 0, total: 0 });
        }
        let sending = Sending { key, text: text.clone(), attached };
        let (put_tree, put_handle) = (to.tree_id.clone(), to.handle.clone());
        let handle = to.handle.clone();
        let running = self.agents.iter().find(|a| a.tree_id == to.tree_id && a.handle == to.handle).is_some_and(|a| a.state.is_live());
        let user = UserIdentity {
            handle: self.config.user.handle.clone(),
            email: self.config.user.email.clone(),
            display_name: self.config.user.display_name.clone(),
            auth_level: AuthLevel::ClaimedHandle { handle: self.config.user.handle.clone(), email: self.config.user.email.clone() },
        };
        let request = Request::Send {
            selector: TargetSelector { tree_id: to.tree_id, handles: vec![to.handle], ..Default::default() },
            text,
            envelope: MessageEnvelope::Human { user, place: None },
            pin: false,
            place: Some(from.place().to_owned()),
            about: to.about,
            files: Vec::new(),
        };
        let (cli, tree) = (to.cli, self.active_tree.clone());
        let asked = Some(self.pushed.count());
        let messenger = cx.messenger();
        let of = Arc::downgrade(&conn);
        let told = cx.messenger();
        cx.work(
            move || {
                let mut request = request;
                // (Its files put in the agent's folder first, and named: one that can't be
                // put sends nothing.)
                let mut put: Vec<String> = Vec::new();
                if !files.is_empty() {
                    let stop = std::sync::atomic::AtomicBool::new(false);
                    let up = crate::transfers::put_for_message(&conn, &put_tree, &put_handle, files, &stop, &|p| {
                        told.send(Msg::Attach(crate::attachments::AttachMsg::Progress(crate::attachments::AttachFor::Bar(from), p)));
                    });
                    if let Some(why) = up.failed {
                        return Outcome::Refused(why.trim_end_matches('.').to_owned());
                    }
                    put = up.paths.iter().filter_map(|p| std::path::Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned())).collect();
                    if let Request::Send { files, .. } = &mut request {
                        files.clone_from(&put);
                    }
                }
                let reply = match conn.call_reply(request) {
                    Ok(reply) => reply,
                    Err(why) => return Outcome::NoAnswer(why),
                };
                if !reply.ok {
                    // (Refused: its files, put for it alone, taken away again.)
                    let _ = crate::transfers::take_away(&conn, &put_tree, &put_handle, put, crate::transfers::TAKE_AWAY_WITHIN);
                    return Outcome::Refused(reply.error.unwrap_or_else(|| olo_kit::words::tr("daemon error").into()));
                }
                if let Ok(snap) = fetch_snapshot(&conn, tree, asked) {
                    messenger.send(Msg::Refreshed(of, Ok(Box::new(snap))));
                }
                Outcome::Receipts(match reply.data {
                    Some(ResponseData::Receipts(receipts)) => receipts,
                    _ => Vec::new(),
                })
            },
            move |outcome: Outcome| {
                let (said, taken) = match outcome {
                    Outcome::Receipts(receipts) => match receipts.first() {
                        Some(receipt) => (receipt_said(receipt, cli, running), !matches!(receipt.status, DeliveryStatus::Failed { .. })),
                        None => ((olo_kit::tr!("Sent.").to_owned(), false), true),
                    },
                    Outcome::Refused(why) => ((olo_kit::tr!("The message to {} wasn’t sent ({}): what you wrote is back in its draft.", handle, why).to_owned(), true), false),
                    Outcome::NoAnswer(why) => {
                        ((olo_kit::tr!("No answer came for the message to {} ({}): it may not have been sent, and what you wrote is back in its draft.", handle, why).to_owned(), true), false)
                    }
                };
                Msg::Message(MessageMsg::Said(from, said, (!taken).then_some(sending)))
            },
        );
    }

    /// A message the daemon didn't take, given back to its draft: into the field if the
    /// field holds that agent's draft, else into the draft kept for it; before what was
    /// written since, never over it (the caret kept in that), and what was attached with
    /// it, before what was attached since.
    fn give_back(&mut self, from: MessageFrom, back: Sending, cx: &mut Cx<Self>) {
        let joined = |since: &str| if since.is_empty() { back.text.clone() } else { format!("{}\n{since}", back.text) };
        if self.message_row(from).holds.as_deref() == Some(back.key.as_str()) {
            let (since, picked) = {
                let field = self.message_row(from).field.read(cx);
                (field.text().to_owned(), field.selection())
            };
            let text = joined(&since);
            let by = text.len() - since.len();
            let typed_since = !since.is_empty();
            self.message_row(from).field.update(cx, move |f, cx| {
                f.set_text(text, cx);
                if typed_since {
                    f.set_selection(picked.start + by..picked.end + by, cx);
                }
            });
            self.message_row_mut(from).attached.give_back(back.attached);
        } else {
            let row = self.message_row_mut(from);
            let text = joined(&row.drafts.remove(&back.key).unwrap_or_default());
            row.drafts.insert(back.key.clone(), text);
            row.parked.entry(back.key).or_default().give_back(back.attached);
        }
    }
}

/// A receipt in words: what became of the message, and whether that is a failure.
/// `running`: its terminal runs (a message kept for it is typed at its prompt, not at its
/// next start).
pub(crate) fn receipt_said(receipt: &SendReceipt, cli: CliKind, running: bool) -> (String, bool) {
    let handle = receipt.handle.as_str();
    match &receipt.status {
        DeliveryStatus::Delivered if receipt.as_command => (olo_kit::tr!("Given to {} as its own command.", handle), false),
        DeliveryStatus::Delivered => (olo_kit::tr!("Given to {}.", handle), false),
        DeliveryStatus::QueuedForTurn => (olo_kit::tr!("{} is working: it gets this after its current turn.", handle), false),
        DeliveryStatus::QueuedForStep if cli == CliKind::Codex => (olo_kit::tr!("{} is working: it gets this after its current turn.", handle), false),
        DeliveryStatus::QueuedForStep => (olo_kit::tr!("{} is working: it gets this after its current step.", handle), false),
        // (Behind a screen of its harness's that is a person's (its folder's trust, Codex's
        // Command Center, its lock), there is no approval to give: it waits on the person.)
        DeliveryStatus::HeldWaitingApproval if receipt.kept_because == Some(KeptBecause::PersonsDialog) => {
            (olo_kit::tr!("{} waits on you at its terminal: it gets this once you’ve gone on from there.", handle), false)
        }
        DeliveryStatus::HeldWaitingApproval => (olo_kit::tr!("{} waits on an approval: it gets this once that’s answered.", handle), false),
        // (Running, not at its prompt yet (starting, a dialog on its screen): kept and typed
        // there once it is, which "isn't running" denied.)
        DeliveryStatus::StoredInInbox if running => (olo_kit::tr!("{} isn’t at its prompt yet: this is given to it there.", handle), false),
        DeliveryStatus::StoredInInbox => (olo_kit::tr!("{} isn’t running: this waits in its inbox for its next start.", handle), false),
        // (What is known and no more: the daemon typed it in and couldn't see it go, which
        // it says of messages that went too. Not a failure, and no key to press for it.)
        // (Where it didn't go, Return sends it without unlocking the terminal.)
        DeliveryStatus::NotSubmitted { .. } => {
            (olo_kit::tr!("Typed into {}’s prompt; the daemon couldn’t see it go from there: its terminal shows whether it did, and Agent ▸ Send Key ▸ Return sends it if it didn’t.", handle), false)
        }
        DeliveryStatus::TargetMoved { new_location } => (olo_kit::tr!("Given to {}.", new_location), false),
        DeliveryStatus::Failed { reason } => (olo_kit::tr!("The message wasn’t given to {} ({}): what you wrote is back in its draft.", handle, reason), true),
    }
}

/// [`receipt_said`] of an agent the app doesn't list (removed, or not listed yet): its
/// harness and whether its terminal runs aren't known here, so words that say neither.
pub(crate) fn receipt_said_unlisted(receipt: &SendReceipt) -> (String, bool) {
    let handle = receipt.handle.as_str();
    match &receipt.status {
        DeliveryStatus::QueuedForTurn | DeliveryStatus::QueuedForStep => (olo_kit::tr!("{} is busy: it gets this once it’s free.", handle), false),
        DeliveryStatus::StoredInInbox => (olo_kit::tr!("{} has this in its inbox: it’s given to it at its prompt.", handle), false),
        // (The rest name neither its harness nor its terminal's state.)
        _ => receipt_said(receipt, CliKind::Command, false),
    }
}

#[cfg(test)]
mod tests {
    use olo_armada_proto::{AgentState, AuthLevel, SentAbout, UserIdentity};
    use olo_kit::{WindowHandle, WindowOptions};

    use super::*;
    use crate::config::ClientConfig;
    use crate::projects::test_host::{WAIT, ask, project, serve, status};
    use crate::test_dir::TestDir;
    use crate::transport::ArmadaConn;

    fn agent(handle: &str) -> AgentView {
        serde_json::from_value(serde_json::json!({ "agent_id": format!("id-{handle}"), "handle": handle, "tree_id": "site", "cli": CliKind::Claude, "cwd": "/home/sam/src/site", "state": AgentState::Idle, "updated_at": 0 })).unwrap()
    }

    /// The Agent Pins tab's bar writes to the project's lead about the pins as a whole: to
    /// whom, the place for the daemon to say (`SentAbout::Pins`, and the place's words for an
    /// older one), no pin chosen; with no lead, or a lead that is a command, Send is off and
    /// the hint's words say why as the person writes; its draft comes back with the window; in
    /// a tab too short for both it gives way and the pins have the tab; and the picture drawn
    /// for a pin's agent is the pin alone. (Faults: a message from the Pins tab the agent
    /// can't tell from one typed in its terminal; Send on to nobody; a draft a reload
    /// loses; the bar over the pins in a horizontal third.)
    #[test]
    fn the_pins_tabs_bar_writes_to_the_lead_about_the_pins() {
        let mut lint = olo_kit::lint::Lint::new();
        let dir = TestDir::new("pins-bar-test");
        let sock = dir.join("d.sock");
        let asked = serve(&sock, |req| match req {
            Request::Send { selector, .. } => Ok(ResponseData::Receipts(vec![SendReceipt::new(&selector.handles[0], DeliveryStatus::Delivered, "m-1")])),
            _ => Err(("not_here".into(), "not in this test".into())),
        });
        let user = UserIdentity { handle: "sam".into(), email: String::new(), display_name: String::new(), auth_level: AuthLevel::LocalPeer { uid: 0 } };
        let conn = Arc::new(ArmadaConn::LocalUnix { sock_path: sock, user, next_id: Default::default(), wait: crate::transport::ANSWER_WAIT });
        let pinned: olo_armada_proto::PinInfo = serde_json::from_value(serde_json::json!({ "tree_id": "site", "name": "standup", "title": "Standup", "owner": "a", "view": { "type": "text", "text": "Billing endpoints: 14 of 22 done" }, "created_at": 1, "updated_at": 1, "data_updated_at": 1 })).unwrap();
        let open = move |saved: Option<SavedWindowState>, conn: Arc<ArmadaConn>, height: f32, pins: Vec<olo_armada_proto::PinInfo>| {
            let config = ClientConfig { hosts: Vec::new(), active_host_id: None, ..Default::default() };
            let window = olo_kit::open_window(WindowOptions::new("Olo Agent Armada", 1060.0, height), move |cx| ArmadaApp::with_config(saved, config, cx));
            ask(&window, move |app, cx| {
                app.conn = Some(conn);
                app.active_tree = Some("site".into());
                let mut project = project("site", "Site", 2);
                project.owner_role_handle = Some("lead".into());
                app.trees = vec![project];
                app.agents = vec![agent("a"), agent("lead")];
                app.status = Some(olo_armada_proto::DaemonStatus { sent_about: true, ..status(true) });
                app.pins_came(pins, cx);
                app.tab = MainTab::Pins;
                cx.invalidate();
            });
            window
        };
        let window = open(None, conn.clone(), 680.0, vec![pinned.clone()]);
        let nodes = |window: &WindowHandle<ArmadaApp>| {
            ask(window, |_, _| ());
            olo_kit::lint::nodes(window)
        };
        let shows = |window: &WindowHandle<ArmadaApp>, words: &str| nodes(window).iter().any(|n| n.name.as_deref() == Some(words) || n.value.as_deref() == Some(words));
        let write = |window: &WindowHandle<ArmadaApp>, words: &'static str| {
            ask(window, move |app, cx| {
                app.pins_message.field.update(cx, |f, cx| f.set_text(words, cx));
                app.pins_message.field.focus(cx);
                app.message(Msg::Message(MessageMsg::Typed(MessageFrom::Pins)), cx);
            });
        };
        let send = |window: &WindowHandle<ArmadaApp>| ask(window, |app, cx| app.message(Msg::Message(MessageMsg::Send(MessageFrom::Pins)), cx));
        let send_off = |window: &WindowHandle<ArmadaApp>| nodes(window).iter().any(|n| n.role == "Button" && n.name.as_deref() == Some("Send") && !n.enabled);

        // To the lead, about the pins: the daemon says the place and the pins it shows.
        assert!(shows(&window, "Standup"), "the pin isn't shown over the bar");
        write(&window, "Can the billing pin say what blocks it?");
        send(&window);
        let sent = loop {
            if let Request::Send { selector, text, about, place, .. } = asked.recv_timeout(WAIT).expect("a Send asked of the host") {
                break (selector.handles, text, about, place);
            }
        };
        assert_eq!(sent, (vec!["lead".to_owned()], "Can the billing pin say what blocks it?".to_owned(), Some(SentAbout::Pins), Some("Olo Agent Armada's Agent Pins tab".to_owned())));

        // No lead: Send is off, and why is said as the person writes; a lead that is a
        // command, in the Status bar's words.
        ask(&window, |app, cx| {
            app.agents = vec![agent("a")];
            app.trees[0].owner_role_handle = None;
            cx.invalidate();
        });
        write(&window, "Anyone?");
        assert!(send_off(&window), "Send is on with nobody to write to");
        let launch = olo_kit::words::menu_path(&["Project", "Launch Lead Agent…"]);
        assert!(shows(&window, &format!("No lead to message in this project: {launch} starts one.")), "why Send is off isn't said");
        ask(&window, |app, cx| {
            app.agents = vec![agent("a"), AgentView { cli: CliKind::Command, ..agent("lead") }];
            app.trees[0].owner_role_handle = Some("lead".into());
            cx.invalidate();
        });
        write(&window, "Anyone now?");
        assert!(send_off(&window), "Send is on to a command");
        assert!(shows(&window, "lead, the project’s lead, is a command, not an agent: it takes no messages."), "a command lead isn't said to take no messages");

        // Its draft comes back with the window.
        ask(&window, |app, cx| {
            app.agents = vec![agent("a"), agent("lead")];
            cx.invalidate();
        });
        write(&window, "Kept for later");
        let saved = ask(&window, |app, cx| app.save_state(cx)).expect("the window's state");
        window.close();
        let saved: SavedWindowState = serde_json::from_str(&saved).unwrap();
        let window = open(Some(saved), conn.clone(), 680.0, vec![pinned.clone()]);
        assert_eq!(ask(&window, |app, cx| app.pins_message.field.read(cx).text().to_owned()), "Kept for later");
        window.close();

        // Too short for both (a horizontal third's room): the bar gives way, the pin stays.
        let window = open(None, conn, 250.0, vec![pinned.clone()]);
        assert!(shows(&window, "Standup") && !ask(&window, |app, _| app.pins_bar_drawn), "the bar stood in a tab too short for it and the pins");
        assert!(!nodes(&window).iter().any(|n| n.name.as_deref() == Some("Message")), "the bar's field is in a tab too short for it");
        window.close();

        // The pin as its agent is shown it: its box alone.
        let trees = lint.trees(&WindowOptions::new("Drawn", 320.0, 200.0), move |_| crate::pin_draw::PinDrawing::fresh(pinned.clone(), 290.0, Vec::new(), None, Default::default()));
        assert!(trees.iter().flat_map(|(_, nodes)| nodes).all(|n| n.name.as_deref() != Some("Message") && n.name.as_deref() != Some("Send")), "the bar is in the picture drawn for the pin's agent");
    }

    /// Files dropped anywhere on the bar are attached to its draft, on each tab that has one:
    /// on its field, on Attach…, on Send, on what is attached already, in the gap between
    /// Attach… and the field. Text dragged over it, its line says it takes files alone, until
    /// the drag leaves; a folder dropped on it isn't attached, and its line names it until the
    /// person writes; files with nobody to write to aren't attached, and its line says why.
    /// (The fault: nothing on the bar took a drop, so a picture dragged onto it from Tracker
    /// did nothing, Ben, 2026-12-10.)
    #[test]
    fn files_dropped_anywhere_on_the_bar_are_attached_and_what_it_wont_take_is_said() {
        use olo_kit::{DropOffer, FileDropEvent};
        use olo_kit_base::commands::UiNode;
        let _lint = olo_kit::lint::Lint::new();
        let dir = TestDir::new("bar-drop-test");
        std::fs::create_dir_all(dir.join("Trip")).unwrap();
        for name in ["sun.png", "harbour.png", "notes.txt", "plan.pdf", "kim.png", "zoe.png"] {
            std::fs::write(dir.join(name), name.as_bytes()).unwrap();
        }
        let user = UserIdentity { handle: "sam".into(), email: String::new(), display_name: String::new(), auth_level: AuthLevel::LocalPeer { uid: 0 } };
        let conn = Arc::new(ArmadaConn::LocalUnix { sock_path: crate::test_dir::nowhere(), user, next_id: Default::default(), wait: crate::transport::ANSWER_WAIT });
        let config = ClientConfig { hosts: Vec::new(), active_host_id: None, ..Default::default() };
        let window = olo_kit::open_window(WindowOptions::new("Olo Agent Armada", 1060.0, 680.0), move |cx| ArmadaApp::with_config(None, config, cx));
        ask(&window, move |app, cx| {
            app.conn = Some(conn);
            app.active_tree = Some("site".into());
            let mut project = project("site", "Site", 3);
            project.owner_role_handle = Some("lead".into());
            app.trees = vec![project];
            app.agents = vec![agent("a"), agent("lead")];
            app.selected_agent = Some("a".into());
            app.status = Some(olo_armada_proto::DaemonStatus { message_files: true, sent_about: true, ..status(true) });
            cx.invalidate();
        });
        let nodes = |window: &WindowHandle<ArmadaApp>| {
            ask(window, |_, _| ());
            olo_kit::lint::nodes(window)
        };
        let node = |window: &WindowHandle<ArmadaApp>, role: &str, name: &str| -> UiNode {
            nodes(window).into_iter().find(|n| n.role == role && n.name.as_deref() == Some(name)).unwrap_or_else(|| panic!("no {role} “{name}” on the bar"))
        };
        let shows = |window: &WindowHandle<ArmadaApp>, words: &str| nodes(window).iter().any(|n| n.name.as_deref() == Some(words) || n.value.as_deref() == Some(words));
        // (What the platform tells a window as something is dragged into it from another
        // program, the pointer having left it to pick that up, moved and let go at `x`, `y`:
        // files, or text.)
        let drag = |window: &WindowHandle<ArmadaApp>, x: f32, y: f32, files: &[&str], dropped: bool| {
            let at = olo_kit::point(px(x), px(y));
            let paths: Vec<std::path::PathBuf> = files.iter().map(|name| dir.join(name)).collect();
            let types = if paths.is_empty() { vec!["text/plain;charset=utf-8".to_owned()] } else { vec!["text/uri-list".to_owned(), "text/plain;charset=utf-8".to_owned()] };
            let mut events = vec![FileDropEvent::Exited, FileDropEvent::Offered(DropOffer { types, copy: true, paths: paths.clone(), ..Default::default() })];
            if !paths.is_empty() {
                events.push(FileDropEvent::Entered { position: at, paths: paths.into_iter().collect() });
            }
            events.push(FileDropEvent::Pending { position: at });
            if dropped {
                events.push(FileDropEvent::Submit { position: at });
            }
            for event in events {
                let told = ask(window, move |_, cx| cx.headless_drop(event));
                told.recv_timeout(WAIT).expect("the window is told it");
            }
            ask(window, |_, _| ());
        };
        let leave = |window: &WindowHandle<ArmadaApp>| {
            let told = ask(window, |_, cx| cx.headless_drop(FileDropEvent::Exited));
            told.recv_timeout(WAIT).expect("the window is told it");
            ask(window, |_, _| ());
        };
        let middle = |n: &UiNode| (n.x + n.width / 2.0, n.y + n.height / 2.0);
        let attached = |window: &WindowHandle<ArmadaApp>, name: &str| shows(window, &format!("Remove {name}"));

        // The Agent tab's: on the field, Attach…, Send, what is attached, the gap.
        let (x, y) = middle(&node(&window, "TextInput", "Message"));
        drag(&window, x, y, &["sun.png"], true);
        assert!(attached(&window, "sun.png"), "a picture dropped on the field wasn't attached");
        let (x, y) = middle(&node(&window, "Button", "Attach…"));
        drag(&window, x, y, &["harbour.png"], true);
        let (x, y) = middle(&node(&window, "Button", "Send"));
        drag(&window, x, y, &["notes.txt"], true);
        let gap = node(&window, "Button", "Attach…");
        drag(&window, gap.x + gap.width + m::TIGHT / 2.0, gap.y + gap.height / 2.0, &["plan.pdf"], true);
        let (x, y) = middle(&node(&window, "Button", "Remove sun.png"));
        drag(&window, x, y, &["kim.png"], true);
        for name in ["harbour.png", "notes.txt", "plan.pdf", "kim.png"] {
            assert!(attached(&window, name), "{name}, dropped on the bar, wasn't attached");
        }

        // Text dragged over it: why it won't take it, while it is over it.
        let only_files = "Only files and pictures can be attached, not text or links.";
        let (x, y) = middle(&node(&window, "TextInput", "Message"));
        drag(&window, x, y, &[], false);
        assert!(shows(&window, only_files), "text dragged over the bar wasn't said to be refused");
        leave(&window);
        assert!(!shows(&window, only_files), "why text is refused stayed after the drag left");

        // A folder: not attached, named until the person writes.
        drag(&window, x, y, &["Trip"], true);
        let folder = "“Trip” is a folder: attach the files in it.";
        assert!(!attached(&window, "Trip") && shows(&window, folder), "a folder dropped on the bar was attached, or nothing said why not");
        ask(&window, |app, cx| {
            app.agent_message.field.update(cx, |f, cx| f.set_text("The trip's pictures", cx));
            app.message(Msg::Message(MessageMsg::Typed(MessageFrom::Agent)), cx);
        });
        assert!(!shows(&window, folder), "why the folder wasn't attached stayed as the person wrote");

        // Status's and the Agent Pins tab's, to the lead.
        for tab in [MainTab::Board, MainTab::Pins] {
            ask(&window, move |app, cx| {
                app.tab = tab;
                cx.invalidate();
            });
            let (x, y) = middle(&node(&window, "TextInput", "Message"));
            drag(&window, x, y, &["zoe.png"], true);
            assert!(attached(&window, "zoe.png"), "a picture dropped on {tab:?}'s bar wasn't attached");
        }

        // With nobody to write to (the lead a command): not attached, and why.
        ask(&window, |app, cx| {
            app.agents = vec![agent("a"), AgentView { cli: CliKind::Command, ..agent("lead") }];
            app.message_detach(MessageFrom::Pins, 0);
            cx.invalidate();
        });
        let (x, y) = middle(&node(&window, "TextInput", "Message"));
        drag(&window, x, y, &["zoe.png"], true);
        assert!(
            !attached(&window, "zoe.png") && shows(&window, "lead, the project’s lead, is a command, not an agent: it takes no messages."),
            "files for nobody were attached, or nothing said why not"
        );
        window.close();
    }

    /// What the bar says of a receipt: a message the daemon typed in and couldn't see go
    /// (which it says of messages that went: the lead's live run, twice with Claude Code)
    /// is no failure and asks for no key; a failure is one.
    #[test]
    fn a_receipt_says_what_is_known() {
        let receipt = |status| SendReceipt::new("c1", status, "m");
        let (said, failed) = receipt_said(&receipt(DeliveryStatus::NotSubmitted { reason: "text still visible".into() }), CliKind::Claude, true);
        assert!(!failed && !said.contains("press") && said.contains("its terminal"), "{said}");
        let (said, failed) = receipt_said(&receipt(DeliveryStatus::Failed { reason: "gone".into() }), CliKind::Claude, true);
        assert!(failed && said.contains("back in its draft"), "{said}");
        // (Behind a person's own screen, Codex's Command Center among them: no approval.)
        let behind = SendReceipt { kept_because: Some(KeptBecause::PersonsDialog), ..receipt(DeliveryStatus::HeldWaitingApproval) };
        let (said, failed) = receipt_said(&behind, CliKind::Codex, true);
        assert!(!failed && !said.contains("approval") && said.contains("its terminal"), "{said}");
    }

    /// The bar is as tall as its words' lines at the width they are drawn: in the Agent tab,
    /// Status and Agent Pins, at every width of window, at 1× and 1.5×, a message of a few
    /// lines is shown whole, its well never scrolled and no line empty under it; and one
    /// longer than the well has room for is scrolled, its bar beside it. (Faults:
    /// given the width the page is told, which with the tabs' panel round the page is the
    /// panel's 16 points more than its own, it counted the lines that much wider than drawn:
    /// where the last word wrapped within those 16 points it was a line short, and the well
    /// scrolled it out of sight; and counted with the well's bar, which shows only while it
    /// scrolls, a last line ending in the bar's 14 points was a line more, empty: found-6.)
    #[test]
    fn the_bar_is_as_tall_as_its_lines_where_they_are_drawn() {
        use crate::projects::test_host::drawn_at;
        let _lint = olo_kit::lint::Lint::new();
        let config = ClientConfig { hosts: Vec::new(), active_host_id: None, ..Default::default() };
        let window = olo_kit::open_window(WindowOptions::new("Olo Agent Armada", 1060.0, 680.0), move |cx| ArmadaApp::with_config(None, config, cx));
        let words = "Please read the release notes for the new build before Friday, and say what you would change in them, which of the pictures should go, and whether the part about the installer says enough.";
        ask(&window, move |app, cx| {
            app.connecting = true;
            app.active_tree = Some("site".into());
            let mut project = project("site", "Site", 2);
            project.owner_role_handle = Some("lead".into());
            app.trees = vec![project];
            app.agents = vec![agent("a"), agent("lead")];
            app.selected_agent = Some("a".into());
            for from in [MessageFrom::Agent, MessageFrom::Status, MessageFrom::Pins] {
                app.message_row(from).field.update(cx, |f, cx| f.set_text(words, cx));
            }
            cx.invalidate();
        });
        let field = |nodes: &[olo_kit_base::commands::UiNode]| nodes.iter().find(|n| n.role == "TextInput" && n.name.as_deref() == Some("Message")).cloned();
        // (A well scrolled has its bar beside the field, before Send.)
        let scrolled = |nodes: &[olo_kit_base::commands::UiNode], field: &olo_kit_base::commands::UiNode| {
            nodes.iter().any(|n| n.role == "ScrollBar" && n.x >= field.x + field.width - 1.0 && n.y < field.y + field.height && n.y + n.height > field.y - 4.0)
        };
        for scale in [1.0_f32, 1.5] {
            ask(&window, move |_, cx| cx.set_headless_scale(scale));
            let until = std::time::Instant::now() + crate::projects::test_host::WAIT;
            while !ask(&window, move |_, cx| cx.scale_factor() == scale) {
                assert!(std::time::Instant::now() < until, "the window never came to {scale}×");
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let line_h = f32::from(TextField::line_height_for(scale, style::PLAIN_SIZE));
            for (tab, from) in [(MainTab::Agent, "the Agent tab"), (MainTab::Board, "Status"), (MainTab::Pins, "Agent Pins")] {
                ask(&window, move |app, cx| {
                    app.tab = tab;
                    cx.invalidate();
                });
                // (Every fifth point of the window's width at 1×, a third of the panel's 16,
                // every fourth at 1.5× (six device pixels), where the tabs are unfolded: alone,
                // and with the agents' list beside the page, where it folds them till the page
                // is wide again. Folded the bar was given its width.)
                let (mut unfolded, mut heights) = (0, std::collections::BTreeSet::new());
                for width in (640..=1060).step_by(if scale == 1.0 { 5 } else { 4 }).map(|width| width as f32) {
                    let (nodes, folded) = drawn_at(&window, width, |nodes| field(nodes).is_some());
                    if folded {
                        continue;
                    }
                    let field = field(&nodes).unwrap();
                    let lines = (field.height / line_h).round();
                    assert!(!scrolled(&nodes, &field), "in {from} at {width} at {scale}×, the bar's {lines} lines high and scrolls its words");
                    // (Send stands at the well's foot: under the last line, the well's own
                    // room, less than a line.)
                    let send = nodes
                        .iter()
                        .filter(|n| n.role == "Button" && n.name.as_deref() == Some("Send") && n.x >= field.x + field.width)
                        .min_by(|a, b| a.x.total_cmp(&b.x))
                        .expect("Send beside the bar");
                    let under = send.y + send.height - (field.y + field.height);
                    assert!(under < line_h, "in {from} at {width} at {scale}×, the bar has a line more than its {lines} lines of words, empty ({under} points under them)");
                    unfolded += 1;
                    heights.insert(field.height.round() as i32);
                }
                // (Its words wrapped to another count of lines somewhere in the sweep, where it
                // was a line short or a line long.)
                assert!(unfolded >= 40 && heights.len() > 1, "in {from} at {scale}×, {unfolded} widths unfolded, the bar {heights:?} high: the sweep crossed no wrap");
            }
        }
        // (A message longer than the well has room for: scrolled, its bar beside it, a
        // frame after the well is as tall as it may be.)
        ask(&window, move |app, cx| {
            app.tab = MainTab::Agent;
            let long = words.repeat(4);
            app.message_row(MessageFrom::Agent).field.update(cx, |f, cx| f.set_text(long.as_str(), cx));
            cx.invalidate();
        });
        let barred = (0..10).any(|_| {
            let (nodes, _) = drawn_at(&window, 1060.0, |nodes| field(nodes).is_some());
            scrolled(&nodes, &field(&nodes).unwrap())
        });
        assert!(barred, "a message longer than the bar has room for isn't scrolled: no bar beside it");
        window.close();
    }
}
