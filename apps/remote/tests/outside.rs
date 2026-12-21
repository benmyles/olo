//! `olo-outside` with a real Wayland program: this test's own binary, run
//! again as one. What goes over ssh is read and written here.

use std::{
    io::{BufReader, Read as _, Write as _},
    os::fd::AsFd as _,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

use olo_remote::{
    pixels::{self, Picture},
    sessions::{Answer, Ask},
    wire::{self, Said, Told, VERSION},
};
use olo_remote_clip::{Clip, Passing};
use wayland_client::{
    Connection, Dispatch, QueueHandle, WEnum, delegate_noop, event_created_child,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer::WlBuffer,
        wl_compositor::WlCompositor,
        wl_data_device::{self, WlDataDevice},
        wl_data_device_manager::WlDataDeviceManager,
        wl_data_offer::WlDataOffer,
        wl_data_source::{self, WlDataSource},
        wl_keyboard, wl_registry,
        wl_seat::WlSeat,
        wl_shm,
        wl_shm_pool::WlShmPool,
        wl_surface::WlSurface,
    },
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};
use zbus::zvariant::OwnedObjectPath;

/// Only ends a broken test.
const HANG: Duration = Duration::from_secs(75);
const BEFORE: u32 = 0xff20_4060;
const AFTER: u32 = 0xffe0_8010;

const TEXT: &str = "text/plain";

/// The program: a window of one colour, and of another once A is pressed. V
/// pastes, and copies what that gave with a word before it.
struct Program {
    shm: wl_shm::WlShm,
    surface: WlSurface,
    colour: u32,
    closed: bool,
    copies: WlDataDeviceManager,
    clipboard: WlDataDevice,
    offer: Option<WlDataOffer>,
    copied: Vec<u8>,
}

impl Program {
    fn draw(&self, qh: &QueueHandle<Program>) {
        let (w, h) = (40, 30);
        let file = rustix::fs::memfd_create("test", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
        rustix::io::write(&file, &self.colour.to_le_bytes().repeat(w * h)).unwrap();
        let pool = self.shm.create_pool(file.as_fd(), (w * h * 4) as i32, qh, ());
        let buffer = pool.create_buffer(0, w as i32, h as i32, w as i32 * 4, wl_shm::Format::Argb8888, qh, ());
        self.surface.attach(Some(&buffer), 0, 0);
        self.surface.damage_buffer(0, 0, w as i32, h as i32);
        self.surface.commit();
    }
}

#[test]
fn program() {
    if std::env::var_os("OLO_TEST_PROGRAM").is_none() {
        return;
    }
    let connection = Connection::connect_to_env().unwrap();
    let (globals, mut queue) = registry_queue_init::<Program>(&connection).unwrap();
    let qh = queue.handle();
    let compositor: WlCompositor = globals.bind(&qh, 4..=4, ()).unwrap();
    let shell: xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=1, ()).unwrap();
    let seat: WlSeat = globals.bind(&qh, 1..=1, ()).unwrap();
    seat.get_keyboard(&qh, ());
    let surface = compositor.create_surface(&qh, ());
    let top = shell.get_xdg_surface(&surface, &qh, ()).get_toplevel(&qh, ());
    top.set_title("A test".into());
    surface.commit();
    let copies: WlDataDeviceManager = globals.bind(&qh, 3..=3, ()).unwrap();
    let clipboard = copies.get_data_device(&seat, &qh, ());
    let mut program = Program { shm: globals.bind(&qh, 1..=1, ()).unwrap(), surface, colour: BEFORE, closed: false, copies, clipboard, offer: None, copied: Vec::new() };
    // (Before it draws: what's drawn is there to read.)
    let _accessible = std::env::var("AT_SPI_BUS_ADDRESS").ok().map(|bus| accessible(&bus));
    while !program.closed {
        queue.blocking_dispatch(&mut program).unwrap();
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for Program {
    fn event(program: &mut Program, _: &wl_keyboard::WlKeyboard, event: wl_keyboard::Event, _: &(), connection: &Connection, qh: &QueueHandle<Program>) {
        let wl_keyboard::Event::Key { serial, key, state: WEnum::Value(wl_keyboard::KeyState::Pressed), .. } = event else { return };
        match key {
            30 => {
                program.colour = AFTER;
                program.draw(qh);
            }
            47 => {
                let (mut from, to) = std::io::pipe().unwrap();
                program.offer.as_ref().unwrap().receive(TEXT.into(), to.as_fd());
                drop(to);
                connection.flush().unwrap();
                program.copied = b"pasted ".to_vec();
                from.read_to_end(&mut program.copied).unwrap();
                let source = program.copies.create_data_source(qh, ());
                source.offer(TEXT.into());
                program.clipboard.set_selection(Some(&source), serial);
            }
            _ => {}
        }
    }
}
impl Dispatch<WlDataDevice, ()> for Program {
    fn event(program: &mut Program, _: &WlDataDevice, event: wl_data_device::Event, _: &(), _: &Connection, _: &QueueHandle<Program>) {
        if let wl_data_device::Event::Selection { id } = event {
            program.offer = id;
        }
    }
    event_created_child!(Program, WlDataDevice, [wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ())]);
}
impl Dispatch<WlDataSource, ()> for Program {
    fn event(program: &mut Program, _: &WlDataSource, event: wl_data_source::Event, _: &(), _: &Connection, _: &QueueHandle<Program>) {
        if let wl_data_source::Event::Send { fd, .. } = event {
            std::fs::File::from(fd).write_all(&program.copied).unwrap();
        }
    }
}
impl Dispatch<xdg_surface::XdgSurface, ()> for Program {
    fn event(program: &mut Program, xdg: &xdg_surface::XdgSurface, event: xdg_surface::Event, _: &(), _: &Connection, qh: &QueueHandle<Program>) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg.ack_configure(serial);
            program.draw(qh);
        }
    }
}
impl Dispatch<xdg_toplevel::XdgToplevel, ()> for Program {
    fn event(program: &mut Program, _: &xdg_toplevel::XdgToplevel, event: xdg_toplevel::Event, _: &(), _: &Connection, _: &QueueHandle<Program>) {
        program.closed |= matches!(event, xdg_toplevel::Event::Close);
    }
}
impl Dispatch<xdg_wm_base::XdgWmBase, ()> for Program {
    fn event(_: &mut Program, shell: &xdg_wm_base::XdgWmBase, event: xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<Program>) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            shell.pong(serial);
        }
    }
}
impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Program {
    fn event(_: &mut Program, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Program>) {}
}
delegate_noop!(Program: ignore WlDataOffer);
delegate_noop!(Program: WlDataDeviceManager);
delegate_noop!(Program: ignore WlCompositor);
delegate_noop!(Program: ignore WlSurface);
delegate_noop!(Program: ignore WlSeat);
delegate_noop!(Program: ignore wl_shm::WlShm);
delegate_noop!(Program: ignore WlShmPool);
delegate_noop!(Program: ignore WlBuffer);

/// One of the program's widgets, as it tells the accessibility bus.
struct Accessible {
    name: String,
    role: &'static str,
    extents: (i32, i32, i32, i32),
    children: Vec<(String, OwnedObjectPath)>,
}

#[zbus::interface(name = "org.a11y.atspi.Accessible")]
impl Accessible {
    fn get_children(&self) -> Vec<(String, OwnedObjectPath)> {
        self.children.clone()
    }
    fn get_state(&self) -> Vec<u32> {
        // (Showing, visible and enabled.)
        vec![1 << 25 | 1 << 30 | 1 << 8, 0]
    }
    fn get_role_name(&self) -> String {
        self.role.into()
    }
    #[zbus(property)]
    fn name(&self) -> String {
        self.name.clone()
    }
}

struct Component((i32, i32, i32, i32));

#[zbus::interface(name = "org.a11y.atspi.Component")]
impl Component {
    fn get_extents(&self, _coords: u32) -> (i32, i32, i32, i32) {
        self.0
    }
}

/// The program's window and a button in it, on the accessibility bus.
fn accessible(bus: &str) -> zbus::blocking::Connection {
    let bus = zbus::blocking::connection::Builder::address(bus).unwrap().build().unwrap();
    let me = bus.unique_name().unwrap().to_string();
    let at = |path: &str| OwnedObjectPath::try_from(path).unwrap();
    let serve = |path: &str, node: Accessible| {
        bus.object_server().at(path, Component(node.extents)).unwrap();
        bus.object_server().at(path, node).unwrap();
    };
    serve("/org/a11y/atspi/accessible/root", Accessible { name: "test".into(), role: "application", extents: (0, 0, 0, 0), children: vec![(me.clone(), at("/test/window"))] });
    serve("/test/window", Accessible { name: "A test".into(), role: "frame", extents: (0, 0, 40, 30), children: vec![(me, at("/test/button"))] });
    serve("/test/button", Accessible { name: "Press".into(), role: "push button", extents: (4, 6, 20, 12), children: Vec::new() });
    bus
}

fn put(to: &Mutex<ChildStdin>, said: &Said, after: &[u8]) {
    let mut to = to.lock().unwrap();
    wire::put(&mut *to, said, after).unwrap();
    to.flush().unwrap();
}

/// This end of a connection.
struct Viewer {
    relay: Child,
    to: Arc<Mutex<ChildStdin>>,
    told: mpsc::Receiver<(Told, Vec<u8>)>,
    session: String,
}

impl Viewer {
    fn connect(home: &std::path::Path, args: &[&str]) -> Viewer {
        Viewer::connect_with(home, args, &[])
    }

    fn connect_with(home: &std::path::Path, args: &[&str], env: &[(&str, &str)]) -> Viewer {
        let mut relay = Command::new(env!("CARGO_BIN_EXE_olo-outside"))
            .args(args)
            .env_clear()
            .envs([("HOME", home), ("XDG_RUNTIME_DIR", home)])
            .envs(env.iter().copied())
            .env("PATH", "/usr/bin:/bin")
            .env("OLO_TEST_PROGRAM", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let (to, from) = (relay.stdin.take().unwrap(), relay.stdout.take().unwrap());
        let (tell, told) = mpsc::channel();
        std::thread::spawn(move || {
            let mut from = zstd::stream::read::Decoder::new(BufReader::new(from)).unwrap();
            while let Ok(Some(what)) = wire::take::<Told>(&mut from) {
                if tell.send(what).is_err() {
                    return;
                }
            }
        });
        let mut viewer = Viewer { relay, to: Arc::new(Mutex::new(to)), told, session: String::new() };
        viewer.session = viewer.until(|told, _| if let Told::Hello { session, .. } = told { Some(session) } else { None });
        viewer.say(&Said::Hello { version: VERSION, scale: 1., screen: (1280, 800) });
        viewer
    }

    fn say(&mut self, said: &Said) {
        put(&self.to, said, &[]);
    }

    fn until<T>(&mut self, mut is: impl FnMut(Told, Vec<u8>) -> Option<T>) -> T {
        loop {
            let (told, after) = self.told.recv_timeout(HANG).expect("it says what's waited for");
            if let Some(found) = is(told, after) {
                return found;
            }
        }
    }

    /// Takes pictures until the window is all of one colour.
    fn until_colour(&mut self, picture: &mut Picture, colour: u32) {
        self.until(|told, after| {
            let Told::Frame(f) = told else { return None };
            if (picture.w, picture.h) != f.pixels {
                picture.resize(f.pixels.0, f.pixels.1);
            }
            pixels::apply(picture, &after).expect("a picture that makes sense");
            (f.pixels == (40, 30) && picture.px.iter().all(|p| *p == colour)).then_some(())
        });
    }
}

/// A program's window comes over with its exact picture, takes a key, is
/// still there as it was after the connection is lost, and closes.
#[test]
fn a_program_outlives_its_connection() {
    let home = std::path::PathBuf::from(format!("/var/tmp/olo-outside-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    let me = std::env::current_exe().unwrap();
    let program = ["--new", "1", me.to_str().unwrap(), "--exact", "program", "--nocapture"];

    let mut viewer = Viewer::connect(&home, &program);
    let (id, title) = viewer.until(|told, _| if let Told::Window(id, top) = told { Some((id, top.title)) } else { None });
    assert_eq!(title, "A test");
    let mut picture = Picture::default();
    viewer.until_colour(&mut picture, BEFORE);
    viewer.say(&Said::Focus(Some(id)));
    viewer.say(&Said::Key { number: 1, code: 30, down: true, again: false });
    viewer.until_colour(&mut picture, AFTER);
    viewer.until(|told, _| matches!(told, Told::Answered(1)).then_some(()));

    let session = viewer.session.clone();
    viewer.relay.kill().unwrap();
    viewer.relay.wait().unwrap();
    let mut viewer = Viewer::connect(&home, &["--again", &session]);
    let again = viewer.until(|told, _| if let Told::Window(id, _) = told { Some(id) } else { None });
    assert_eq!(again, id);
    viewer.until_colour(&mut Picture::default(), AFTER);

    viewer.say(&Said::Close(id));
    let why = viewer.until(|told, _| if let Told::Bye(why) = told { Some(why) } else { None });
    assert_eq!(why, None);
    viewer.relay.wait().unwrap();

    // One that fails at once is heard out too.
    let mut viewer = Viewer::connect(&home, &["--new", "3", "sh", "-c", "echo it broke >&2; exit 3"]);
    let why = viewer.until(|told, _| if let Told::Bye(why) = told { why } else { None });
    assert!(why.contains("it broke"), "{why}");
    viewer.relay.wait().unwrap();
    // One that ends without a window says why, with what it printed last.
    let mut viewer = Viewer::connect(&home, &["--new", "4", "sh", "-c", "echo 'Topology: 8 cores'; echo 'Error: cannot open display :0'"]);
    let why = viewer.until(|told, _| if let Told::Bye(why) = told { why } else { None });
    assert!(why.contains("without opening a window") && why.contains("X11") && why.ends_with("Topology: 8 cores\nError: cannot open display :0"), "{why}");
    viewer.relay.wait().unwrap();
    std::fs::remove_dir_all(&home).unwrap();
}

fn ask(home: &std::path::Path, what: &Ask) -> Answer {
    let mut asks = Command::new(env!("CARGO_BIN_EXE_olo-outside")).arg("--sessions").env_clear().env("HOME", home).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    writeln!(asks.stdin.take().unwrap(), "{}", serde_json::to_string(what).unwrap()).unwrap();
    serde_json::from_slice(&asks.wait_with_output().unwrap().stdout).unwrap()
}

/// A program started again is another one, even with the first left there;
/// but not by a connection that was lost before it heard which it had
/// started. Each left is listed by its window, and closes when asked to.
#[test]
fn programs_left_running_are_listed_and_closed() {
    let home = std::path::PathBuf::from(format!("/var/tmp/olo-outside-left-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    let me = std::env::current_exe().unwrap();
    let start = |token: &str| {
        let mut viewer = Viewer::connect(&home, &["--new", token, me.to_str().unwrap(), "--exact", "program", "--nocapture"]);
        viewer.until(|told, _| matches!(told, Told::Window(..)).then_some(()));
        viewer.relay.kill().unwrap();
        viewer.relay.wait().unwrap();
        viewer.session
    };
    let first = start("1");
    let second = start("2");
    assert_ne!(first, second);
    assert_eq!(start("1"), first);

    let list = || {
        let Answer::List(all) = ask(&home, &Ask::List) else { panic!("not a list") };
        all
    };
    // (Their viewers' ends may still be on their way to them.)
    while list().iter().any(|r| r.shown) {}
    let mut all = list();
    all.sort_by_key(|r| r.session != first);
    assert_eq!(all.iter().map(|r| &r.session).collect::<Vec<_>>(), [&first, &second]);
    assert_eq!(all[0].titles, ["A test"]);

    assert!(matches!(ask(&home, &Ask::Close(first)), Answer::Closed(true)));
    assert_eq!(list().into_iter().map(|r| r.session).collect::<Vec<_>>(), std::slice::from_ref(&second));
    assert!(matches!(ask(&home, &Ask::Close(second)), Answer::Closed(true)));
    std::fs::remove_dir_all(&home).unwrap();
}

/// What was copied here is pasted by the program, and what it copies then is
/// pasted here: whole, each more than may be on its way at once.
#[test]
fn what_is_copied_is_pasted_at_the_other_end() {
    let home = std::path::PathBuf::from(format!("/var/tmp/olo-outside-clip-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    let me = std::env::current_exe().unwrap();
    let mut viewer = Viewer::connect(&home, &["--new", "1", me.to_str().unwrap(), "--exact", "program", "--nocapture"]);
    let id = viewer.until(|told, _| if let Told::Window(id, _) = told { Some(id) } else { None });
    viewer.until_colour(&mut Picture::default(), BEFORE);
    viewer.say(&Said::Focus(Some(id)));

    let to = viewer.to.clone();
    let mut passing = Passing::new(move |clip, after| put(&to, &Said::Clip(clip), &after));
    let here: Vec<u8> = (0..1_500_000_u32).map(|n| (n % 251) as u8).collect();
    passing.say(Clip::Holds(vec![TEXT.into()]));
    viewer.say(&Said::Key { number: 1, code: 47, down: true, again: false });
    let (from, to) = std::io::pipe().unwrap();
    let pasted = std::thread::spawn(move || {
        let mut all = Vec::new();
        std::io::BufReader::new(from).read_to_end(&mut all).unwrap();
        all
    });
    let mut to = Some(to);
    viewer.until(|told, after| {
        let Told::Clip(clip) = told else { return None };
        match clip {
            Clip::Wants(number, mime) => {
                assert_eq!(mime, TEXT);
                passing.give(number, std::io::Cursor::new(here.clone()));
            }
            Clip::Holds(types) => {
                assert_eq!(types, [TEXT]);
                passing.ask(TEXT.into(), to.take().unwrap());
            }
            Clip::Took { number, more } => passing.took(number, more),
            Clip::Piece { number, last } => {
                passing.piece(number, last, after);
                return last.then_some(());
            }
        }
        None
    });
    let pasted = pasted.join().unwrap();
    assert!(pasted == [b"pasted ", &here[..]].concat(), "{} bytes came back", pasted.len());

    viewer.say(&Said::Close(id));
    viewer.until(|told, _| matches!(told, Told::Bye(_)).then_some(()));
    viewer.relay.wait().unwrap();
    std::fs::remove_dir_all(&home).unwrap();
}

/// An agent asks what the program's window shows (`olo-screen tree`): its
/// widgets come back as the program tells the accessibility bus there,
/// under the window they're in.
#[test]
fn what_a_window_shows_is_read_for_agents() {
    let home = std::path::PathBuf::from(format!("/var/tmp/olo-outside-trees-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    // (Its own accessibility bus, for as long as the test runs.)
    let address = format!("unix:path={}", home.join("bus").display());
    let (listening, ready) = mpsc::channel();
    let socket = address.clone();
    std::thread::spawn(move || {
        async_io::block_on(async {
            let mut bus = olo_bus::bus::Bus::for_address(Some(&socket)).await.unwrap();
            listening.send(()).unwrap();
            let _ = bus.run().await;
        });
    });
    ready.recv_timeout(HANG).expect("the bus starts");

    let me = std::env::current_exe().unwrap();
    let program = ["--new", "trees", me.to_str().unwrap(), "--exact", "program", "--nocapture"];
    let mut viewer = Viewer::connect_with(&home, &program, &[("AT_SPI_BUS_ADDRESS", &address)]);
    let window = viewer.until(|told, _| if let Told::Window(id, top) = told { (top.title == "A test").then_some(id) } else { None });
    // (On the bus before it draws.)
    viewer.until(|told, _| matches!(told, Told::Frame(f) if f.id == window).then_some(()));
    viewer.say(&Said::Trees(7));
    let trees = viewer.until(|told, _| if let Told::Trees(7, trees) = told { Some(trees) } else { None });
    let [(id, tree)] = &trees[..] else { panic!("{trees:?}") };
    assert_eq!(*id, window);
    let button = tree.nodes.iter().find(|n| n.name.as_deref() == Some("Press")).expect("the button");
    assert_eq!((button.role.as_str(), button.clickable, button.x, button.y, button.width, button.height), ("Button", true, 4., 6., 20., 12.));
    viewer.say(&Said::Close(window));
    viewer.relay.wait().unwrap();
    std::fs::remove_dir_all(&home).unwrap();
}
