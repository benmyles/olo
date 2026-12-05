//! Importing credentials from the operator's own password store (Olo Passwords or
//! 1Password, through `op`) into a tree's Lead Vault, or adding one by hand.
//!
//! A real store has thousands of items, so the list is one to work in: it loads as the
//! window opens, narrows as you type (every word, in an item's name, vault, username or
//! address) and by vault, takes a selection of many (⌘ and ⇧, ⌘A), and imports them one
//! after another with what is done so far said and a Stop. One that fails doesn't end the
//! rest: what failed is listed when the others are in.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use olo_armada_proto::{OpItemOverview, Request, ResponseData, VaultFieldPayload, VaultItemSummary};
use olo_kit::{
    Child, Cx, Element, FontWeight, IntoElement as _, Painter, ParentElement as _, SharedString, Styled as _, View, WindowOptions, div, metrics as m, open_window, px, style, theme,
    widgets::{BBox, Button, Cell, Column, ColumnListView, ListModel, MenuField, StringView, TextControl, TextField, TextFieldEvent, button_row, divider_for, inline_error},
};

use crate::transport::ArmadaConn;

/// How far the wait's busy bar has moved (a quarter each tick, four a second) when its
/// words are put up, and when they have stood long enough to be taken away.
const WORDS_AFTER: f32 = 0.5;
const WORDS_STAND: f32 = 1.0;

/// Told each item as it lands in the vault (the window stays open while more follow).
pub type OnVaultImported = Arc<dyn Fn(VaultItemSummary) + Send + Sync>;

pub struct VaultImportDialog {
    conn: Arc<ArmadaConn>,
    tree_id: String,
    search: Child<TextField>,
    manual_title: Child<TextField>,
    manual_url: Child<TextField>,
    manual_user: Child<TextField>,
    manual_pass: Child<TextField>,
    /// Every item the store listed, and what each is searched by (lower case).
    items: Vec<OpItemOverview>,
    haystacks: Vec<String>,
    /// The store's vaults by name, and which the list is narrowed to (0: all).
    vaults: Vec<String>,
    vault_idx: usize,
    /// The rows shown: indices into `items`, as narrowed.
    shown: Vec<usize>,
    list: ListModel,
    loading: bool,
    /// While the store is read: how far its busy bar has moved, and the timer that
    /// moves it (none once the store has answered: nothing runs at rest).
    phase: f32,
    tick: Option<olo_kit::TimerId>,
    /// The store's answer, come while the words of the wait had only just been put
    /// up: taken once they have stood half a second (they flashed, otherwise).
    answer: Option<Result<Vec<OpItemOverview>, String>>,
    /// The store has answered once, whatever it said: there is a list (with rows, or
    /// saying why it has none) for a Reload to keep up through its first half second.
    listed_once: bool,
    /// An import under way: how many of how many are done, and its Stop.
    importing: Option<(usize, usize, Arc<AtomicBool>)>,
    adding: bool,
    error: Option<String>,
    on_imported: OnVaultImported,
}

#[derive(Clone)]
pub enum VaultImportMsg {
    Reload,
    /// The store is still being read: its busy bar moves on.
    Tick,
    Loaded(Result<Vec<OpItemOverview>, String>),
    Narrowed,
    SelectVault(usize),
    SelectionChanged,
    ImportSelected,
    /// One item is in the vault (`Ok`), or failed (its name and why).
    Progress(Result<Box<VaultItemSummary>, (String, String)>),
    /// The import ended: stopped or through, with the failures.
    ImportEnded(Vec<(String, String)>),
    StopImport,
    AddManual,
    Added(Result<Box<VaultItemSummary>, String>),
    Changed,
    Cancel,
}

/// What an item is searched by.
fn haystack(item: &OpItemOverview) -> String {
    format!("{}\n{}\n{}\n{}", item.title, item.vault_name, item.username.as_deref().unwrap_or(""), item.url.as_deref().unwrap_or("")).to_lowercase()
}

/// The rows of `haystacks` that hold every word of `query`, in vault `vault` when one is named.
fn narrow(items: &[OpItemOverview], haystacks: &[String], query: &str, vault: Option<&str>) -> Vec<usize> {
    let query = query.to_lowercase();
    let words: Vec<&str> = query.split_whitespace().collect();
    (0..items.len()).filter(|&i| vault.is_none_or(|v| items[i].vault_name == v) && words.iter().all(|w| haystacks[i].contains(w))).collect()
}

impl VaultImportDialog {
    pub fn open(conn: Arc<ArmadaConn>, tree_id: String, on_imported: OnVaultImported) {
        let opts = WindowOptions::new("Import to Lead Vault", 640.0, 560.0).dialog().child().fits_content();
        open_window(opts, move |cx| Self::new(conn, tree_id, on_imported, cx));
    }

    fn new(conn: Arc<ArmadaConn>, tree_id: String, on_imported: OnVaultImported, cx: &mut Cx<Self>) -> Self {
        let search = cx.new_view(|_| TextField::new().name("Search").hint("Name, vault, username or address"));
        let manual_title = cx.new_view(|_| TextField::new().name("Title").hint("What to call it"));
        let manual_url = cx.new_view(|_| TextField::new().name("URL").hint("Where it signs in (optional)"));
        let manual_user = cx.new_view(|_| TextField::new().name("Username"));
        let manual_pass = cx.new_view(|_| TextField::new().name("Password").password(true));

        cx.subscribe(&search, |this, ev: &TextFieldEvent, cx| match ev {
            TextFieldEvent::Changed | TextFieldEvent::Typed(_) => this.message(VaultImportMsg::Narrowed, cx),
            TextFieldEvent::Entered => this.message(VaultImportMsg::ImportSelected, cx),
        });
        for f in [&manual_title, &manual_url, &manual_user, &manual_pass] {
            cx.subscribe(f, |this, ev: &TextFieldEvent, cx| match ev {
                TextFieldEvent::Changed | TextFieldEvent::Typed(_) => this.message(VaultImportMsg::Changed, cx),
                TextFieldEvent::Entered => this.message(VaultImportMsg::AddManual, cx),
            });
        }
        search.focus(cx);

        let this = Self {
            conn,
            tree_id,
            search,
            manual_title,
            manual_url,
            manual_user,
            manual_pass,
            items: Vec::new(),
            haystacks: Vec::new(),
            vaults: Vec::new(),
            vault_idx: 0,
            shown: Vec::new(),
            list: ListModel::new(true),
            loading: true,
            phase: 0.0,
            tick: None,
            answer: None,
            listed_once: false,
            importing: None,
            adding: false,
            error: None,
            on_imported,
        };
        // The store is asked once this window has drawn (two frames on: the first is
        // then with the window server), not as it is made. Olo Passwords answers `op`
        // by asking the person, in a window of its own: asked from here at once, that
        // window was up before this one, and this one then covered it ("Reading your
        // password store…" for good, with nothing to say why: seen with a real store,
        // 2026-12-05).
        let messenger = cx.messenger();
        cx.on_next_frame(move |cx| {
            cx.on_next_frame(move |_| {
                messenger.send(VaultImportMsg::Reload);
            })
        });
        this
    }

    fn reload(&mut self, cx: &mut Cx<Self>) {
        self.loading = true;
        self.error = None;
        self.phase = 0.0;
        self.answer = None;
        // (What was chosen goes with the list it was chosen in: left, the button went
        // on saying "Import 4 Items" of rows no longer shown.)
        self.list.state_mut().selected.clear();
        if self.tick.is_none() {
            self.tick = Some(cx.every(std::time::Duration::from_millis(250), || VaultImportMsg::Tick));
        }
        let messenger = cx.messenger();
        olo_kit::app_kit::pool::run(move || {
            let res = olo_armada_proto::op_cli::list_items(None).map_err(|e| e.to_string());
            messenger.send(VaultImportMsg::Loaded(res));
        })
        .detach();
        cx.invalidate();
    }

    /// The store has answered: nothing waits, and nothing moves.
    fn read(&mut self, cx: &mut Cx<Self>) {
        self.loading = false;
        self.listed_once = true;
        if let Some(tick) = self.tick.take() {
            cx.cancel(tick);
        }
    }

    fn renarrow(&mut self, cx: &mut Cx<Self>) {
        let vault = self.vault_idx.checked_sub(1).and_then(|i| self.vaults.get(i)).cloned();
        self.shown = narrow(&self.items, &self.haystacks, self.search.read(cx).text(), vault.as_deref());
        // (A selection is of rows: what they were is gone once the rows change.)
        self.list.state_mut().selected.clear();
        cx.invalidate();
    }

    /// The items selected, in the list's order.
    fn selected(&self) -> Vec<OpItemOverview> {
        self.list.state().selected.iter().filter_map(|&row| self.shown.get(row)).filter_map(|&i| self.items.get(i)).cloned().collect()
    }

    fn import_selected(&mut self, cx: &mut Cx<Self>) {
        let picked = self.selected();
        // (Nor while the store is read: the list of before stays up for the first half
        // second of a Reload, and a row of it opened then, by a double click or Return,
        // was imported though the button was off.)
        if picked.is_empty() || self.importing.is_some() || self.loading {
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        self.importing = Some((0, picked.len(), stop.clone()));
        self.error = None;
        let (conn, tree_id, messenger) = (self.conn.clone(), self.tree_id.clone(), cx.messenger());
        olo_kit::app_kit::pool::run(move || {
            let mut failed = Vec::new();
            for item in picked {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                // (By its id, in its vault: two items may share a name, and a name may hold a `/`.)
                let res = olo_armada_proto::op_cli::fetch_item(&item.id, Some(&item.vault_name)).map_err(|e| e.to_string()).and_then(|got| {
                    match conn.call(Request::VaultImport {
                        tree_id: tree_id.clone(),
                        title: got.title,
                        category: got.category,
                        url: got.url,
                        username: got.username,
                        source_op_ref: Some(got.source_op_ref),
                        fields: got.fields,
                    })? {
                        ResponseData::VaultItem(summary) => Ok(Box::new(summary)),
                        _ => Err("the host answered something else than the item".into()),
                    }
                });
                match res {
                    Ok(summary) => {
                        messenger.send(VaultImportMsg::Progress(Ok(summary)));
                    }
                    Err(why) => {
                        failed.push((item.title.clone(), why.clone()));
                        messenger.send(VaultImportMsg::Progress(Err((item.title, why))));
                    }
                }
            }
            messenger.send(VaultImportMsg::ImportEnded(failed));
        })
        .detach();
        cx.invalidate();
    }

    fn add_manual(&mut self, cx: &mut Cx<Self>) {
        let title = self.manual_title.read(cx).text().trim().to_owned();
        let url = self.manual_url.read(cx).text().trim().to_owned();
        let username = self.manual_user.read(cx).text().trim().to_owned();
        let password = self.manual_pass.read(cx).text().to_owned();
        if title.is_empty() {
            self.error = Some("Give the credential a title.".into());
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
            self.error = Some("Enter a username, a password, or both.".into());
            cx.invalidate();
            return;
        }
        self.adding = true;
        self.error = None;
        let (conn, tree_id, messenger) = (self.conn.clone(), self.tree_id.clone(), cx.messenger());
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
                Ok(_) => Err("The host answered something else than the item.".into()),
                Err(e) => Err(e),
            };
            messenger.send(VaultImportMsg::Added(res));
        })
        .detach();
        cx.invalidate();
    }
}

impl View for VaultImportDialog {
    type Message = VaultImportMsg;

    fn window_closing(&mut self, _cx: &mut Cx<Self>) {
        // (An import under way ends with its window: nothing more is asked of the store.)
        if let Some((_, _, stop)) = &self.importing {
            stop.store(true, Ordering::SeqCst);
        }
    }

    fn message(&mut self, msg: VaultImportMsg, cx: &mut Cx<Self>) {
        match msg {
            VaultImportMsg::Reload => self.reload(cx),
            VaultImportMsg::Tick => {
                if self.loading {
                    self.phase += 0.25;
                    if self.phase >= WORDS_STAND
                        && let Some(answer) = self.answer.take()
                    {
                        self.message(VaultImportMsg::Loaded(answer), cx);
                    }
                    // (Nothing is drawn of the wait before its words are: the ticks
                    // till then change nothing to see.)
                    if self.phase >= WORDS_AFTER {
                        cx.invalidate();
                    }
                }
            }
            // (Come while the wait's words had only just been put up: kept till they
            // have stood their half second.)
            VaultImportMsg::Loaded(answer) if self.loading && (WORDS_AFTER..WORDS_STAND).contains(&self.phase) => self.answer = Some(answer),
            VaultImportMsg::Loaded(Ok(mut items)) => {
                self.read(cx);
                // (By name, as a list to find something in is: the store gives them
                // newest first, "Stripe staging 3000" over "Backblaze internal 2999".)
                items.sort_by_cached_key(|i| (i.title.to_lowercase(), i.vault_name.to_lowercase()));
                self.haystacks = items.iter().map(haystack).collect();
                let mut vaults: Vec<String> = items.iter().map(|i| i.vault_name.clone()).collect();
                vaults.sort_by_key(|v| v.to_lowercase());
                vaults.dedup();
                self.vaults = vaults;
                self.vault_idx = 0;
                self.items = items;
                self.renarrow(cx);
            }
            VaultImportMsg::Loaded(Err(e)) => {
                self.read(cx);
                self.error = Some(format!("Couldn’t read your password store: {e}"));
                cx.invalidate();
            }
            VaultImportMsg::Narrowed => self.renarrow(cx),
            VaultImportMsg::SelectVault(i) => {
                self.vault_idx = i;
                self.renarrow(cx);
            }
            VaultImportMsg::SelectionChanged => cx.invalidate(),
            VaultImportMsg::ImportSelected => self.import_selected(cx),
            VaultImportMsg::Progress(res) => {
                if let Some((done, _, _)) = &mut self.importing {
                    *done += 1;
                }
                if let Ok(summary) = res {
                    (self.on_imported)(*summary);
                }
                cx.invalidate();
            }
            VaultImportMsg::ImportEnded(failed) => {
                let stopped = self.importing.take().is_some_and(|(done, of, _)| done < of);
                if failed.is_empty() && !stopped {
                    cx.close_window();
                    return;
                }
                if !failed.is_empty() {
                    let (first, why) = &failed[0];
                    self.error = Some(match failed.len() {
                        1 => format!("“{first}” was not imported: {why}"),
                        n => format!("{n} items were not imported. “{first}”: {why}"),
                    });
                }
                cx.invalidate();
            }
            VaultImportMsg::StopImport => {
                if let Some((_, _, stop)) = &self.importing {
                    stop.store(true, Ordering::SeqCst);
                }
            }
            VaultImportMsg::AddManual => self.add_manual(cx),
            VaultImportMsg::Added(Ok(summary)) => {
                self.adding = false;
                (self.on_imported)(*summary);
                cx.close_window();
            }
            VaultImportMsg::Added(Err(e)) => {
                self.adding = false;
                self.error = Some(e);
                cx.invalidate();
            }
            VaultImportMsg::Changed => {
                if self.error.is_some() {
                    self.error = None;
                }
                cx.invalidate();
            }
            VaultImportMsg::Cancel => cx.close_window(),
        }
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let div_x = divider_for(&["Title:", "URL:", "Username:", "Password:"]);
        let has_manual = !self.manual_title.read(cx).text().trim().is_empty();
        let chosen = self.list.state().selected.len();
        let busy = self.importing.is_some() || self.adding;

        let cols = vec![Column::new("Item", 250.0), Column::new("Vault", 120.0), Column::new("Username", 190.0)];
        let table = ColumnListView::new(cx, "armada-vault-import", &self.list, cols, self.shown.len(), move |this: &Self, cell: &mut Cell, g: &mut Painter| {
            let Some(item) = this.shown.get(cell.row).and_then(|&i| this.items.get(i)) else { return };
            let p = theme::palette();
            let quiet = if cell.selected { cell.text_color } else { style::secondary_text(&p) };
            match cell.column {
                0 => cell.text(g, item.title.clone()),
                1 => cell.text_with(g, item.vault_name.clone(), style::ui_font(FontWeight::NORMAL), quiet),
                2 => cell.text_with(g, item.username.clone().unwrap_or_else(|| "—".into()), style::ui_font(FontWeight::NORMAL), quiet),
                _ => {}
            }
        })
        .type_select(|this: &Self, row| this.shown.get(row).and_then(|&i| this.items.get(i)).map(|i| i.title.clone()).unwrap_or_default().into())
        .empty_text(if self.loading {
            ""
        } else if self.items.is_empty() {
            "Your password store has no items, or isn’t unlocked."
        } else {
            "Nothing matches."
        })
        .on_select(cx.msg(VaultImportMsg::SelectionChanged))
        .on_open(cx.msg_with(|_: &usize| VaultImportMsg::ImportSelected));

        let mut vault_opts: Vec<SharedString> = vec!["All Vaults".into()];
        vault_opts.extend(self.vaults.iter().map(|v| SharedString::from(v.clone())));
        // (As wide as its longest vault's name asks, within reason: never cut.)
        let vault_w = (self.vaults.iter().map(|v| v.chars().count()).max().unwrap_or(0).max(10) as f32 * 8.0 + 48.0).min(240.0);

        // A list already there (with rows or without: a store that was locked, a read
        // that failed) stays through the first half second of reading the store again
        // (Reload): one that answers at once changes only the rows that changed, where
        // the list and its header went and came back.
        let shows_list = !self.loading || (self.phase < WORDS_AFTER && self.listed_once);
        // (What the list holds, under it. While the store is read, and where it has
        // nothing, the list's own place says so: said here too, it was said twice. And
        // how many are chosen is the button's to say, "Import 4 Items".)
        let all = olo_kit::words::count(self.items.len() as u64, "1 item", "{n} items");
        let said = match (&self.importing, !shows_list, self.shown.len(), self.items.len()) {
            (Some((done, of, _)), ..) => format!("Importing {} of {of}…", (done + 1).min(*of)),
            (None, true, ..) | (None, _, _, 0) => String::new(),
            (None, _, shown, n) if shown == n => all,
            (None, _, shown, _) => format!("{shown} of {all}"),
        };

        let import_label = match chosen {
            0 | 1 => "Import".to_owned(),
            n => format!("Import {n} Items"),
        };
        let mut actions = div().flex().flex_row().items_center().justify_between().gap(px(m::SPACING)).w_full().child(StringView::new(said).small(true).dim(true).cut(true).height(m::LABEL_ROW));
        actions = actions.child(if self.importing.is_some() {
            Button::new("Stop").on_click(cx.msg(VaultImportMsg::StopImport))
        } else {
            Button::new(import_label).default(chosen > 0 && !self.loading).enabled(chosen > 0 && !busy && !self.loading).on_click(cx.msg(VaultImportMsg::ImportSelected))
        });

        // While the store is read, its list's place says so as the app says anything that
        // is being made: the words a third of the way down, a busy bar under them.
        // (They were one grey line in the middle of the list, with nothing moving: a
        // wait that may be the person's own, for Passwords' question, looked like a
        // hang, and Passwords' window came up across the line.) Not in the first half
        // second, when the well is bare: a store that answers at once isn't announced.
        // (The list itself isn't drawn till there is one: its header came, went with
        // the words, and came again.)
        let listed = if shows_list {
            table.into_element()
        } else if self.phase < WORDS_AFTER {
            crate::armada_blank_well()
        } else {
            let bar = div().w(px(200.0)).child(olo_kit::widgets::StatusBar::busy(self.phase).color(crate::host_wizard::neutral_bar_color())).into_element();
            crate::armada_empty_well_with("passwords", "Reading Your Password Store", "If Passwords asks, allow it there.", true, 300.0, vec![bar])
        };

        let store_box = BBox::new("From Your Password Store")
            .child(
                div().flex().flex_row().items_center().gap(px(m::SPACING)).w_full().child(div().flex_1().min_w_0().child(TextControl::new(cx, &self.search).label("Search:"))).child(
                    MenuField::new("armada-vault-import-vault", vault_opts, self.vault_idx)
                        .width(vault_w)
                        .enabled(!self.loading && !self.vaults.is_empty())
                        .on_change(cx.msg_with(|i: &usize| VaultImportMsg::SelectVault(*i))),
                ),
            )
            .child(div().h(px(232.0)).w_full().child(listed))
            .child(actions);

        let manual_box = BBox::new("Or Add One by Hand")
            .child(TextControl::new(cx, &self.manual_title).label("Title:").divider(div_x))
            .child(TextControl::new(cx, &self.manual_url).label("URL:").divider(div_x))
            .child(TextControl::new(cx, &self.manual_user).label("Username:").divider(div_x))
            .child(TextControl::new(cx, &self.manual_pass).label("Password:").divider(div_x))
            .child(div().pl(px(div_x)).child(Button::new(if self.adding { "Adding…" } else { "Add to Lead Vault" }).enabled(has_manual && !busy).on_click(cx.msg(VaultImportMsg::AddManual))));

        let mut col = div().w_full().flex().flex_col().gap(px(m::SECTION)).p(px(m::WINDOW_INSET)).child(store_box).child(manual_box);
        if let Some(err) = &self.error {
            col = col.child(inline_error(err.clone()));
        }
        let buttons =
            button_row().child(Button::new("Reload").enabled(!self.loading && !busy).on_click(cx.msg(VaultImportMsg::Reload))).child(Button::new("Close").on_click(cx.msg(VaultImportMsg::Cancel)));

        crate::dialog_csd_wrap("Import to Lead Vault", "vault-import-border", col.child(buttons).into_element(), cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(title: &str, vault: &str, user: Option<&str>, url: Option<&str>) -> OpItemOverview {
        OpItemOverview { id: title.to_lowercase(), title: title.into(), vault_name: vault.into(), category: "LOGIN".into(), username: user.map(Into::into), url: url.map(Into::into) }
    }

    /// What a person types finds an item by any of what it is known by, every word
    /// counting and case not, and a vault chosen narrows further: with 1,400 items this is
    /// the only way to the one wanted.
    #[test]
    fn a_search_finds_items_by_every_word_in_any_of_their_parts() {
        let items = vec![
            item("Staging Stripe", "Work", Some("qa@example.com"), Some("https://dashboard.stripe.com")),
            item("Stripe (personal)", "Private", Some("me@example.org"), None),
            item("GitHub", "Work", Some("octo"), Some("https://github.com/login")),
        ];
        let hay: Vec<String> = items.iter().map(haystack).collect();
        assert_eq!(narrow(&items, &hay, "", None), vec![0, 1, 2]);
        assert_eq!(narrow(&items, &hay, "STRIPE", None), vec![0, 1]);
        assert_eq!(narrow(&items, &hay, "stripe qa@", None), vec![0]);
        assert_eq!(narrow(&items, &hay, "github.com", None), vec![2]);
        assert_eq!(narrow(&items, &hay, "stripe", Some("Private")), vec![1]);
        assert_eq!(narrow(&items, &hay, "work", Some("Private")), Vec::<usize>::new());
    }
}
