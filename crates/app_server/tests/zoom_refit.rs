//! A zoomed window whose app is slow to answer a configure still ends at
//! the room's size when Deskbar folds away and back before it answers.
//!
//! Deskbar folded away and back within a second left Spotify (behind
//! other windows, a frame callback a second) at the folded room's width,
//! under Deskbar: refit compared the room with the size the window had
//! last *drawn*, which was still the unfolded one, so it asked nothing,
//! and the window went on to draw the folded size it had been asked
//! last. Here a layer surface named `deskbar` at the top right, as
//! Deskbar is, folds and unfolds by its width.

use std::{
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Write},
    os::{
        fd::{AsFd, AsRawFd},
        unix::{fs::DirBuilderExt, net::UnixStream},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use olo_protocol::{Reply, Request, WindowInfo};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, delegate_noop,
    protocol::{wl_buffer, wl_callback, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface},
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

struct Server {
    child: Child,
    dir: PathBuf,
    wayland: PathBuf,
    ipc: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Server {
    fn start() -> Self {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = PathBuf::from("/var/tmp").join(format!("olo-zoom-refit-test-{}-{stamp}", std::process::id()));
        std::fs::DirBuilder::new().mode(0o700).create(&dir).expect("scratch dir under /var/tmp");
        let (runtime, home) = (dir.join("runtime"), dir.join("home"));
        std::fs::DirBuilder::new().mode(0o700).create(&runtime).unwrap();
        std::fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
        let log = dir.join("stderr.log");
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
            // Test compositors draw in software, never on the person's GPU.
            .env("OLO_HEADLESS_RENDERER", "software")
            .env("LIBGL_ALWAYS_SOFTWARE", "1")
            .env("GALLIUM_DRIVER", "llvmpipe")
            .env("LP_NUM_THREADS", "2")
            .stdout(Stdio::null())
            .stderr(Stdio::from(File::create(&log).unwrap()));
        if let Some(mesa) = ["/usr/share/glvnd/egl_vendor.d/50_mesa.json", "/etc/glvnd/egl_vendor.d/50_mesa.json"].into_iter().find(|p| Path::new(p).is_file()) {
            cmd.env("__EGL_VENDOR_LIBRARY_FILENAMES", mesa);
        }
        let child = cmd.spawn().expect("spawn headless olo-app-server");
        let mut server = Server { child, dir, wayland: PathBuf::new(), ipc: PathBuf::new() };
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let Ok(Some(status)) = server.child.try_wait() {
                panic!("olo-app-server exited early ({status}):\n{}", std::fs::read_to_string(&log).unwrap_or_default());
            }
            let names: Vec<PathBuf> = std::fs::read_dir(&runtime).map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default();
            let name = |p: &PathBuf| p.file_name().unwrap().to_string_lossy().into_owned();
            let wl = names.iter().find(|p| name(p).starts_with("wayland-") && !name(p).ends_with(".lock"));
            let ipc = names.iter().find(|p| name(p).starts_with("olo-wayland-") && name(p).ends_with(".sock"));
            if let (Some(wl), Some(ipc)) = (wl, ipc)
                && matches!(ask(ipc, &Request::Ping), Ok(Reply::Pong { .. }))
            {
                (server.wayland, server.ipc) = (wl.clone(), ipc.clone());
                return server;
            }
            assert!(Instant::now() < deadline, "olo-app-server's sockets never came:\n{}", std::fs::read_to_string(&log).unwrap_or_default());
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn request(&self, req: &Request) -> Reply {
        ask(&self.ipc, req).expect("ipc request")
    }

    fn margin(&self) -> i32 {
        let Reply::Settings { settings, .. } = self.request(&Request::GetSettings) else { panic!("no settings") };
        settings.tiling.margin as i32
    }

    fn window(&self) -> WindowInfo {
        let Reply::Windows { windows } = self.request(&Request::ListWindows) else { panic!("no windows") };
        windows.into_iter().find(|w| w.app_id == "olo.test.zoom-refit").expect("the test window")
    }

    /// The test window's frame once it stops changing, as (x, y, width,
    /// height).
    fn settled_frame(&self) -> (i32, i32, i32, i32) {
        let read = || {
            let f = self.window().frame.expect("on screen");
            (f.x, f.y, f.width, f.height)
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut last = read();
        loop {
            std::thread::sleep(Duration::from_millis(100));
            let now = read();
            if now == last {
                return now;
            }
            assert!(Instant::now() < deadline, "the window's frame never settled: {now:?}");
            last = now;
        }
    }

    /// The display's room for windows inside the margins: where a window
    /// zooms to.
    fn zoom_area(&self) -> (i32, i32) {
        let Reply::UsableAreas { areas } = self.request(&Request::UsableAreas) else { panic!("no usable areas") };
        let (a, margin) = (&areas.first().expect("a display").area, self.margin());
        (a.width - 2 * margin, a.height - 2 * margin)
    }

    fn scale(&self) -> i32 {
        let Reply::Outputs { outputs } = self.request(&Request::Outputs) else { panic!("no outputs") };
        let scale = outputs.first().expect("a display").scale;
        assert_eq!(scale.fract(), 0.0, "the test draws at a whole scale");
        scale as i32
    }
}

fn ask(path: &Path, req: &Request) -> std::io::Result<Reply> {
    let mut stream = UnixStream::connect(path)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    writeln!(stream, "{}", serde_json::to_string(req).unwrap())?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    serde_json::from_str(line.trim()).map_err(|e| std::io::Error::other(format!("bad reply {line:?}: {e}")))
}

/// A client that answers configures only when told to (`answer`): an
/// app slow to draw a new size.
#[derive(Default)]
struct Client {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm: Option<xdg_wm_base::XdgWmBase>,
    layers: Option<zwlr_layer_shell_v1::ZwlrLayerShellV1>,
    /// The Deskbar stand-in's configures, not yet answered.
    bar: Vec<(u32, (i32, i32))>,
    /// The size of the configure coming with the next `xdg_surface`
    /// configure, and the configures received and not answered.
    size: (i32, i32),
    unanswered: Vec<(u32, (i32, i32))>,
    synced: usize,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Client {
    fn event(c: &mut Self, registry: &wl_registry::WlRegistry, event: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_registry::Event::Global { name, interface, version } = event {
            match interface.as_str() {
                "wl_compositor" => c.compositor = Some(registry.bind(name, version.min(4), qh, ())),
                "wl_shm" => c.shm = Some(registry.bind(name, 1, qh, ())),
                "xdg_wm_base" => c.wm = Some(registry.bind(name, version.min(2), qh, ())),
                "zwlr_layer_shell_v1" => c.layers = Some(registry.bind(name, version.min(4), qh, ())),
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
            c.unanswered.push((serial, c.size));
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

impl Dispatch<zwlr_layer_surface_v1::ZwlrLayerSurfaceV1, ()> for Client {
    fn event(c: &mut Self, _: &zwlr_layer_surface_v1::ZwlrLayerSurfaceV1, event: zwlr_layer_surface_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let zwlr_layer_surface_v1::Event::Configure { serial, width, height } = event {
            c.bar.push((serial, (width as i32, height as i32)));
        }
    }
}

delegate_noop!(Client: ignore zwlr_layer_shell_v1::ZwlrLayerShellV1);
delegate_noop!(Client: ignore wl_compositor::WlCompositor);
delegate_noop!(Client: ignore wl_shm::WlShm);
delegate_noop!(Client: ignore wl_shm_pool::WlShmPool);
delegate_noop!(Client: ignore wl_buffer::WlBuffer);
delegate_noop!(Client: ignore wl_surface::WlSurface);

struct Window {
    conn: Connection,
    queue: EventQueue<Client>,
    client: Client,
    surface: wl_surface::WlSurface,
    xdg: xdg_surface::XdgSurface,
    toplevel: xdg_toplevel::XdgToplevel,
    pool: wl_shm_pool::WlShmPool,
    _file: File,
    scale: i32,
    /// The size it last drew, kept when a configure leaves the size to it.
    drawn: (i32, i32),
}

/// Room for a buffer of the whole display at scale 2.
const POOL: usize = 2560 * 1600 * 4;

impl Window {
    fn open(server: &Server) -> Self {
        let conn = Connection::from_socket(UnixStream::connect(&server.wayland).expect("connect")).expect("wayland connection");
        let mut queue = conn.new_event_queue::<Client>();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let mut client = Client::default();
        while client.compositor.is_none() || client.shm.is_none() || client.wm.is_none() || client.layers.is_none() {
            queue.blocking_dispatch(&mut client).expect("globals");
        }
        let surface = client.compositor.as_ref().unwrap().create_surface(&qh, ());
        let xdg = client.wm.as_ref().unwrap().get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg.get_toplevel(&qh, ());
        toplevel.set_app_id("olo.test.zoom-refit".into());
        let path = server.dir.join("shm.bin");
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
        file.set_len(POOL as u64).unwrap();
        let pool = client.shm.as_ref().unwrap().create_pool(file.as_fd(), POOL as i32, &qh, ());
        let scale = server.scale();
        surface.set_buffer_scale(scale);
        surface.commit();
        let mut w = Window { conn, queue, client, surface, xdg, toplevel, pool, _file: file, scale, drawn: (320, 240) };
        w.pump_until("the first configure", |c| !c.unanswered.is_empty());
        w.answer();
        w
    }

    /// Wait (with a deadline) for the compositor's events until `done`.
    fn pump_until(&mut self, what: &str, done: impl Fn(&Client) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            self.queue.flush().expect("flush");
            self.queue.dispatch_pending(&mut self.client).expect("dispatch");
            if done(&self.client) {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            if let Some(guard) = self.queue.prepare_read() {
                let mut pfd = libc::pollfd { fd: guard.connection_fd().as_raw_fd(), events: libc::POLLIN, revents: 0 };
                // SAFETY: one valid pollfd for the connection's fd.
                if unsafe { libc::poll(&mut pfd, 1, 50) } > 0 {
                    guard.read().expect("read");
                }
            }
        }
    }

    /// A round trip: every event the compositor has sent is in.
    fn sync(&mut self) {
        let before = self.client.synced;
        let _cb = self.conn.display().sync(&self.queue.handle(), ());
        self.pump_until("a round trip", |c| c.synced > before);
    }

    /// Answer the last configure received, drawing its size (as a slow
    /// app finally does: only the latest counts).
    fn answer(&mut self) {
        let (serial, size) = *self.client.unanswered.last().expect("a configure to answer");
        let (w, h) = if size.0 > 0 && size.1 > 0 { size } else { self.drawn };
        self.drawn = (w, h);
        self.client.unanswered.clear();
        self.xdg.ack_configure(serial);
        let surface = self.surface.clone();
        self.draw(&surface, (w, h));
    }

    /// Answer every configure as it comes, until none has come for a
    /// while: the window drawn where it ends.
    fn settle(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut quiet = Instant::now();
        loop {
            self.sync();
            if !self.client.unanswered.is_empty() {
                self.answer();
                quiet = Instant::now();
            } else if quiet.elapsed() > Duration::from_millis(300) {
                return;
            }
            assert!(Instant::now() < deadline, "configures never stopped coming");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// `surface` drawn at `size` (logical), committed.
    fn draw(&mut self, surface: &wl_surface::WlSurface, (w, h): (i32, i32)) {
        let (bw, bh) = (w * self.scale, h * self.scale);
        assert!((bw * bh * 4) as usize <= POOL, "a buffer bigger than the pool");
        let buffer = self.pool.create_buffer(0, bw, bh, bw * 4, wl_shm::Format::Argb8888, &self.queue.handle(), ());
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        buffer.destroy();
        self.sync();
    }

    /// A stand-in for Deskbar: a layer surface named `deskbar` at the
    /// display's top right, `width` wide.
    fn deskbar(&mut self, width: i32) -> (wl_surface::WlSurface, zwlr_layer_surface_v1::ZwlrLayerSurfaceV1) {
        let qh = self.queue.handle();
        let surface = self.client.compositor.as_ref().unwrap().create_surface(&qh, ());
        surface.set_buffer_scale(self.scale);
        let layer = self.client.layers.as_ref().unwrap().get_layer_surface(&surface, None, zwlr_layer_shell_v1::Layer::Top, "deskbar".into(), &qh, ());
        layer.set_anchor(zwlr_layer_surface_v1::Anchor::Top | zwlr_layer_surface_v1::Anchor::Right);
        let bar = (surface, layer);
        self.fold(&bar, width);
        bar
    }

    /// Deskbar folded to, or unfolded at, `width`: as it does, it asks
    /// that size, and draws it once told to.
    fn fold(&mut self, (surface, layer): &(wl_surface::WlSurface, zwlr_layer_surface_v1::ZwlrLayerSurfaceV1), width: i32) {
        layer.set_size(width as u32, 120);
        surface.commit();
        self.pump_until("Deskbar's configure", |c| !c.bar.is_empty());
        let (serial, size) = *self.client.bar.last().unwrap();
        self.client.bar.clear();
        layer.ack_configure(serial);
        self.draw(surface, size);
    }
}

#[test]
fn a_zoomed_window_slow_to_answer_ends_at_the_rooms_size() {
    let server = Server::start();
    let mut window = Window::open(&server);
    let bar = window.deskbar(200);

    // Zoomed beside Deskbar, drawn at the room's size.
    window.toplevel.set_maximized();
    window.sync();
    window.answer();
    let zoomed = server.zoom_area();
    let frame = server.window().frame.expect("on screen");
    assert_eq!((frame.width, frame.height), zoomed, "zoomed beside Deskbar at first");

    // Deskbar folds away: the window is asked for the whole width, and
    // doesn't answer yet...
    window.fold(&bar, 30);
    assert!(server.zoom_area().0 > zoomed.0, "Deskbar's room given to the windows");
    assert!(!window.client.unanswered.is_empty(), "asked for the wider room");
    // ...and Deskbar comes back before it does: it still drew the size
    // beside Deskbar, but was last asked the wider one, so it must be
    // asked again.
    window.fold(&bar, 200);
    assert_eq!(server.zoom_area(), zoomed);
    window.answer();
    let frame = server.window().frame.expect("on screen");
    assert_eq!((frame.width, frame.height), zoomed, "left at the size of a room that's gone");
}

/// The same for a window zoomed along one axis (Zoom Horizontally): it
/// fills the room's width, and must end at the width it had before
/// Deskbar folded away and back. (A window zoomed to a part needs no
/// test of its own: centred in the room, it moves as the room changes,
/// and its frame differs from the room's part even at its old size.)
#[test]
fn a_window_zoomed_along_one_axis_slow_to_answer_ends_where_it_was() {
    let server = Server::start();
    let mut window = Window::open(&server);
    let bar = window.deskbar(200);

    let id = server.window().id;
    let reply = server.request(&Request::RunShortcut { id: "zoom-horizontal".into(), window: Some(id) });
    assert!(matches!(reply, Reply::Ok), "{reply:?}");
    window.settle();
    let before = server.settled_frame();

    window.fold(&bar, 30);
    assert!(!window.client.unanswered.is_empty(), "asked for the wider room");
    window.fold(&bar, 200);
    window.answer();
    let after = server.settled_frame();
    assert_eq!(after, before, "left at the width of a room that's gone");
}
