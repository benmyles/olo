//! The tasks at the window's side and the terminal beside them: which of
//! the two a key is for.
use olo_rex_link::agents::{
    board::{Board, Change, ItemId, ItemState, Mark, NewStep, Who},
    wire::BoardTold,
};

use super::*;

fn id(s: &str) -> ItemId {
    s.parse().unwrap()
}

/// A task with a step, a sign-off that waits and a last step, then a task
/// with none.
fn board(session: &str) -> Board {
    let step = |title: &str, mark| NewStep { title: title.into(), mark };
    let steps = vec![step("Write spec", Mark::None), step("Review spec", Mark::SignOff), step("Ship", Mark::None)];
    let add = |title: &str, steps| Change::Add { title: title.into(), mark: Mark::None, under: None, after: None, steps };
    let changes = [add("Task board", steps), add("Icons", Vec::new()), Change::Ask { id: id("1.2"), note: None }];
    changes.iter().fold(Board::new(session), |b, change| b.apply(change, Who::AGENT).unwrap().0)
}

impl Desk {
    /// A key pressed as a keyboard sends it, with the character it types.
    fn press(&self, key: &'static str) {
        let keystroke = olo_kit::Keystroke::parse(key).unwrap().with_simulated_ime();
        drawn(&self.window, move |cx| cx.headless_key_event(KeyDownEvent { keystroke, is_held: false })).recv_timeout(WAIT).unwrap();
        for _ in 0..2 {
            drawn(&self.window, |_| ());
        }
    }

    /// A command of the window's menus.
    fn chosen(&self, command: &'static str) {
        drawn(&self.window, move |cx| cx.update_main_view(|v: &mut RexWindow, cx| v.command(command, cx)).unwrap());
        drawn(&self.window, |_| ());
    }

    /// A press and a release on the board's own `role` called `name`.
    fn click_on(&self, role: &'static str, name: &'static str) {
        let nodes = drawn(&self.window, |cx| cx.agent_nodes());
        let at = nodes.into_iter().find(|n| n.role == role && n.name.as_ref().is_some_and(|n| n.as_str() == name)).unwrap().bounds.center();
        for down in [true, false] {
            drawn(&self.window, move |cx| cx.headless_button(at, MouseButton::Left, down)).recv_timeout(WAIT).unwrap();
        }
        drawn(&self.window, |_| ());
    }

    /// Whether a terminal shows that it has the keyboard.
    fn typed_in(&self) -> bool {
        drawn(&self.window, |cx| cx.agent_nodes()).iter().any(|n| n.role == "Terminal" && n.focused)
    }

    /// The task or step the keyboard is on. (The sessions are at the window's other side.)
    fn on_row(&self) -> Option<String> {
        let nodes = drawn(&self.window, |cx| cx.agent_nodes());
        nodes.into_iter().find(|n| n.role == "ListItem" && f32::from(n.bounds.left()) > 600. && n.selected == Some(true)).and_then(|n| n.name).map(|n| n.to_string())
    }
}

/// The terminal has every key until the list is given the keyboard, and
/// none while it has it: not the letters a list has no use for either.
#[test]
fn a_key_is_the_lists_or_the_terminals_and_never_both() {
    let Some(desk) = Desk::open_sized("tasks::a_key_is_the_lists_or_the_terminals_and_never_both", 1200., 700.) else { return };
    let _block = select_copy_test_pane(&desk);
    drawn(&desk.window, |cx| cx.headless_active(true));
    olo_kit::lint::until_drawn(&desk.window, "a focused terminal", |view: &mut RexWindow, cx| view.focus.is_focused(cx) && view.focused_block_key().is_some());
    let (host, session) = drawn(&desk.window, |cx| cx.update_main_view(|v: &mut RexWindow, _| (v.active_host.clone(), v.active_session.clone().unwrap())).unwrap());
    desk.hub.state.lock().unwrap().boards.entry(host.clone()).or_default().told(BoardTold::Boards { boards: vec![board(&session)] });
    if !drawn(&desk.window, |cx| cx.update_main_view(|v: &mut RexWindow, _| v.tasks.side.showing()).unwrap()) {
        desk.chosen("app.toggle_tasks");
    }
    let mut writes = desk.hub.test_terminal_writes(&host);
    let state = |i: &str| desk.hub.state.lock().unwrap().boards[&host].shown_with_added(&session).0.and_then(|b| b.item(id(i)).map(|i| i.state_now()));

    // A box ticked with the pointer, and the terminal goes on being typed in.
    desk.press("x");
    assert_eq!(writes().len(), 1);
    desk.click_on("CheckBox", "Icons");
    assert_eq!((state("2"), desk.on_row(), desk.typed_in()), (Some(ItemState::Done), None, true));
    desk.press("space");
    assert_eq!((writes().len(), state("2")), (1, Some(ItemState::Done)));
    // A title pressed takes the keyboard, and Escape gives it back.
    desk.click_on("ListItem", "Icons");
    assert_eq!((desk.on_row().as_deref(), desk.typed_in()), (Some("Icons"), false), "the terminal doesn't look typed in");
    desk.press("escape");
    assert_eq!((writes().len(), desk.on_row(), desk.typed_in()), (0, None, true));
    desk.press("space");
    assert_eq!((writes().len(), state("2")), (1, Some(ItemState::Done)));

    desk.chosen("app.focus_tasks");
    assert_eq!(desk.on_row().as_deref(), Some("Icons"));
    desk.press("home");
    desk.press("down");
    assert_eq!(desk.on_row().as_deref(), Some("Write spec"));
    desk.press("space");
    assert_eq!(state("1.1"), Some(ItemState::Done));
    for key in ["x", "ctrl-c", "f5"] {
        desk.press(key);
    }
    // (Nor does a box pressed now hand it to the terminal.)
    desk.click_on("CheckBox", "Icons");
    assert_eq!((state("2"), desk.on_row().as_deref()), (Some(ItemState::Todo), Some("Write spec")));
    desk.press("left");
    desk.press("left");
    assert_eq!(desk.on_row().as_deref(), Some("Task board"));
    assert_eq!(drawn(&desk.window, |cx| cx.agent_nodes()).iter().filter(|n| n.role == "ListItem" && f32::from(n.bounds.left()) > 600.).count(), 2, "folded");
    desk.press("right");
    // The first stop after the list is the answer to what waits, not a box a row.
    desk.press("tab");
    desk.press("space");
    assert_eq!(state("1.2"), Some(ItemState::Done), "approved from the keyboard");
    assert_eq!(desk.on_row().as_deref(), Some("Review spec"), "its button went, and the keyboard is on its row");
    // A title, typed and entered, and the keyboard is the list's again.
    desk.press("end");
    desk.press("enter");
    for key in ["o", "k", "enter"] {
        desk.press(key);
    }
    assert_eq!(desk.on_row().as_deref(), Some("ok"));
    desk.press("delete");
    assert_eq!((state("2"), desk.on_row().as_deref()), (None, Some("Ship")));
    assert_eq!(writes(), Vec::<Value>::new(), "none of it was typed into the terminal");

    // Tab past the pane's last stop, and what is typed is the terminal's.
    let ours = |desk: &Desk| drawn(&desk.window, |cx| cx.update_main_view(|v: &mut RexWindow, cx| v.tasks.has_keyboard(cx)).unwrap());
    for _ in 0..12 {
        if ours(&desk) {
            desk.press("tab");
        }
    }
    assert!(!ours(&desk));
    writes();
    desk.press("x");
    assert_eq!(writes().len(), 1);
}
