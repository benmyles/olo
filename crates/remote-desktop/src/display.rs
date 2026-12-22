//! What the device sees: REMOTE-1, asked of app_server once the device
//! has passed the password, captured as it changes and coded as H.264
//! for the graphics pipeline (EGFX), or sent as bitmaps to a device
//! without it; the pointer apart, drawn by the device.
//!
//! Three parts, each waiting on what it needs and nothing else: the
//! capture thread asks for a frame when the screen has changed, no more
//! than [`FPS`] a second and only while fewer than [`IN_FLIGHT`] frames
//! wait for the device; the coding thread takes the newest frame; the
//! session's task passes keys and sizes to app_server. A still screen
//! sends nothing.

use std::{
    num::{NonZeroU16, NonZeroUsize},
    sync::{Arc, Condvar, Mutex, atomic::Ordering::SeqCst},
    time::{Duration, Instant},
};

use ironrdp_egfx::{
    pdu::{Avc420Region, CapabilitiesAdvertisePdu, CapabilitySet},
    server::GraphicsPipelineHandler,
};
use ironrdp_server::{
    BitmapUpdate, DesktopSize, DisplayContext, DisplayUpdate, EgfxServerMessage, GfxContext, GfxServerFactory, GfxServerHandle, PixelFormat, RGBAPointer, RdpServerDisplay, RdpServerDisplayUpdates,
    ServerEvent, ServerEventSender, ServerResult,
};
use olo_capture::{Capture, Source};
use olo_protocol::remote_desktop::{self as rd, Size};
use tokio::sync::mpsc;

use crate::{
    desktop::{Desktop, Over},
    session::Session,
};

/// Frames a second, at most.
const FPS: u32 = 30;
/// Frames sent and not yet acknowledged by the device, at most: what
/// keeps a slow link from filling with old pictures.
const IN_FLIGHT: usize = 2;
/// How long a device that opened EGFX may take to make it ready before
/// its pictures go as bitmaps: only a guard.
const GFX_GUARD: Duration = Duration::from_secs(10);
/// The largest pointer RDP carries (a Large Pointer).
const POINTER_MOST: u32 = 384;

// ---------- the graphics pipeline's handler ----------

pub struct Gfx {
    pub session: Arc<Session>,
    pub frames: Frames,
}

impl ServerEventSender for Gfx {
    fn set_sender(&mut self, sender: mpsc::UnboundedSender<ServerEvent>) {
        *self.session.events.lock().unwrap() = Some(sender);
    }
}

impl GfxServerFactory for Gfx {
    fn build_gfx_handler(&self, _ctx: GfxContext) -> Box<dyn GraphicsPipelineHandler> {
        Box::new(GfxHandler { session: Arc::clone(&self.session), frames: Arc::clone(&self.frames) })
    }
}

struct GfxHandler {
    session: Arc<Session>,
    frames: Frames,
}

impl GraphicsPipelineHandler for GfxHandler {
    fn capabilities_advertise(&mut self, _pdu: &CapabilitiesAdvertisePdu) {}

    fn on_ready(&mut self, _negotiated: &CapabilitySet) {
        self.session.gfx_ready.store(true, SeqCst);
        self.session.wake.poke();
        // (The coding thread may hold a frame for it.)
        self.frames.1.notify_all();
    }

    fn on_frame_ack(&mut self, _frame_id: u32, _queue_depth: u32, _decoded: u32) {
        // (One fewer in flight: the capture thread may ask for the next.)
        self.session.wake.poke();
    }
}

// ---------- the display ----------

pub struct Display {
    session: Arc<Session>,
    frames: Frames,
    size: DesktopSize,
    /// The updates' one receiver, shared by every stream the server asks
    /// for (it asks again after a reactivation).
    updates: Option<Arc<tokio::sync::Mutex<mpsc::Receiver<DisplayUpdate>>>>,
}

impl Display {
    pub fn new(session: Arc<Session>, frames: Frames) -> Display {
        Display { session, frames, size: DesktopSize { width: 1280, height: 800 }, updates: None }
    }
}

fn fitted(width: u16, height: u16, scale: f64) -> Size {
    Size { width: u32::from(width), height: u32::from(height), scale }.fitted()
}

fn desktop(size: Size) -> DesktopSize {
    DesktopSize { width: size.width as u16, height: size.height as u16 }
}

#[async_trait::async_trait]
impl RdpServerDisplay for Display {
    async fn size(&mut self) -> DesktopSize {
        self.size
    }

    async fn request_initial_size(&mut self, client: DesktopSize) -> DesktopSize {
        // (REMOTE-1's pixels don't depend on the scale: the scale comes
        // later, with the connection's info.)
        self.size = desktop(fitted(client.width, client.height, 1.0));
        self.size
    }

    async fn updates(&mut self, ctx: DisplayContext) -> ServerResult<Box<dyn RdpServerDisplayUpdates>> {
        if let Some(rx) = &self.updates {
            return Ok(Box::new(Updates { rx: Arc::clone(rx), session: Arc::clone(&self.session) }));
        }
        let scale = self.session.scale.lock().unwrap().map_or(1.0, |s| f64::from(s) / 100.0);
        let asked = fitted(self.size.width, self.size.height, scale);
        let (desktop_conn, entered) =
            Desktop::enter(&self.session.app_server, self.session.device(), asked).await.map_err(|e| <ironrdp_server::ServerError as ironrdp_server::ServerErrorExt>::reason("app_server", e))?;
        self.session.open.send_replace(true);
        self.size = desktop(entered);
        let (tx, rx) = mpsc::channel(8);
        let rx = Arc::new(tokio::sync::Mutex::new(rx));
        self.updates = Some(Arc::clone(&rx));
        conduct(Arc::clone(&self.session), desktop_conn);
        start_pipeline(Arc::clone(&self.session), Arc::clone(&self.frames), ctx.gfx_handle.clone(), tx, entered);
        Ok(Box::new(Updates { rx, session: Arc::clone(&self.session) }))
    }

    fn request_layout(&mut self, layout: ironrdp_displaycontrol::pdu::DisplayControlMonitorLayout) {
        let Some(m) = layout.monitors().iter().find(|m| m.is_primary()).or(layout.monitors().first()) else { return };
        let (w, h) = m.dimensions();
        let scale = m.desktop_scale_factor().map_or(1.0, |s| f64::from(s) / 100.0);
        let size = Size { width: w, height: h, scale }.fitted();
        if let Some(tx) = self.session.resize.lock().unwrap().as_ref() {
            let _ = tx.send(size);
        }
    }
}

struct Updates {
    rx: Arc<tokio::sync::Mutex<mpsc::Receiver<DisplayUpdate>>>,
    session: Arc<Session>,
}

#[async_trait::async_trait]
impl RdpServerDisplayUpdates for Updates {
    async fn next_update(&mut self) -> ServerResult<Option<DisplayUpdate>> {
        // (None, the end of the stream, ends the connection: once app_server
        // has ended the remote session or the capture stopped.)
        let mut open = self.session.open.subscribe();
        let mut rx = self.rx.lock().await;
        tokio::select! {
            update = rx.recv() => Ok(update),
            _ = open.wait_for(|open| !open) => Ok(None),
        }
    }
}

/// The session's task: the device's keys, pointer and sizes to
/// app_server, and app_server's lock and end back, until the connection
/// stops or app_server ends the session; then the socket is closed and
/// app_server gives the computer back, locked.
fn conduct(session: Arc<Session>, desktop: Desktop) {
    let (input_tx, mut input_rx) = mpsc::unbounded_channel();
    let (resize_tx, mut resize_rx) = mpsc::unbounded_channel();
    *session.input.lock().unwrap() = Some(input_tx);
    *session.resize.lock().unwrap() = Some(resize_tx);
    tokio::spawn(async move {
        let mut locked = desktop.locked();
        let mut over = desktop.over();
        loop {
            tokio::select! {
                events = input_rx.recv() => match events {
                    Some(events) => desktop.input(events),
                    None => break,
                },
                size = resize_rx.recv() => match size {
                    Some(size) => desktop.resize(size),
                    None => break,
                },
                changed = locked.changed() => {
                    if changed.is_err() { break; }
                    let now = *locked.borrow_and_update();
                    session.locked.send_replace(now);
                }
                _ = over.wait_for(Option::is_some) => break,
            }
        }
        let gone = over.borrow().is_some_and(|o| o == Over::Gone);
        if !gone {
            desktop.leave();
        }
        drop(desktop);
        // app_server closes its end once it has given the computer back.
        let _ = tokio::time::timeout(Duration::from_secs(30), over.wait_for(Option::is_some)).await;
        session.locked.send_replace(true);
        session.stop();
        session.open.send_replace(false);
    });
}

// ---------- the pipeline ----------

/// A frame for the coding thread: the newest wins.
struct Frame {
    data: Vec<u8>,
    width: u32,
    height: u32,
}

#[derive(Default)]
pub struct Slot {
    frame: Option<Frame>,
    spare: Option<Vec<u8>>,
}

/// The frame between the capture and coding threads, and what wakes the
/// coding thread: a new frame, EGFX ready, the end.
pub type Frames = Arc<(Mutex<Slot>, Condvar)>;

fn start_pipeline(session: Arc<Session>, slot: Frames, gfx: Option<GfxServerHandle>, tx: mpsc::Sender<DisplayUpdate>, size: Size) {
    {
        let (session, gfx, slot, tx) = (Arc::clone(&session), gfx.clone(), Arc::clone(&slot), tx.clone());
        std::thread::Builder::new()
            .name("rd-capture".into())
            .spawn(move || {
                if let Err(e) = capture(&session, gfx.as_ref(), &slot, &tx) {
                    eprintln!("olo-remote-desktop: REMOTE-1 can't be captured: {e}");
                }
                // (The capture ended: so does the connection.)
                session.open.send_replace(false);
                slot.1.notify_all();
            })
            .expect("a thread");
    }
    std::thread::Builder::new()
        .name("rd-code".into())
        .spawn(move || {
            if let Err(e) = code(&session, gfx.as_ref(), &slot, &tx, size) {
                eprintln!("olo-remote-desktop: the picture can't be coded: {e}");
                session.open.send_replace(false);
            }
        })
        .expect("a thread");
}

/// Wait on the capture's connection and the wake pipe, `at_most` (None:
/// until one of them).
fn wait(conn: i32, wake: i32, at_most: Option<Duration>) {
    let mut fds = [libc::pollfd { fd: conn, events: libc::POLLIN, revents: 0 }, libc::pollfd { fd: wake, events: libc::POLLIN, revents: 0 }];
    let ms = at_most.map_or(-1, |d| d.as_millis().clamp(1, i32::MAX as u128) as i32);
    // SAFETY: poll on two pollfds of ours.
    unsafe { libc::poll(fds.as_mut_ptr(), 2, ms) };
}

fn in_flight(gfx: Option<&GfxServerHandle>) -> usize {
    gfx.map_or(0, |g| g.lock().unwrap().frames_in_flight() as usize)
}

fn capture(session: &Session, gfx: Option<&GfxServerHandle>, slot: &Frames, tx: &mpsc::Sender<DisplayUpdate>) -> Result<(), String> {
    use std::os::fd::AsRawFd as _;
    let source = Source::Output(Some(rd::OUTPUT.into()));
    let mut capture = match &session.wayland {
        Some(display) => Capture::on(Some(display), &source, false)?,
        None => Capture::new(&source, false)?,
    };
    let following = capture.follow_cursor().is_ok();
    let conn = capture.fd()?;
    let every = Duration::from_secs(1) / FPS;
    let mut asked_at: Option<Instant> = None;
    let mut pointer = Pointer::default();
    loop {
        session.wake.drain();
        if session.stopping() || !*session.open.borrow() {
            return Ok(());
        }
        if capture.stopped() {
            return Err("app_server ended the capture".into());
        }
        if following
            && let Some((cursor, true)) = capture.cursor()
            && let Some(update) = pointer.update(&cursor, capture.cursor_image())
        {
            let _ = tx.blocking_send(update);
        }
        if !capture.waiting() {
            let busy = slot.0.lock().unwrap().frame.is_some();
            let due = asked_at.map_or(Duration::ZERO, |a| (a + every).saturating_duration_since(Instant::now()));
            if busy || in_flight(gfx) >= IN_FLIGHT {
                wait(conn.as_raw_fd(), session.wake.fd(), None);
            } else if due > Duration::ZERO {
                wait(conn.as_raw_fd(), session.wake.fd(), Some(due));
            } else {
                capture.request()?;
                asked_at = Some(Instant::now());
                continue;
            }
            capture.poll().map_err(|e| format!("app_server: {e}"))?;
            continue;
        }
        wait(conn.as_raw_fd(), session.wake.fd(), None);
        // (Some(Err): a new size, which the next request takes.)
        if let Some(Ok(())) = capture.poll().map_err(|e| format!("app_server: {e}"))? {
            let Some((w, h)) = capture.frame_size() else { continue };
            let (m, cv) = &**slot;
            let mut held = m.lock().unwrap();
            let mut data = held.frame.take().map(|f| f.data).or_else(|| held.spare.take()).unwrap_or_default();
            data.resize(w as usize * h as usize * 4, 0);
            capture.copy_into(&mut data, w as usize * 4)?;
            held.frame = Some(Frame { data, width: w, height: h });
            cv.notify_one();
        }
    }
}

/// The pointer as last sent, so only a change goes.
#[derive(Default)]
struct Pointer {
    serial: u64,
    hidden: bool,
}

impl Pointer {
    fn update(&mut self, cursor: &olo_capture::Cursor, image: Option<&[u8]>) -> Option<DisplayUpdate> {
        if cursor.position.is_none() {
            if self.hidden {
                return None;
            }
            self.hidden = true;
            return Some(DisplayUpdate::HidePointer);
        }
        if cursor.serial == self.serial && !self.hidden {
            return None;
        }
        let image = image?;
        self.serial = cursor.serial;
        self.hidden = false;
        Some(rgba_pointer(image, cursor.size, cursor.hotspot).unwrap_or(DisplayUpdate::DefaultPointer))
    }
}

/// app_server's pointer picture (premultiplied BGRA rows, top row first)
/// as RDP's: straight alpha, bottom row first.
fn rgba_pointer(image: &[u8], (w, h): (u32, u32), (hx, hy): (i32, i32)) -> Option<DisplayUpdate> {
    if w == 0 || h == 0 || w > POINTER_MOST || h > POINTER_MOST || image.len() < (w * h * 4) as usize {
        return None;
    }
    let row = w as usize * 4;
    let mut data = Vec::with_capacity(row * h as usize);
    for y in (0..h as usize).rev() {
        for px in image[y * row..(y + 1) * row].as_chunks::<4>().0 {
            let a = u16::from(px[3]);
            let straight = |c: u8| (u16::from(c) * 255 + a / 2).checked_div(a).map_or(0, |v| v.min(255) as u8);
            data.extend_from_slice(&[straight(px[0]), straight(px[1]), straight(px[2]), px[3]]);
        }
    }
    let clamp = |v: i32, most: u32| v.clamp(0, most as i32 - 1) as u16;
    Some(DisplayUpdate::RGBAPointer(RGBAPointer { cache_index: 0, width: w as u16, height: h as u16, hot_x: clamp(hx, w), hot_y: clamp(hy, h), data }))
}

/// How the picture goes: H.264 on an EGFX surface, which codec, or
/// bitmaps.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Codec {
    /// AVC444 with its luma view alone (MS-RDPEGFX 3.3.8.3.2): full-range
    /// BT.709 colour on every client that takes it.
    Avc444,
    Avc420,
}

struct Surface {
    id: u16,
    width: u32,
    height: u32,
    codec: Codec,
}

fn code(session: &Session, gfx: Option<&GfxServerHandle>, slot: &Frames, tx: &mpsc::Sender<DisplayUpdate>, size: Size) -> Result<(), String> {
    let started = Instant::now();
    let mut encoder: Option<olo_video::Encoder> = None;
    let mut surface: Option<Surface> = None;
    let mut size = (size.width, size.height);
    loop {
        // The newest frame; while EGFX isn't ready yet, it's held.
        let frame = {
            let (m, cv) = &**slot;
            let mut held = m.lock().unwrap();
            loop {
                if session.stopping() || !*session.open.borrow() {
                    return Ok(());
                }
                let gfx_left = GFX_GUARD.saturating_sub(started.elapsed());
                let waiting_for_gfx = gfx.is_some() && !session.gfx_ready.load(SeqCst) && !gfx_left.is_zero();
                if !waiting_for_gfx && let Some(frame) = held.frame.take() {
                    break frame;
                }
                held = if waiting_for_gfx { cv.wait_timeout(held, gfx_left).unwrap().0 } else { cv.wait(held).unwrap() };
            }
        };
        // (A slot free: the capture thread may ask for the next.)
        session.wake.poke();
        let (w, h) = (frame.width & !1, frame.height & !1);
        if w == 0 || h == 0 {
            continue;
        }
        let egfx = gfx.filter(|g| session.gfx_ready.load(SeqCst) && g.lock().unwrap().is_ready());
        if let Some(g) = egfx {
            if encoder.as_ref().is_none_or(|e| e.size() != (w, h)) {
                encoder = Some(olo_video::Encoder::for_remote_desktop(w, h, FPS)?);
            }
            let (coded, _key) = encoder.as_mut().unwrap().encode(&frame.data, frame.width as usize * 4, olo_video::Order::Bgra)?;
            let resized = (w, h) != size;
            let messages = {
                let mut server = g.lock().unwrap();
                if surface.as_ref().is_none_or(|s| (s.width, s.height) != (w, h)) {
                    // A new size resets the graphics, which deletes every
                    // surface.
                    server.resize(w as u16, h as u16);
                    let codec = if server.supports_avc444() { Codec::Avc444 } else { Codec::Avc420 };
                    let id = server.create_surface(w as u16, h as u16).ok_or("EGFX refused a surface")?;
                    server.map_surface_to_output(id, 0, 0);
                    surface = Some(Surface { id, width: w, height: h, codec });
                }
                let s = surface.as_ref().unwrap();
                let region = Avc420Region { left: 0, top: 0, right: w as u16, bottom: h as u16, quantization_parameter: 22, quality: 100 };
                let ts = started.elapsed().as_millis() as u32;
                let _ = match s.codec {
                    Codec::Avc444 => server.try_send_avc444_frame(s.id, &coded, &[region], None, None, ts),
                    Codec::Avc420 => server.try_send_avc420_frame(s.id, &coded, &[region], ts),
                };
                let msgs = server.drain_output();
                let channel = server.channel_id().ok_or("EGFX has no channel")?;
                ironrdp_dvc::encode_dvc_messages(channel, msgs, ironrdp_svc::ChannelFlags::SHOW_PROTOCOL).map_err(|e| format!("{e:?}"))?
            };
            if !session.send(ServerEvent::Egfx(EgfxServerMessage::SendMessages { messages })) {
                return Ok(());
            }
            if resized {
                size = (w, h);
                if tx.blocking_send(DisplayUpdate::GraphicsResize(DesktopSize { width: w as u16, height: h as u16 })).is_err() {
                    return Ok(());
                }
            }
        } else {
            // Bitmaps, at the size the connection began at (a device
            // without EGFX keeps it).
            if (w, h) != size {
                continue;
            }
            let bitmap = BitmapUpdate {
                x: 0,
                y: 0,
                width: NonZeroU16::new(frame.width as u16).ok_or("width")?,
                height: NonZeroU16::new(frame.height as u16).ok_or("height")?,
                format: PixelFormat::BgrX32,
                stride: NonZeroUsize::new(frame.width as usize * 4).ok_or("stride")?,
                data: frame.data.into(),
            };
            if tx.blocking_send(DisplayUpdate::Bitmap(bitmap)).is_err() {
                return Ok(());
            }
            continue;
        }
        slot.0.lock().unwrap().spare = Some(frame.data);
    }
}
