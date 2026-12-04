//! Native BeOS dialog for importing credentials from the operator's local
//! Olo Passwords or 1Password (`op` CLI) into a tree's Lead Agent Vault —
//! or adding a credential directly.
//!
//! Works across ALL platforms (Olo Desktop via Olo Passwords' `op`, Linux Wayland
//! via 1Password's `op`, and macOS ARM64 via 1Password's `op`).

use std::sync::Arc;

use olo_factory_proto::{OpItemOverview, Request, ResponseData, VaultFieldPayload, VaultItemSummary};
use olo_kit::{
    Child, Cx, Element, FontWeight, IntoElement as _, Painter, ParentElement as _, Styled as _, View, WindowOptions, div, metrics as m, open_window, px, style, theme,
    widgets::{BBox, Button, Cell, Column, ColumnListView, ListModel, StringView, TextControl, TextField, TextFieldEvent, button_row, divider_for, inline_error},
};

use crate::transport::FactoryConn;

pub type OnVaultImported = Arc<dyn Fn(VaultItemSummary) + Send + Sync>;

pub struct VaultImportDialog {
    conn: Option<Arc<FactoryConn>>,
    tree_id: String,
    op_ref: Child<TextField>,
    manual_title: Child<TextField>,
    manual_url: Child<TextField>,
    manual_user: Child<TextField>,
    manual_pass: Child<TextField>,
    op_items: Vec<OpItemOverview>,
    op_list: ListModel,
    browsing: bool,
    busy: bool,
    status_hint: String,
    error: Option<String>,
    on_imported: OnVaultImported,
}

#[derive(Clone)]
pub enum VaultImportMsg {
    BrowseOp,
    OpItemsLoaded(Result<Vec<OpItemOverview>, String>),
    SelectOpRow,
    ImportFromOp,
    AddManual,
    Imported(Result<Box<VaultItemSummary>, String>),
    Changed,
    Cancel,
}

impl VaultImportDialog {
    pub fn open(conn: Option<Arc<FactoryConn>>, tree_id: String, on_imported: OnVaultImported) {
        let opts = WindowOptions::new("Import to Lead Vault", 580.0, 420.0).dialog().child().fits_content();
        open_window(opts, move |cx| Self::new(conn, tree_id, on_imported, cx));
    }

    fn new(conn: Option<Arc<FactoryConn>>, tree_id: String, on_imported: OnVaultImported, cx: &mut Cx<Self>) -> Self {
        let op_ref = cx.new_view(|_| TextField::new().name("op:// Reference").hint("op://Work/Staging Stripe Login"));
        let manual_title = cx.new_view(|_| TextField::new().name("Title").hint("e.g. Staging Admin Account"));
        let manual_url = cx.new_view(|_| TextField::new().name("URL").hint("https://staging.example.com"));
        let manual_user = cx.new_view(|_| TextField::new().name("Username").hint("qa@example.com"));
        let manual_pass = cx.new_view(|_| TextField::new().name("Password").hint("Secret value (encrypted at rest)").password(true));

        cx.subscribe(&op_ref, |this, ev: &TextFieldEvent, cx| match ev {
            TextFieldEvent::Changed | TextFieldEvent::Typed(_) => this.message(VaultImportMsg::Changed, cx),
            TextFieldEvent::Entered => this.message(VaultImportMsg::ImportFromOp, cx),
        });
        for f in [&manual_title, &manual_url, &manual_user, &manual_pass] {
            cx.subscribe(f, |this, ev: &TextFieldEvent, cx| match ev {
                TextFieldEvent::Changed | TextFieldEvent::Typed(_) => this.message(VaultImportMsg::Changed, cx),
                TextFieldEvent::Entered => this.message(VaultImportMsg::AddManual, cx),
            });
        }
        op_ref.focus(cx);

        Self {
            conn,
            tree_id,
            op_ref,
            manual_title,
            manual_url,
            manual_user,
            manual_pass,
            op_items: Vec::new(),
            op_list: ListModel::new(false),
            browsing: false,
            busy: false,
            status_hint: "Browse local Olo Passwords / 1Password items or enter an op:// reference.".into(),
            error: None,
            on_imported,
        }
    }

    fn run_browse_op(&mut self, cx: &mut Cx<Self>) {
        self.browsing = true;
        self.error = None;
        self.status_hint = "Reading items from local op CLI (Olo Passwords / 1Password)…".into();
        cx.invalidate();

        if self.conn.is_none() {
            // Demo mode: show realistic local Olo Passwords / 1Password items for review & testing.
            let demo_items = vec![
                OpItemOverview {
                    id: "op-item-1".into(),
                    title: "Staging Stripe Dashboard".into(),
                    vault_name: "Work".into(),
                    category: "LOGIN".into(),
                    username: Some("qa@shiftup.ai".into()),
                    url: Some("https://staging.shiftup.ai/billing".into()),
                },
                OpItemOverview {
                    id: "op-item-2".into(),
                    title: "Staging Postgres Read-Only".into(),
                    vault_name: "Engineering".into(),
                    category: "DATABASE".into(),
                    username: Some("ro_inspector".into()),
                    url: Some("postgres://staging-db.internal:5432".into()),
                },
                OpItemOverview {
                    id: "op-item-3".into(),
                    title: "GitHub Staging Bot PAT".into(),
                    vault_name: "Engineering".into(),
                    category: "API_CREDENTIAL".into(),
                    username: Some("shiftup-ci-bot".into()),
                    url: Some("https://github.com/shiftup".into()),
                },
            ];
            self.message(VaultImportMsg::OpItemsLoaded(Ok(demo_items)), cx);
            return;
        }

        let messenger = cx.messenger();
        olo_kit::app_kit::pool::run(move || {
            let res = olo_factory_proto::op_cli::list_items(None).map_err(|e| e.to_string());
            messenger.send(VaultImportMsg::OpItemsLoaded(res));
        })
        .detach();
    }

    fn run_import_op(&mut self, cx: &mut Cx<Self>) {
        let raw_ref = self.op_ref.read(cx).text().trim().to_owned();
        if raw_ref.is_empty() {
            self.error = Some("Select an item above or enter an op://VAULT/ITEM reference.".into());
            cx.invalidate();
            return;
        }
        self.busy = true;
        self.error = None;
        cx.invalidate();

        if let Some(conn) = self.conn.clone() {
            let tree_id = self.tree_id.clone();
            let messenger = cx.messenger();
            olo_kit::app_kit::pool::run(move || {
                let res = (|| -> Result<Box<VaultItemSummary>, String> {
                    let imported = olo_factory_proto::op_cli::fetch_item(&raw_ref, None).map_err(|e| e.to_string())?;
                    match conn.call(Request::VaultImport {
                        tree_id,
                        title: imported.title,
                        category: imported.category,
                        url: imported.url,
                        username: imported.username,
                        source_op_ref: Some(imported.source_op_ref),
                        fields: imported.fields,
                    })? {
                        ResponseData::VaultItem(summary) => Ok(Box::new(summary)),
                        _ => Err("Unexpected reply importing vault item.".into()),
                    }
                })();
                messenger.send(VaultImportMsg::Imported(res));
            })
            .detach();
        } else {
            let parsed_title = raw_ref.strip_prefix("op://").and_then(|s| s.split('/').nth(1)).filter(|s| !s.is_empty()).unwrap_or(&raw_ref).to_owned();
            let picked = self.op_list.state().single().and_then(|i| self.op_items.get(i));
            let now = olo_factory_proto::now_ms();
            let summary = VaultItemSummary {
                item_id: format!("vi-{}", &olo_factory_proto::new_id()[..8]),
                tree_id: self.tree_id.clone(),
                title: picked.map(|p| p.title.clone()).unwrap_or(parsed_title),
                category: picked.map(|p| p.category.clone()).unwrap_or_else(|| "LOGIN".into()),
                url: picked.and_then(|p| p.url.clone()),
                username: picked.and_then(|p| p.username.clone()).or_else(|| Some("qa@shiftup.ai".into())),
                source_op_ref: Some(raw_ref),
                field_keys: vec!["username".into(), "password".into()],
                created_by: "ben".into(),
                created_at: now,
                updated_at: now,
                active_grants: 0,
            };
            self.message(VaultImportMsg::Imported(Ok(Box::new(summary))), cx);
        }
    }

    fn run_add_manual(&mut self, cx: &mut Cx<Self>) {
        let title = self.manual_title.read(cx).text().trim().to_owned();
        let url = self.manual_url.read(cx).text().trim().to_owned();
        let username = self.manual_user.read(cx).text().trim().to_owned();
        let password = self.manual_pass.read(cx).text().to_owned();
        if title.is_empty() {
            self.error = Some("Enter a title for the credential.".into());
            cx.invalidate();
            return;
        }
        let mut fields = Vec::new();
        if !username.is_empty() {
            fields.push(VaultFieldPayload { key: "username".into(), label: "Username".into(), value: username.clone(), secret: false });
        }
        if !password.is_empty() {
            fields.push(VaultFieldPayload { key: "password".into(), label: "Password".into(), value: password, secret: true });
        }
        if fields.is_empty() {
            self.error = Some("Enter at least a username or password.".into());
            cx.invalidate();
            return;
        }
        self.busy = true;
        self.error = None;
        cx.invalidate();

        if let Some(conn) = self.conn.clone() {
            let tree_id = self.tree_id.clone();
            let messenger = cx.messenger();
            olo_kit::app_kit::pool::run(move || {
                let res = match conn.call(Request::VaultImport {
                    tree_id,
                    title,
                    category: "LOGIN".into(),
                    url: (!url.is_empty()).then_some(url),
                    username: (!username.is_empty()).then_some(username),
                    source_op_ref: None,
                    fields,
                }) {
                    Ok(ResponseData::VaultItem(summary)) => Ok(Box::new(summary)),
                    Ok(_) => Err("Unexpected reply adding vault item.".into()),
                    Err(e) => Err(e),
                };
                messenger.send(VaultImportMsg::Imported(res));
            })
            .detach();
        } else {
            let now = olo_factory_proto::now_ms();
            let summary = VaultItemSummary {
                item_id: format!("vi-{}", &olo_factory_proto::new_id()[..8]),
                tree_id: self.tree_id.clone(),
                title,
                category: "LOGIN".into(),
                url: (!url.is_empty()).then_some(url),
                username: (!username.is_empty()).then_some(username),
                source_op_ref: None,
                field_keys: fields.into_iter().map(|f| f.key).collect(),
                created_by: "ben".into(),
                created_at: now,
                updated_at: now,
                active_grants: 0,
            };
            self.message(VaultImportMsg::Imported(Ok(Box::new(summary))), cx);
        }
    }
}

impl View for VaultImportDialog {
    type Message = VaultImportMsg;

    fn message(&mut self, msg: VaultImportMsg, cx: &mut Cx<Self>) {
        match msg {
            VaultImportMsg::BrowseOp => self.run_browse_op(cx),
            VaultImportMsg::OpItemsLoaded(Ok(items)) => {
                self.browsing = false;
                let count = items.len();
                self.op_items = items;
                self.status_hint = if count == 0 {
                    "No items returned by local op CLI.".into()
                } else if count == 1 {
                    "Found 1 item via local op. Select it to import into the Lead Vault.".into()
                } else {
                    format!("Found {count} items via local op. Select one to import into the Lead Vault.")
                };
                if count > 0 {
                    self.op_list.state_mut().select(0);
                    let first = &self.op_items[0];
                    let op_ref = format!("op://{}/{}", first.vault_name, first.title);
                    self.op_ref.update(cx, |f, cx| f.set_text(op_ref, cx));
                }
                cx.invalidate();
            }
            VaultImportMsg::OpItemsLoaded(Err(e)) => {
                self.browsing = false;
                self.error = Some(format!("Unable to list local op items: {e}"));
                cx.invalidate();
            }
            VaultImportMsg::SelectOpRow => {
                if let Some(item) = self.op_list.state().single().and_then(|i| self.op_items.get(i)) {
                    let op_ref = format!("op://{}/{}", item.vault_name, item.title);
                    self.op_ref.update(cx, |f, cx| f.set_text(op_ref, cx));
                    cx.invalidate();
                }
            }
            VaultImportMsg::ImportFromOp => self.run_import_op(cx),
            VaultImportMsg::AddManual => self.run_add_manual(cx),
            VaultImportMsg::Imported(Ok(summary)) => {
                self.busy = false;
                (self.on_imported)(*summary);
                cx.close_window();
            }
            VaultImportMsg::Imported(Err(e)) => {
                self.busy = false;
                self.error = Some(e);
                cx.invalidate();
            }
            VaultImportMsg::Changed => {
                if self.error.is_some() {
                    self.error = None;
                    cx.invalidate();
                }
            }
            VaultImportMsg::Cancel => cx.close_window(),
        }
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let div_x = divider_for(&["op:// Reference:", "Title:", "URL:", "Username:", "Password:"]);
        let has_ref = !self.op_ref.read(cx).text().trim().is_empty();
        let has_manual = !self.manual_title.read(cx).text().trim().is_empty();

        let op_cols = vec![Column::new("Item", 210.0), Column::new("Vault", 110.0).fits_title(), Column::new("Username", 160.0).fits_title()];
        let op_table = ColumnListView::new(cx, "vault-op-picker", &self.op_list, op_cols, self.op_items.len(), move |this: &Self, cell: &mut Cell, g: &mut Painter| {
            let Some(item) = this.op_items.get(cell.row) else { return };
            let p = theme::palette();
            match cell.column {
                0 => cell.text(g, item.title.clone()),
                1 => cell.text_with(g, item.vault_name.clone(), style::ui_font(FontWeight::NORMAL), if cell.selected { cell.text_color } else { style::secondary_text(&p) }),
                2 => {
                    cell.text_with(g, item.username.clone().unwrap_or_else(|| "—".into()), style::ui_font(FontWeight::NORMAL), if cell.selected { cell.text_color } else { style::secondary_text(&p) })
                }
                _ => {}
            }
        })
        .empty_text("Click Browse Local Passwords… to load items from Olo Passwords / 1Password.")
        .on_select(cx.msg(VaultImportMsg::SelectOpRow));

        let op_box =
            BBox::new("Import from Olo Passwords / 1Password")
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(m::TIGHT))
                        .w_full()
                        .child(StringView::new(self.status_hint.clone()).small(true).dim(true).cut_words(true).height(m::LABEL_ROW))
                        .child(
                            Button::new(if self.browsing { "Loading…" } else { "Browse Local Passwords…" }).small().enabled(!self.browsing && !self.busy).on_click(cx.msg(VaultImportMsg::BrowseOp)),
                        ),
                )
                .child(div().h(px(116.0)).w_full().child(op_table))
                .child(TextControl::new(cx, &self.op_ref).label("op:// Reference:").divider(div_x))
                .child(
                    div().pl(px(div_x)).flex().flex_row().items_center().gap(px(m::TIGHT)).child(
                        Button::new(if self.busy { "Importing…" } else { "Import to Lead Vault" }).default(has_ref).enabled(has_ref && !self.busy).on_click(cx.msg(VaultImportMsg::ImportFromOp)),
                    ),
                );

        let manual_box = BBox::new("Or Add Credential Directly")
            .child(TextControl::new(cx, &self.manual_title).label("Title:").divider(div_x))
            .child(TextControl::new(cx, &self.manual_url).label("URL:").divider(div_x))
            .child(TextControl::new(cx, &self.manual_user).label("Username:").divider(div_x))
            .child(TextControl::new(cx, &self.manual_pass).label("Password:").divider(div_x));

        let mut col = div().w_full().flex().flex_col().gap(px(m::SECTION)).p(px(m::WINDOW_INSET)).child(op_box).child(manual_box);

        if let Some(err) = &self.error {
            col = col.child(inline_error(err.clone()));
        }

        let buttons = button_row()
            .child(Button::new("Cancel").on_click(cx.msg(VaultImportMsg::Cancel)))
            .child(Button::new("Add Manual Item").default(!has_ref).enabled(has_manual && !self.busy).on_click(cx.msg(VaultImportMsg::AddManual)));

        crate::dialog_csd_wrap("Import into Lead Vault", "vault-import-border", col.child(buttons).into_element(), cx)
    }
}
