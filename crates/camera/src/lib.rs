//! Cameras, in process: a V4L2 camera's stream (MJPEG decoded by
//! zune-jpeg, YUYV or NV12 converted) as BGRA frames, for a screen
//! recording's camera bubble (and, later, face sign-in's colour camera).
//!
//! Listing opens each device's first video node for a moment and asks it
//! what it is, with no stream started. It keeps the nodes that capture
//! colour pictures, and leaves out the rest: a converter between memory
//! buffers (Apple silicon's `apple-msr`), a node for metadata, an infrared
//! or depth camera. A camera's light comes on only while it streams. Each
//! camera has a key that stays the same when it is unplugged and plugged
//! in again (a node's number doesn't), and the name the device gives when
//! asked (sysfs has only the driver's name for a camera in the computer:
//! `apple-isp` for the FaceTime HD Camera). `OLO_CAMERA_FAKE=1` puts a
//! stand-in first (`Fake`, "Test Camera": a moving pattern at 30 frames a
//! second), for tests and headless sessions, which never open a real one.
//!
//! ```no_run
//! let mut cam = olo_camera::open(None, (640, 480)).unwrap();
//! let frame = cam.frame().unwrap();
//! assert_eq!(frame.bgra.len(), (frame.width * frame.height * 4) as usize);
//! ```

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use v4l::{
    FourCC,
    buffer::Type,
    capability::Flags,
    format::{Colorspace, Quantization},
    io::{mmap::Stream as Mmap, traits::CaptureStream},
    video::Capture,
};

/// The stand-in's id and key.
pub const FAKE: &str = "fake";

/// A camera, as listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Info {
    /// "video0" (its node), or [`FAKE`]. A node's number follows the order
    /// devices were connected in, so nothing is remembered by it.
    pub id: String,
    /// What the camera is known by from one connection to the next: a USB
    /// camera's vendor and product ids and serial number
    /// ("usb-046d-085e-A1B2C3D4"), or its port when it has no serial
    /// ("usb-046d-085e-port-3-1.2"); a camera in the computer's bus and
    /// device ("platform-384000000.isp"); [`FAKE`] for the stand-in.
    pub key: String,
    /// As the device names itself ("FaceTime HD Camera"), with " (2)" after
    /// the second of two that give the same name, in the order of their
    /// keys.
    pub name: String,
    /// In the computer (a platform device, or USB on a port the firmware
    /// calls fixed), not plugged in.
    pub built_in: bool,
}

/// The cameras there are, those in the computer first, each group in the
/// order of their keys; the stand-in first with `OLO_CAMERA_FAKE`.
pub fn cameras() -> Vec<Info> {
    let mut out = Vec::new();
    if fake_wanted() {
        out.push(Info { id: FAKE.into(), key: FAKE.into(), name: "Test Camera".into(), built_in: false });
    }
    let Ok(dir) = std::fs::read_dir("/sys/class/video4linux") else { return out };
    let mut found: Vec<Info> = dir
        .flatten()
        .filter_map(|e| {
            let id = e.file_name().to_string_lossy().into_owned();
            id.strip_prefix("video")?.parse::<u32>().ok()?;
            // (A device's other nodes are its metadata.)
            if read(&e.path().join("index")).as_deref() != Some("0") {
                return None;
            }
            let name = match ask(&id) {
                Asked::Camera(name) => name,
                Asked::NotOne => return None,
                // (Then opening it says why.)
                Asked::Unknown => String::new(),
            };
            let name = Some(name).filter(|n| !n.is_empty()).or_else(|| read(&e.path().join("name"))).unwrap_or_else(|| id.clone());
            let (key, built_in) = identity(&e.path()).unwrap_or_else(|| (id.clone(), false));
            Some(Info { id, key, name, built_in })
        })
        .collect();
    found.sort_by(|a, b| b.built_in.cmp(&a.built_in).then_with(|| a.key.cmp(&b.key)));
    number(&mut found);
    out.extend(found);
    out
}

/// What a node said when asked.
enum Asked {
    /// A camera that sends colour, and the name it gives.
    Camera(String),
    /// Something else.
    NotOne,
    /// It couldn't be opened (its permissions).
    Unknown,
}

/// Ask node `id` what it is: opened, with no stream started.
fn ask(id: &str) -> Asked {
    let Ok(device) = v4l::Device::with_path(Path::new("/dev").join(id)) else { return Asked::Unknown };
    let Ok(caps) = device.query_caps() else { return Asked::NotOne };
    // (Single-planar capture: what `open` streams.)
    if !caps.capabilities.contains(Flags::VIDEO_CAPTURE) {
        return Asked::NotOne;
    }
    let formats = device.enum_formats().unwrap_or_default();
    if formats.iter().all(|f| GREY.contains(&f.fourcc.repr)) {
        return Asked::NotOne;
    }
    Asked::Camera(caps.card.trim().to_owned())
}

/// Formats without colour, which an infrared or depth camera sends alone.
const GREY: [[u8; 4]; 19] = [
    *b"GREY",
    *b"Y04 ",
    *b"Y06 ",
    *b"Y10 ",
    *b"Y12 ",
    *b"Y14 ",
    *b"Y16 ",
    [b'Y', b'1', b'6', b' ' | 0x80],
    *b"Y10B",
    *b"Y10P",
    *b"Y12P",
    *b"Y14P",
    *b"Y8I ",
    *b"Y12I",
    *b"Y16I",
    *b"Z16 ",
    *b"INZI",
    *b"INVZ",
    *b"CNF4",
];

/// A camera's key and whether it is in the computer, from its node's
/// folder in sysfs (`/sys/class/video4linux/videoN`).
fn identity(node: &Path) -> Option<(String, bool)> {
    let device = std::fs::canonicalize(node.join("device")).ok()?;
    // A USB camera's node belongs to one of its interfaces ("3-1.2:1.0"),
    // and the device it's part of ("3-1.2", named by its port) has the ids.
    // (The hub it's plugged into has ids too, further up.)
    if let Some(usb) = device.ancestors().find(|d| d.join("idVendor").is_file()) {
        let port = usb.file_name()?.to_str()?;
        let serial = read(&usb.join("serial")).map(|s| s.chars().map(|c| if c.is_ascii_alphanumeric() || "-._".contains(c) { c } else { '_' }).collect::<String>()).filter(|s| !s.is_empty());
        let mut key = format!("usb-{}-{}-{}", read(&usb.join("idVendor"))?, read(&usb.join("idProduct"))?, serial.unwrap_or_else(|| format!("port-{port}")));
        // (A device with a second camera: the interface it's on.)
        if let Some(i) = read(&device.join("bInterfaceNumber")).filter(|i| i != "00") {
            key.push_str(&format!("-if{i}"));
        }
        return Some((key, read(&usb.join("removable")).as_deref() == Some("fixed")));
    }
    let bus = std::fs::canonicalize(device.join("subsystem")).ok()?;
    Some((format!("{}-{}", bus.file_name()?.to_str()?, device.file_name()?.to_str()?), true))
}

/// Number the second and later of cameras that give the same name, in the
/// order of their keys.
fn number(cameras: &mut [Info]) {
    let mut order: Vec<usize> = (0..cameras.len()).collect();
    order.sort_by(|&a, &b| cameras[a].key.cmp(&cameras[b].key));
    let mut seen: HashMap<String, u32> = HashMap::new();
    for i in order {
        let n = seen.entry(cameras[i].name.clone()).or_default();
        *n += 1;
        if *n > 1 {
            cameras[i].name = format!("{} ({n})", cameras[i].name);
        }
    }
}

fn read(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok().map(|s| s.trim().to_owned())
}

fn fake_wanted() -> bool {
    std::env::var_os("OLO_CAMERA_FAKE").is_some_and(|v| !v.is_empty() && v != "0")
}

/// A frame: BGRA, top row first, `width` × `height`.
#[derive(Debug, Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// A camera streaming.
pub struct Camera {
    pub info: Info,
    /// What it sends: "MJPG", "YUYV", "NV12", or "fake".
    pub format: String,
    pub width: u32,
    pub height: u32,
    source: Source,
}

enum Source {
    V4l {
        // (The stream before the device: stopped, then closed.)
        stream: Mmap<'static>,
        _device: v4l::Device,
        sends: Sends,
        /// Bytes a row (of the luma plane, for NV12).
        stride: usize,
    },
    Fake {
        started: Instant,
        shown: u64,
    },
}

/// What a camera's frames are, to turn them into BGRA.
#[derive(Clone, Copy)]
enum Sends {
    Jpeg,
    Yuyv(Yuv),
    Nv12(Yuv),
}

const MJPG: [u8; 4] = *b"MJPG";
const YUYV: [u8; 4] = *b"YUYV";
const NV12: [u8; 4] = *b"NV12";
/// How long a frame may take before the camera is given up on.
const TIMEOUT: Duration = Duration::from_secs(3);

/// Open camera `id` (its key, its name or its node), else the stand-in
/// with `OLO_CAMERA_FAKE`, else a camera plugged in (it was plugged in to
/// be used), else the computer's own. It streams at about `want` (the size
/// nearest it), MJPEG if it sends that, else YUYV, else NV12, at 30 frames
/// a second.
pub fn open(id: Option<&str>, want: (u32, u32)) -> Result<Camera, String> {
    let mut candidates = cameras();
    match id {
        Some(id) => candidates.retain(|c| c.key == id || c.name == id || c.id == id),
        None => candidates.sort_by_key(|c| (c.id != FAKE, c.built_in)),
    }
    if candidates.is_empty() {
        return Err(match id {
            Some(id) => format!("no camera {id}"),
            None => "no camera".into(),
        });
    }
    let mut why = Vec::new();
    for info in candidates {
        if info.id == FAKE {
            return Ok(Camera { info, format: "fake".into(), width: want.0, height: want.1, source: Source::Fake { started: Instant::now(), shown: 0 } });
        }
        match open_v4l(&info, want) {
            Ok(c) => return Ok(c),
            Err(e) => why.push(format!("{}: {e}", info.name)),
        }
    }
    Err(why.join("; "))
}

fn open_v4l(info: &Info, want: (u32, u32)) -> Result<Camera, String> {
    let path = PathBuf::from("/dev").join(&info.id);
    let device = v4l::Device::with_path(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let formats = device.enum_formats().map_err(|e| e.to_string())?;
    let Some(fourcc) = [MJPG, YUYV, NV12].into_iter().find(|&f| formats.iter().any(|d| d.fourcc.repr == f)) else {
        let sent: Vec<String> = formats.iter().map(|d| String::from_utf8_lossy(&d.fourcc.repr).trim().to_owned()).collect();
        return Err(format!("it sends none of MJPEG, YUYV and NV12, only {}", sent.join(", ")));
    };
    let (w, h) = nearest(&device, fourcc, want);
    let mut fmt = device.format().map_err(|e| e.to_string())?;
    (fmt.width, fmt.height, fmt.fourcc) = (w, h, FourCC::new(&fourcc));
    let set = device.set_format(&fmt).map_err(|e| e.to_string())?;
    if set.fourcc.repr != fourcc {
        return Err(format!("it wouldn't send {}", String::from_utf8_lossy(&fourcc)));
    }
    let sends = match fourcc {
        MJPG => Sends::Jpeg,
        YUYV => Sends::Yuyv(Yuv::of(&set)),
        _ => Sends::Nv12(Yuv::of(&set)),
    };
    // (A driver that doesn't say: rows packed.)
    let packed = set.width as usize * if fourcc == YUYV { 2 } else { 1 };
    let stride = (set.stride as usize).max(packed);
    let _ = device.set_params(&v4l::video::capture::Parameters::with_fps(30));
    let mut stream = Mmap::with_buffers(&device, Type::VideoCapture, 4).map_err(|e| e.to_string())?;
    stream.set_timeout(TIMEOUT);
    Ok(Camera { info: info.clone(), format: String::from_utf8_lossy(&fourcc).into_owned(), width: set.width, height: set.height, source: Source::V4l { stream, _device: device, sends, stride } })
}

/// The size `fourcc` comes in nearest `want` (by area, larger preferred).
fn nearest(device: &v4l::Device, fourcc: [u8; 4], want: (u32, u32)) -> (u32, u32) {
    let sizes: Vec<(u32, u32)> = device.enum_framesizes(FourCC::new(&fourcc)).unwrap_or_default().into_iter().flat_map(|s| s.size.to_discrete()).map(|d| (d.width, d.height)).collect();
    pick(&sizes, want)
}

/// Of `sizes`, the one nearest `want`: the smallest at least as big, else
/// the biggest.
fn pick(sizes: &[(u32, u32)], want: (u32, u32)) -> (u32, u32) {
    let area = |(w, h): (u32, u32)| u64::from(w) * u64::from(h);
    sizes.iter().copied().filter(|&(w, h)| w >= want.0 && h >= want.1).min_by_key(|&s| area(s)).or_else(|| sizes.iter().copied().max_by_key(|&s| area(s))).unwrap_or(want)
}

impl Camera {
    /// The next frame, waiting for it (a real camera paces itself; the
    /// stand-in sleeps till its next 30th of a second).
    pub fn frame(&mut self) -> Result<Frame, String> {
        let (width, height) = (self.width, self.height);
        match &mut self.source {
            Source::V4l { stream, sends, stride, .. } => {
                let (sends, stride) = (*sends, *stride);
                let (bytes, meta) = CaptureStream::next(stream).map_err(|e| e.to_string())?;
                let data = &bytes[..(meta.bytesused as usize).min(bytes.len())];
                match sends {
                    Sends::Jpeg => jpeg(data),
                    Sends::Yuyv(m) => Ok(Frame { width, height, bgra: yuyv(data, width, height, stride, m) }),
                    Sends::Nv12(m) => Ok(Frame { width, height, bgra: nv12(data, width, height, stride, m) }),
                }
            }
            Source::Fake { started, shown } => {
                *shown += 1;
                let due = *started + Duration::from_secs_f64(*shown as f64 / 30.0);
                if let Some(wait) = due.checked_duration_since(Instant::now()) {
                    std::thread::sleep(wait);
                }
                Ok(Frame { width, height, bgra: pattern(width, height, started.elapsed().as_secs_f32()) })
            }
        }
    }
}

/// An MJPEG frame decoded.
fn jpeg(data: &[u8]) -> Result<Frame, String> {
    use zune_core::{colorspace::ColorSpace, options::DecoderOptions};
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::BGRA);
    let mut d = zune_jpeg::JpegDecoder::new_with_options(data, options);
    let bgra = d.decode().map_err(|e| format!("a frame that isn't a JPEG: {e:?}"))?;
    let (w, h) = d.dimensions().ok_or("a JPEG without a size")?;
    Ok(Frame { width: w as u32, height: h as u32, bgra })
}

/// How YCbCr becomes RGB: BT.601's or BT.709's weights, over the limited
/// range (16 to 235) or the full one, in 8.8 fixed point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Yuv {
    /// Luma's scale, and its black.
    y: i32,
    black: i32,
    /// V's weight in red, U's and V's in green, U's in blue.
    rv: i32,
    gu: i32,
    gv: i32,
    bu: i32,
}

impl Yuv {
    const BT601: Yuv = Yuv { y: 298, black: 16, rv: 409, gu: 100, gv: 208, bu: 516 };
    const BT709: Yuv = Yuv { y: 298, black: 16, rv: 459, gu: 55, gv: 136, bu: 541 };
    const BT601_FULL: Yuv = Yuv { y: 256, black: 0, rv: 359, gu: 88, gv: 183, bu: 454 };
    const BT709_FULL: Yuv = Yuv { y: 256, black: 0, rv: 403, gu: 48, gv: 120, bu: 475 };

    /// As the driver says with the format, and V4L2's defaults where it
    /// leaves them: BT.709's weights for that colour space and BT.601's for
    /// the others, the full range for JPEG's and the limited for the others.
    fn of(f: &v4l::Format) -> Yuv {
        let hd = matches!(f.colorspace, Colorspace::Rec709);
        let full = match f.quantization {
            Quantization::FullRange => true,
            Quantization::LimitedRange => false,
            Quantization::Default => matches!(f.colorspace, Colorspace::JPEG),
        };
        match (hd, full) {
            (false, false) => Yuv::BT601,
            (true, false) => Yuv::BT709,
            (false, true) => Yuv::BT601_FULL,
            (true, true) => Yuv::BT709_FULL,
        }
    }

    /// One pixel, into `o`'s blue, green and red.
    fn bgra(self, y: u8, u: u8, v: u8, o: &mut [u8]) {
        let c = self.y * (i32::from(y) - self.black);
        let (d, e) = (i32::from(u) - 128, i32::from(v) - 128);
        let clip = |x: i32| ((x + 128) >> 8).clamp(0, 255) as u8;
        o[0] = clip(c + self.bu * d);
        o[1] = clip(c - self.gu * d - self.gv * e);
        o[2] = clip(c + self.rv * e);
    }
}

/// YUYV (4:2:2: Y, U, Y, V for each two pixels, `stride` bytes a row) to
/// BGRA.
fn yuyv(data: &[u8], w: u32, h: u32, stride: usize, m: Yuv) -> Vec<u8> {
    let (w, h) = (w as usize, h as usize);
    let mut out = vec![255u8; w * h * 4];
    if w == 0 {
        return out;
    }
    for (y, row) in out.chunks_exact_mut(w * 4).enumerate() {
        let Some(line) = data.get(y * stride..y * stride + w * 2) else { break };
        for (quad, o) in line.as_chunks::<4>().0.iter().zip(row.as_chunks_mut::<8>().0) {
            m.bgra(quad[0], quad[1], quad[3], &mut o[..4]);
            m.bgra(quad[2], quad[1], quad[3], &mut o[4..]);
        }
    }
    out
}

/// NV12 (4:2:0: the luma plane, then U and V interleaved, a pair for each
/// 2 × 2 pixels, `stride` bytes a row in both planes) to BGRA.
fn nv12(data: &[u8], w: u32, h: u32, stride: usize, m: Yuv) -> Vec<u8> {
    let (w, h) = (w as usize, h as usize);
    let mut out = vec![255u8; w * h * 4];
    if w == 0 {
        return out;
    }
    let chroma = stride * h;
    for (y, row) in out.chunks_exact_mut(w * 4).enumerate() {
        let uv = chroma + y / 2 * stride;
        let (Some(luma), Some(uv)) = (data.get(y * stride..y * stride + w), data.get(uv..uv + w.next_multiple_of(2))) else { break };
        for (x, o) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let pair = x & !1;
            m.bgra(luma[x], uv[pair], uv[pair + 1], o);
        }
    }
    out
}

/// The stand-in's picture at `t` seconds: a soft gradient, a disc going
/// round, a bar sweeping (motion, so a recording has something to show).
fn pattern(w: u32, h: u32, t: f32) -> Vec<u8> {
    let mut out = Vec::with_capacity(w as usize * h as usize * 4);
    let (cx, cy) = (w as f32 * (0.5 + 0.25 * (t * 1.7).cos()), h as f32 * (0.5 + 0.25 * (t * 1.7).sin()));
    let r = w.min(h) as f32 * 0.16;
    let bar = (t * 0.5).fract() * w as f32;
    for y in 0..h {
        for x in 0..w {
            let (fx, fy) = (x as f32, y as f32);
            let mut c = [(60.0 + 120.0 * fx / w as f32) as u8, (90.0 + 60.0 * fy / h as f32) as u8, 150u8];
            if (fx - cx).hypot(fy - cy) < r {
                c = [70, 170, 250];
            }
            if (fx - bar).abs() < 3.0 {
                c = [240, 240, 240];
            }
            out.extend_from_slice(&[c[2], c[1], c[0], 255]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_nearest_size() {
        let sizes = [(1920, 1080), (1280, 720), (640, 480), (320, 240)];
        assert_eq!(pick(&sizes, (640, 480)), (640, 480));
        assert_eq!(pick(&sizes, (600, 400)), (640, 480));
        assert_eq!(pick(&sizes, (4000, 3000)), (1920, 1080));
        assert_eq!(pick(&[], (640, 480)), (640, 480));
    }

    #[test]
    fn yuyv_greys_and_colours() {
        // Black, white and mid grey stay grey; pure red's V up, U down.
        let grey = yuyv(&[16, 128, 235, 128], 2, 1, 4, Yuv::BT601);
        assert_eq!(&grey[..3], &[0, 0, 0]);
        assert_eq!(&grey[4..7], &[255, 255, 255]);
        let red = yuyv(&[81, 90, 81, 240], 2, 1, 4, Yuv::BT601);
        assert!(red[2] > 240 && red[1] < 10 && red[0] < 10, "{red:?}");
    }

    #[test]
    fn nv12_colours_in_their_places() {
        // A 4 × 4 frame as Apple silicon's camera sends it: the luma plane,
        // then U and V for each 2 × 2 block. Red, blue on top; green, grey
        // below. Rows are 6 bytes for 4 pixels: the 2 over are junk.
        #[rustfmt::skip]
        let frame = [
            81, 81, 41, 41, 0xee, 0xee,
            81, 81, 41, 41, 0xee, 0xee,
            145, 145, 126, 126, 0xee, 0xee,
            145, 145, 126, 126, 0xee, 0xee,
            90, 240, 240, 110, 0xee, 0xee,
            54, 34, 128, 128, 0xee, 0xee,
        ];
        let out = nv12(&frame, 4, 4, 6, Yuv::BT601);
        let px = |x: usize, y: usize| <[u8; 3]>::try_from(&out[(y * 4 + x) * 4..][..3]).unwrap();
        let near = |got: [u8; 3], want: [u8; 3]| got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 3);
        // (Blue, green, red.)
        for (x, y, want) in
            [(0, 0, [0, 0, 255]), (1, 1, [0, 0, 255]), (2, 0, [255, 0, 0]), (3, 1, [255, 0, 0]), (0, 2, [0, 255, 0]), (1, 3, [0, 255, 0]), (2, 2, [128, 128, 128]), (3, 3, [128, 128, 128])]
        {
            assert!(near(px(x, y), want), "({x}, {y}): {:?}, not {want:?}", px(x, y));
        }
    }

    #[test]
    fn a_camera_keeps_its_key_wherever_it_is_plugged_in() {
        // A sysfs of our own: a webcam with a serial number seen as two
        // nodes (unplugged and plugged in again), the same model without one
        // on another port, a laptop's camera on a fixed USB port, and a
        // camera in the computer itself.
        struct Gone(PathBuf);
        impl Drop for Gone {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let sys = Gone(std::env::temp_dir().join(format!("olo-camera-sysfs-{}", std::process::id())));
        let s = sys.0.as_path();
        let dir = |p: &str| std::fs::create_dir_all(s.join(p)).unwrap();
        let file = |p: &str, text: &str| std::fs::write(s.join(p), text).unwrap();
        let usb = |port: &str, serial: Option<&str>, removable: &str| {
            let d = format!("devices/pci0000:00/usb3/{port}");
            dir(&format!("{d}/{port}:1.0"));
            file(&format!("{d}/idVendor"), "046d\n");
            file(&format!("{d}/idProduct"), "085e\n");
            file(&format!("{d}/removable"), &format!("{removable}\n"));
            file(&format!("{d}/{port}:1.0/bInterfaceNumber"), "00\n");
            if let Some(serial) = serial {
                file(&format!("{d}/serial"), &format!("{serial}\n"));
            }
            format!("{d}/{port}:1.0")
        };
        // (The hub has ids too.)
        dir("devices/pci0000:00/usb3");
        file("devices/pci0000:00/usb3/idVendor", "1d6b\n");
        let webcam = usb("3-1", Some("A1B2 C3D4"), "removable");
        let twin = usb("3-2", None, "removable");
        let laptop = usb("3-3", Some("0001"), "fixed");
        dir("devices/platform/soc/384000000.isp");
        dir("bus/platform");
        std::os::unix::fs::symlink(s.join("bus/platform"), s.join("devices/platform/soc/384000000.isp/subsystem")).unwrap();
        let node = |n: &str, device: &str| {
            dir(&format!("class/video4linux/{n}"));
            std::os::unix::fs::symlink(s.join(device), s.join(format!("class/video4linux/{n}/device"))).unwrap();
            identity(&s.join(format!("class/video4linux/{n}"))).unwrap()
        };
        assert_eq!(node("video2", &webcam), ("usb-046d-085e-A1B2_C3D4".to_owned(), false));
        assert_eq!(node("video6", &webcam), ("usb-046d-085e-A1B2_C3D4".to_owned(), false));
        assert_eq!(node("video4", &twin), ("usb-046d-085e-port-3-2".to_owned(), false));
        assert_eq!(node("video8", &laptop), ("usb-046d-085e-0001".to_owned(), true));
        assert_eq!(node("video1", "devices/platform/soc/384000000.isp"), ("platform-384000000.isp".to_owned(), true));
    }

    #[test]
    fn the_stand_in_streams() {
        // (Set for this process only: no real camera is opened.)
        unsafe { std::env::set_var("OLO_CAMERA_FAKE", "1") };
        assert_eq!(cameras().first().map(|c| c.id.as_str()), Some(FAKE));
        let mut cam = open(None, (320, 240)).unwrap();
        assert_eq!(cam.format, "fake");
        let t = Instant::now();
        let a = cam.frame().unwrap();
        let b = cam.frame().unwrap();
        assert_eq!(a.bgra.len(), 320 * 240 * 4);
        assert_ne!(a.bgra, b.bgra, "it moves");
        assert!(t.elapsed() >= Duration::from_millis(60), "paced: {:?}", t.elapsed());
    }

    #[test]
    fn jpeg_frames_decode() {
        // An 8 × 8 red square, as a camera's MJPEG frame would be one.
        let f = jpeg(&RED_8X8).unwrap();
        assert_eq!((f.width, f.height), (8, 8));
        assert!(f.bgra[2] > 190 && f.bgra[0] < 70, "{:?}", &f.bgra[..4]);
    }

    /// An 8 × 8 JPEG of red (220, 20, 30), made with PIL.
    #[rustfmt::skip]
    const RED_8X8: [u8; 634] = [255, 216, 255, 224, 0, 16, 74, 70, 73, 70, 0, 1, 1, 0, 0, 1, 0, 1, 0, 0, 255, 219, 0, 67, 0, 3, 2, 2, 3, 2, 2, 3, 3, 3, 3, 4, 3, 3, 4, 5, 8, 5, 5, 4, 4, 5, 10, 7, 7, 6, 8, 12, 10, 12, 12, 11, 10, 11, 11, 13, 14, 18, 16, 13, 14, 17, 14, 11, 11, 16, 22, 16, 17, 19, 20, 21, 21, 21, 12, 15, 23, 24, 22, 20, 24, 18, 20, 21, 20, 255, 219, 0, 67, 1, 3, 4, 4, 5, 4, 5, 9, 5, 5, 9, 20, 13, 11, 13, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 255, 192, 0, 17, 8, 0, 8, 0, 8, 3, 1, 34, 0, 2, 17, 1, 3, 17, 1, 255, 196, 0, 31, 0, 0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 255, 196, 0, 181, 16, 0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 125, 1, 2, 3, 0, 4, 17, 5, 18, 33, 49, 65, 6, 19, 81, 97, 7, 34, 113, 20, 50, 129, 145, 161, 8, 35, 66, 177, 193, 21, 82, 209, 240, 36, 51, 98, 114, 130, 9, 10, 22, 23, 24, 25, 26, 37, 38, 39, 40, 41, 42, 52, 53, 54, 55, 56, 57, 58, 67, 68, 69, 70, 71, 72, 73, 74, 83, 84, 85, 86, 87, 88, 89, 90, 99, 100, 101, 102, 103, 104, 105, 106, 115, 116, 117, 118, 119, 120, 121, 122, 131, 132, 133, 134, 135, 136, 137, 138, 146, 147, 148, 149, 150, 151, 152, 153, 154, 162, 163, 164, 165, 166, 167, 168, 169, 170, 178, 179, 180, 181, 182, 183, 184, 185, 186, 194, 195, 196, 197, 198, 199, 200, 201, 202, 210, 211, 212, 213, 214, 215, 216, 217, 218, 225, 226, 227, 228, 229, 230, 231, 232, 233, 234, 241, 242, 243, 244, 245, 246, 247, 248, 249, 250, 255, 196, 0, 31, 1, 0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 255, 196, 0, 181, 17, 0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 119, 0, 1, 2, 3, 17, 4, 5, 33, 49, 6, 18, 65, 81, 7, 97, 113, 19, 34, 50, 129, 8, 20, 66, 145, 161, 177, 193, 9, 35, 51, 82, 240, 21, 98, 114, 209, 10, 22, 36, 52, 225, 37, 241, 23, 24, 25, 26, 38, 39, 40, 41, 42, 53, 54, 55, 56, 57, 58, 67, 68, 69, 70, 71, 72, 73, 74, 83, 84, 85, 86, 87, 88, 89, 90, 99, 100, 101, 102, 103, 104, 105, 106, 115, 116, 117, 118, 119, 120, 121, 122, 130, 131, 132, 133, 134, 135, 136, 137, 138, 146, 147, 148, 149, 150, 151, 152, 153, 154, 162, 163, 164, 165, 166, 167, 168, 169, 170, 178, 179, 180, 181, 182, 183, 184, 185, 186, 194, 195, 196, 197, 198, 199, 200, 201, 202, 210, 211, 212, 213, 214, 215, 216, 217, 218, 226, 227, 228, 229, 230, 231, 232, 233, 234, 242, 243, 244, 245, 246, 247, 248, 249, 250, 255, 218, 0, 12, 3, 1, 0, 2, 17, 3, 17, 0, 63, 0, 240, 42, 40, 162, 191, 50, 63, 208, 131, 255, 217];
}
