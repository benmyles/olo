//! A window's frame callbacks and preferred scale come from its primary
//! display. A display switched off draws nothing, so a window that moved
//! off it must take the display now drawing it as its primary; kept on
//! the dark one, its callbacks came only from the once-a-second fallback,
//! and every key took up to a second to show (found on a laptop with a
//! monitor switched off in Preferences, 2026-12-14). The preferred scale
//! is the same choice, told as an event, so the test reads that.

#[path = "../../../tools/dev/test_dir.rs"]
pub mod test_dir;

mod headless;
use headless::{Server, pump_until};

use std::os::{fd::AsFd, unix::net::UnixStream};

use olo_protocol::{Event, EventKind, Frame, ImageFormat, Mode, OutputConfig, Reply, Request, SyntheticEvent, WindowId};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, delegate_noop,
    protocol::{wl_buffer, wl_callback, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface},
};
use wayland_protocols::wp::fractional_scale::v1::client::{wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, wp_fractional_scale_v1};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

impl Server {
    fn configure(&self, name: &str, config: OutputConfig) {
        self.ask(Request::ConfigureOutput { name: name.into(), config });
    }

    fn screenshot(&self, name: &str, pointer: bool) -> Vec<u8> {
        let path = self.dir.path().join("screenshot.rgba");
        self.ask(Request::Screenshot { path: path.to_string_lossy().into_owned(), output: Some(name.into()), window: None, border: true, pointer, format: ImageFormat::Rgba, as_shown: false });
        std::fs::read(path).unwrap()
    }
}

#[derive(Default)]
struct Client {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm: Option<xdg_wm_base::XdgWmBase>,
    scales: Option<WpFractionalScaleManagerV1>,
    configured: bool,
    /// The preferred scale last told, in 120ths.
    preferred: Option<u32>,
    synced: usize,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Client {
    fn event(c: &mut Self, registry: &wl_registry::WlRegistry, event: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_registry::Event::Global { name, interface, version } = event {
            match interface.as_str() {
                "wl_compositor" => c.compositor = Some(registry.bind(name, version.min(4), qh, ())),
                "wl_shm" => c.shm = Some(registry.bind(name, 1, qh, ())),
                "xdg_wm_base" => c.wm = Some(registry.bind(name, 1, qh, ())),
                "wp_fractional_scale_manager_v1" => c.scales = Some(registry.bind(name, 1, qh, ())),
                _ => {}
            }
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for Client {
    fn event(_: &mut Self, wm: &xdg_wm_base::XdgWmBase, event: xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for Client {
    fn event(c: &mut Self, xdg: &xdg_surface::XdgSurface, event: xdg_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg.ack_configure(serial);
            c.configured = true;
        }
    }
}

impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, ()> for Client {
    fn event(c: &mut Self, _: &wp_fractional_scale_v1::WpFractionalScaleV1, event: wp_fractional_scale_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            c.preferred = Some(scale);
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for Client {
    fn event(c: &mut Self, _: &wl_callback::WlCallback, event: wl_callback::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_callback::Event::Done { .. } = event {
            c.synced += 1;
        }
    }
}

delegate_noop!(Client: ignore xdg_toplevel::XdgToplevel);
delegate_noop!(Client: ignore wl_compositor::WlCompositor);
delegate_noop!(Client: ignore wl_shm::WlShm);
delegate_noop!(Client: ignore wl_shm_pool::WlShmPool);
delegate_noop!(Client: ignore wl_buffer::WlBuffer);
delegate_noop!(Client: ignore wl_surface::WlSurface);
delegate_noop!(Client: ignore WpFractionalScaleManagerV1);

struct Window<Draw> {
    conn: Connection,
    queue: EventQueue<Client>,
    client: Client,
    id: WindowId,
    draw: Draw,
}

fn open_window(server: &Server, (w, h): (i32, i32)) -> Window<impl Fn()> {
    let conn = Connection::from_socket(UnixStream::connect(&server.wayland).expect("connect")).expect("wayland connection");
    let mut queue = conn.new_event_queue::<Client>();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut client = Client::default();
    let _sync = conn.display().sync(&qh, ());
    pump_until(server.deadline, &mut queue, &mut client, "the registry", |c| c.synced == 1);
    assert!(client.scales.is_some(), "app_server offers fractional scales");

    let surface = client.compositor.as_ref().unwrap().create_surface(&qh, ());
    let _scale = client.scales.as_ref().unwrap().get_fractional_scale(&surface, &qh, ());
    let xdg = client.wm.as_ref().unwrap().get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg.get_toplevel(&qh, ());
    toplevel.set_app_id("olo.test.primary".into());
    surface.commit();
    pump_until(server.deadline, &mut queue, &mut client, "the first configure", |c| c.configured);
    let file = tempfile::tempfile_in(server.dir.path()).unwrap();
    file.set_len((w * h * 4) as u64).unwrap();
    let pool = client.shm.as_ref().unwrap().create_pool(file.as_fd(), w * h * 4, &qh, ());
    let draw = move || {
        let buffer = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Xrgb8888, &qh, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, w, h);
        surface.commit();
        buffer.destroy();
    };
    draw();

    let before = client.synced;
    let _sync = conn.display().sync(&queue.handle(), ());
    pump_until(server.deadline, &mut queue, &mut client, "the window to map", |c| c.synced > before);
    let Reply::Windows { windows } = server.request(&Request::ListWindows) else { panic!("no windows") };
    let id = windows.iter().find(|w| w.app_id == "olo.test.primary").expect("the window").id;
    Window { conn, queue, client, id, draw }
}

/// Two screens, the second at 2×: a window moved to the second is told
/// 2×; the second switched off, the window is on the first, which takes
/// over as its primary display and tells it 1×.
#[test]
fn a_window_off_a_display_switched_off_follows_the_one_drawing_it() {
    let server = Server::with_screens("1280x800,1280x800", &[]);
    // (Headless screens start at 2×.)
    server.configure("HEADLESS-1", OutputConfig { scale: Some(1.0), ..Default::default() });
    server.configure("HEADLESS-2", OutputConfig { scale: Some(2.0), ..Default::default() });
    let Window { conn, mut queue, mut client, id, draw } = open_window(&server, (600, 400));
    server.ask(Request::MoveToWorkspace { id, index: 0, output: Some("HEADLESS-2".into()) });
    let drawn = |client: &mut Client, queue: &mut EventQueue<Client>, want: u32, what: &str| {
        let deadline = server.deadline;
        loop {
            // A sync reply can arrive on every draw without the expected scale.
            assert!(std::time::Instant::now() < deadline, "hit the redraw hang guard waiting for {what}");
            draw();
            let before = client.synced;
            let _sync = conn.display().sync(&queue.handle(), ());
            pump_until(deadline, queue, client, what, |c| c.synced > before || c.preferred == Some(want));
            if client.preferred == Some(want) {
                return;
            }
        }
    };
    drawn(&mut client, &mut queue, 240, "2× on the second display");

    server.configure("HEADLESS-2", OutputConfig { enabled: Some(false), mirror: Some(String::new()), ..Default::default() });
    drawn(&mut client, &mut queue, 120, "1× from the display drawing it, the second switched off");
}

/// The raw screenshot starts with its width and height.
fn rgba_pixels(picture: &[u8]) -> &[[u8; 4]] {
    picture[8..].as_chunks::<4>().0
}

#[test]
#[ignore = "live: Wayland surface geometry on a headless mirror"]
fn a_mirror_follows_the_source_scale_for_the_whole_window() {
    let server = Server::with_screens("1280x800,1280x800,1280x800", &[]);
    server.configure("HEADLESS-2", OutputConfig { mirror: Some("HEADLESS-1".into()), ..Default::default() });
    let window = open_window(&server, (48, 64));
    for (source, mirror) in [(2.0, 1.0), (1.0, 2.0), (2.0, 2.0)] {
        server.configure("HEADLESS-1", OutputConfig { scale: Some(source), ..Default::default() });
        server.configure("HEADLESS-2", OutputConfig { scale: Some(mirror), ..Default::default() });
        server.ask(Request::Place { id: window.id, frame: Frame { x: 41, y: 97, width: 48, height: 64 } });
        let pixels = server.display_picture("HEADLESS-1");
        let black = rgba_pixels(&pixels).iter().filter(|p| **p == [0, 0, 0, 255]).count();
        assert_eq!(black, 48 * 64 * source as usize * source as usize);
        assert!(server.display_picture("HEADLESS-2") == pixels, "mirror at {mirror}× differs from source at {source}×");
        assert!(server.screenshot("HEADLESS-2", false) == pixels, "screenshot at {mirror}× differs from source at {source}×");
    }
    // The same scale and mode can now show a different desktop.
    server.configure("HEADLESS-2", OutputConfig { mirror: Some("HEADLESS-3".into()), ..Default::default() });
    assert!(server.display_picture("HEADLESS-2") == server.display_picture("HEADLESS-3"));
}

#[test]
#[ignore = "live: a mirror of a different workspace"]
fn a_mirror_screenshot_has_the_source_workspace_colour() {
    let server = Server::with_screens("1280x800,1280x800", &[]);
    server.ask(Request::SwitchWorkspace { index: 1, output: Some("HEADLESS-2".into()) });
    let source = server.screenshot("HEADLESS-1", false);
    assert!(server.screenshot("HEADLESS-2", false) != source);
    server.configure("HEADLESS-2", OutputConfig { mirror: Some("HEADLESS-1".into()), ..Default::default() });
    assert!(server.screenshot("HEADLESS-2", false) == source);
}

#[test]
#[ignore = "live: the pointer on a letterboxed headless mirror"]
fn a_mirror_screenshot_fits_the_pointer_along_with_the_scene() {
    let server = Server::with_screens("1280x800,1280x800,800x800", &[("OLO_HEADLESS_RESIZE", "1")]);
    server.configure("HEADLESS-3", OutputConfig { scale: Some(1.0), mirror: Some("HEADLESS-2".into()), ..Default::default() });
    let move_to = |x| server.ask(Request::Synthetic { events: vec![SyntheticEvent::Move { x, y: 120.0 }] });
    let plain = server.screenshot("HEADLESS-3", false);
    move_to(160.0);
    assert!(server.screenshot("HEADLESS-3", true) == plain, "the pointer is on another display");

    // The second display starts at x=640. Its 640×400 points fit into
    // 800×500 pixels, with 150 pixels above and below.
    move_to(640.0 + 160.0);
    let cursor = server.screenshot("HEADLESS-3", true);
    assert_eq!(cursor.len(), 8 + 800 * 800 * 4);
    let mut changed = 0;
    for (i, (a, b)) in rgba_pixels(&plain).iter().zip(rgba_pixels(&cursor)).enumerate() {
        if a != b {
            let (x, y) = (i % 800, i / 800);
            assert!((190..233).contains(&x) && (290..333).contains(&y), "pointer pixel at ({x}, {y})");
            changed += 1;
        }
    }
    assert!(changed > 0, "the mirror dropped the pointer");

    let mode = Some(Mode { width: 1280, height: 800, refresh: 60_000 });
    server.configure("HEADLESS-3", OutputConfig { mode, ..Default::default() });
    assert!(server.screenshot("HEADLESS-3", true) == server.screenshot("HEADLESS-2", true), "the full-size copy changed the cursor");
}

#[test]
#[ignore = "live: rotating an HDR screen with a Wayland window"]
fn a_rotated_hdr_frame_reaches_the_far_edge() {
    let server = Server::start_with(&[("OLO_HEADLESS_COLOR", "p3-hdr")]);
    server.configure("HEADLESS-1", OutputConfig { hdr: Some(true), scale: Some(1.0), ..Default::default() });
    let plain = server.display_picture("HEADLESS-1");
    let background = rgba_pixels(&plain)[0];
    let window = open_window(&server, (48, 64));
    for rotation in [90, 270, 0] {
        server.configure("HEADLESS-1", OutputConfig { rotation: Some(rotation), ..Default::default() });
        let y = if rotation == 0 { 97 } else { 1007 };
        server.ask(Request::Place { id: window.id, frame: Frame { x: 41, y, width: 48, height: 64 } });
        let frame = server.display_picture("HEADLESS-1");
        assert_eq!(frame.len(), plain.len());
        let changed = rgba_pixels(&frame).iter().filter(|p| **p != background).count();
        assert_eq!(changed, 48 * 64, "window pixels at {rotation} degrees");
    }
}

#[test]
#[ignore = "live: changing the scale of an HDR screen"]
fn an_hdr_window_follows_scale_changes_at_the_same_mode() {
    let server = Server::start_with(&[("OLO_HEADLESS_COLOR", "p3-hdr")]);
    server.configure("HEADLESS-1", OutputConfig { hdr: Some(true), ..Default::default() });
    let window = open_window(&server, (48, 64));
    for (scale, area) in [(2.0, 96 * 128), (1.0, 48 * 64), (1.5, 72 * 96), (2.0, 96 * 128)] {
        server.configure("HEADLESS-1", OutputConfig { scale: Some(scale), ..Default::default() });
        server.ask(Request::Place { id: window.id, frame: Frame { x: 41, y: 97, width: 48, height: 64 } });
        let frame = server.display_picture("HEADLESS-1");
        let pixels = rgba_pixels(&frame);
        let changed = pixels.iter().filter(|p| **p != pixels[0]).count();
        assert_eq!(changed, area, "window pixels at {scale}×");
    }
}

#[test]
#[ignore = "live: screenshots during a locked Remote Desktop session"]
fn a_remote_display_takes_its_screenshots_while_connected() {
    use olo_protocol::remote_desktop::{self as rd, Ask, Device, Said, Size};
    use std::{io::Write, time::Instant};

    let me = std::env::current_exe().unwrap();
    let server = Server::start_with(&[("OLO_REMOTE_DESKTOP_TEST_PEER", me.to_str().unwrap())]);
    let window = open_window(&server, (48, 64));
    let mut peer = UnixStream::connect(rd::socket(&server.dir.path().join("r"), "wayland-1")).unwrap();
    peer.set_read_timeout(Some(server.deadline.saturating_duration_since(Instant::now()))).unwrap();
    let size = Size { width: 1440, height: 900, scale: 1.0 };
    let enter = Ask::Enter { device: Device { name: "Viewer".into(), network: "Test".into() }, size };
    writeln!(peer, "{}", serde_json::to_string(&enter).unwrap()).unwrap();
    for expected in [Said::Entered { size }, Said::Locked { locked: true }] {
        let (line, _) = rd::read_line_with_fd(&peer, 4096).unwrap();
        assert_eq!(serde_json::from_slice::<Said>(&line).unwrap(), expected);
    }

    let screen = server.dir.path().join("remote.rgba");
    let private = server.dir.path().join("window.rgba");
    let mut ipc = server.ipc();
    for (path, window) in [(&screen, None), (&private, Some(window.id))] {
        ipc.send(&Request::Screenshot { path: path.to_string_lossy().into_owned(), output: Some(rd::OUTPUT.into()), window, border: true, pointer: false, format: ImageFormat::Rgba, as_shown: false })
            .unwrap();
    }
    // Both requests have reached the server by the pong. Let a frame
    // complete, then disconnect so even a stranded request gets a reply.
    ipc.send(&Request::Ping).unwrap();
    let mut replies = Vec::new();
    loop {
        match ipc.read().unwrap() {
            Reply::Pong { .. } => break,
            reply => replies.push(reply),
        }
    }
    let signal = server.display_picture(rd::OUTPUT);
    drop(peer);
    while replies.len() < 2 {
        replies.push(ipc.read().unwrap());
    }
    assert!(replies.contains(&Reply::Ok), "{replies:?}");
    assert!(replies.contains(&Reply::Error { message: "the screen is locked".into() }), "{replies:?}");
    assert!(!private.exists());
    assert!(std::fs::read(screen).unwrap() == signal);
}

#[test]
#[ignore = "live: headless mirror and the source's Painted events"]
fn refitting_a_mirror_does_not_report_a_change_on_its_source() {
    let server = Server::with_screens("1280x800,1280x800", &[("OLO_HEADLESS_RESIZE", "1")]);
    server.configure("HEADLESS-2", OutputConfig { mirror: Some("HEADLESS-1".into()), ..Default::default() });
    let mut watch = server.ipc();
    watch.subscribe_to(&[EventKind::Painted]).unwrap();
    // A ping on the same connection marks the end of the events so far.
    let mut painted = || {
        watch.send(&Request::Ping).unwrap();
        let mut outputs = Vec::new();
        loop {
            match watch.read().unwrap() {
                Reply::Pong { .. } => return outputs,
                Reply::Event { event: Event::Painted { output } } => outputs.push(output),
                other => panic!("unexpected reply {other:?}"),
            }
        }
    };
    let _window = open_window(&server, (48, 64));
    server.display_picture("HEADLESS-1");
    server.display_picture("HEADLESS-2");
    assert!(painted().iter().any(|name| name == "HEADLESS-1"));
    let mode = Some(Mode { width: 960, height: 600, refresh: 60_000 });
    server.configure("HEADLESS-2", OutputConfig { mode, ..Default::default() });
    server.display_picture("HEADLESS-2");
    assert!(!painted().iter().any(|name| name == "HEADLESS-1"));
}
