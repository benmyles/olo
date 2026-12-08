//! The Vault tab: the lead's passwords in one table, and what of them is shared with which
//! agent in another. (They were columns of white cards: the kit's tables now, as every
//! list in Olo is.)

use super::*;

/// What the tab keeps between two drawings of it.
pub struct VaultPane {
    items: ListModel,
    grants: ListModel,
    /// The item selected is to be brought into view at the next drawing (one just
    /// imported, selected where it stands by name).
    reveal: bool,
    /// How wide the passwords' kinds and the shares' agents ask their columns to be, and
    /// the two tables' names (an item's title; a share's, with what tells it from its
    /// agent's others of the item): worked out when the vault changes
    /// ([`ArmadaApp::vault_changed`]), not at each drawing of the tab (a sort and a measure
    /// of every item, a push from the host).
    kind_w: f32,
    agent_w: f32,
    title_w: f32,
    share_w: f32,
}

impl VaultPane {
    /// The tab's main control: what takes the keyboard as it is shown.
    pub(crate) fn main_list(&self) -> &ListModel {
        &self.items
    }
}

impl Default for VaultPane {
    fn default() -> Self {
        VaultPane { items: ListModel::new(false), grants: ListModel::new(false), reveal: false, kind_w: 70.0, agent_w: 60.0, title_w: 110.0, share_w: 110.0 }
    }
}

/// The room an item's name is given first in its table: an ordinary title's.
const ITEM_ROOM: f32 = 200.0;

impl VaultPane {
    /// The item selected is brought into view when the tab is next drawn.
    pub(crate) fn show_selected(&mut self) {
        self.reveal = true;
    }
}

/// How long a share still lasts, in words, and whether it ends soon.
pub(crate) fn lasts(expires_at: Option<i64>) -> (String, bool) {
    lasts_at(expires_at, olo_armada_proto::now_ms())
}

/// [`lasts`], at `now`.
fn lasts_at(expires_at: Option<i64>, now: i64) -> (String, bool) {
    let Some(at) = expires_at else { return ("Until revoked".into(), false) };
    let left = (at - now) / 1000;
    // (To the nearest: cut down, a share made for 4 hours said "3 h left" from the first.)
    if left <= 0 {
        ("Ended".into(), true)
    } else if left < 3600 {
        (format!("{} min left", ((left + 30) / 60).max(1)), left < 600)
    } else if left < 86_400 {
        (format!("{} h left", (left + 1800) / 3600), false)
    } else {
        (format!("{} d left", (left + 43_200) / 86_400), false)
    }
}

/// Which of its agent's shares of its item `grant` is, among `grants`, where that agent has
/// more than one: how long it has left; or what it gives, where another has as long left and
/// gives different fields (a tie between two others said the fields of a third, its time
/// enough; and "until revoked" beside "Revoke" said twice what the time was); and when it was
/// made where that is all one with another's. Not `with_time`, the time isn't said (the
/// shares' table has it in a column of its own): None where it alone tells them apart. None
/// where it is the only one. `item_fields` are the item's own: a share of
/// every one of them gives what one of every field does. (By how long each had left alone,
/// two shares till revoked, of different fields, read the same; named where the times told
/// them apart, or where one named each of a key's four fields and the other every field, a
/// key's four fields ran its menu to the screen's edge.)
pub(crate) fn which_share(grant: &VaultGrantInfo, grants: &[VaultGrantInfo], item_fields: &[String], with_time: bool, now: i64) -> Option<String> {
    let theirs: Vec<&VaultGrantInfo> = grants.iter().filter(|g| g.item_id == grant.item_id && g.grantee_handle == grant.grantee_handle).collect();
    if theirs.len() < 2 {
        return None;
    }
    // (What each gives as a set, none for every field: compared as words, every field and a
    // field named "every field" were one. A field is the item's however it is spelt, as the
    // daemon has it.)
    let has = |g: &VaultGrantInfo, f: &str| g.allowed_fields.iter().any(|a| a.eq_ignore_ascii_case(f));
    let gives = |g: &VaultGrantInfo| {
        if !item_fields.is_empty() && item_fields.iter().all(|f| has(g, f)) {
            return Vec::new();
        }
        let mut fields = g.allowed_fields.clone();
        fields.sort_by_key(|f| f.to_lowercase());
        fields.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
        fields
    };
    let alike = |a: &[String], b: &[String]| a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.eq_ignore_ascii_case(b));
    // (`now`, one reading of the clock for every row of a menu: read at each, two of as
    // long said otherwise.)
    let left = |g: &VaultGrantInfo| lasts_at(g.expires_at, now).0.to_lowercase();
    // (Those with as long left as this one: told apart from the rest by its time, that is
    // all said of it.)
    let mine_left = left(grant);
    let tied: Vec<&VaultGrantInfo> = theirs.iter().copied().filter(|g| left(g) == mine_left).collect();
    let apart = tied.iter().any(|g| !alike(&gives(g), &gives(grant)));
    // (What is said of a share: its fields where they tell it apart, else its time, which
    // the table leaves to its own column.)
    let said = |g: &VaultGrantInfo| {
        if !apart {
            return with_time.then(|| left(g));
        }
        let fields = gives(g);
        if fields.is_empty() {
            return Some("every field".to_owned());
        }
        // (A name that reads as these words, "every field" or two fields, is quoted: unquoted,
        // two shares that give different fields read alike.)
        let named: Vec<String> = fields.iter().map(|f| if f.contains(',') || f.eq_ignore_ascii_case("every field") { format!("“{f}”") } else { f.clone() }).collect();
        Some(named.join(", "))
    };
    let mine = said(grant);
    // (Alike by what they give, not by how it is spelt: "Password" and "password" read as
    // two.)
    if tied.iter().filter(|g| !apart || alike(&gives(g), &gives(grant))).count() > 1 {
        // (By this computer's clock: by the epoch's, it was a time nobody's clock said.)
        let at = olo_kit::clock::local(grant.granted_at.max(0) / 1000);
        let at = format!("shared at {:02}:{:02}:{:02}", at.hour, at.minute, at.second);
        return Some(match mine {
            Some(mine) => format!("{mine}, {at}"),
            None => at,
        });
    }
    mine
}

/// Whether `item` is an SSH key (shared whole, to sign with): of that kind, or holding
/// nothing but a private key and what is said of it.
pub(crate) fn is_ssh_key(item: &olo_armada_proto::VaultItemSummary) -> bool {
    matches!(item.category.to_ascii_uppercase().replace([' ', '-'], "_").as_str(), "SSH_KEY" | "SSHKEY")
        || (item.field_keys.iter().any(|k| k == "private_key") && item.field_keys.iter().all(|k| matches!(k.as_str(), "private_key" | "public_key" | "fingerprint" | "key_type" | "notesPlain")))
}

/// What of key item `item` its share gives: its private key and what is said of it, by the
/// names a store gives them; none where no field is named as its private key (a share that
/// names no field gives every field, a password or a note kept with the key too). A field is
/// its private key by that name alone, however it is spelt ("Private Key"): one whose name
/// only holds it, "Private Key Passphrase", was shared with the key, to be read.
pub(crate) fn key_fields(item: &olo_armada_proto::VaultItemSummary) -> Option<Vec<String>> {
    const OF_A_KEY: [&str; 4] = ["private_key", "public_key", "fingerprint", "key_type"];
    let mut fields: Vec<String> = item.field_keys.iter().filter(|k| OF_A_KEY.contains(&k.as_str())).cloned().collect();
    if !fields.iter().any(|k| k == "private_key") {
        fields.extend(item.field_keys.iter().filter(|k| names_a_private_key(k)).cloned());
    }
    fields.iter().any(|k| names_a_private_key(k)).then_some(fields)
}

/// Whether field name `k` is a private key's, however it is spelt ("Private Key").
fn names_a_private_key(k: &str) -> bool {
    matches!(k.to_ascii_lowercase().replace([' ', '-'], "_").as_str(), "private_key" | "privatekey" | "ssh_private_key")
}

/// What removing `item`, one of `items`, does, as its question says it: the lead's SSH agent
/// stops offering a key, and so do those of the agents a share of it let sign, and every
/// share of it ends, said by whose they are. (Counted, the shares read "2" beside the Shared
/// column's 1, which counts agents; and which have ended is the host's clock's to say, not
/// this one's.)
pub(crate) fn removal_said(item: &olo_armada_proto::VaultItemSummary, items: &[olo_armada_proto::VaultItemSummary], grants: &[VaultGrantInfo]) -> String {
    let of_it: Vec<&VaultGrantInfo> = grants.iter().filter(|g| g.item_id == item.item_id).collect();
    let mut agents: Vec<&str> = of_it.iter().map(|g| g.grantee_handle.as_str()).collect();
    agents.sort_unstable();
    agents.dedup();
    // (Where the vault was read without its shares, the host's count of the agents.)
    let many = agents.len().max(item.active_grants);
    // (Those whose share let them sign with it: one of its public key alone never did.)
    let mut signers: Vec<&str> = of_it.iter().filter(|g| share_gives_a_key(item, &g.allowed_fields)).map(|g| g.grantee_handle.as_str()).collect();
    signers.sort_unstable();
    signers.dedup();
    // (The same item imported again: the lead's SSH agent may offer its key from that one.)
    let twins: Vec<&olo_armada_proto::VaultItemSummary> = match &item.source_op_ref {
        Some(from) => items.iter().filter(|i| i.item_id != item.item_id && i.source_op_ref.as_ref() == Some(from)).collect(),
        None => Vec::new(),
    };
    // (What it came from may be another store's, or gone since: "the copy in Olo Passwords"
    // promised one.)
    let stays = if item.source_op_ref.is_some() { " The item it was imported from is left as it is." } else { "" };
    let lead = "The lead’s SSH agent stops offering this key at once";
    let key = key_fields(item).is_some();
    // (What happens first, then whose: led by the other item's name, it buried both. Hedged:
    // imported from the same place, the other may hold the key as it was then or another
    // since, and this app sees no key to tell.)
    if key && !twins.is_empty() {
        // (Those whose share of another lets them sign may go on signing too.)
        let stopping: Vec<&str> =
            signers.iter().copied().filter(|a| !grants.iter().any(|g| g.grantee_handle == *a && twins.iter().any(|t| t.item_id == g.item_id && share_gives_a_key(t, &g.allowed_fields)))).collect();
        let stop = match stopping.as_slice() {
            [] => String::new(),
            [a] => format!(", and {a}’s SSH agent stops offering it"),
            [a, b] => format!(", and {a}’s and {b}’s SSH agents stop offering it"),
            more => format!(", and the SSH agents of the {} subagents it let sign stop offering it", more.len()),
        };
        // (Imported twice, the two have one title, as importing again gives them: "unless
        // “Sam's key”" named the item removed, "every share of “Sam's key”" took in the
        // other's, and "the other", of three, didn't say which.)
        let this = if twins.iter().any(|t| t.title == item.title) { "this one".to_owned() } else { format!("“{}”", item.title) };
        let ends = if many == 0 { String::new() } else { format!(" Every share of {this} ends{stop}.") };
        // (Of the same title, the clause is what picks it out of others of that title: no
        // commas, which made it an aside.)
        let which = match twins.as_slice() {
            [t] if t.title == item.title => format!("another “{}” imported from the same place", t.title),
            [t] => format!("“{}”, imported from the same place,", t.title),
            _ => "another item imported from the same place".to_owned(),
        };
        return format!("The lead’s SSH agent stops offering this key at once, unless {which} holds it too.{ends}{stays}");
    }
    let said = match (key, agents.as_slice()) {
        (true, _) if many == 0 => "This key will be permanently removed from the Lead Vault, and the lead’s SSH agent stops offering it at once.".to_owned(),
        (false, _) if many == 0 => "This item will be permanently removed from the Lead Vault.".to_owned(),
        (true, _) => match signers.as_slice() {
            [] => format!("{lead}, and every share of it ends."),
            [a] => format!("{lead}, and so does {a}’s: every share of it ends."),
            [a, b] => format!("{lead}, and so do {a}’s and {b}’s: every share of it ends."),
            more => format!("{lead}, and so do those of the {} subagents it lets sign: every share of it ends.", more.len()),
        },
        (false, [a]) => format!("Every share of it ends, and it leaves {a}’s synced Agent Screens."),
        (false, [a, b]) => format!("Every share of it ends, and it leaves {a}’s and {b}’s synced Agent Screens."),
        (false, _) => format!("Every share of it ends, and it leaves the synced Agent Screens of the {many} subagents it is shared with."),
    };
    format!("{said}{stays}")
}

/// Whether agent `grantee` keeps `item_id` once share `grant_id` is revoked: by another of
/// its shares that gives the key where `key`. Every share `grants` lists counts: the daemon
/// lists those in force by the host's clock, which this computer's may be off from (judged
/// by this one's, a share the host still honoured was said to have ended).
pub(crate) fn kept_by_another_share(grants: &[VaultGrantInfo], items: &[olo_armada_proto::VaultItemSummary], grant_id: &str, item_id: &str, grantee: &str, key: bool) -> bool {
    let item = items.iter().find(|i| i.item_id == item_id);
    grants.iter().any(|g| g.grant_id != grant_id && g.item_id == item_id && g.grantee_handle == grantee && (!key || item.is_some_and(|i| share_gives_a_key(i, &g.allowed_fields))))
}

/// Whether a share of `item` giving `allowed_fields` (none named: every one) gives its key,
/// which the agent's SSH agent then offers: what a revoke takes from it at once.
pub(crate) fn share_gives_a_key(item: &olo_armada_proto::VaultItemSummary, allowed_fields: &[String]) -> bool {
    key_fields(item).is_some() && (allowed_fields.is_empty() || allowed_fields.iter().any(|f| names_a_private_key(f) && item.field_keys.iter().any(|k| k.eq_ignore_ascii_case(f))))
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

/// Whom a share is with, as its table says it: the agent, and how many of its screens
/// the share is filled into where it is kept to some.
fn shared_with(grant: &VaultGrantInfo) -> String {
    match grant.synced_screens.len() {
        0 => grant.grantee_handle.clone(),
        screens => format!("{} · {}", grant.grantee_handle, olo_kit::words::count(screens as u64, "1 screen", "{n} screens")),
    }
}

impl ArmadaApp {
    /// The vault changed (the host's word on it, or an item just imported): its items
    /// by name, and the widths its tables' short columns ask, a kind's as wide as the
    /// longest kind listed and an agent's as the longest agent shared with.
    pub(crate) fn vault_changed(&mut self) {
        crate::vault_by_name(&mut self.vault.items);
        let wide = |text: String| f32::from(style::text_width(SharedString::from(text), style::PLAIN_SIZE, style::ui_font(FontWeight::NORMAL)));
        let mut kinds: Vec<&str> = self.vault.items.iter().map(|i| i.category.as_str()).collect();
        kinds.sort_unstable();
        kinds.dedup();
        let kind = kinds.iter().map(|kind| wide(kind_said(kind))).fold(0.0_f32, f32::max);
        let agent = self.vault.grants.iter().map(|grant| wide(shared_with(grant))).fold(0.0_f32, f32::max);
        let title = self.vault.items.iter().map(|item| wide(item.title.clone())).fold(0.0_f32, f32::max);
        // (As the wide table says it, with its Lasts column: the fields alone, where they
        // tell a share apart.)
        let now = olo_armada_proto::now_ms();
        let share = self
            .vault
            .grants
            .iter()
            .map(|grant| {
                let fields = self.vault.items.iter().find(|i| i.item_id == grant.item_id).map_or(&[][..], |i| &i.field_keys[..]);
                match which_share(grant, &self.vault.grants, fields, false, now) {
                    Some(which) => wide(format!("{} ({which})", grant.item_title)),
                    None => wide(grant.item_title.clone()),
                }
            })
            .fold(0.0_f32, f32::max);
        self.vault_pane.kind_w = (kind + 14.0).ceil().clamp(70.0, 170.0);
        self.vault_pane.agent_w = (agent + 14.0).ceil().clamp(60.0, 150.0);
        self.vault_pane.title_w = (title + 14.0).ceil().clamp(110.0, ITEM_ROOM);
        self.vault_pane.share_w = (share + 14.0).ceil().clamp(110.0, 300.0);
    }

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
            let mut menu = Menu::new("Item").item("Share with Agent…", "share").enabled(idle && !self.subagent_handles().is_empty());
            // (Each of its shares taken back from here too: where the window is too short
            // for the shares' table, and so for its Revoke Share, a share made was there to
            // see only as a count, and nothing took it back. Two with one agent told apart
            // by how long each has.)
            let shares: Vec<&VaultGrantInfo> = self.vault.grants.iter().filter(|g| g.item_id == item.item_id).collect();
            let now = olo_armada_proto::now_ms();
            for grant in &shares {
                let label = match which_share(grant, &self.vault.grants, &item.field_keys, true, now) {
                    Some(which) => olo_kit::tr!("Revoke Share with {} ({})", grant.grantee_handle, which),
                    None => olo_kit::tr!("Revoke Share with {}", grant.grantee_handle),
                };
                menu = menu.item(label, format!("revoke:{}", grant.grant_id)).enabled(idle);
            }
            menu.separator().item("Remove Item", "remove").enabled(idle)
        };
        let view = cx.view_ref();
        olo_kit::menu::context_menu(cx, menu, at, move |command, wcx| match command {
            "revoke" => view.send(wcx, Msg::RevokeSelectedVaultGrant),
            "share" => view.send(wcx, Msg::OpenSheet(InlineSheet::ShareVaultItem)),
            "remove" => view.send(wcx, Msg::RemoveSelectedVaultItem),
            other => {
                if let Some(grant_id) = other.strip_prefix("revoke:") {
                    view.send(wcx, Msg::RevokeVaultGrant(grant_id.to_owned()));
                }
            }
        });
        cx.invalidate();
    }

    pub(crate) fn build_vault_tab(&mut self, cx: &mut Cx<Self>, avail_w: f32, avail_h: f32) -> Element {
        let p = theme::palette();
        self.sync_vault_selection();
        if std::mem::take(&mut self.vault_pane.reveal)
            && let Some(row) = self.selected_vault_item.as_ref().and_then(|id| self.vault.items.iter().position(|i| &i.item_id == id))
        {
            self.vault_pane.items.reveal(cx, row);
        }
        let side_by_side = avail_w >= 680.0;
        let inner_w = avail_w - 16.0;
        // (Side by side, the passwords' table has the larger share: it has a name and a
        // kind to hold whole, where what is shared has two short columns after its
        // name. At half each, a name or its kind was cut in a window of the size the
        // app opens at. But where the shares' names ask more, they have what the
        // passwords' table doesn't ask for: a share's name says its fields too, and
        // "Stagin… (username)" was cut beside a table with room to spare.)
        let chrome = 4.0 + olo_kit::widgets::SCROLL_BAR;
        let pair = inner_w - GUTTER;
        let (items_w, grants_w) = if side_by_side {
            let grants_had = pair - (pair * 0.54).floor();
            let items_ask = self.vault_pane.title_w + self.vault_pane.kind_w + 60.0 + chrome;
            let grants_ask = self.vault_pane.share_w + self.vault_pane.agent_w + 96.0 + chrome;
            let spare = (pair - grants_had - items_ask).max(0.0);
            let grants_w = (grants_had + (grants_ask - grants_had).clamp(0.0, spare)).floor();
            (pair - grants_w, grants_w)
        } else {
            (inner_w, inner_w)
        };
        // (No count where there is nothing to count: a tree with no lead.)
        let heading = |title: &str, count: String| {
            let row = div().flex().flex_row().items_center().justify_between().w_full().flex_shrink_0().child(StringView::new(title.to_owned()).bold(true).height(m::LABEL_ROW));
            if count.is_empty() { row } else { row.child(StringView::new(count).small(true).beside(style::PLAIN_SIZE).dim(true).height(m::LABEL_ROW)) }.into_element()
        };

        // The lead's passwords.
        let table_w = items_w - 4.0 - olo_kit::widgets::SCROLL_BAR;
        // The columns. An item's name is what a person finds it by, so it has the room
        // first (up to `ITEM_ROOM`, an ordinary title's); then its kind, up to the longest
        // kind listed ("API credential", "Secure note": at the width of "Login" they
        // were cut, seen once a real store's items were in a vault), cut before the name
        // is; and what is left is the name's again. A username's column only where both
        // have theirs.
        let kind_whole = self.vault_pane.kind_w;
        let kind_least = kind_whole.min(80.0);
        // (The name's width and the kind's, of `room` for the two.)
        let shared = |room: f32| {
            let kind_w = (room - ITEM_ROOM).clamp(kind_least, kind_whole);
            (room - kind_w, kind_w)
        };
        let item_cols = if table_w >= ITEM_ROOM + kind_whole + 180.0 {
            let (item_w, kind_w) = shared(table_w - 180.0);
            vec![Column::new("Item", item_w), Column::new("Kind", kind_w), Column::new("Username", 120.0), Column::new("Agents", 60.0).right().fits_title()]
        } else if table_w >= 110.0 + kind_least + 60.0 {
            let (item_w, kind_w) = shared(table_w - 60.0);
            vec![Column::new("Item", item_w), Column::new("Kind", kind_w), Column::new("Agents", 60.0).right().fits_title()]
        } else {
            vec![Column::new("Item", (table_w - 60.0).max(90.0)), Column::new("Agents", 60.0).right().fits_title()]
        };
        let item_n = item_cols.len();
        let items_table = ColumnListView::new(cx, "vault-items", &self.vault_pane.items, item_cols, self.vault.items.len(), move |this: &Self, cell: &mut Cell, g: &mut Painter| {
            let Some(item) = this.vault.items.get(cell.row) else { return };
            let p = theme::palette();
            let quiet = if cell.selected { cell.text_color } else { style::secondary_text(&p) };
            let shared = cell.column + 1 == item_n;
            match cell.column {
                // (No key before each: every row had the same one, which says nothing,
                // and a key beside a note said the wrong thing.)
                0 => cell.text(g, item.title.clone()),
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
        // (A tree of a person's terminals alone has no lead: its terminals ask the desktop
        // of whoever types in them for SSH keys, and a vault is nobody's there.)
        let has_lead = self.has_vault_owner();
        let items: Element = if self.vault.items.is_empty() {
            armada_empty_well_for(
                "passwords",
                // (Not "No Passwords": its SSH keys are kept here too. And in a tree with no lead,
                // why, not that it is empty: "No Items in the Vault" and "0 items" stood over
                // "This tree has no lead to use a vault".)
                if has_lead { "No Items in the Vault" } else { "No Lead in This Tree" },
                if has_lead {
                    "Import passwords and SSH keys from Olo Passwords. The lead has every item, connected or not; a subagent has what you share with it."
                } else {
                    "This tree has no lead to use a vault. Its terminals ask your Olo Passwords for SSH keys when they need them."
                },
                avail_h,
            )
        } else {
            items_table.into_element()
        };
        // (By the one name it has in the menu, the import's window and what is said of
        // it: it stood here as "lead’s Vault", after its agent. A tree with no lead has no
        // lead's vault: it said "Lead Vault" over "This tree has no lead to use a vault".)
        let owner = if has_lead { "Lead Vault" } else { "Vault" }.to_owned();
        // (Its heading: over its table, or beside the way back to the agents where a page
        // has that in its head, one row for both.)
        let narrow_head = self.back_in_page();
        let items_heading = heading(&owner, if has_lead || !self.vault.items.is_empty() { olo_kit::words::count(self.vault.items.len() as u64, "1 item", "{n} items") } else { String::new() });
        let items_head: Element = if narrow_head {
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(m::TIGHT))
                .w_full()
                .flex_shrink_0()
                .child(ArrowButton::back("Show Agent Tree").on_click(cx.msg(Msg::ShowSidebar)))
                .child(div().flex_1().min_w_0().child(items_heading))
                .into_element()
        } else {
            items_heading
        };
        // (Said under the headings, as long as there is anything in the vault: whose it all
        // is. Ben, 2026-12-06: the lead's vault items are the lead's "even when I'm not
        // connected", and a share gives a subagent one. Across both columns where they are
        // side by side: under the items' heading alone it set their table 20 pt below the
        // shares'.)
        // (Not while a sheet or an alert is open under the tables, which says the same and
        // needs the room: the table was pressed to its head, the item being shared out of
        // sight.)
        // (Of a subagent only where the tree has one: in a lead's alone it spoke of none.)
        let description = (!self.vault.items.is_empty() && has_lead && self.sheet == InlineSheet::None && self.pending_confirm.is_none()).then(|| {
            let said = if self.subagent_handles().is_empty() {
                // (In the words the tab uses where there are subagents: two ways of saying it
                // read as two things.)
                "The lead has every item, connected or not."
            } else {
                // (Short enough for one line where the tab is a half's: longer, its last
                // two words stood on a line of their own.)
                "The lead has every item, connected or not. A subagent has what is shared with it."
            };
            StringView::new(said).small(true).dim(true).wrap(true).into_element()
        });

        // What is shared, with whom, for how long.
        let gtable_w = grants_w - 4.0 - olo_kit::widgets::SCROLL_BAR;
        // (Its two short columns as wide as what they hold asks, an agent's name and
        // "Until revoked": the item's name has the rest, and how long a share lasts is
        // there in a window of the size the app opens at, beside the wider table. The
        // agent's column was "Shared With", as wide as that title, under a heading
        // that says the same.)
        let agent_w = self.vault_pane.agent_w;
        let timed = gtable_w >= 110.0 + agent_w + 96.0;
        let now = olo_armada_proto::now_ms();
        let grant_cols = if timed {
            vec![Column::new("Item", gtable_w - agent_w - 96.0), Column::new("Agent", agent_w), Column::new("Lasts", 96.0)]
        } else {
            vec![Column::new("Item", (gtable_w - agent_w).max(90.0)), Column::new("Agent", agent_w)]
        };
        let grants_table = ColumnListView::new(cx, "vault-grants", &self.vault_pane.grants, grant_cols, self.vault.grants.len(), move |this: &Self, cell: &mut Cell, g: &mut Painter| {
            let Some(grant) = this.vault.grants.get(cell.row) else { return };
            let p = theme::palette();
            let row_bg = if cell.selected { p.list_selected_background } else { p.document_background };
            match cell.column {
                // (What tells it from its agent's other shares of the item, beyond how long it
                // lasts, where the Lasts column shows that: two shares of one item with one
                // agent, until revoked, were two rows alike.)
                0 => {
                    let fields = this.vault.items.iter().find(|i| i.item_id == grant.item_id).map_or(&[][..], |i| &i.field_keys[..]);
                    match which_share(grant, &this.vault.grants, fields, !timed, now) {
                        // (Its title gives way first: "(use…" told neither row from the other.)
                        Some(which) => cell.text_keeping(g, &grant.item_title, &format!(" ({which})")),
                        None => cell.text(g, grant.item_title.clone()),
                    }
                }
                1 => cell.text(g, shared_with(grant)),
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
            // (Where there is no subagent, Share with Agent… is off: the well said to choose it.
            // That the lead has every item is said once, under the headings.)
            let said = if !has_lead {
                "A tree with no lead has no vault to share from."
            } else if self.subagent_handles().is_empty() {
                "This tree has no subagent to share an item with."
            } else {
                "Select an item and choose Share with Agent… to let a subagent use it for a while: a password is filled into its screens, an SSH key signs for its ssh and git. Revoke it at any time."
            };
            // (Stacked under the items, its well is a strip of the same height in any
            // window: its words without the icon, which left them pressed under it.)
            if side_by_side { armada_empty_well_for("key", "Nothing Is Shared", said, avail_h) } else { armada_empty_well("key", "Nothing Is Shared", said, true) }
        } else {
            grants_table.into_element()
        };
        let grants_heading = heading("Shared with Agents", olo_kit::words::count(self.vault.grants.len() as u64, "1 share", "{n} shares"));
        let well = |e: Element| div().flex_1().min_h_0().w_full().child(e);

        let mut page = div().size_full().flex().flex_col().gap(px(m::STACK));
        let body: Element = if side_by_side {
            // (The headings on one row, what is said under them across both, then the two
            // tables, their tops on one line.)
            let heads =
                div().flex().flex_row().gap(px(GUTTER)).w_full().flex_shrink_0().child(div().w(px(items_w)).flex_shrink_0().child(items_head)).child(div().flex_1().min_w_0().child(grants_heading));
            let wells = div()
                .flex()
                .flex_row()
                .gap(px(GUTTER))
                .w_full()
                .flex_1()
                .min_h_0()
                .child(div().flex().flex_col().w(px(items_w)).flex_shrink_0().h_full().child(well(items)))
                .child(div().flex().flex_col().flex_1().min_w_0().h_full().child(well(grants)));
            let mut col = div().flex().flex_col().gap(px(m::TIGHT)).size_full().child(heads);
            if let Some(description) = description {
                col = col.child(description);
            }
            col.child(wells).into_element()
        } else {
            // (One under another: the items' heading with the way back, where the page has
            // it, over what is said and the items; what is shared under them.)
            let mut items_col = div().flex().flex_col().gap(px(m::TIGHT)).min_w_0().w_full();
            if narrow_head {
                page = page.child(items_head);
            } else {
                items_col = items_col.child(items_head);
            }
            if let Some(description) = description {
                items_col = items_col.child(description);
            }
            let items_col = items_col.child(well(items));
            if avail_h >= 430.0 {
                let grants_col = div().flex().flex_col().gap(px(m::TIGHT)).min_w_0().w_full().h(px(170.0)).flex_shrink_0().child(grants_heading).child(well(grants));
                div().flex().flex_col().gap(px(m::SPACING)).size_full().child(items_col.flex_1().min_h_0()).child(grants_col).into_element()
            } else {
                items_col.size_full().into_element()
            }
        };
        page = page.child(div().flex_1().min_h_0().w_full().child(body));
        if self.sheet == InlineSheet::ShareVaultItem {
            page = page.child(self.build_share_vault_sheet(cx, &p, avail_w));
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
        let mut footer = div().flex().flex_row().items_center().gap(px(m::TIGHT)).w_full().flex_shrink_0().child({
            let import = Button::new("Import from Passwords…").default(self.vault.items.is_empty() && has_lead).enabled(self.conn.is_some() && has_lead).on_click(cx.msg(Msg::OpenVaultImportDialog));
            // (A tree with no lead has nobody to keep an item for: it imported into a
            // vault no agent used.)
            if has_lead { import } else { import.tip("This tree has no lead to use a vault.") }
        });
        if avail_w >= 340.0 {
            let mut share = Button::new("Share with Agent…").enabled(has_item && has_agents && idle).on_click(cx.msg(Msg::OpenSheet(InlineSheet::ShareVaultItem)));
            // (Why it is off, where it is for a reason of the tree's.)
            if !has_lead {
                share = share.tip("This tree has no lead to use a vault.");
            } else if !has_agents {
                // (Not "the lead has every item" again: what is said under the heading says it.)
                share = share.tip("This tree has no subagent to share an item with.");
            } else if self.vault.items.is_empty() {
                // (Not "Select an item", with none to select.)
                share = share.tip("Import an item to share it.");
            } else if !has_item {
                share = share.tip("Select an item to share it.");
            }
            footer = footer.child(share);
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

#[cfg(test)]
mod tests {
    use super::*;

    /// What tells an agent's shares of one item apart in its menu and its revoke: how long
    /// each has, to the nearest (a share made for 4 hours said "3 h left" from the first), and
    /// the fields each gives only where they differ (a key's two shares each named its four
    /// fields, and ran the menu to the screen's edge).
    #[test]
    fn an_agents_shares_of_an_item_are_told_apart_by_what_differs() {
        let now = olo_armada_proto::now_ms();
        let share = |id: &str, fields: &[&str], left_ms: i64| VaultGrantInfo {
            grant_id: id.into(),
            tree_id: "website".into(),
            item_id: "key".into(),
            item_title: "Sam's key".into(),
            grantee_handle: "helper".into(),
            granted_by: "sam".into(),
            allowed_fields: fields.iter().map(|f| (*f).to_owned()).collect(),
            granted_at: now,
            expires_at: Some(now + left_ms),
            note: None,
            synced_screens: Vec::new(),
        };
        let key = ["public_key", "private_key"];
        let none: &[String] = &[];
        let shares = [share("a", &key, 4 * 3_600_000 - 2_000), share("b", &key, 30 * 60_000 - 2_000)];
        assert_eq!(which_share(&shares[0], &shares, none, true, now).as_deref(), Some("4 h left"));
        assert_eq!(which_share(&shares[1], &shares, none, true, now).as_deref(), Some("30 min left"));
        // (The table, its time in a column of its own, adds nothing where that tells them
        // apart.)
        assert_eq!(which_share(&shares[0], &shares, none, false, now), None);
        // (Told apart by their times, the fields aren't said: a key's four ran the menu to the
        // screen's edge.)
        // (An hour and a minute: an hour exactly read "60 min left" a millisecond on.)
        let shares = [share("a", &key, 3_660_000), share("b", &[], 30 * 60_000)];
        assert_eq!(which_share(&shares[0], &shares, none, true, now).as_deref(), Some("1 h left"), "fields said where the times told the shares apart");
        let shares = [share("a", &["password"], 3_600_000 * 2), share("b", &["username", "password"], 3_600_000 * 2)];
        // (Fields alone where they tell them apart: in the table too, two rows alike.)
        assert_eq!(which_share(&shares[0], &shares, none, true, now).as_deref(), Some("password"));
        assert_eq!(which_share(&shares[0], &shares, none, false, now).as_deref(), Some("password"), "the table's two shares of different fields read alike");
        assert_eq!(which_share(&shares[0], &shares[..1], none, true, now), None, "one share was told apart from none");
        // (Two others tied, this one's time is enough.)
        let shares = [share("a", &["password"], 30 * 60_000 - 2_000), share("b", &["username"], 30 * 60_000 - 2_000), share("c", &key, 4 * 3_600_000 - 2_000)];
        assert_eq!(which_share(&shares[2], &shares, none, true, now).as_deref(), Some("4 h left"), "a tie between two others said this one's fields");
        // (A field however it is spelt, as the daemon has it.)
        let shares = [share("a", &["Password"], 3_600_000 * 2), share("b", &["password"], 3_600_000 * 2 + 1_000)];
        assert!(which_share(&shares[0], &shares, none, true, now).is_some_and(|w| w.starts_with("2 h left, shared at ")), "one field spelt two ways read as two fields");
        assert!(which_share(&shares[0], &shares, none, false, now).is_some_and(|w| w.starts_with("shared at ")), "the table's two shares alike read alike");
        // (A share naming each of the item's fields gives what one of every field does: said
        // as one, by when each was made.)
        let fields: Vec<String> = key.iter().map(|f| (*f).to_owned()).collect();
        let shares = [share("a", &key, 3_600_000 * 2), share("b", &[], 3_600_000 * 2)];
        assert!(which_share(&shares[0], &shares, &fields, true, now).is_some_and(|w| w.starts_with("2 h left, shared at ")), "a share of each of the item's fields read as one of other fields");
        // (Every field, and one field that happens to be named so, are told apart; so are two
        // fields, and one whose name has both.)
        let shares = [share("a", &[], 3_600_000 * 2), share("b", &["every field"], 3_600_000 * 2)];
        assert_eq!(which_share(&shares[0], &shares, none, true, now).as_deref(), Some("every field"));
        assert_eq!(which_share(&shares[1], &shares, none, true, now).as_deref(), Some("“every field”"), "a share of a field named every field read as one of every field");
        let shares = [share("a", &["username", "password"], 3_600_000 * 2), share("b", &["password, username"], 3_600_000 * 2)];
        assert_eq!(which_share(&shares[0], &shares, none, true, now).as_deref(), Some("password, username"));
        assert_eq!(which_share(&shares[1], &shares, none, true, now).as_deref(), Some("“password, username”"), "a share of one field read as one of two");
    }

    /// A removal's question says whose shares end, as the Agents column counts them (it said
    /// "2 active subagent shares" beside a 1, the two shares being one agent's).
    #[test]
    fn a_removal_says_whose_shares_of_the_key_end() {
        let now = olo_armada_proto::now_ms();
        let key = olo_armada_proto::VaultItemSummary {
            item_id: "key".into(),
            tree_id: "website".into(),
            title: "Sam's key".into(),
            category: "SSH_KEY".into(),
            url: None,
            username: None,
            source_op_ref: Some("op://Private/Sam's key".into()),
            field_keys: vec!["private_key".into(), "public_key".into()],
            created_by: "sam".into(),
            created_at: now,
            updated_at: now,
            active_grants: 1,
        };
        let share = |id: &str, to: &str| VaultGrantInfo {
            grant_id: id.into(),
            tree_id: "website".into(),
            item_id: "key".into(),
            item_title: "Sam's key".into(),
            grantee_handle: to.into(),
            granted_by: "sam".into(),
            allowed_fields: Vec::new(),
            granted_at: now,
            expires_at: None,
            note: None,
            synced_screens: Vec::new(),
        };
        let items = [key.clone()];
        assert_eq!(
            removal_said(&key, &items, &[share("four-hours", "helper"), share("for-good", "helper")]),
            "The lead’s SSH agent stops offering this key at once, and so does helper’s: every share of it ends. The item it was imported from is left as it is."
        );
        let both = removal_said(&key, &items, &[share("a", "helper"), share("b", "reviewer")]);
        assert!(both.contains("so do helper’s and reviewer’s"), "{both}");
        // (A share of its public key alone never let its agent sign.)
        let mut public = share("public", "reviewer");
        public.allowed_fields = vec!["public_key".into()];
        let one = removal_said(&key, &items, &[share("a", "helper"), public]);
        assert!(one.contains("so does helper’s:") && !one.contains("reviewer"), "{one}");
        // (Imported twice, the other may keep the key in the lead's SSH agent: "another" of
        // the same title, as importing twice gives them; of three, none named.)
        let mut again = key.clone();
        again.item_id = "key-2".into();
        let twice = removal_said(&key, &[key.clone(), again.clone()], &[]);
        assert!(twice.starts_with("The lead’s SSH agent stops offering this key at once, unless another “Sam's key” imported from the same place holds it too."), "{twice}");
        let mut third = again.clone();
        third.item_id = "key-3".into();
        let thrice = removal_said(&key, &[key.clone(), again, third], &[]);
        assert!(thrice.starts_with("The lead’s SSH agent stops offering this key at once, unless another item imported from the same place holds it too."), "{thrice}");
    }

    /// What revoking one share of a key tells the person is what the daemon does: the agent
    /// signs on where another share of the key, in force, still lets it (it was told it could
    /// no longer sign, and could), and not where the other gives no key or has ended.
    #[test]
    fn revoking_one_share_says_whether_another_still_lets_its_agent_sign() {
        let now = olo_armada_proto::now_ms();
        let key = olo_armada_proto::VaultItemSummary {
            item_id: "key".into(),
            tree_id: "website".into(),
            title: "Sam's key".into(),
            category: "SSH_KEY".into(),
            url: None,
            username: None,
            source_op_ref: None,
            field_keys: vec!["private_key".into(), "public_key".into()],
            created_by: "sam".into(),
            created_at: now,
            updated_at: now,
            active_grants: 1,
        };
        let share = |id: &str, fields: &[&str], expires_at: Option<i64>| VaultGrantInfo {
            grant_id: id.into(),
            tree_id: "website".into(),
            item_id: "key".into(),
            item_title: "Sam's key".into(),
            grantee_handle: "helper".into(),
            granted_by: "sam".into(),
            allowed_fields: fields.iter().map(|f| (*f).to_owned()).collect(),
            granted_at: now,
            expires_at,
            note: None,
            synced_screens: Vec::new(),
        };
        let items = [key];
        let kept = |others: &[VaultGrantInfo]| {
            let mut grants = vec![share("four-hours", &[], Some(now + 4 * 3_600_000))];
            grants.extend_from_slice(others);
            kept_by_another_share(&grants, &items, "four-hours", "key", "helper", true)
        };
        assert!(kept(&[share("for-good", &[], None)]), "a share for good of the same key was said to end with the one revoked");
        assert!(!kept(&[]), "a key's only share was said to be kept");
        // (The host lists a share while it is in force by its own clock: ended by this one's,
        // it was said to have ended while the agent still signed by it.)
        assert!(kept(&[share("by-the-hosts-clock", &[], Some(now - 20 * 60_000))]), "a share the host still lists was said to have ended, by this computer's clock");
        assert!(!kept(&[share("public", &["public_key"], None)]), "a share of the public key alone was said to let the agent sign");
        let mut someone_else = share("theirs", &[], None);
        someone_else.grantee_handle = "lead-2".into();
        assert!(!kept(&[someone_else]), "another agent's share was said to keep the key for this one");
    }
}
