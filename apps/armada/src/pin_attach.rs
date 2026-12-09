//! A pin's `attach` block (ARMADA-HOST-3 C; Ben, 2026-12-08: "also support pins that have
//! an attach file functionality on them so e.g. if an agent wants something from me, like
//! a screenshot, it can add a button for me to attach that"): the message bar's control
//! (`attachments.rs`), in a pin.
//!
//! `{"type": "attach", "id": "shot", "label": "…", "most": 1, "kind": "pictures"}`
//! (`pin_view::AttachBlock`): its label as a field's; Attach… and a line naming who gets
//! what is attached ("For b-api, sent with this pin’s next press": the agent's picture shows it
//! too, so it says no "you"); under them each file attached, its
//! name, size and a way to take it off. Files come by Attach… (the kit's file panel:
//! several where the block takes more than one, pictures first where it asks for them), by
//! a drop on the block itself (never elsewhere in the tab), or by Paste while the keyboard
//! is in the block (files copied, or a picture, its bytes held here). A file past what the
//! block takes, a folder, what isn't a file (a pipe, a device, a socket) or one that can't be
//! read is said, not attached.
//!
//! Nothing leaves this computer before a press of the pin's: until then what is attached
//! is this app's alone, held for that block of that pin and the owner it had then (its
//! [`PinSlot`] and [`Held::owner`]). The pin set again with another owner, or without the
//! block, or removed: what was held is emptied, said on the status line, and sent to
//! nobody. Where the block can't take files (not connected, a host older, an owner whose
//! record is gone, a program's pin), Attach… is off and one line says why; a drop or a
//! paste on it says so too. In the picture drawn for the pin's agent it is as set: never
//! what a person attached, nor why it is off here.

use olo_armada_proto::pin_view::{AttachBlock, attach_blocks};
use olo_kit::ExternalPaths;
use olo_kit::file_panel::{FilePanel, Filter, PanelResult};

use super::*;
use crate::attachments::{AttachFor, AttachMsg, Attached, Attachments, PinSlot, Unsized, attach_button_of, attached_row};
use crate::transfers::Clipboard;

/// What a person attached to one attach block, held for its pin and the owner it had.
pub(crate) struct Held {
    owner: String,
    /// The pin's title, as said where what is held is emptied.
    title: String,
    files: Attachments,
}

impl PinsPane {
    /// Attach block `block` of pin `pin` (`at` its place among the pin's blocks), `width`
    /// across.
    pub(super) fn pin_attach_block<H: PinHost>(&mut self, cx: &mut Cx<H>, pin: &PinInfo, block: &Value, width: f32, at: usize) -> Element {
        // (Said for its agent, as the pins' other notes are.)
        let note = |what: String| StringView::new(what).small(true).dim(true).wrap(true).into_element();
        let Some(attach) = AttachBlock::of(block) else { return note(String::new()) };
        // (A grid row's press is about its row: it carries no files. Said in English, for its agent,
        // never a catalog's word.)
        const IN_A_ROW: &str = "(An attach block can’t be in a grid’s row: its files go with a press of the pin’s own buttons.)";
        if self.row.is_some() {
            return note(IN_A_ROW.into());
        }
        if !olo_armada_proto::pin_picture_key_ok(&attach.id) {
            return note("(An attach block’s \"id\" is letters, digits, '-', '_' and '.', at most 64 of them.)".into());
        }
        let data = self.binding(pin);
        let slot = PinSlot { host: self.host.clone(), tree: self.tree.clone().unwrap_or_default(), pin: pin.name.clone(), block: attach.id.clone() };
        let files: Vec<Attached> = self.attached.get(&slot).filter(|held| held.owner == pin.owner).map(|held| held.files.files().to_vec()).unwrap_or_default();
        // (Drawn for its agent: as set, never why it is off here; but a program's, which no
        // press gives files, said as one.)
        let why = match self.decided {
            None => self.attach_why.clone(),
            Some(_) => self.owners.get(&pin.owner).filter(|(cli, _)| *cli == CliKind::Command).map(|_| olo_kit::tr!("{} is a program: a press gives it words alone, never files.", pin.owner)),
        };
        let full = files.len() >= attach.most;
        let of = AttachFor::Pin(slot);

        let mut col = div().flex().flex_col().gap(px(LABEL_OVER)).w_full();
        let label = clean(&prop_text(block, data, "label"), MOST_LABEL);
        if !label.is_empty() {
            let (label, said) = label_lines(label, width);
            if let Some(said) = said {
                self.decide(format!("{}: {said}", olo_armada_proto::pin_view::named(block, data, at)));
            }
            col = col.child(label);
        }
        let tip = match &why {
            Some(why) => why.clone(),
            None if full => takes_said(attach.most),
            None => olo_kit::tr!("Files for {}: each is put in its own folder when you press one of this pin’s buttons, and it is told where.", pin.owner),
        };
        let (button, button_w) = attach_button_of(
            Some(format!("pin {} attach {}", pin.name, attach.id)),
            why.is_none() && !full && self.conn.is_some(),
            tip,
            cx.msg(H::pin_msg(PinsMsg::Attach(AttachMsg::Choose(of.clone())))),
        );
        // (Who gets it, or why it can't go: beside Attach… where it fits whole, else under it.)
        let line = why.unwrap_or_else(|| olo_kit::tr!("For {}, sent with this pin’s next press", pin.owner));
        let line_w = f32::from(style::text_width(SharedString::from(line.clone()), style::SMALL_SIZE, style::ui_font(FontWeight::NORMAL))).ceil();
        let control = if button_w + m::TIGHT + line_w <= width {
            div().flex().flex_row().items_center().gap(px(m::TIGHT)).w_full().child(button).child(StringView::new(line).small(true).dim(true).height(m::CONTROL_HEIGHT).beside(style::PLAIN_SIZE))
        } else {
            div().flex().flex_col().gap(px(m::TIGHT)).w_full().child(div().flex().flex_row().child(button)).child(StringView::new(line).small(true).dim(true).lines(2))
        };
        let mut under = div().flex().flex_col().gap(px(m::TIGHT)).w_full().child(control);
        if !files.is_empty() {
            let ids = format!("pin {} attach {} file", pin.name, attach.id);
            under = under.child(attached_row(&files, width, &ids, |i| cx.msg(H::pin_msg(PinsMsg::Attach(AttachMsg::Remove(of.clone(), i))))));
        }
        // (A drop counts here alone: nothing else in the tab takes one.)
        let (dropped, keyed) = (of.clone(), of);
        col.child(under)
            .on_drop(cx.msg_with(move |paths: &ExternalPaths| H::pin_msg(PinsMsg::Attach(AttachMsg::Dropped(dropped.clone(), paths.paths().to_vec())))))
            .on_focus_changed(cx.msg_with(move |on: &bool| H::pin_msg(PinsMsg::Attach(AttachMsg::Keyboard(keyed.clone(), *on)))))
            .into_element()
    }
}

/// That a block takes `most` files at most, and how to attach another.
fn takes_said(most: usize) -> String {
    olo_kit::tr!("It takes {} at most: take one off to attach another.", olo_kit::words::count(most as u64, "1 file", "{n} files"))
}

impl ArmadaApp {
    /// Why pin `pin`'s attach blocks can't take files now, in a line; none where they can.
    pub(super) fn attach_why(&self, pin: &PinInfo) -> Option<String> {
        if self.conn.is_none() {
            return Some(olo_kit::words::tr("Not connected to olo-armadad.").to_owned());
        }
        // (In the words the tab has for a host older: a fed pin's menu, Full Width.)
        if !self.status.as_ref().is_some_and(|s| s.pin_attach >= 1) {
            return Some(match self.host_label() {
                Some(host) => olo_kit::tr!("Update Olo on {} to attach files to a pin.", host),
                None => olo_kit::words::tr("Update Olo on the host to attach files to a pin.").to_owned(),
            });
        }
        match self.agents.iter().find(|a| self.active_tree.as_deref() == Some(a.tree_id.as_str()) && a.handle == pin.owner) {
            None => Some(olo_kit::tr!("{} is no longer in this project: nothing can be sent to it.", pin.owner)),
            Some(agent) if agent.cli == CliKind::Command => Some(olo_kit::tr!("{} is a program: it is given your words alone, never files.", pin.owner)),
            Some(_) => None,
        }
    }

    /// The pin and attach block `slot` names, where they are shown now (this host, this
    /// project).
    fn attach_shown(&self, slot: &PinSlot) -> Option<(&PinInfo, AttachBlock)> {
        if slot.host != self.host_key() || self.active_tree.as_deref() != Some(slot.tree.as_str()) {
            return None;
        }
        let pin = self.pins.iter().find(|p| p.name == slot.pin)?;
        let attach = attach_blocks(&pin.view).into_iter().find(|a| a.id == slot.block)?;
        Some((pin, attach))
    }

    /// A pin's attach block's messages (the bar's are `attachments.rs`'s).
    pub(crate) fn pin_attach_message(&mut self, msg: AttachMsg, cx: &mut Cx<Self>) {
        match msg {
            AttachMsg::Choose(AttachFor::Pin(slot)) => {
                let Some((pin, attach)) = self.attach_shown(&slot) else { return };
                let owner = pin.owner.clone();
                let held = self.pins_pane.attached.get(&slot).map_or(0, |held| held.files.files().len());
                let mut panel = FilePanel::open(std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()));
                if attach.most.saturating_sub(held) > 1 {
                    panel = panel.multiple();
                }
                // (Pictures first where it asks for them: the app's filter, no more.)
                if attach.pictures {
                    panel = panel.filters(vec![Filter::new("Pictures").mime("image/*"), Filter::new("All Files").glob("*")], 0);
                }
                let (to, of) = (cx.messenger(), AttachFor::Pin(slot));
                olo_kit::file_panel::show("Attach Files", panel, move |answer| {
                    let chosen = match answer.result {
                        PanelResult::Chosen(path) => vec![path],
                        PanelResult::Several(paths) => paths,
                        PanelResult::Cancelled => return,
                    };
                    to.send(Msg::Attach(AttachMsg::Chosen(of, owner, chosen)));
                });
            }
            AttachMsg::Chosen(AttachFor::Pin(slot), owner, paths) => self.pin_attach_add(slot, &owner, paths.into_iter().map(Attached::file).collect(), cx),
            AttachMsg::Dropped(AttachFor::Pin(slot), paths) => {
                let Some(owner) = self.attach_shown(&slot).map(|(pin, _)| pin.owner.clone()) else { return };
                self.pin_attach_add(slot, &owner, paths.into_iter().map(Attached::file).collect(), cx);
            }
            AttachMsg::Paste(AttachFor::Pin(slot)) => {
                let Some(owner) = self.attach_shown(&slot).map(|(pin, _)| pin.owner.clone()) else { return };
                let (to, of) = (cx.messenger(), AttachFor::Pin(slot));
                crate::transfers::read_files_or_picture(move |held| {
                    to.send(Msg::Attach(AttachMsg::Pasted(of, owner, held)));
                });
            }
            AttachMsg::Pasted(AttachFor::Pin(slot), owner, held) => {
                let files = match held {
                    Clipboard::Files(paths) => paths.into_iter().map(Attached::file).collect(),
                    Clipboard::Picture { mime, bytes } => vec![Attached::picture(&mime, bytes)],
                    Clipboard::Text(_) | Clipboard::Nothing => {
                        self.say(olo_kit::words::tr("The clipboard holds no file or picture to attach.").to_owned(), true, cx);
                        return;
                    }
                };
                self.pin_attach_add(slot, &owner, files, cx);
            }
            // (Where Paste attaches: Edit ▸ Paste while the keyboard is in the block.)
            AttachMsg::Keyboard(AttachFor::Pin(slot), on) => {
                if on {
                    self.pins_pane.attach_keyboard = Some(slot);
                } else if self.pins_pane.attach_keyboard.as_ref() == Some(&slot) {
                    self.pins_pane.attach_keyboard = None;
                }
                cx.invalidate();
            }
            AttachMsg::Remove(AttachFor::Pin(slot), i) => {
                if let Some(held) = self.pins_pane.attached.get_mut(&slot) {
                    held.files.remove(i);
                    if held.files.is_empty() {
                        self.pins_pane.attached.remove(&slot);
                    }
                }
                cx.invalidate();
            }
            _ => {}
        }
    }

    /// `files` attached to `slot`'s block for `owner` (its pin's owner when the person chose
    /// them), as many as it takes; what isn't, said on the status line with why.
    fn pin_attach_add(&mut self, slot: PinSlot, owner: &str, files: Vec<Attached>, cx: &mut Cx<Self>) {
        let Some((pin, attach)) = self.attach_shown(&slot) else {
            self.say(olo_kit::tr!("Nothing was attached: “{}” isn’t shown now.", slot.pin), true, cx);
            return;
        };
        let (title, now) = (pin.title.clone(), pin.owner.clone());
        if let Some(why) = self.attach_why(pin) {
            self.say(why, true, cx);
            return;
        }
        if now != owner {
            self.say(olo_kit::tr!("Nothing was attached: “{}” is {}’s now.", title, now), true, cx);
            return;
        }
        let (files, unread): (Vec<Attached>, Vec<Attached>) = files.into_iter().partition(|file| file.size.is_ok());
        let held = self.pins_pane.attached.entry(slot.clone()).or_insert_with(|| Held { owner: now, title, files: Attachments::default() });
        let left = held.files.add(files, attach.most);
        if held.files.is_empty() {
            self.pins_pane.attached.remove(&slot);
        }
        let said = match unread.first() {
            Some(file) if file.size == Err(Unsized::Folder) => Some(olo_kit::tr!("“{}” is a folder: attach the files in it.", file.name)),
            Some(file) if file.size == Err(Unsized::NotAFile) => Some(olo_kit::tr!("“{}” isn’t a file: it wasn’t attached.", file.name)),
            Some(file) => Some(olo_kit::tr!("“{}” can’t be read: it wasn’t attached.", file.name)),
            None if left > 0 => Some(takes_said(attach.most)),
            None => None,
        };
        if let Some(said) = said {
            self.say(said, true, cx);
        }
        cx.invalidate();
    }

    /// What is held for this project's attach blocks kept only where its pin is still
    /// shown with that block and that owner: the rest emptied, said, and sent to nobody.
    pub(super) fn attached_kept(&mut self, cx: &mut Cx<Self>) {
        let (host, tree) = (self.host_key(), self.active_tree.clone().unwrap_or_default());
        let pins = &self.pins;
        let mut emptied = Vec::new();
        self.pins_pane.attached.retain(|slot, held| {
            if slot.host != host || slot.tree != tree {
                return true;
            }
            let said = match pins.iter().find(|p| p.name == slot.pin) {
                None => olo_kit::tr!("What you attached to “{}” was taken off and sent to nobody: the pin was removed.", held.title),
                Some(pin) if !attach_blocks(&pin.view).iter().any(|a| a.id == slot.block) => {
                    olo_kit::tr!("What you attached to “{}” was taken off and sent to nobody: it no longer asks for files.", pin.title)
                }
                Some(pin) if pin.owner != held.owner => olo_kit::tr!("What you attached to “{}” was taken off and sent to nobody: it is {}’s now.", pin.title, pin.owner),
                Some(pin) => {
                    held.title.clone_from(&pin.title);
                    return true;
                }
            };
            emptied.push(said);
            false
        });
        if self.pins_pane.attach_keyboard.as_ref().is_some_and(|slot| self.attach_shown(slot).is_none()) {
            self.pins_pane.attach_keyboard = None;
        }
        for said in emptied {
            self.say(said, true, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use olo_armada_proto::{AgentView, DaemonStatus};
    use olo_kit::WindowHandle;

    use super::super::tests::{ask, conn_to, named, on_pins, pin, pins_host, until_nodes};
    use super::*;

    /// Pin "deploy" ("Deploy"), `owner`'s, set at `stamp`: a block asking for `most`
    /// pictures, and Deploy.
    fn asking(owner: &str, most: u64, stamp: i64) -> PinInfo {
        let view = serde_json::json!({ "type": "column", "children": [
            { "type": "attach", "id": "shot", "label": "A screenshot of the Providers tab", "most": most, "kind": "pictures" },
            { "type": "button", "label": "Deploy", "action": "deploy", "default": true },
        ]});
        PinInfo { owner: owner.into(), ..pin("deploy", "Deploy", false, view, Value::Null, stamp) }
    }

    fn agent(handle: &str, cli: CliKind) -> AgentView {
        serde_json::from_value(serde_json::json!({ "agent_id": handle, "handle": handle, "tree_id": "t", "cli": cli, "cwd": "/var/tmp", "state": olo_armada_proto::AgentState::Idle, "updated_at": 0 }))
            .unwrap()
    }

    /// A daemon's status, its presses taking files where `takes`.
    fn status(takes: bool) -> DaemonStatus {
        serde_json::from_value(serde_json::json!({
            "version": "test", "protocol_version": olo_armada_proto::PROTOCOL_VERSION, "pid": 1, "user": "dana", "home": "/home/dana", "uptime_secs": 1,
            "trees": 1, "live_agents": 0, "connected_users": 1, "ordered_views": true, "projects": true, "pins": olo_armada_proto::PINS_LEVEL, "pin_attach": u32::from(takes)
        }))
        .unwrap()
    }

    /// The app on its Pins tab showing `pins` over `conn`, of a host whose presses take
    /// files: b-x and b-2 harnesses' agents, p-1 a program.
    fn on_attach_pins(pins: Vec<PinInfo>, conn: Arc<crate::transport::ArmadaConn>, cx: &mut Cx<ArmadaApp>) -> ArmadaApp {
        let mut app = on_pins(pins, Some(conn), cx);
        app.agents = vec![agent("b-x", CliKind::Claude), agent("b-2", CliKind::Codex), agent("p-1", CliKind::Command)];
        app.status = Some(status(true));
        app
    }

    /// Deploy's block, as the app keys it (no host's entry: none connected by one).
    fn shot() -> AttachFor {
        AttachFor::Pin(PinSlot { host: String::new(), tree: "t".into(), pin: "deploy".into(), block: "shot".into() })
    }

    /// Files of `dir`, each named and of as many bytes as said.
    fn files_in(dir: &std::path::Path, files: &[(&str, usize)]) -> Vec<PathBuf> {
        files
            .iter()
            .map(|(name, size)| {
                let path = dir.join(name);
                std::fs::write(&path, vec![b'x'; *size]).unwrap();
                path
            })
            .collect()
    }

    /// What the status line says now.
    fn said(window: &WindowHandle<ArmadaApp>) -> Option<String> {
        ask(window, |app, _| app.toast.as_ref().map(|(text, _)| text.clone()))
    }

    fn says(nodes: &[olo_kit_base::commands::UiNode], words: &str) -> bool {
        nodes.iter().any(|n| n.name.as_deref() == Some(words))
    }

    /// What a person attaches to a pin's block is held for that pin and the owner it had,
    /// and nothing of it goes to the host: as many as the block takes, the rest and a
    /// folder said; each with its name, its size and a way to take it off. The pin set
    /// again with another owner, without the block, or removed: emptied, said, sent to
    /// nobody; files chosen for the owner it had arrive to nothing. (Faults: a file a person
    /// meant for one agent sent with a press to the pin's next owner; files held for a
    /// block or a pin that is gone; anything asked of the host before a press.)
    #[test]
    fn what_is_attached_to_a_pin_is_held_for_its_pin_and_owner_alone() {
        let dir = crate::test_dir::TestDir::new("pin-attach-held");
        let sock = dir.join("host.sock");
        let (asked, _) = pins_host(&sock, Vec::new(), 0);
        let conn = conn_to(&sock);
        let paths = files_in(&dir, &[("shot.png", 3), ("log.txt", 5000), ("more.txt", 1)]);
        std::fs::create_dir(dir.join("screens")).unwrap();
        let window = olo_kit::open_window(WindowOptions::new("Olo Agent Armada", 1060.0, 760.0), move |cx| on_attach_pins(vec![asking("b-x", 2, 1)], conn.clone(), cx));
        let nodes = until_nodes(&window, "Deploy's Attach…", |nodes| !named(nodes, "Button", "Attach…").is_empty());
        assert!(named(&nodes, "Button", "Attach…")[0].enabled, "Attach… is on");
        assert!(says(&nodes, "For b-x, sent with this pin’s next press"), "it names who gets it");
        let choose = |owner: &str, paths: Vec<PathBuf>| {
            let owner = owner.to_owned();
            ask(&window, move |app, cx| app.attach_message(AttachMsg::Chosen(shot(), owner, paths), cx));
        };

        // (A folder chosen: said, not attached. Three files, of a block that takes two: two
        // attached, the third said.)
        choose("b-x", vec![dir.join("screens")]);
        assert_eq!(said(&window).as_deref(), Some("“screens” is a folder: attach the files in it."));
        // (Nor what is neither a file nor a folder, a socket here: taken as a file of no bytes,
        // it was refused only at the press.)
        let socket = dir.join("a.sock");
        let _listening = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        choose("b-x", vec![socket]);
        assert_eq!(said(&window).as_deref(), Some("“a.sock” isn’t a file: it wasn’t attached."));
        choose("b-x", paths.clone());
        let nodes = until_nodes(&window, "two attached", |nodes| !named(nodes, "Button", "Remove log.txt").is_empty());
        assert_eq!((named(&nodes, "Button", "Remove shot.png").len(), named(&nodes, "Button", "Remove more.txt").len()), (1, 0), "the first two");
        assert!(named(&nodes, "Button", "Remove a.sock").is_empty(), "the socket was attached");
        assert!(says(&nodes, &format!("({})", olo_armada_proto::files::size_said(5000))), "each with its size");
        assert!(!named(&nodes, "Button", "Attach…")[0].enabled, "full, Attach… is off");
        assert_eq!(said(&window).as_deref(), Some("It takes 2 files at most: take one off to attach another."));

        // (Set again with another owner: emptied, said. What was chosen for the owner it
        // had, arriving after, is attached to nothing.)
        ask(&window, |app, cx| {
            app.pins_came(vec![asking("b-2", 2, 2)], cx);
            cx.invalidate();
        });
        let nodes = until_nodes(&window, "emptied for b-2", |nodes| named(nodes, "Button", "Remove shot.png").is_empty() && says(nodes, "For b-2, sent with this pin’s next press"));
        assert!(named(&nodes, "Button", "Remove log.txt").is_empty());
        assert_eq!(said(&window).as_deref(), Some("What you attached to “Deploy” was taken off and sent to nobody: it is b-2’s now."));
        choose("b-x", vec![paths[0].clone()]);
        assert_eq!(said(&window).as_deref(), Some("Nothing was attached: “Deploy” is b-2’s now."));
        assert!(ask(&window, |app, _| app.pins_pane.attached.is_empty()));

        // (Attached for b-2, then the block taken out of its view; attached again, then the
        // pin removed: each emptied, said.)
        choose("b-2", vec![paths[0].clone()]);
        assert!(!ask(&window, |app, _| app.pins_pane.attached.is_empty()), "attached for b-2");
        ask(&window, |app, cx| {
            let without = PinInfo { view: serde_json::json!({ "type": "column", "children": [{ "type": "button", "label": "Deploy", "action": "deploy" }] }), ..asking("b-2", 2, 3) };
            app.pins_came(vec![without], cx);
        });
        assert_eq!(said(&window).as_deref(), Some("What you attached to “Deploy” was taken off and sent to nobody: it no longer asks for files."));
        assert!(ask(&window, |app, _| app.pins_pane.attached.is_empty()));
        ask(&window, |app, cx| app.pins_came(vec![asking("b-2", 2, 4)], cx));
        choose("b-2", vec![paths[0].clone()]);
        ask(&window, |app, cx| app.pins_came(Vec::new(), cx));
        assert_eq!(said(&window).as_deref(), Some("What you attached to “Deploy” was taken off and sent to nobody: the pin was removed."));
        assert!(ask(&window, |app, _| app.pins_pane.attached.is_empty()));

        let host_asked: Vec<Request> = asked.try_iter().collect();
        assert!(host_asked.is_empty(), "nothing goes to the host before a press: {host_asked:?}");
        window.close();
    }

    /// An attach block that can't take files has Attach… off and one line saying why, and
    /// a drop on it says so and attaches nothing: not connected, a host older, an owner
    /// whose record is gone, a program's pin. (Faults: a control that looks usable where
    /// the host would send the press without its files; a drop that does nothing, unsaid.)
    #[test]
    fn an_attach_block_that_cant_take_files_is_off_and_says_why() {
        let dir = crate::test_dir::TestDir::new("pin-attach-off");
        let sock = dir.join("host.sock");
        let _host = pins_host(&sock, Vec::new(), 0);
        let conn = conn_to(&sock);
        let paths = files_in(&dir, &[("shot.png", 3)]);
        let opened = conn.clone();
        let window = olo_kit::open_window(WindowOptions::new("Olo Agent Armada", 1060.0, 760.0), move |cx| on_attach_pins(vec![asking("b-x", 1, 1)], opened.clone(), cx));
        until_nodes(&window, "Deploy's Attach…", |nodes| named(nodes, "Button", "Attach…").first().is_some_and(|b| b.enabled));
        for (case, why) in [
            ("not connected", "Not connected to olo-armadad."),
            ("older", "Update Olo on the host to attach files to a pin."),
            ("gone", "b-gone is no longer in this project: nothing can be sent to it."),
            ("program", "p-1 is a program: it is given your words alone, never files."),
        ] {
            let conn = conn.clone();
            ask(&window, move |app, cx| {
                (app.conn, app.connecting, app.status) = (Some(conn), false, Some(status(true)));
                match case {
                    "not connected" => (app.conn, app.connecting) = (None, true),
                    "older" => app.status = Some(status(false)),
                    _ => {}
                }
                let owner = match case {
                    "gone" => "b-gone",
                    "program" => "p-1",
                    _ => "b-x",
                };
                app.pins_came(vec![asking(owner, 1, 1)], cx);
                cx.invalidate();
            });
            let nodes = until_nodes(&window, case, |nodes| says(nodes, why));
            assert!(!named(&nodes, "Button", "Attach…")[0].enabled, "{case}: Attach… is off");
            let dropped = vec![paths[0].clone()];
            ask(&window, move |app, cx| app.attach_message(AttachMsg::Dropped(shot(), dropped), cx));
            assert_eq!(said(&window).as_deref(), Some(why), "{case}: a drop says why");
            assert!(ask(&window, |app, _| app.pins_pane.attached.is_empty()), "{case}: nothing attached");
        }
        window.close();
    }

    /// What its agent is shown of a pin is the pin as set: an attach block's Attach… and who
    /// it is for, never what a person attached to it in the tab; a program's pin, that it
    /// takes none. (Faults: a person's file, chosen and not sent, named to an agent in its
    /// picture; a program's pin shown as sending files with a press.)
    #[test]
    fn a_pin_drawn_for_its_agent_shows_none_of_what_a_person_attached() {
        let mut lint = olo_kit::lint::Lint::new();
        let dir = crate::test_dir::TestDir::new("pin-attach-drawn");
        let sock = dir.join("host.sock");
        let _host = pins_host(&sock, Vec::new(), 0);
        let conn = conn_to(&sock);
        let paths = files_in(&dir, &[("shot.png", 3)]);
        let window = olo_kit::open_window(WindowOptions::new("Olo Agent Armada", 1060.0, 760.0), move |cx| on_attach_pins(vec![asking("b-x", 1, 1)], conn.clone(), cx));
        until_nodes(&window, "Deploy's Attach…", |nodes| !named(nodes, "Button", "Attach…").is_empty());
        ask(&window, move |app, cx| app.attach_message(AttachMsg::Chosen(shot(), "b-x".into(), paths), cx));
        until_nodes(&window, "attached in the tab", |nodes| !named(nodes, "Button", "Remove shot.png").is_empty());
        let pinned = asking("b-x", 1, 1);
        let trees = lint.trees(&WindowOptions::new("Drawn", 320.0, 200.0), move |_| crate::pin_draw::PinDrawing::fresh(pinned.clone(), 290.0, Vec::new(), None, Default::default()));
        let names: Vec<&str> = trees.iter().flat_map(|(_, nodes)| nodes.iter().filter_map(|n| n.name.as_deref())).collect();
        assert!(!names.iter().any(|n| n.contains("shot.png")), "the person's file isn't in its picture: {names:?}");
        assert!(names.contains(&"Attach…") && names.contains(&"For b-x, sent with this pin’s next press"), "{names:?}");
        let program = asking("p-1", 1, 1);
        let owners = std::collections::HashMap::from([("p-1".to_owned(), (CliKind::Command, true))]);
        let trees = lint.trees(&WindowOptions::new("Drawn", 320.0, 200.0), move |_| crate::pin_draw::PinDrawing::fresh(program.clone(), 290.0, Vec::new(), None, Default::default()).owned_by(owners.clone()));
        let names: Vec<&str> = trees.iter().flat_map(|(_, nodes)| nodes.iter().filter_map(|n| n.name.as_deref())).collect();
        assert!(names.contains(&"p-1 is a program: a press gives it words alone, never files.") && !names.iter().any(|n| n.starts_with("For p-1")), "{names:?}");
        window.close();
    }

    /// A pin asking for files is clean in every look and at every scale with what it holds
    /// and when it can't take any: in the tab of a window at its least width (one column),
    /// three files attached, one with a name too long for its row, each size right after
    /// its name; beside it a program's pin, its line saying why; and as its agent is shown
    /// it, at its narrowest. (Faults: a size crowding its ✕; a cut name's box as wide as the
    /// room, its size floating off it.)
    #[test]
    fn ui_lint_a_pin_asking_for_files_is_clean_at_its_narrowest() {
        let mut lint = olo_kit::lint::Lint::new();
        let dir = crate::test_dir::TestDir::new("pin-attach-lint");
        let sock = dir.join("host.sock");
        let _host = pins_host(&sock, Vec::new(), 0);
        let conn = conn_to(&sock);
        let long = "Screenshot from 2026-12-09 06-15-03, the Providers tab with its quota bar.png";
        let paths = files_in(&dir, &[(long, 412_000), ("log.txt", 5000), ("b.png", 3)]);
        let program = PinInfo { name: "notes".into(), title: "Notes".into(), ..asking("p-1", 1, 1) };
        let pins = vec![asking("b-x", 3, 1), program];
        let (drawn, drawn_program) = (pins[0].clone(), pins[1].clone());
        let options = WindowOptions::new("Olo Agent Armada", crate::MIN_WIDTH, 760.0);
        let build = move |cx: &mut Cx<ArmadaApp>| {
            let mut app = on_attach_pins(pins.clone(), conn.clone(), cx);
            let AttachFor::Pin(slot) = shot() else { unreachable!() };
            let mut files = Attachments::default();
            files.add(paths.iter().cloned().map(Attached::file).collect(), 3);
            app.pins_pane.attached.insert(slot, Held { owner: "b-x".into(), title: "Deploy".into(), files });
            app
        };
        // (The pin box's latch under the tab's section pop-up, 4 points apart at this width,
        // is the tab's with any pin of a daemon that folds, an attach block or none: told to
        // the lead, 2026-12-09, not this block's.)
        let found: Vec<_> = lint
            .window(&options, build.clone())
            .into_iter()
            .filter(|f| f.kind != "fit" || !(f.text.contains("above its bottom") || f.text.contains("empty at the bottom")))
            .filter(|f| !(f.kind == "control-edges" && f.text.contains("ComboBox \"Section\"") && f.text.contains("DisclosureTriangle")))
            .collect();
        olo_kit::lint::assert_clean("a pin asking for files in the tab of a window at its least width", &found);
        let nodes = lint.trees(&options, build).swap_remove(0).1;
        for (name, size) in [(long, 412_000), ("log.txt", 5000)] {
            let size = format!("({})", olo_armada_proto::files::size_said(size));
            let (Some(named), Some(sized)) = (nodes.iter().find(|n| n.name.as_deref() == Some(name)), nodes.iter().find(|n| n.name.as_deref() == Some(size.as_str()))) else {
                panic!("{name} and {size} aren't both read: {:?}", nodes.iter().filter_map(|n| n.name.as_deref()).collect::<Vec<_>>());
            };
            let gap = sized.x - (named.x + named.width);
            assert!((0.0..=5.0).contains(&gap), "{name}: its size is {gap} points after it");
        }
        let column = crate::pin_draw::NARROWEST_COLUMN;
        let options = WindowOptions::new("Drawn", column + 2.0 * m::WINDOW_INSET, 100.0).fits_content();
        olo_kit::lint::assert_clean(
            "a pin asking for files drawn for its agent at its narrowest",
            &lint.window(&options, move |_| crate::pin_draw::PinDrawing::fresh(drawn.clone(), column, Vec::new(), None, Default::default())),
        );
        let owners = std::collections::HashMap::from([("p-1".to_owned(), (CliKind::Command, true))]);
        olo_kit::lint::assert_clean(
            "a program's pin asking for files drawn for its agent at its narrowest",
            &lint.window(&options, move |_| crate::pin_draw::PinDrawing::fresh(drawn_program.clone(), column, Vec::new(), None, Default::default()).owned_by(owners.clone())),
        );
    }
}
