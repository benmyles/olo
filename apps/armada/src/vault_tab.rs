//! The Vault tab: the lead's passwords in one table, and what of them is shared with which
//! agent in another. (They were columns of white cards: the kit's tables now, as every
//! list in Olo is.)

use super::*;

/// What the tab keeps between two drawings of it.
pub struct VaultPane {
    items: ListModel,
    grants: ListModel,
}

impl Default for VaultPane {
    fn default() -> Self {
        VaultPane { items: ListModel::new(false), grants: ListModel::new(false) }
    }
}

/// How long a share still lasts, in words, and whether it ends soon.
fn lasts(expires_at: Option<i64>) -> (String, bool) {
    let Some(at) = expires_at else { return ("Until revoked".into(), false) };
    let left = (at - olo_armada_proto::now_ms()) / 1000;
    if left <= 0 {
        ("Ended".into(), true)
    } else if left < 3600 {
        (format!("{} min left", (left / 60).max(1)), left < 600)
    } else if left < 86_400 {
        (format!("{} h left", left / 3600), false)
    } else {
        (format!("{} d left", left / 86_400), false)
    }
}

/// A password's kind as its table says it ("login" → "Login").
fn kind_said(category: &str) -> String {
    // (As a store's `op` names kinds, "LOGIN", "API_CREDENTIAL", "SSH_KEY", or as one
    // added here is, "login": one way of saying each. A real store's items stood as
    // "LOGIN" beside "Login".)
    let words: Vec<String> = category
        .split(['_', '-', ' '])
        .filter(|w| !w.is_empty())
        .enumerate()
        .map(|(i, word)| match word.to_ascii_lowercase().as_str() {
            "api" => "API".to_owned(),
            "ssh" => "SSH".to_owned(),
            lower if i == 0 => {
                let mut letters = lower.chars();
                letters.next().map(|first| first.to_ascii_uppercase().to_string() + letters.as_str()).unwrap_or_default()
            }
            lower => lower.to_owned(),
        })
        .collect();
    words.join(" ")
}

impl ArmadaApp {
    /// The tables' selections are made to say what is selected (by id).
    fn sync_vault_selection(&self) {
        let set = |model: &ListModel, row: Option<usize>| {
            let mut state = model.state_mut();
            if state.single() != row {
                match row {
                    Some(row) => state.select(row),
                    None => {
                        state.selected.clear();
                        state.anchor = None;
                        state.cursor = None;
                    }
                }
            }
        };
        set(&self.vault_pane.items, self.selected_vault_item.as_deref().and_then(|id| self.vault.items.iter().position(|i| i.item_id == id)));
        set(&self.vault_pane.grants, self.selected_vault_grant.as_deref().and_then(|id| self.vault.grants.iter().position(|g| g.grant_id == id)));
    }

    /// A table's selection changed: the item, or the share.
    pub(crate) fn vault_picked(&mut self, grants: bool, cx: &mut Cx<Self>) {
        if grants {
            let row = self.vault_pane.grants.state().single();
            self.selected_vault_grant = row.and_then(|r| self.vault.grants.get(r).map(|g| g.grant_id.clone()));
        } else {
            let row = self.vault_pane.items.state().single();
            self.selected_vault_item = row.and_then(|r| self.vault.items.get(r).map(|i| i.item_id.clone()));
        }
        cx.invalidate();
    }

    /// A row's own menu: what the foot's buttons do for it, there too where the window is
    /// too narrow for all of them.
    pub(crate) fn vault_context(&mut self, grants: bool, row: usize, at: olo_kit::Point<olo_kit::Pixels>, cx: &mut Cx<Self>) {
        let idle = self.pending_confirm.is_none() && self.sheet == InlineSheet::None;
        let menu = if grants {
            let Some(grant) = self.vault.grants.get(row) else { return };
            self.selected_vault_grant = Some(grant.grant_id.clone());
            Menu::new("Share").item("Revoke Share", "revoke").enabled(idle)
        } else {
            let Some(item) = self.vault.items.get(row) else { return };
            self.selected_vault_item = Some(item.item_id.clone());
            Menu::new("Item").item("Share with Agent…", "share").enabled(idle && !self.subagent_handles().is_empty()).separator().item("Remove Item", "remove").enabled(idle)
        };
        let view = cx.view_ref();
        olo_kit::menu::context_menu(cx, menu, at, move |command, wcx| match command {
            "revoke" => view.send(wcx, Msg::RevokeSelectedVaultGrant),
            "share" => view.send(wcx, Msg::OpenSheet(InlineSheet::ShareVaultItem)),
            "remove" => view.send(wcx, Msg::RemoveSelectedVaultItem),
            _ => {}
        });
        cx.invalidate();
    }

    pub(crate) fn build_vault_tab(&mut self, cx: &mut Cx<Self>, avail_w: f32, avail_h: f32) -> Element {
        let p = theme::palette();
        self.sync_vault_selection();
        let side_by_side = avail_w >= 680.0;
        let inner_w = avail_w - 16.0;
        let items_w = if side_by_side { ((inner_w - GUTTER) * 0.5).floor() } else { inner_w };
        let grants_w = if side_by_side { inner_w - GUTTER - items_w } else { inner_w };
        let heading = |title: &str, count: String| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .w_full()
                .flex_shrink_0()
                .child(StringView::new(title.to_owned()).bold(true).height(m::LABEL_ROW))
                .child(StringView::new(count).small(true).beside(style::PLAIN_SIZE).dim(true).height(m::LABEL_ROW))
                .into_element()
        };

        // The lead's passwords.
        let table_w = items_w - 4.0 - olo_kit::widgets::SCROLL_BAR;
        let item_cols = if table_w >= 380.0 {
            vec![Column::new("Item", (table_w - 250.0).max(120.0)), Column::new("Kind", 70.0), Column::new("User Name", 120.0), Column::new("Shared", 60.0).right().fits_title()]
        } else if table_w >= 250.0 {
            vec![Column::new("Item", (table_w - 130.0).max(110.0)), Column::new("Kind", 70.0), Column::new("Shared", 60.0).right().fits_title()]
        } else {
            vec![Column::new("Item", (table_w - 60.0).max(90.0)), Column::new("Shared", 60.0).right().fits_title()]
        };
        let item_n = item_cols.len();
        let items_table = ColumnListView::new(cx, "vault-items", &self.vault_pane.items, item_cols, self.vault.items.len(), move |this: &Self, cell: &mut Cell, g: &mut Painter| {
            let Some(item) = this.vault.items.get(cell.row) else { return };
            let p = theme::palette();
            let quiet = if cell.selected { cell.text_color } else { style::secondary_text(&p) };
            let shared = cell.column + 1 == item_n;
            match cell.column {
                0 => cell.icon_text(g, "key", "passwords", item.title.clone()),
                _ if shared => cell.text_with(
                    g,
                    if item.active_grants == 0 { "—".to_owned() } else { item.active_grants.to_string() },
                    style::ui_font(FontWeight::NORMAL),
                    if item.active_grants == 0 { quiet } else { cell.text_color },
                ),
                1 => cell.text_with(g, kind_said(&item.category), style::ui_font(FontWeight::NORMAL), quiet),
                _ => cell.text_with(g, item.username.clone().unwrap_or_else(|| "—".into()), style::ui_font(FontWeight::NORMAL), quiet),
            }
        })
        .type_select(|this: &Self, row| this.vault.items.get(row).map(|i| SharedString::from(i.title.clone())).unwrap_or_default())
        .on_select(cx.msg(Msg::VaultPicked(false)))
        .on_context(cx.msg_with(|(row, at): &(usize, olo_kit::Point<olo_kit::Pixels>)| Msg::VaultContext(false, *row, *at)))
        .on_open(cx.msg_with(|_: &usize| Msg::OpenSheet(InlineSheet::ShareVaultItem)));
        let items: Element = if self.vault.items.is_empty() {
            armada_empty_well_for(
                "passwords",
                "No Passwords in the Vault",
                "Import the ones this tree’s lead needs from Olo Passwords. Agents never see them: the lead shares one with an agent for a while, and it is filled into that agent’s screens.",
                avail_h,
            )
        } else {
            items_table.into_element()
        };
        let owner = if self.vault.owner_handle.is_empty() { "Lead Vault".to_owned() } else { format!("{}’s Vault", self.vault.owner_handle) };
        // (Its heading: over its table, or beside the way back to the agents where a page
        // has that in its head, one row for both.)
        let narrow_head = self.back_in_page();
        let items_heading = heading(&owner, olo_kit::words::count(self.vault.items.len() as u64, "1 item", "{n} items"));
        let mut items_col = div().flex().flex_col().gap(px(m::TIGHT)).min_w_0();
        let mut title = div().flex().flex_row().items_center().gap(px(m::TIGHT)).w_full().flex_shrink_0();
        if narrow_head {
            title = title.child(ArrowButton::back("Show Agent Tree").on_click(cx.msg(Msg::ShowSidebar))).child(div().flex_1().min_w_0().child(items_heading));
        } else {
            items_col = items_col.child(items_heading);
        }
        let items_col = items_col.child(div().flex_1().min_h_0().w_full().child(items));

        // What is shared, with whom, for how long.
        let gtable_w = grants_w - 4.0 - olo_kit::widgets::SCROLL_BAR;
        let grant_cols = if gtable_w >= 330.0 {
            vec![Column::new("Item", (gtable_w - 210.0).max(110.0)), Column::new("Shared With", 100.0), Column::new("Lasts", 110.0)]
        } else {
            vec![Column::new("Item", (gtable_w - 100.0).max(90.0)), Column::new("Shared With", 100.0)]
        };
        let grants_table = ColumnListView::new(cx, "vault-grants", &self.vault_pane.grants, grant_cols, self.vault.grants.len(), move |this: &Self, cell: &mut Cell, g: &mut Painter| {
            let Some(grant) = this.vault.grants.get(cell.row) else { return };
            let p = theme::palette();
            let row_bg = if cell.selected { p.list_selected_background } else { p.document_background };
            match cell.column {
                0 => cell.text(g, grant.item_title.clone()),
                1 => {
                    let screens = grant.synced_screens.len();
                    cell.text(g, if screens == 0 { grant.grantee_handle.clone() } else { format!("{} · {}", grant.grantee_handle, olo_kit::words::count(screens as u64, "1 screen", "{n} screens")) });
                }
                _ => {
                    let (said, soon) = lasts(grant.expires_at);
                    if soon {
                        let dot_x = cell.bounds.left() + px(m::CELL_INSET + 4.0);
                        paint_status_mark(g, point(dot_x, cell.bounds.center().y), 7.5, StatusMark::Warning, row_bg);
                        style::label_fit(
                            g,
                            dot_x + px(8.0),
                            cell.bounds.center().y,
                            style::Align::Left,
                            said.clone(),
                            style::PLAIN_SIZE,
                            style::ui_font(FontWeight::NORMAL),
                            warning_ink_on(row_bg, &p),
                            (cell.bounds.right() - dot_x - px(12.0)).max(px(0.0)),
                        );
                        cell.say(said);
                    } else {
                        cell.text_with(g, said, style::ui_font(FontWeight::NORMAL), if cell.selected { cell.text_color } else { style::secondary_text(&p) });
                    }
                }
            }
        })
        .on_select(cx.msg(Msg::VaultPicked(true)))
        .on_context(cx.msg_with(|(row, at): &(usize, olo_kit::Point<olo_kit::Pixels>)| Msg::VaultContext(true, *row, *at)));
        let grants: Element = if self.vault.grants.is_empty() {
            armada_empty_well_for(
                "key",
                "Nothing Is Shared",
                "Select a password and choose Share with Agent… to let one agent use it for a while. It is filled into that agent’s screens, and can be revoked at any time.",
                avail_h,
            )
        } else {
            grants_table.into_element()
        };
        let grants_col = div()
            .flex()
            .flex_col()
            .gap(px(m::TIGHT))
            .min_w_0()
            .child(heading("Shared with Agents", olo_kit::words::count(self.vault.grants.len() as u64, "1 share", "{n} shares")))
            .child(div().flex_1().min_h_0().w_full().child(grants));

        let body: Element = if side_by_side {
            div().flex().flex_row().gap(px(GUTTER)).size_full().child(items_col.w(px(items_w)).flex_shrink_0().h_full()).child(grants_col.flex_1().h_full()).into_element()
        } else if avail_h >= 430.0 {
            div().flex().flex_col().gap(px(m::SPACING)).size_full().child(items_col.w_full().flex_1().min_h_0()).child(grants_col.w_full().h(px(170.0)).flex_shrink_0()).into_element()
        } else {
            items_col.size_full().into_element()
        };

        let mut page = div().size_full().flex().flex_col().gap(px(m::STACK));
        if narrow_head {
            page = page.child(title);
        }
        page = page.child(div().flex_1().min_h_0().w_full().child(body));
        if self.sheet == InlineSheet::ShareVaultItem {
            page = page.child(self.build_share_vault_sheet(cx, &p));
        }
        if let Some(alert) = self.build_confirm_alert_for_tab(MainTab::Vault, cx) {
            page = page.child(alert);
        }

        // The footer: bring one in, share it, take one out; what was shared, taken back.
        let has_item = self.selected_vault_item.is_some() && !self.vault.items.is_empty();
        let has_grant = self.selected_vault_grant.is_some() && !self.vault.grants.is_empty();
        let has_agents = !self.subagent_handles().is_empty();
        let idle = self.pending_confirm.is_none() && self.sheet == InlineSheet::None;
        // (Each button whole or not there, the last to go first: "Import…", "Share…",
        // "Remove" had lost their nouns in a narrow window. What goes is in its row's
        // own menu.)
        let mut footer = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(m::TIGHT))
            .w_full()
            .flex_shrink_0()
            .child(Button::new("Import from Passwords…").default(self.vault.items.is_empty()).enabled(self.conn.is_some()).on_click(cx.msg(Msg::OpenVaultImportDialog)));
        if avail_w >= 340.0 {
            footer = footer.child(Button::new("Share with Agent…").enabled(has_item && has_agents && idle).on_click(cx.msg(Msg::OpenSheet(InlineSheet::ShareVaultItem))));
        }
        if avail_w >= 470.0 {
            footer = footer.child(Button::new("Remove Item").enabled(has_item && idle).on_click(cx.msg(Msg::RemoveSelectedVaultItem)));
        }
        if avail_w >= 600.0 {
            footer = footer.child(Button::new("Revoke Share").enabled(has_grant && idle).on_click(cx.msg(Msg::RevokeSelectedVaultGrant)));
        }
        footer = footer.child(div().flex_1().min_w_0());
        if avail_w >= 820.0 {
            footer = footer.child(StringView::new(format!("Updated {}", self.last_updated)).small(true).beside(style::PLAIN_SIZE).dim(true).height(m::LABEL_ROW));
        }
        if avail_w >= 700.0 {
            footer = footer.child(Button::new("Refresh").on_click(cx.listener(|this, _, cx| this.refresh_live(cx))));
        }
        page.child(footer).into_element()
    }
}
