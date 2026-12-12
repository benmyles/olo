//! A convertible's session, on a headless display: what only a live
//! app_server does with a turn and with the light.
//!
//! - A turn to portrait moves the windows that no longer fit, and nothing
//!   put them back when the display turned back to landscape (the PX13's
//!   owner, 2026-12-12: "when I went into portrait mode and came back to
//!   landscape, my windows were all still in portrait mode"). Here the
//!   display is turned by IPC, as Preferences turns one, which takes the
//!   same path as the accelerometer's turn (`refit_turned`).
//! - Brightness set in HDR moves SDR's white, and while the brightness
//!   follows the light it must be kept as the person's bias from the
//!   light's level, as it is in SDR; it wasn't, so the next change of
//!   light undid it. Here the light sensor is a folder the test writes
//!   (`OLO_LIGHT_SENSOR`).

use std::{
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Write},
    os::{
        fd::{AsFd, AsRawFd},
        unix::{fs::DirBuilderExt, net::UnixStream},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use olo_protocol::{Event, EventKind, Frame, OutputConfig, OutputInfo, Reply, Request, WindowInfo};
use tempfile::TempDir;
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, delegate_noop,
    protocol::{wl_buffer, wl_callback, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface},
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

const HANG_GUARD: Duration = Duration::from_secs(75);
const APP_ID: &str = "olo.test.turn-back";

struct Server {
    child: Child,
    log_writer: Option<JoinHandle<()>>,
    dir: TempDir,
    wayland: PathBuf,
    ipc: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(writer) = self.log_writer.take() {
            let _ = writer.join();
        }
    }
}

impl Server {
    /// A headless app_server, 1280 × 800, with `env` besides.
    fn start(env: &[(&str, &Path)]) -> Self {
        let dir = tempfile::Builder::new().prefix("olo-convertible.").tempdir_in("/var/tmp").expect("a private test directory");
        let (runtime, home) = (dir.path().join("r"), dir.path().join("h"));
        std::fs::DirBuilder::new().mode(0o700).create(&runtime).unwrap();
        std::fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
        let log = dir.path().join("app_server.log");
        let mut log_file = File::create(&log).unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_olo-app-server"));
        cmd.args(["--headless", "1280x800"])
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &home)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("OLO_REALTIME", "0")
            .env("RUST_LOG", "info")
            // Test compositors draw in software, never on the person's GPU.
            .env("OLO_HEADLESS_RENDERER", "software")
            .env("LIBGL_ALWAYS_SOFTWARE", "1")
            .env("GALLIUM_DRIVER", "llvmpipe")
            .env("LP_NUM_THREADS", "2")
            .envs(env.iter().copied())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(log_file.try_clone().unwrap()));
        if let Some(mesa) = ["/usr/share/glvnd/egl_vendor.d/50_mesa.json", "/etc/glvnd/egl_vendor.d/50_mesa.json"].into_iter().find(|p| Path::new(p).is_file()) {
            cmd.env("__EGL_VENDOR_LIBRARY_FILENAMES", mesa);
        }
        let mut child = cmd.spawn().expect("spawn headless olo-app-server");
        let stdout = child.stdout.take().unwrap();
        let (ready, listening) = mpsc::sync_channel(1);
        let log_writer = thread::spawn(move || {
            let mut ready = Some(ready);
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let _ = writeln!(log_file, "{line}");
                if line.contains("IPC listening")
                    && let Some(ready) = ready.take()
                {
                    let _ = ready.send(());
                }
            }
        });
        let server = Server { child, log_writer: Some(log_writer), dir, wayland: runtime.join("wayland-1"), ipc: runtime.join("olo-wayland-1.sock") };
        listening.recv_timeout(HANG_GUARD).unwrap_or_else(|_| panic!("hit the server hang guard waiting for the IPC listener:\n{}", std::fs::read_to_string(&log).unwrap_or_default()));
        server
    }

    fn request(&self, req: &Request) -> Reply {
        let mut stream = UnixStream::connect(&self.ipc).expect("connect to IPC");
        stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
        writeln!(stream, "{}", serde_json::to_string(req).unwrap()).unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).expect("an IPC reply within the hang guard");
        serde_json::from_str(line.trim()).unwrap_or_else(|e| panic!("bad reply {line:?}: {e}"))
    }

    fn window(&self) -> WindowInfo {
        let Reply::Windows { windows } = self.request(&Request::ListWindows) else { panic!("no windows") };
        windows.into_iter().find(|w| w.app_id == APP_ID).expect("the test window")
    }

    fn output(&self) -> OutputInfo {
        let Reply::Outputs { outputs } = self.request(&Request::Outputs) else { panic!("no outputs") };
        outputs.into_iter().next().expect("a display")
    }

    /// The headless display configured as Preferences configures one.
    fn configure(&self, config: OutputConfig) {
        let reply = self.request(&Request::ConfigureOutput { name: self.output().name, config });
        assert!(matches!(reply, Reply::Ok), "{reply:?}");
    }

    /// The display turned to `rotation` degrees.
    fn turn(&self, rotation: u16) {
        self.configure(OutputConfig { rotation: Some(rotation), ..Default::default() });
    }

    /// A connection that receives the displays' changes.
    fn outputs_changed(&self) -> BufReader<UnixStream> {
        let mut stream = UnixStream::connect(&self.ipc).expect("connect to IPC");
        stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
        writeln!(stream, "{}", serde_json::to_string(&Request::SubscribeTo { events: vec![EventKind::Outputs] }).unwrap()).unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).expect("the subscription's reply within the hang guard");
        assert!(matches!(serde_json::from_str(line.trim()), Ok(Reply::Ok)), "{line}");
        reader
    }
}

#[derive(Default)]
struct Client {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm: Option<xdg_wm_base::XdgWmBase>,
    /// The size of the configure coming with the next `xdg_surface`
    /// configure, and the last configure not yet answered.
    size: (i32, i32),
    unanswered: Option<(u32, (i32, i32))>,
    synced: usize,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Client {
    fn event(c: &mut Self, registry: &wl_registry::WlRegistry, event: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_registry::Event::Global { name, interface, version } = event {
            match interface.as_str() {
                "wl_compositor" => c.compositor = Some(registry.bind(name, version.min(4), qh, ())),
                "wl_shm" => c.shm = Some(registry.bind(name, 1, qh, ())),
                "xdg_wm_base" => c.wm = Some(registry.bind(name, version.min(2), qh, ())),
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

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for Client {
    fn event(c: &mut Self, _: &xdg_toplevel::XdgToplevel, event: xdg_toplevel::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_toplevel::Event::Configure { width, height, .. } = event {
            c.size = (width, height);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for Client {
    fn event(c: &mut Self, _: &xdg_surface::XdgSurface, event: xdg_surface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = event {
            c.unanswered = Some((serial, c.size));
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

delegate_noop!(Client: ignore wl_compositor::WlCompositor);
delegate_noop!(Client: ignore wl_shm::WlShm);
delegate_noop!(Client: ignore wl_shm_pool::WlShmPool);
delegate_noop!(Client: ignore wl_buffer::WlBuffer);
delegate_noop!(Client: ignore wl_surface::WlSurface);

/// An app's window that draws each size it's asked for, at scale 1.
struct Window {
    conn: Connection,
    queue: EventQueue<Client>,
    client: Client,
    surface: wl_surface::WlSurface,
    xdg: xdg_surface::XdgSurface,
    _toplevel: xdg_toplevel::XdgToplevel,
    pool: wl_shm_pool::WlShmPool,
    _file: File,
    drawn: (i32, i32),
}

/// Room for a buffer of the whole display.
const POOL: usize = 1280 * 1280 * 4;

impl Window {
    fn open(server: &Server) -> Self {
        let conn = Connection::from_socket(UnixStream::connect(&server.wayland).expect("connect")).expect("wayland connection");
        let queue = conn.new_event_queue::<Client>();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(server.dir.path().join("shm.bin")).unwrap();
        file.set_len(POOL as u64).unwrap();
        let mut client = Client::default();
        let mut queue = queue;
        let _registered = conn.display().sync(&qh, ());
        pump_until(&mut queue, &mut client, "the registry", |c| c.synced == 1);
        let surface = client.compositor.as_ref().expect("wl_compositor").create_surface(&qh, ());
        let xdg = client.wm.as_ref().expect("xdg_wm_base").get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg.get_toplevel(&qh, ());
        toplevel.set_app_id(APP_ID.into());
        let pool = client.shm.as_ref().expect("wl_shm").create_pool(file.as_fd(), POOL as i32, &qh, ());
        surface.commit();
        let mut w = Window { conn, queue, client, surface, xdg, _toplevel: toplevel, pool, _file: file, drawn: (500, 300) };
        w.pump_until("the first configure", |c| c.unanswered.is_some());
        w.answer();
        w
    }

    fn pump_until(&mut self, what: &str, done: impl Fn(&Client) -> bool) {
        pump_until(&mut self.queue, &mut self.client, what, done);
    }

    fn sync(&mut self) {
        let before = self.client.synced;
        let _cb = self.conn.display().sync(&self.queue.handle(), ());
        self.pump_until("a round trip", |c| c.synced > before);
    }

    /// The last configure answered with a buffer of its size (the size
    /// drawn before, where it leaves that to the app).
    fn answer(&mut self) {
        let (serial, size) = self.client.unanswered.take().expect("a configure to answer");
        let (w, h) = if size.0 > 0 && size.1 > 0 { size } else { self.drawn };
        self.drawn = (w, h);
        self.xdg.ack_configure(serial);
        let buffer = self.pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Argb8888, &self.queue.handle(), ());
        self.surface.attach(Some(&buffer), 0, 0);
        self.surface.commit();
        buffer.destroy();
        self.sync();
    }

    /// Every configure answered until the compositor has finished with
    /// the window: its frame then.
    fn settle(&mut self, server: &Server) -> Frame {
        let deadline = Instant::now() + HANG_GUARD;
        loop {
            self.sync();
            if self.client.unanswered.is_some() {
                self.answer();
            } else {
                let w = server.window();
                if !w.settling {
                    return w.frame.expect("the window is on screen");
                }
            }
            assert!(Instant::now() < deadline, "hit the hang guard waiting for the window to settle");
        }
    }
}

fn pump_until(queue: &mut EventQueue<Client>, client: &mut Client, what: &str, done: impl Fn(&Client) -> bool) {
    let deadline = Instant::now() + HANG_GUARD;
    loop {
        queue.flush().expect("flush Wayland requests");
        queue.dispatch_pending(client).expect("dispatch Wayland events");
        if done(client) {
            return;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "hit the Wayland hang guard waiting for {what}");
        if let Some(guard) = queue.prepare_read() {
            let mut fd = libc::pollfd { fd: guard.connection_fd().as_raw_fd(), events: libc::POLLIN, revents: 0 };
            // SAFETY: fd describes one descriptor held open by the guard.
            let n = unsafe { libc::poll(&mut fd, 1, remaining.as_millis().max(1) as i32) };
            if n > 0 {
                guard.read().expect("read Wayland events");
            } else if n < 0 {
                let e = std::io::Error::last_os_error();
                assert_eq!(e.kind(), std::io::ErrorKind::Interrupted, "poll Wayland events: {e}");
            }
        }
    }
}

#[test]
fn a_window_gets_its_frame_back_when_the_display_turns_back() {
    let server = Server::start(&[]);
    let mut window = Window::open(&server);
    let id = server.window().id;
    // At the right of the landscape display: past a portrait one's edge.
    let frame = Frame { x: 700, y: 120, width: 500, height: 300 };
    assert!(matches!(server.request(&Request::Place { id, frame }), Reply::Ok));
    let landscape = window.settle(&server);
    assert!(landscape.x + landscape.width > 800, "the window starts where a portrait display can't hold it: {landscape:?}");

    server.turn(90);
    let portrait = window.settle(&server);
    assert!(portrait.x + portrait.width <= 800, "the portrait display keeps the window on it: {portrait:?}");

    server.turn(0);
    assert_eq!(window.settle(&server), landscape, "the turn back gives the window its landscape frame");
}

#[test]
fn brightness_set_in_hdr_is_kept_from_the_lights_level() {
    // A dark room: the light's level is the curve's least, 20%.
    let light = tempfile::Builder::new().prefix("olo-light.").tempdir_in("/var/tmp").expect("a light sensor's folder");
    for (file, text) in [("name", "als\n"), ("in_illuminance_raw", "0\n"), ("in_illuminance_scale", "1.0\n")] {
        std::fs::write(light.path().join(file), text).unwrap();
    }
    let server = Server::start(&[
        ("OLO_INTERNAL_OUTPUT", Path::new("HEADLESS-1")),
        ("OLO_HEADLESS_COLOR", Path::new("p3-hdr")),
        ("OLO_LIGHT_SENSOR", light.path()),
    ]);
    let mut changes = server.outputs_changed();
    server.configure(OutputConfig { hdr: Some(true), ..Default::default() });
    let display = server.output();
    assert_eq!(display.hdr, Some(true), "the stand-in panel shows HDR");

    // The light read: its fade moves SDR's white.
    loop {
        let mut line = String::new();
        changes.read_line(&mut line).expect("the light's fade within the hang guard");
        if let Ok(Reply::Event { event: Event::OutputsChanged { outputs } }) = serde_json::from_str(line.trim())
            && outputs.iter().any(|o| o.name == display.name && o.sdr_nits != display.sdr_nits)
        {
            break;
        }
    }

    let reply = server.request(&Request::SetOutputBrightness { name: display.name.clone(), level: 0.6 });
    assert!(matches!(reply, Reply::Ok), "{reply:?}");
    let Reply::Settings { settings, .. } = server.request(&Request::GetSettings) else { panic!("no settings") };
    let (follows, bias) = settings.display.auto_brightness_for(&display.key, &display.name);
    assert!(follows, "the brightness follows the light by default");
    assert!((bias - 0.4).abs() < 0.01, "60% where the light gives 20% is kept as 40% above it, not {bias}");
}
