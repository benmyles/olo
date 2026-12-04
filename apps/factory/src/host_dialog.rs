//! Native BeOS dialog for adding/editing an `Olo Agent Factory` host
//! (`local` or `olo-agent-factory@host[:22]`), pasting an `op://` SSH key
//! reference (resolved through `op` — works with Olo Passwords AND 1Password!),
//! and configuring the operator's handle, email, and display name.

use std::sync::Arc;

use olo_kit::{
    Child, Cx, Element, IntoElement as _, ParentElement as _, Styled as _, View, WindowOptions, div, metrics as m, open_window, px, style,
    widgets::{BBox, Button, StringView, TextControl, TextField, TextFieldEvent, button_row, divider_for},
};

use crate::config::{HostEntry, LocalUserConfig};

pub type OnHostSaved = Arc<dyn Fn(HostEntry, LocalUserConfig) + Send + Sync>;

pub struct HostDialog {
    host_id: String,
    label: Child<TextField>,
    address: Child<TextField>,
    op_ref: Child<TextField>,
    handle: Child<TextField>,
    email: Child<TextField>,
    display_name: Child<TextField>,
    error: Option<String>,
    on_save: OnHostSaved,
}

#[derive(Clone)]
pub enum DialogMsg {
    Save,
    Cancel,
    Changed,
}

impl HostDialog {
    pub fn open(host: Option<HostEntry>, user: LocalUserConfig, on_save: OnHostSaved) {
        let title = if host.is_some() { "Host & Identity" } else { "Add Agent Factory Host" };
        let opts = WindowOptions::new(title, 500.0, 320.0).dialog().child().fits_content();
        open_window(opts, move |cx| Self::new(host, user, on_save, cx));
    }

    fn new(host: Option<HostEntry>, user: LocalUserConfig, on_save: OnHostSaved, cx: &mut Cx<Self>) -> Self {
        let (host_id, label_val, addr_val, op_val) = match host {
            Some(h) => (h.id, h.label, h.address, h.ssh_key_op_ref.unwrap_or_default()),
            None => (format!("host-{}", olo_factory_proto::now_ms()), String::new(), "olo-agent-factory@".into(), "op://Team/Olo Agent Factory SSH Key/private key".into()),
        };
        let label = cx.new_view(|_| TextField::new().name("Host Label").hint("e.g. ShiftUp Build Server").with_text(label_val));
        let address = cx.new_view(|_| TextField::new().name("SSH Address").hint("local or olo-agent-factory@host:22").with_text(addr_val));
        let op_ref = cx.new_view(|_| TextField::new().name("SSH Key Reference").hint("op://VAULT/ITEM/private key").with_text(op_val));
        let handle = cx.new_view(|_| TextField::new().name("Handle").hint("e.g. ben").with_text(user.handle));
        let email = cx.new_view(|_| TextField::new().name("Email").hint("e.g. ben@shiftup.ai").with_text(user.email));
        let display_name = cx.new_view(|_| TextField::new().name("Display Name").hint("e.g. Ben").with_text(user.display_name));

        for field in [&label, &address, &op_ref, &handle, &email, &display_name] {
            cx.subscribe(field, |this, ev: &TextFieldEvent, cx| match ev {
                TextFieldEvent::Changed | TextFieldEvent::Typed(_) => this.message(DialogMsg::Changed, cx),
                TextFieldEvent::Entered => this.message(DialogMsg::Save, cx),
            });
        }
        label.focus(cx);

        Self { host_id, label, address, op_ref, handle, email, display_name, error: None, on_save }
    }

    fn validate_and_save(&mut self, cx: &mut Cx<Self>) {
        let label = self.label.read(cx).text().trim().to_owned();
        let address = self.address.read(cx).text().trim().to_owned();
        let op_ref_raw = self.op_ref.read(cx).text().trim().to_owned();
        let handle = self.handle.read(cx).text().trim().to_owned();
        let email = self.email.read(cx).text().trim().to_owned();
        let display_name = self.display_name.read(cx).text().trim().to_owned();

        if address.is_empty() {
            self.error = Some("Enter \"local\" or an SSH address such as olo-agent-factory@host.".into());
            cx.invalidate();
            return;
        }
        if !address.eq_ignore_ascii_case("local") && !op_ref_raw.is_empty() && !op_ref_raw.starts_with("op://") {
            self.error = Some("SSH key reference must start with op:// (fetched through op CLI).".into());
            cx.invalidate();
            return;
        }
        if handle.is_empty() {
            self.error = Some("Enter your handle so the server can identify your session.".into());
            cx.invalidate();
            return;
        }

        let host = HostEntry {
            id: self.host_id.clone(),
            label: if label.is_empty() { address.clone() } else { label },
            address: address.clone(),
            ssh_key_op_ref: if address.eq_ignore_ascii_case("local") || op_ref_raw.is_empty() { None } else { Some(op_ref_raw) },
            socket_path: None,
        };
        let user = LocalUserConfig { handle: handle.clone(), email, display_name: if display_name.is_empty() { handle } else { display_name } };
        (self.on_save)(host, user);
        cx.close_window();
    }
}

impl View for HostDialog {
    type Message = DialogMsg;

    fn message(&mut self, message: DialogMsg, cx: &mut Cx<Self>) {
        match message {
            DialogMsg::Save => self.validate_and_save(cx),
            DialogMsg::Cancel => cx.close_window(),
            DialogMsg::Changed => {
                if self.error.is_some() {
                    self.error = None;
                    cx.invalidate();
                }
            }
        }
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let div_x = divider_for(&["Label:", "SSH Address:", "SSH Key (op://):", "Handle:", "Email:", "Display Name:"]);

        let host_box = BBox::new("Host Connection")
            .child(TextControl::new(cx, &self.label).label("Label:").divider(div_x))
            .child(TextControl::new(cx, &self.address).label("SSH Address:").divider(div_x))
            .child(TextControl::new(cx, &self.op_ref).label("SSH Key (op://):").divider(div_x))
            .child(
                div()
                    .pl(px(div_x))
                    .child(StringView::new("Fetched in memory via op (Olo Passwords or 1Password). Never saved to disk; bootstraps CNSA 2.0 QUIC.").size(style::SMALL_SIZE).dim(true).wrap(true)),
            );

        let user_box = BBox::new("Your Operator Identity")
            .child(TextControl::new(cx, &self.handle).label("Handle:").divider(div_x))
            .child(TextControl::new(cx, &self.email).label("Email:").divider(div_x))
            .child(TextControl::new(cx, &self.display_name).label("Display Name:").divider(div_x))
            .child(
                div().pl(px(div_x)).child(
                    StringView::new("Shared team SSH keys record your handle; optional per-user keys registered via of setup-host --add-user-key show as verified.")
                        .size(style::SMALL_SIZE)
                        .dim(true)
                        .wrap(true),
                ),
            );

        let mut col = div().w_full().flex().flex_col().gap(px(m::SECTION)).p(px(m::WINDOW_INSET)).child(host_box).child(user_box);

        if let Some(err) = &self.error {
            col = col.child(olo_kit::widgets::inline_error(err.clone()));
        }

        let buttons = button_row().child(Button::new("Cancel").on_click(cx.msg(DialogMsg::Cancel))).child(Button::new("Save & Connect").default(true).on_click(cx.msg(DialogMsg::Save)));

        crate::dialog_csd_wrap("Factory Host", "host-dialog-border", col.child(buttons).into_element(), cx)
    }
}
