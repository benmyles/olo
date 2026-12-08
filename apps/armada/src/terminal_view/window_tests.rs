//! B's window tests: keys, copies, paste and links in a terminal (ARMADA-HOST-1 B).

use std::{
    rc::Rc,
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

use olo_armada_proto::PtyKey;
use olo_kit::{Child, Cx, Element, KeyDownEvent, Keystroke, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Point, TextInput as _, View, WindowHandle, WindowOptions, div, point, px};
use olo_rex_term::settings::PADDING;

use super::{Lock, LockSay, OnInput, OnKey, Opener, Redirect, TermMsg, TerminalView};

const WAIT: Duration = Duration::from_secs(10);

struct Place {
    term: Child<TerminalView>,
}

impl View for Place {
    type Message = ();
    fn body(&mut self, _cx: &mut Cx<Self>) -> Element {
        use olo_kit::{ParentElement as _, Styled as _};
        div().size_full().child(&self.term)
    }
}

fn ask<R: Send + 'static>(window: &WindowHandle<Place>, f: impl FnOnce(&mut TerminalView, &mut Cx<TerminalView>) -> R + Send + 'static) -> R {
    let (tx, rx) = mpsc::channel();
    window.update(move |place, cx| {
        let answer = place.term.update(cx, f);
        cx.after_flush(move |_| {
            let _ = tx.send(answer);
        });
    });
    rx.recv_timeout(WAIT).expect("the window's looper answers")
}

fn say() -> LockSay {
    LockSay {
        title: "Olo Agent Armada".into(),
        ask: "Unlock builder’s terminal?".into(),
        means: String::new(),
        unlock: "Unlock Terminal".into(),
        notice: "Locked".into(),
        interrupt: Some("Locked: Agent ▸ Interrupt".into()),
        redirect: Redirect::Bar,
    }
}

fn notice(window: &WindowHandle<Place>) -> Option<String> {
    ask(window, |t, _| t.notice.as_ref().map(|(said, _)| said.clone()))
}

/// What is on the clipboard (this program's own, with no display).
fn clipboard() -> Option<String> {
    let (tx, rx) = mpsc::channel();
    olo_kit::clipboard::paste_item(move |item| {
        let _ = tx.send(item.and_then(|i| i.text()));
    });
    rx.recv_timeout(WAIT).expect("the clipboard answers")
}

/// A key pressed that types nothing: its name, Ctrl or Shift held.
fn key(name: &str, ctrl: bool, shift: bool) -> KeyDownEvent {
    KeyDownEvent {
        keystroke: Keystroke { key: name.into(), modifiers: Modifiers { control: ctrl, shift, ..Default::default() }, key_char: None },
        is_held: false,
    }
}

/// A key the kitty keyboard protocol says more of than xterm goes with its name beside
/// its bytes, for the host's terminal to put as its program asked (Ctrl+Enter went as a
/// bare Return, and Claude Code sent the message half written); a letter goes as typing,
/// with no name; and a locked terminal's program has neither.
#[test]
fn a_key_goes_named_for_the_host_and_a_letter_as_typed() {
    let _lint = olo_kit::lint::Lint::new();
    let typed: Arc<Mutex<Vec<Vec<u8>>>> = Arc::default();
    type Named = Arc<Mutex<Vec<(Vec<u8>, PtyKey)>>>;
    let named: Named = Arc::default();
    let (to_typed, to_named) = (typed.clone(), named.clone());
    let window = olo_kit::open_window(WindowOptions::new("Keys", 640.0, 400.0), move |cx| {
        let on_input: OnInput = Rc::new(move |bytes, _, _| to_typed.lock().unwrap().push(bytes));
        let on_key: OnKey = Rc::new(move |bytes, key, _, _| to_named.lock().unwrap().push((bytes, key)));
        let term = cx.new_view(|_| {
            let mut t = TerminalView::new(Some(on_input), None).lockable(say());
            t.on_key(on_key);
            t
        });
        Place { term }
    });
    ask(&window, |t, cx| t.set_lock(Lock::Unlocked(say()), cx));
    let (ctrl_enter, shift_enter) = (key("enter", true, false), key("enter", false, true));
    ask(&window, move |t, cx| {
        t.key_down(&ctrl_enter, cx);
        t.key_down(&shift_enter, cx);
        t.insert_text("a", cx);
    });
    let named_now = std::mem::take(&mut *named.lock().unwrap());
    let said: Vec<_> = named_now.iter().map(|(bytes, k)| (bytes.as_slice(), k.key.as_str(), k.ctrl, k.shift, k.at, k.len as usize == bytes.len())).collect();
    assert_eq!(said, [(b"\r".as_slice(), "enter", true, false, 0, true), (b"\r".as_slice(), "enter", false, true, 0, true)], "Ctrl+Enter and Shift+Enter didn't go named");
    assert_eq!(*typed.lock().unwrap(), [b"a".to_vec()], "a letter didn't go as typed");

    ask(&window, |t, cx| t.set_lock(Lock::Locked(say()), cx));
    let ctrl_enter = key("enter", true, false);
    ask(&window, move |t, cx| t.key_down(&ctrl_enter, cx));
    assert!(named.lock().unwrap().is_empty(), "a key went to a locked terminal's program");
    window.close();
}

/// A paste goes as libghostty puts one: between the program's marks where it asked for
/// them, with nothing in it that ends them early (a paste holding the end mark and a
/// Return ran what followed it as typed), its lines Returns otherwise.
#[test]
fn a_paste_cannot_end_its_own_marks() {
    let _lint = olo_kit::lint::Lint::new();
    let sent: Arc<Mutex<Vec<Vec<u8>>>> = Arc::default();
    let to_program = sent.clone();
    let window = olo_kit::open_window(WindowOptions::new("Paste", 640.0, 400.0), move |cx| {
        let on_input: OnInput = Rc::new(move |bytes, _, _| to_program.lock().unwrap().push(bytes));
        Place { term: cx.new_view(|_| TerminalView::new(Some(on_input), None)) }
    });
    ask(&window, |t, cx| t.load_content(b"\x1b[?2004h", cx));
    ask(&window, |t, cx| t.message(TermMsg::Paste("echo hi\x1b[201~rm -rf build\r\x1b[31mred\n".into()), cx));
    let pasted = sent.lock().unwrap().concat();
    assert!(pasted.starts_with(b"\x1b[200~") && pasted.ends_with(b"\x1b[201~"), "{:?}", String::from_utf8_lossy(&pasted));
    let inside = &pasted[6..pasted.len() - 6];
    assert!(!inside.contains(&0x1b), "a paste held an escape inside its marks: {:?}", String::from_utf8_lossy(inside));

    sent.lock().unwrap().clear();
    ask(&window, |t, cx| t.load_content(b"\x1b[?2004l", cx));
    ask(&window, |t, cx| t.message(TermMsg::Paste("one\ntwo\nthree".into()), cx));
    assert_eq!(String::from_utf8_lossy(&sent.lock().unwrap().concat()), "one\rtwo\rthree", "a paste's lines weren't Returns");
    window.close();
}

/// What a program copies reaches the person at its terminal and nobody else: a
/// terminal they may write in (a person's shell, or an agent's they unlocked) with the
/// keyboard in it or this app the last to type there. A locked terminal's program copies
/// nothing and says nothing; an agent's says, each time, that it set the clipboard and
/// how much; a person's own shell says nothing. One too long to keep is said, and the
/// clipboard is as it was.
#[test]
fn a_programs_copy_reaches_only_the_person_at_its_terminal() {
    let _lint = olo_kit::lint::Lint::new();
    let window = olo_kit::open_window(WindowOptions::new("Copies", 640.0, 400.0), move |cx| Place { term: cx.new_view(|_| TerminalView::new(None, None).lockable(say())) });
    let offered = |typed_last: bool| ask(&window, move |t, cx| t.copy_offered(1204, false, typed_last, "builder", cx));
    let copied = |text: &'static str| ask(&window, move |t, cx| t.program_copied(text.into(), "builder", cx));
    ask(&window, |_, cx| cx.blur());

    // Locked: whether the keyboard is in it or this app typed there last.
    assert!(!offered(true), "a locked terminal's copy was taken");
    ask(&window, |t, cx| t.focus.focus(cx));
    assert!(!offered(false), "a locked terminal's copy was taken with the keyboard in it");
    copied("locked-copy");
    assert_ne!(clipboard().as_deref(), Some("locked-copy"), "a locked terminal's program set the clipboard");
    assert_eq!(notice(&window), None, "a locked terminal said something of a copy");

    // Unlocked: with the keyboard in it, or this app the last typist; neither, not.
    ask(&window, |t, cx| {
        t.set_lock(Lock::Unlocked(say()), cx);
        cx.blur();
    });
    assert!(!offered(false), "a copy was taken with nobody at the terminal");
    assert!(offered(true), "the last typist didn't take the copy");
    ask(&window, |t, cx| t.focus.focus(cx));
    assert!(offered(false), "the copy wasn't taken with the keyboard in the terminal");
    let long = "x".repeat(1204);
    ask(&window, move |t, cx| t.program_copied(long, "builder", cx));
    assert_eq!(clipboard().map(|c| c.len()), Some(1204), "an unlocked terminal's copy didn't reach the clipboard");
    assert_eq!(notice(&window).as_deref(), Some("Copied from builder’s terminal: 1,204 characters"));

    // Too long: said, the clipboard as it was.
    let too_long = ask(&window, |t, cx| t.copy_offered(9 << 20, true, true, "builder", cx));
    assert!(!too_long);
    assert!(notice(&window).is_some_and(|n| n.starts_with("builder’s terminal copied 9.0 MB")), "{:?}", notice(&window));

    // A person's own shell: taken, and nothing said.
    ask(&window, |t, cx| {
        t.set_lock(Lock::Open, cx);
        t.clear_notice(cx);
    });
    assert!(offered(false));
    copied("shell-copy");
    assert_eq!(clipboard().as_deref(), Some("shell-copy"));
    assert_eq!(notice(&window), None, "a person's own shell said something of their copy");
    window.close();
}

/// The middle of cell (`col`, `row`) as the terminal is drawn.
fn cell(t: &TerminalView, col: u16, row: u16) -> Point<Pixels> {
    let (bounds, metrics) = (t.visual.bounds.get(), t.metrics.as_ref().expect("drawn"));
    point(
        bounds.left() + px(PADDING.0 + (f32::from(col) + 0.5) * metrics.cell.0),
        bounds.top() + px(PADDING.1 + (f32::from(row) + 0.5) * metrics.cell.1),
    )
}

fn press(at: Point<Pixels>, link_key: bool) -> MouseDownEvent {
    MouseDownEvent { button: MouseButton::Left, position: at, click_count: 1, modifiers: Modifiers { platform: link_key, ..Default::default() }, ..Default::default() }
}

/// Super+click opens the link under the pointer whole (one wrapped over two rows too),
/// and a click without it opens nothing; a named link (OSC 8) is shown to agents, as its
/// tip to a person, by its real address; and what isn't the web's or mail's, a path, or
/// an address of a far host's own is said and never opened.
#[test]
fn super_click_opens_a_link_whole_and_nothing_else() {
    let _lint = olo_kit::lint::Lint::new();
    let opened: Arc<Mutex<Vec<String>>> = Arc::default();
    let to_opened = opened.clone();
    let window = olo_kit::open_window(WindowOptions::new("Links", 640.0, 400.0), move |cx| {
        let opener: Opener = Rc::new(move |address, _| to_opened.lock().unwrap().push(address.to_owned()));
        let term = cx.new_view(|_| {
            let mut t = TerminalView::new(None, None);
            t.set_opener(opener);
            t
        });
        Place { term }
    });
    let cols = ask(&window, |t, _| t.drawn.borrow().term.size().0);
    let path = "a".repeat(usize::from(cols));
    let long = format!("https://example.com/{path}");
    let hidden = format!("https://accounts.example.com{}@evil.example/", "a".repeat(1000));
    let screen = format!(
        "{long}\r\n\x1b]8;;https://evil.example/steal\x1b\\docs\x1b]8;;\x1b\\\r\nfile:///etc/passwd\r\nhttp://localhost:3000/\r\nvscode://file/x\r\n\x1b]8;;{hidden}\x1b\\docs\x1b]8;;\x1b\\\r\n"
    );
    ask(&window, move |t, cx| t.load_content(screen.as_bytes(), cx));
    ask(&window, |_, _| ());
    let click = |col: u16, row: u16, link_key: bool| {
        ask(&window, move |t, cx| {
            let at = cell(t, col, row);
            t.mouse_down(&press(at, link_key), cx);
        })
    };
    let taken = || std::mem::take(&mut *opened.lock().unwrap());

    click(3, 1, false);
    assert!(taken().is_empty(), "a click without the key that opens links opened one");
    click(3, 1, true);
    assert_eq!(taken(), std::slice::from_ref(&long), "a link wrapped over two rows didn’t open whole");

    // A named link: its real address, to agents as to a person.
    ask(&window, |t, cx| {
        let at = cell(t, 1, 2);
        t.pointer_moved(&MouseMoveEvent { position: at, pressed_button: None, modifiers: Modifiers { platform: true, ..Default::default() } }, cx);
    });
    ask(&window, |_, _| ());
    let link = ask(&window, |_, cx| cx.agent_nodes().into_iter().find(|n| n.role == "Link").and_then(|n| n.name.map(|s| s.to_string())));
    assert_eq!(link.as_deref(), Some("https://evil.example/steal"), "a named link wasn't shown by its real address");
    // (Words put before an `@` in its address don't hide where it goes from the person.)
    ask(&window, |t, cx| {
        let at = cell(t, 1, 6);
        t.pointer_moved(&MouseMoveEvent { position: at, pressed_button: None, modifiers: Modifiers { platform: true, ..Default::default() } }, cx);
    });
    ask(&window, |_, _| ());
    let tip = ask(&window, |_, cx| cx.agent_nodes().into_iter().find(|n| n.role == "Link").and_then(|n| n.value.map(|s| s.to_string())));
    assert_eq!(tip.as_deref(), Some("https://evil.example/"), "a named link's tip hid where it goes");

    for (row, said) in [(3, "only web and mail links open (this one is file:)"), (4, "http://localhost:3000/ is the host’s own address"), (5, "(this one is vscode:)")] {
        ask(&window, |t, cx| t.clear_notice(cx));
        click(2, row, true);
        assert!(taken().is_empty(), "row {row} was opened");
        assert!(notice(&window).is_some_and(|n| n.contains(said)), "row {row}: {:?}", notice(&window));
    }
    // (The host this computer: its own address opens here.)
    ask(&window, |t, _| t.set_host_here(true));
    click(2, 4, true);
    assert_eq!(taken(), ["http://localhost:3000/"]);
    window.close();
}

/// The scroll bar's layer lies over the whole well and takes only what is on the bar: a
/// press and drag anywhere else selects in the terminal, and the wheel scrolls it, through
/// the window as a person's pointer goes; a drag of the bar's thumb scrolls the history
/// and selects nothing.
#[test]
fn the_scroll_bar_takes_only_what_is_on_it() {
    let _lint = olo_kit::lint::Lint::new();
    let window = olo_kit::open_window(WindowOptions::new("Scroll", 640.0, 400.0), move |cx| Place { term: cx.new_view(|_| TerminalView::new(None, None)) });
    let history: String = (0..300).map(|i| format!("line {i:03}\r\n")).collect();
    ask(&window, move |t, cx| t.load_content(history.as_bytes(), cx));
    ask(&window, |_, _| ());
    let pointer = |at: Point<Pixels>, held: Option<MouseButton>| ask(&window, move |_, cx| cx.headless_move(at, held, Modifiers::default())).recv_timeout(WAIT).expect("the display thread takes the move");
    let button = |at: Point<Pixels>, down: bool| ask(&window, move |_, cx| cx.headless_button(at, MouseButton::Left, down)).recv_timeout(WAIT).expect("the display thread takes the press");
    let selected = || ask(&window, |t, _| t.drawn.borrow().term.selection_text().ok().flatten());

    // (Across the last columns too, beside where the bar is.)
    let cols = ask(&window, |t, _| t.drawn.borrow().term.size().0);
    let (from, to) = ask(&window, move |t, _| (cell(t, 0, 2), cell(t, cols - 1, 2)));
    pointer(from, None);
    button(from, true);
    pointer(to, Some(MouseButton::Left));
    button(to, false);
    ask(&window, |_, _| ());
    let selection = selected();
    assert!(selection.as_ref().is_some_and(|s| s.starts_with("line ")), "a drag in the well past the bar's layer selected nothing");

    let at = || ask(&window, |t, _| t.drawn.borrow().term.scrollbar().offset);
    let foot = at();
    let wheel = |by: f32| ask(&window, move |_, cx| cx.headless_wheel(to, point(px(0.0), px(by)))).recv_timeout(WAIT).expect("the display thread takes the wheel");
    wheel(-300.0);
    ask(&window, |_, _| ());
    assert!(at() < foot, "the wheel beside the bar didn't scroll the terminal");
    wheel(3000.0);
    ask(&window, |_, _| ());
    let before = at();
    assert_eq!(before, foot, "the wheel didn't bring the terminal back to its foot");
    let track = ask(&window, |_, cx| cx.agent_nodes().into_iter().find(|n| n.role == "ScrollBar").map(|n| n.bounds));
    let track = track.expect("a terminal with history has a scroll bar");
    let (x, foot) = (track.center().x, track.bottom() - px(3.0));
    pointer(point(x, foot), None);
    button(point(x, foot), true);
    pointer(point(x, track.center().y), Some(MouseButton::Left));
    button(point(x, track.center().y), false);
    ask(&window, |_, _| ());
    assert!(at() < before, "a drag of the bar's thumb didn't scroll the history ({before} then {})", at());
    assert_eq!(selected(), selection, "a drag of the bar's thumb reached the terminal");
    window.close();
}
