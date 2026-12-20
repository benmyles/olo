//! The window of what is running on the host: each program left there, to
//! reopen or close.

use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{Read as _, Seek as _},
    process::{Command, Stdio},
    sync::mpsc,
    time::{Duration, SystemTime},
};

use olo_kit::{
    Cx, Element, IntoElement as _, MenuBar, Messenger, ParentElement as _, Pixels, Point, Styled as _, View, WindowOptions, div,
    menu::{self, Menu},
    metrics as m, px,
    widgets::{Button, Cell, Column, ColumnListView, ListModel, StringView, button_row, inline_error},
};
use olo_remote::sessions::Running;

use crate::asking::Host;

/// Shows the window, until it's closed.
pub fn open(host: &str) {
    let host = host.to_owned();
    olo_kit::run("olo.remote", move |_| {
        let title = olo_kit::tr!("Running on {}", olo_protocol::far::host_name(&host));
        olo_kit::open_window(WindowOptions::new(title, 520.0, 260.0).min_size(320.0, 180.0).keep_size("running"), move |cx| Programs::new(host, cx));
    });
}

enum Ask {
    List,
    Close(String),
}

#[derive(Clone)]
pub enum Msg {
    Listed(Result<Vec<Running>, String>),
    Closed(String, Result<bool, String>),
    /// What showed one here has ended, and why if it couldn't.
    Ended(String, Option<String>),
    Reopen,
    Open(usize),
    Context(Point<Pixels>),
    Chose(String),
    Close,
    Selected,
}

struct Programs {
    host: String,
    ask: mpsc::Sender<Ask>,
    /// None until the host has first answered, and when it did.
    rows: Option<(Vec<Running>, SystemTime)>,
    list: ListModel,
    /// A list is on its way.
    asking: bool,
    closing: HashSet<String>,
    /// Those this window reopened, which show here still.
    here: HashSet<String>,
    /// What came of the last thing asked of one of them.
    error: Option<String>,
    /// Why the host can't say what runs there.
    lost: Option<String>,
}

impl Programs {
    fn new(host: String, cx: &mut Cx<Self>) -> Programs {
        let (ask, asked) = mpsc::channel();
        let (its, tell) = (host.clone(), cx.messenger());
        // (One at a time: they go by one connection. It ends with the
        // window, which has the other end.)
        std::thread::Builder::new().name("asks-host".into()).spawn(move || answer(&its, &asked, &tell)).expect("no thread to ask with");
        let mut programs = Programs { host, ask, rows: None, list: ListModel::new(false), asking: false, closing: HashSet::new(), here: HashSet::new(), error: None, lost: None };
        programs.refresh(cx);
        programs
    }

    fn refresh(&mut self, cx: &mut Cx<Self>) {
        if !std::mem::replace(&mut self.asking, true) {
            let _ = self.ask.send(Ask::List);
        }
        cx.invalidate();
    }

    fn rows(&self) -> &[Running] {
        self.rows.as_ref().map_or(&[], |(rows, _)| rows)
    }

    fn chosen(&self) -> Option<&Running> {
        self.rows().get(self.list.selected_row()?)
    }

    fn can_reopen(&self, r: &Running) -> bool {
        !r.shown && !self.here.contains(&r.session)
    }

    fn can_close(&self, r: &Running) -> bool {
        !self.closing.contains(&r.session)
    }

    fn reopen(&mut self, cx: &mut Cx<Self>) {
        let Some(session) = self.chosen().filter(|r| self.can_reopen(r)).map(|r| r.session.clone()) else { return };
        self.error = None;
        match show(&self.host, &session, cx.messenger()) {
            Ok(()) => drop(self.here.insert(session)),
            Err(e) => self.error = Some(olo_kit::tr!("It couldn’t be reopened: {}", e)),
        }
        cx.invalidate();
    }

    fn close(&mut self, cx: &mut Cx<Self>) {
        let Some(session) = self.chosen().filter(|r| self.can_close(r)).map(|r| r.session.clone()) else { return };
        self.error = None;
        let _ = self.ask.send(Ask::Close(session.clone()));
        self.closing.insert(session);
        cx.invalidate();
    }

    fn menus(&self) -> Vec<Menu> {
        let its = self.chosen();
        vec![
            Menu::new("Programs")
                .app_items(None)
                .item("Reopen", "reopen")
                .enabled(its.is_some_and(|r| self.can_reopen(r)))
                .item("Close Program", "close-program")
                .enabled(its.is_some_and(|r| self.can_close(r)))
                .separator()
                .item("Refresh", "refresh")
                .key("r")
                .separator()
                .close_quit(),
        ]
    }

    /// How a row stands, said in its last column.
    fn state(&self, r: &Running, when: SystemTime) -> String {
        if self.closing.contains(&r.session) {
            olo_kit::words::tr("Closing…").to_owned()
        } else if r.shown {
            olo_kit::words::tr("Open now").to_owned()
        } else if self.here.contains(&r.session) {
            olo_kit::words::tr("Opening…").to_owned()
        } else {
            olo_kit::ago::ago(when - Duration::from_secs(r.left), olo_kit::ago::long)
        }
    }
}

impl View for Programs {
    type Message = Msg;

    fn message(&mut self, message: Msg, cx: &mut Cx<Self>) {
        match message {
            Msg::Listed(Ok(rows)) => {
                self.asking = false;
                self.lost = None;
                // (The row chosen stays so, wherever it is now; with none,
                // the first that can be reopened is.)
                let chosen = self.chosen().map(|r| r.session.clone());
                let row = rows.iter().position(|r| Some(&r.session) == chosen.as_ref()).or_else(|| rows.iter().position(|r| !r.shown));
                self.list.state_mut().selected.clear();
                if let Some(row) = row {
                    self.list.select_row(row);
                }
                self.rows = Some((rows, SystemTime::now()));
            }
            Msg::Listed(Err(e)) => {
                self.asking = false;
                self.lost = Some(olo_kit::tr!("Couldn’t ask what is running: {}", e));
            }
            Msg::Closed(session, how) => {
                self.closing.remove(&session);
                self.refresh(cx);
                match how {
                    Ok(true) => {}
                    Ok(false) => {
                        let called = self.rows().iter().find(|r| r.session == session).map_or(session, Running::called);
                        self.error = Some(olo_kit::tr!("{} is still running. It may be asking about unsaved work: reopen it to see.", called));
                    }
                    Err(e) => self.error = Some(e),
                }
            }
            Msg::Ended(session, why) => {
                self.here.remove(&session);
                self.refresh(cx);
                self.error = why.map(|why| olo_kit::tr!("It couldn’t be shown: {}", why));
            }
            Msg::Open(row) => {
                self.list.select_row(row);
                self.reopen(cx);
            }
            Msg::Context(at) => {
                let its = self.chosen();
                let menu =
                    Menu::new("").item("Reopen", "reopen").enabled(its.is_some_and(|r| self.can_reopen(r))).item("Close Program", "close-program").enabled(its.is_some_and(|r| self.can_close(r)));
                let chose = cx.msg_with(|command: &str| Msg::Chose(command.to_owned()));
                menu::context_menu(cx, menu, at, chose);
            }
            Msg::Chose(command) => drop(self.command(&command, cx)),
            Msg::Reopen => self.reopen(cx),
            Msg::Close => self.close(cx),
            Msg::Selected => {}
        }
        cx.invalidate();
    }

    fn command(&mut self, command: &str, cx: &mut Cx<Self>) -> bool {
        match command {
            "reopen" => self.reopen(cx),
            "close-program" => self.close(cx),
            "refresh" => self.refresh(cx),
            "close" => cx.close_window(),
            "quit" => olo_kit::quit(),
            _ => return false,
        }
        true
    }

    /// (What was reopened, or closed elsewhere, is so by the time the
    /// person comes back here. Nothing is asked meanwhile.)
    fn window_activated(&mut self, active: bool, cx: &mut Cx<Self>) {
        if active && (self.rows.is_some() || self.lost.is_some()) {
            self.refresh(cx);
        }
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let count = self.rows().len();
        let room = f32::from(cx.viewport_size().width) - 2.0 * m::WINDOW_INSET - 20.0;
        let (program, left) = (130.0, 110.0);
        let columns = [Column::new("Window", (room - program - left).max(80.0)), Column::new("Program", program), Column::new("Last Open", left)];
        // (Said here, where the words are kept up with the clock.)
        let states: HashMap<String, String> = self.rows.iter().flat_map(|(rows, when)| rows.iter().map(|r| (r.session.clone(), self.state(r, *when)))).collect();
        let list = ColumnListView::new(cx, "programs", &self.list, columns, count, move |view: &Self, cell: &mut Cell, g| {
            let Some(r) = view.rows().get(cell.row) else { return };
            let (name, icon) = known(&r.program);
            match cell.column {
                0 => cell.text(g, r.titles.iter().filter(|t| !t.is_empty()).cloned().collect::<Vec<_>>().join(", ")),
                1 => cell.icon_text(g, icon, "application", name),
                _ => cell.text(g, states.get(&r.session).cloned().unwrap_or_default()),
            }
        })
        .type_select(|view, row| view.rows().get(row).map(Running::called).unwrap_or_default().into())
        .empty_text(match (&self.rows, &self.lost) {
            (Some(_), _) => "Nothing is running there.",
            (None, None) => "Connecting…",
            (None, Some(_)) => "",
        })
        .on_select(cx.msg(Msg::Selected))
        .on_open(cx.msg_with(|row: &usize| Msg::Open(*row)))
        .on_context(cx.msg_with(|(_, at): &(usize, Point<Pixels>)| Msg::Context(*at)));

        let its = self.chosen();
        let (can_reopen, can_close) = (its.is_some_and(|r| self.can_reopen(r)), its.is_some_and(|r| self.can_close(r)));
        let buttons = button_row()
            .child(Button::new("Close Program").enabled(can_close).on_click(cx.msg(Msg::Close)))
            .child(Button::new("Reopen").default(true).enabled(can_reopen).on_click(cx.msg(Msg::Reopen)));
        let said = match &self.rows {
            _ if self.asking && (self.rows.is_some() || self.lost.is_some()) => olo_kit::words::tr("Checking…").to_owned(),
            Some(_) if count > 0 => olo_kit::words::count(count as u64, "1 program", "{n} programs"),
            _ => String::new(),
        };
        let mut content = div().flex_1().min_h_0().flex().flex_col().gap(px(m::SPACING)).p(px(m::WINDOW_INSET)).child(div().flex_1().min_h_0().child(list));
        if let Some(error) = self.lost.as_ref().or(self.error.as_ref()) {
            content = content.child(inline_error(error.clone()));
        }
        let foot = div().flex().flex_row().items_center().gap(px(m::SPACING)).child(div().flex_1().min_w_0().child(StringView::new(said).dim(true).cut(true))).child(buttons);
        div().size_full().flex().flex_col().child(MenuBar::of(self, cx, |v, _| v.menus())).child(content.child(foot)).into_element()
    }
}

/// A program's name and icon, by its file's name.
fn known(program: &str) -> (String, &'static str) {
    match olo_xdg::apps::OUR_APPS.iter().find(|(file, ..)| *file == program) {
        Some((_, name, icon)) => ((*name).to_owned(), icon),
        None => {
            let mut letters = program.chars();
            (letters.next().map_or_else(String::new, |first| first.to_uppercase().chain(letters).collect()), "application")
        }
    }
}

fn answer(host: &str, asked: &mpsc::Receiver<Ask>, tell: &Messenger<Msg>) {
    let mut host = Host::new(host);
    for ask in asked {
        tell.send(match ask {
            Ask::List => Msg::Listed(host.list().map_err(|e| format!("{e:#}"))),
            Ask::Close(session) => {
                let how = host.close(&session).map_err(|e| format!("{e:#}"));
                Msg::Closed(session, how)
            }
        });
    }
}

/// Shows a session's windows, by a program of their own: they stay when this
/// window goes.
fn show(host: &str, session: &str, tell: Messenger<Msg>) -> anyhow::Result<()> {
    let mut said = File::from(rustix::fs::memfd_create("olo-remote", rustix::fs::MemfdFlags::CLOEXEC)?);
    let mut child = Command::new(std::env::current_exe()?).args([host, "--again", session]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(said.try_clone()?).spawn()?;
    let session = session.to_owned();
    std::thread::Builder::new().name("shows".into()).spawn(move || {
        let failed = child.wait().is_ok_and(|status| !status.success());
        let mut words = String::new();
        let _ = said.rewind().and_then(|()| said.read_to_string(&mut words));
        let last = words.lines().rev().find_map(|line| line.strip_prefix("olo-outside: ").or_else(|| line.strip_prefix("olo-remote: ")));
        tell.send(Msg::Ended(session, failed.then(|| last.unwrap_or("olo-remote ended").to_owned())));
    })?;
    Ok(())
}
