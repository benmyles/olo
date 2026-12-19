//! StyledEdit's own page: the size its windows show text at, what wraps,
//! spelling, and where Save opens for a new document. Each is StyledEdit's
//! for every window (`olo_protocol::StyledEditSettings`), which follows
//! them live. What a window shows or hides stays in its Document menu.

use olo_kit::{
    ClickEvent, Cx, InteractiveElement as _, ParentElement as _, SharedString, Styled as _, WindowCx, div, metrics as m,
    places::{self, Standing},
    px,
    widgets::{self, Button, TextControl, TextFieldEvent},
};
use olo_protocol::StyledEditSettings;

use crate::{PanelMsg, PanelView, form, form::Ui, panel, prefs, terminal::tilde};

const FIELD: &str = "save-folder";
const FIELD_LABEL: &str = "Save new documents in:";

/// What the page keeps: what workers found of the folder and of the
/// spelling dictionaries.
pub struct State {
    /// The Documents folder in its short form: what the field shows for a
    /// setting that says nothing.
    documents: String,
    /// The setting as last drawn.
    seen: String,
    /// The folder is being typed: nothing is said of it until Return, or
    /// until the keyboard leaves the field.
    typing: bool,
    /// A look at the folder was asked for since it last changed.
    looked: bool,
    /// The last look's number. An older one's answer is dropped.
    look: u64,
    folder: Option<Found>,
    dictionary: Option<bool>,
    /// The field is listened to.
    heard: bool,
}

/// What a worker found of a save folder.
#[derive(Clone, Debug, PartialEq)]
pub enum Found {
    Stands(Standing),
    /// It isn't a path from `/` or `~`.
    NotAPath,
}

/// What a worker tells the page.
pub enum Answer {
    Dictionary(bool),
    Folder(u64, Found),
}

impl State {
    pub fn new() -> State {
        State { documents: short(&places::documents()), seen: String::new(), typing: false, looked: false, look: 0, folder: None, dictionary: None, heard: false }
    }

    /// The page came into sight, or its window to the front: the folder
    /// may have been made, or a dictionary installed, meanwhile.
    pub fn shown(&mut self) {
        self.looked = false;
    }

    pub fn answered(&mut self, answer: Answer) {
        match answer {
            Answer::Dictionary(installed) => self.dictionary = Some(installed),
            Answer::Folder(look, found) if look == self.look => self.folder = Some(found),
            Answer::Folder(..) => {}
        }
    }

    fn look(&mut self, cx: &Cx<PanelView>) {
        self.looked = true;
        self.look += 1;
        let (look, said, to) = (self.look, self.seen.clone(), cx.messenger());
        std::thread::spawn(move || {
            to.send(PanelMsg::StyledEdit(Answer::Dictionary(olo_kit::spell::installed())));
            let dir = if said.is_empty() { Some(places::documents()) } else { places::named(&said) };
            let found = dir.map_or(Found::NotAPath, |dir| Found::Stands(places::standing(&dir)));
            to.send(PanelMsg::StyledEdit(Answer::Folder(look, found)));
        });
    }
}

pub fn state_of(v: &mut PanelView) -> Option<&mut State> {
    match &mut v.state {
        panel::State::StyledEdit(st) => Some(st),
        _ => None,
    }
}

fn short(path: &std::path::Path) -> String {
    tilde(path, std::path::Path::new(&std::env::var_os("HOME").unwrap_or_default()))
}

/// What the setting keeps for a folder typed or chosen: nothing for the
/// Documents folder, so it follows that should it move.
fn kept(said: &str, documents: &str) -> String {
    let said = said.trim();
    let bare = if said.len() > 1 { said.trim_end_matches('/') } else { said };
    if bare == documents || places::named(bare).is_some_and(|path| short(&path) == documents) { String::new() } else { said.to_owned() }
}

pub fn ui(ui: &mut Ui, st: &mut State) {
    let s = ui.s.styled_edit.clone();
    ui.small_notes(true);
    ui.bbox("Text", |ui| {
        text_size(ui, s.percent());
        ui.note(
            "StyledEdit shows text at this size in its windows. Saved files, printing and exports keep the document’s own sizes. Document\u{a0}▸\u{a0}Bigger Text and Smaller Text change this setting too.",
        );
        ui.check("Wrap lines in text documents", s.wraps_text(), |s, on| s.styled_edit.wrap_text = Some(on));
        ui.apart_last(form::SETTING_GAP, m::STACK);
        ui.check("Wrap lines in source code", s.wraps_source(), |s, on| s.styled_edit.wrap_source = Some(on));
        ui.group_note(
            "StyledEdit follows these for new documents and for files that carry no choice of their own. Document\u{a0}▸\u{a0}Wrap Lines changes one document, which keeps its choice when you save it.",
        );
    });
    ui.bbox("Spelling", |ui| {
        ui.check_wrapped("Check spelling while typing", s.checks_spelling(), |s, on| s.styled_edit.check_spelling = Some(on));
        if s.checks_spelling() && st.dictionary == Some(false) {
            ui.problem_note("Olo found no spelling dictionary, so StyledEdit underlines nothing. Install a Hunspell dictionary for your language.");
        } else {
            ui.note("StyledEdit underlines misspelled words in every window, except where it shows source code. Edit\u{a0}▸\u{a0}Check Spelling While Typing changes this setting too.");
        }
    });
    ui.bbox("Saving", |ui| folder(ui, st, s.save_folder()));
}

fn text_size(ui: &mut Ui, now: u16) {
    let divider = form::divider_for(&["Text size:"]);
    let mut offered = StyledEditSettings::TEXT_PERCENTS.to_vec();
    // (One set by another program is an item of its own.)
    if let Err(at) = offered.binary_search(&now) {
        offered.insert(at, now);
    }
    let names: Vec<SharedString> = offered
        .iter()
        .map(|percent| {
            let said = olo_kit::tr!("{}%", percent).to_string();
            if *percent == 100 { olo_kit::tr!("{} (default)", said).to_string().into() } else { said.into() }
        })
        .collect();
    let at = offered.iter().position(|percent| *percent == now).unwrap_or_default();
    ui.menu(
        "text-size",
        names,
        at,
        |f| {
            let f = f.label("Text size:").divider(divider);
            let room = f.natural_width().max(divider + 150.0);
            f.width(room)
        },
        move |s, i| {
            if let Some(percent) = offered.get(i) {
                s.styled_edit.text_percent = Some(*percent);
            }
        },
    );
}

fn folder(ui: &mut Ui, st: &mut State, set: &str) {
    let shown = if set.is_empty() { st.documents.clone() } else { set.to_owned() };
    let (hint, documents) = (st.documents.clone(), st.documents.clone());
    ui.field(FIELD, &shown, |f| f.hint(hint).name("Save new documents in").may_shorten(), move |s, said| s.styled_edit.save_folder = Some(kept(&said, &documents)));
    if !std::mem::replace(&mut st.heard, true) {
        ui.on_field_event(FIELD, |v, e, cx| {
            let Some(st) = state_of(v) else { return };
            match e {
                TextFieldEvent::Changed => {
                    st.typing = true;
                    st.folder = None;
                    // (An answer on its way is about what was there.)
                    st.look += 1;
                }
                TextFieldEvent::Entered => (st.typing, st.looked) = (false, false),
                TextFieldEvent::Typed(_) => {}
            }
            cx.notify();
        });
    }
    if st.seen != set {
        set.clone_into(&mut st.seen);
        st.looked = false;
        // Changed by something other than the typing (Choose…, Undo,
        // Defaults): the field shows it, with the keyboard in it too.
        if !st.typing || kept(&ui.field_text(FIELD), &st.documents) != set {
            (st.typing, st.folder) = (false, None);
            ui.put_in_field(FIELD, &shown);
        }
    }
    if !st.typing && !st.looked {
        st.look(ui.cx);
    }

    let problem: Option<String> = match &st.folder {
        None | Some(Found::Stands(Standing::Ready | Standing::NotYet)) => None,
        Some(Found::NotAPath) => Some(olo_kit::words::tr("Start the path with / or ~/.").into()),
        Some(Found::Stands(Standing::File)) => Some(olo_kit::words::tr("This path leads to a file. Choose a folder.").into()),
        Some(Found::Stands(Standing::Refused)) => Some(olo_kit::words::tr("You don’t have permission to save in this folder. Choose another folder.").into()),
        Some(Found::Stands(Standing::CantMake)) => Some(olo_kit::words::tr("This folder isn’t there, and you don’t have permission to make it. Choose another folder.").into()),
        Some(Found::Stands(Standing::Other(why))) => Some(olo_kit::tr!("StyledEdit can’t save in this folder: {}", why).to_string()),
    };
    let (at, documents) = (places::named(&shown), st.documents.clone());
    let choose = move |_: &ClickEvent, _: &mut WindowCx| {
        let (at, documents) = (at.clone().unwrap_or_else(places::documents), documents.clone());
        choose_folder(at, documents);
    };
    let left = ui.on_view(|v, focused: &bool, cx| {
        if !focused && let Some(st) = state_of(v) {
            (st.typing, st.looked) = (false, false);
            cx.notify();
        }
    });
    let enabled = ui.enabled();
    let control = ui.control_of(FIELD).label(FIELD_LABEL).error(problem.is_some());
    ui.add(
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(m::SPACING))
            .child(div().flex_1().min_w_0().on_focus_changed(left).child(control))
            .child(Button::new("Choose…").id("save-folder-choose").min_width(m::BUTTON_MIN_WIDTH).enabled(enabled).on_click(choose)),
    );
    match problem {
        Some(why) => ui.add(div().mt(px(m::TIGHT - m::STACK)).pl(px(TextControl::label_room(FIELD_LABEL))).child(widgets::inline_error(why))),
        None if st.folder == Some(Found::Stands(Standing::NotYet)) => ui.note_or_error("This folder isn’t there. Until you make it, Save and Save As… open the nearest one above it."),
        None => ui.note_or_error("Save and Save As… open this folder first for a new document."),
    }
}

/// The panel Choose… opens, at the folder set or the nearest above it.
fn choose_folder(at: std::path::PathBuf, documents: String) {
    use olo_kit::file_panel::{self, FilePanel, PanelResult};
    file_panel::show("Choose Where New Documents Go", FilePanel::folder(places::nearest(&at)), move |answer| {
        if let PanelResult::Chosen(path) = answer.result {
            let folder = kept(&short(&path), &documents);
            prefs().edit_as("", "Saving", move |s| s.styled_edit.save_folder = Some(folder));
        }
    });
}
