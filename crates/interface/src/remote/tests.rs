use std::{
    os::{
        fd::OwnedFd,
        unix::net::{UnixListener, UnixStream},
    },
    process::{Command, Stdio},
};

use super::*;
use crate::{Cx, Element, FocusHandle, InteractiveElement as _, IntoElement as _, ParentElement as _, Styled as _, View, WindowSpec, div, size};

const HANG: Duration = Duration::from_secs(75);
const STANDING: u8 = b'i';
const CLOSE: u8 = b'x';
const AGAIN: u8 = b'!';

/// What was typed, as its window's title too.
struct Typed(String, FocusHandle);

impl View for Typed {
    type Message = ();

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let typed = cx.listener(|typed: &mut Typed, e: &crate::KeyDownEvent, cx| {
            typed.0 += &e.keystroke.key;
            cx.set_window_title(&typed.0);
            cx.invalidate();
        });
        div().size_full().bg(crate::rgb(0xd8d8d8)).track_focus(&self.1).on_key_down(typed).child(self.0.clone()).into_element()
    }
}

/// Not a test: the app that the one below runs.
#[test]
fn program() {
    if std::env::var_os("OLO_REMOTE").is_some() {
        // (Its socket for agents, as a kit app's, answering what it heard.)
        if std::env::var_os("OLO_TEST_AGENTS").is_some() {
            let agents = UnixListener::bind(olo_protocol::far::agent_socket(std::process::id())).unwrap();
            std::thread::spawn(move || {
                for mut asked in agents.incoming().flatten() {
                    let mut line = String::new();
                    io::BufRead::read_line(&mut io::BufReader::new(&asked), &mut line).unwrap();
                    asked.write_all(format!("heard {line}").as_bytes()).unwrap();
                }
            });
        }
        crate::run("test", |_| {
            crate::open_window(WindowSpec::new("", 200., 100.), |cx| {
                let keys = FocusHandle::new();
                keys.focus(cx);
                Typed(String::new(), keys)
            });
        });
    }
}

/// The app, which would outlive a test that failed.
struct Program(std::process::Child);

impl Drop for Program {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Viewer {
    number: u64,
    stream: UnixStream,
    sending: Sending,
    got: u64,
    window: u64,
    keys: u64,
    receiver: Receiver,
    unpack: Unpack,
    /// What it was last drawn as, and after which of its inputs.
    drawings: Vec<crate::stage::Item>,
    answered: u64,
}

impl Viewer {
    fn new(at: &std::path::Path, number: u64) -> Viewer {
        let mut viewer = Viewer {
            number,
            stream: UnixStream::connect(at).unwrap(),
            sending: Sending::default(),
            got: 0,
            window: 0,
            keys: 0,
            receiver: Receiver::default(),
            unpack: Unpack::new().unwrap(),
            drawings: Vec::new(),
            answered: 0,
        };
        let welcome = viewer.greet(AGAIN, None);
        assert_eq!(welcome.refused, None);
        viewer.go_on(&welcome);
        let app;
        (viewer.window, app) = viewer.until(|_, said| if let Some(ToViewer::Open(id, its)) = said { Some((*id, its.clone().params("there").app_id)) } else { None });
        // (The desktop groups and names windows by it.)
        assert_eq!(app.as_deref(), Some("test"));
        for event in [Event::Resized(size(px(200.), px(100.)), 1.), Event::Sized, Event::Active(true)] {
            viewer.say(event);
        }
        // (What's typed goes to what has been drawn.)
        viewer.until(|viewer, _| (!viewer.drawings.is_empty()).then_some(()));
        viewer
    }

    fn greet(&mut self, how: u8, got: Option<u64>) -> Welcome {
        self.stream.set_read_timeout(Some(HANG)).unwrap();
        let hello = Hello { version: VERSION, viewer: self.number, got, displays: Vec::new() };
        self.stream.write_all(&[&[how], &message(HELLO, &serde_json::to_vec(&hello).unwrap())[..]].concat()).unwrap();
        let mut answer = [0];
        self.stream.read_exact(&mut answer).unwrap();
        assert_eq!(answer, *b"y");
        let (kind, bytes) = next_message(&mut self.stream).unwrap().unwrap();
        assert_eq!(kind, HELLO);
        serde_json::from_slice(&bytes).unwrap()
    }

    fn go_on(&mut self, welcome: &Welcome) {
        let (to, messages) = mpsc::channel::<Message>();
        assert!(self.sending.resume(welcome.got, to));
        let mut stream = self.stream.try_clone().unwrap();
        std::thread::spawn(move || messages.iter().all(|m| stream.write_all(&m).is_ok()));
    }

    fn again(&mut self, at: &std::path::Path) -> Welcome {
        self.stream = UnixStream::connect(at).unwrap();
        self.greet(AGAIN, Some(self.got))
    }

    fn say(&mut self, event: Event) {
        self.sending.send(json(&ToHost::Event(self.window, event)));
    }

    fn types(&mut self, key: &str) {
        self.keys += 1;
        let down = crate::KeyDownEvent { keystroke: crate::Keystroke::parse(key).unwrap(), is_held: false };
        self.say(Event::Input(Input::KeyDown(down), self.keys, false, None));
    }

    fn until<T>(&mut self, mut is: impl FnMut(&Viewer, Option<&ToViewer>) -> Option<T>) -> T {
        loop {
            let (kind, bytes) = next_message(&mut self.stream).unwrap().expect("it says what's waited for");
            if matches!(kind, PING | GOT) {
                continue;
            }
            self.got += 1;
            if kind == COMMIT {
                let plain = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
                let plain = self.unpack.next(&bytes[12..], plain).unwrap();
                let atlas = wire::FarAtlas::default();
                let commit = self.receiver.commit(&plain, &mut |id, data| wire::place_tile(&atlas, id, &data)).unwrap();
                (self.drawings, self.answered) = (commit.items, commit.answered);
                self.sending.send(json(&ToHost::Took(self.window)));
            }
            let said = (kind == JSON).then(|| serde_json::from_slice(&bytes).unwrap());
            if let Some(found) = is(self, said.as_ref()) {
                return found;
            }
        }
    }

    fn until_titled(&mut self, title: &str) {
        self.until(|_, said| matches!(said, Some(ToViewer::Ask(_, Ask::Title(t))) if t == title).then_some(()));
    }
}

/// What a session answers to one that doesn't show it.
fn asked(at: &std::path::Path, what: u8) -> Vec<u8> {
    let mut to = UnixStream::connect(at).unwrap();
    to.set_read_timeout(Some(HANG)).unwrap();
    to.write_all(&[what]).unwrap();
    let mut answer = Vec::new();
    to.read_to_end(&mut answer).unwrap();
    answer
}

/// The line is lost with things said both ways that never came: each comes
/// once by the next. Then another viewer comes, which is given all of the
/// window; the one before can't take it back without being told. It says
/// meanwhile whether anyone shows it, and closes when asked to.
#[test]
fn a_program_goes_on_by_another_connection_and_for_another_viewer() {
    let at = std::path::PathBuf::from(format!("/var/tmp/olo-remote-test-{}.sock", std::process::id()));
    let listener = UnixListener::bind(&at).unwrap();
    let program = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "remote::tests::program", "--nocapture"])
        .env("OLO_REMOTE", "session")
        .env_remove("WAYLAND_DISPLAY")
        .stdin(OwnedFd::from(listener))
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let mut program = Program(program);

    let mut first = Viewer::new(&at, 1);
    first.types("a");
    first.until_titled("a");
    // (What it says to this is never read, and the next not sent.)
    first.types("b");
    first.sending.cut();
    first.types("c");
    let welcome = first.again(&at);
    assert_eq!(welcome.refused, None);
    first.go_on(&welcome);
    first.types("d");
    first.until_titled("abcd");
    let standing = || serde_json::from_slice::<Standing>(&asked(&at, STANDING)).unwrap();
    // (Asked of it, and it's there to say so.)
    let mut reads = first.stream.try_clone().unwrap();
    let sending = Arc::new(Mutex::new(std::mem::take(&mut first.sending)));
    let its = sending.clone();
    std::thread::spawn(move || {
        while let Ok(Some((kind, _))) = next_message(&mut reads) {
            if kind == PING {
                its.lock().unwrap().aside(&Arc::new(message(GOT, &0_u64.to_le_bytes())));
            }
        }
    });
    let now = standing();
    assert_eq!((now.shown, &now.titles[..]), (true, &["abcd".to_owned()][..]));
    first.stream.shutdown(std::net::Shutdown::Both).unwrap();
    while standing().shown {}

    let mut second = Viewer::new(&at, 2);
    second.types("e");
    second.until_titled("abcde");
    assert!(first.again(&at).refused.is_some());
    // (Counted from this viewer's first, whatever the one before typed.)
    second.types("f");
    second.until_titled("abcdef");
    assert!(second.answered <= 2, "{}", second.answered);

    assert_eq!(asked(&at, CLOSE), *b"y");
    while let Some((kind, _)) = next_message(&mut second.stream).unwrap() {
        if kind == BYE {
            break;
        }
    }
    assert!(program.0.wait().unwrap().success());
    std::fs::remove_file(&at).unwrap();
}

/// An agent asks the viewer what a window shows (`olo-screen tree`): the
/// question goes to the program there, which asks itself on its own socket
/// for agents, and its answer comes back under the question's number.
#[test]
fn an_agents_question_is_answered_by_the_program_there() {
    let at = std::path::PathBuf::from(format!("/var/tmp/olo-remote-agents-test-{}.sock", std::process::id()));
    let listener = UnixListener::bind(&at).unwrap();
    let program = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "remote::tests::program", "--nocapture"])
        .env("OLO_REMOTE", "session")
        .env("OLO_TEST_AGENTS", "1")
        .env_remove("WAYLAND_DISPLAY")
        .stdin(OwnedFd::from(listener))
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let _program = Program(program);

    let mut viewer = Viewer::new(&at, 1);
    viewer.sending.send(json(&ToHost::Agent(7, r#"{"tree":true}"#.to_owned())));
    let answer = viewer.until(|_, said| if let Some(ToViewer::AgentAnswer(7, answer)) = said { Some(answer.clone()) } else { None });
    assert_eq!(answer, r#"heard {"tree":true}"#);
    std::fs::remove_file(&at).unwrap();
    let _ = std::fs::remove_file(olo_protocol::far::agent_socket(_program.0.id()));
}
