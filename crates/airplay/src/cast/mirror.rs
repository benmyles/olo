//! A screen shown live on a Chromecast (Cast Streaming): this computer
//! captures and encodes, as for an AirPlay receiver
//! ([`crate::mirror`]), and the app every receiver with a screen has for
//! that shows it. The app is started and *offered* two streams, H.264
//! and Opus, each with a key of this sender's making; it *answers* with
//! the UDP port they go to and what it takes at most (its screen, how
//! many pictures and bits a second), and they go there
//! ([`super::stream`]).

use std::{
    net::SocketAddr,
    sync::{
        Arc, Condvar, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use olo_video::opus::Live;
use serde_json::{Map, Value, json};

use super::{
    App, Error, SCREEN,
    channel::{Channel, RECEIVER, RECEIVERS},
    rtp::Keys,
    stream::{Offered, Stream, Which},
};
use crate::{
    mirror::{Options, Screen, Shows, video},
    pairing::hap::random,
    play::Trace,
};

const WEBRTC: &str = "urn:x-cast:com.google.cast.webrtc";

/// How far behind the receiver shows it, unless asked otherwise: what
/// Google's senders ask, enough for a lost packet to be asked for and
/// come over Wi-Fi.
const LEAD: Duration = Duration::from_millis(400);
/// A still picture is sent again this often (as Chrome does): some
/// receivers take a picture that never comes for one that's lost.
const AGAIN: Duration = Duration::from_secs(1);

/// The clocks the streams are counted on, ticks a second.
const PICTURES: u32 = 90_000;
const SOUND: u32 = 48_000;
/// What's offered at most: what every receiver with a screen decodes,
/// and the bits a home's Wi-Fi carries beside everything else.
const LARGEST: (u32, u32) = (1920, 1080);
const FASTEST: u32 = 60;
const BITS: u32 = 10_000_000;
/// The sound's (Opus, stereo), and the fewest it's worth hearing at.
const SOUND_BITS: u32 = 192_000;
const LEAST_SOUND: u32 = 32_000;
/// The picture's fewest: a receiver that says less doesn't mean it.
const LEAST_BITS: u32 = 300_000;
/// Sound this far from where it should be (in ticks) wasn't captured
/// for a while: the rest goes where it belongs.
const GAP: i64 = SOUND as i64 / 10;

/// The offer: each stream's place in the answer is its index.
fn offer(picture: &Offered, sound: Option<&Offered>, lead: Duration) -> Value {
    let hex = |b: &[u8; 16]| b.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let stream = |index: usize, o: &Offered, more: Value| {
        let mut s = json!({
            "index": index,
            "rtpProfile": "cast",
            "rtpPayloadType": o.kind,
            "ssrc": o.source,
            "targetDelay": lead.as_millis() as u64,
            "aesKey": hex(&o.keys.key),
            "aesIvMask": hex(&o.keys.mask),
            "timeBase": format!("1/{}", o.rate),
            "receiverRtcpEventLog": false,
        });
        if let (Value::Object(s), Value::Object(more)) = (&mut s, more) {
            s.extend(more);
        }
        s
    };
    let mut streams = vec![stream(
        0,
        picture,
        json!({
            "type": "video_source",
            "codecName": "h264",
            "channels": 1,
            "maxFrameRate": format!("{}/1000", FASTEST * 1000),
            "maxBitRate": BITS,
            "profile": "high",
            "level": "4.2",
            "protection": "",
            "errorRecoveryMode": "castv2",
            "resolutions": [{ "width": LARGEST.0, "height": LARGEST.1 }],
        }),
    )];
    streams.extend(sound.map(|s| stream(1, s, json!({ "type": "audio_source", "codecName": "opus", "channels": 2, "bitRate": SOUND_BITS }))));
    json!({ "type": "OFFER", "offer": { "castMode": "mirroring", "supportedStreams": streams } })
}

/// The answer to it.
#[derive(Debug, PartialEq)]
struct Taken {
    port: u16,
    /// The sound, if it takes any: its bits a second.
    sound: Option<u32>,
    /// The longest it holds what it's sent before it shows it, where it
    /// says.
    lead: Option<Duration>,
    screen: Screen,
}

/// A rate as it's written: "60", "60000/1001", or a number.
fn rate(v: &Value) -> Option<f64> {
    let n = match v.as_str() {
        Some(s) => match s.split_once('/') {
            Some((a, b)) => a.trim().parse::<f64>().ok()? / b.trim().parse::<f64>().ok()?,
            None => s.trim().parse().ok()?,
        },
        None => v.as_f64()?,
    };
    (n.is_finite() && n > 0.0).then_some(n)
}

fn taken(said: &Value) -> Result<Taken, Error> {
    if said["result"].as_str() != Some("ok") {
        let why = said["error"]["description"].as_str().map(str::to_owned).or_else(|| said["error"]["code"].as_i64().map(|c| format!("error {c}")));
        return Err(Error::Refused("the screen", why.unwrap_or_default()));
    }
    let a = &said["answer"];
    let port = a["udpPort"].as_u64().and_then(|p| u16::try_from(p).ok()).filter(|p| *p > 0).ok_or(Error::Unexpected("no port to send to"))?;
    let has = |n: u64| a["sendIndexes"].as_array().is_some_and(|i| i.iter().any(|i| i.as_u64() == Some(n)));
    if !has(0) {
        return Err(Error::Refused("the screen", "it takes no H.264 picture".into()));
    }
    let (video, display) = (&a["constraints"]["video"], &a["display"]);
    let number = |v: &Value| v.as_u64().and_then(|n| u32::try_from(n).ok()).filter(|n| *n > 0);
    // The smallest of what's offered, what it decodes and what it shows.
    let least = |side: &str, offered: u32| [number(&video["maxDimensions"][side]), number(&display["dimensions"][side])].into_iter().flatten().fold(offered, u32::min).max(2);
    let (width, height) = (least("width", LARGEST.0), least("height", LARGEST.1));
    // (Thirty a second where it doesn't say, as Google's assume.)
    let fps = rate(&video["maxDimensions"]["frameRate"]).unwrap_or(30.0);
    let fps = rate(&video["maxPixelsPerSecond"]).map_or(fps, |p| fps.min(p / f64::from(width) / f64::from(height)));
    // It wants every picture in its screen's shape, unless it says that
    // it fits others itself. (One that says nothing may stretch them: it
    // gets a television's.)
    let shape = (display["scaling"].as_str() != Some("receiver")).then(|| {
        let said = display["aspectRatio"].as_str().and_then(|r| r.split_once(':')).and_then(|(w, h)| Some((w.trim().parse().ok()?, h.trim().parse().ok()?)));
        said.filter(|(w, h)| *w > 0 && *h > 0).or(number(&display["dimensions"]["width"]).zip(number(&display["dimensions"]["height"]))).unwrap_or((16, 9))
    });
    let screen =
        Screen { width, height, largest: (width, height), fps: (fps.round() as u32).clamp(1, FASTEST), shape, bits: Some(number(&video["maxBitRate"]).map_or(BITS, |b| b.clamp(LEAST_BITS, BITS))) };
    let audio = &a["constraints"]["audio"];
    let sound = has(1).then(|| number(&audio["maxBitRate"]).map_or(SOUND_BITS, |b| b.min(SOUND_BITS))).filter(|b| *b >= LEAST_SOUND);
    let lead = [&video["maxDelay"], &audio["maxDelay"]].into_iter().filter_map(number).min().map(|ms| Duration::from_millis(ms.into()));
    Ok(Taken { port, sound, lead, screen })
}

struct Shared {
    /// The app that shows it, once it runs.
    app: OnceLock<App>,
    ended: Mutex<Option<String>>,
    changed: Condvar,
    stop: AtomicBool,
    /// It ended at the receiver: what runs there now isn't this one's.
    left: AtomicBool,
    trace: Option<Trace>,
    on_end: Option<Arc<dyn Fn() + Send + Sync>>,
    volume: Mutex<Volume>,
}

/// The volume keys move the receiver's volume by as much as they move
/// this computer's. It's never set to the computer's: a television's
/// own, and what a person can bear of it, isn't a laptop's.
struct Volume {
    /// This computer's, as last told (0: silent).
    ours: f32,
    /// The receiver's as last said, or set from here (then what it says
    /// meanwhile is older).
    theirs: f32,
    set: Option<Instant>,
    /// It can't be set (a television that leaves it to its remote).
    fixed: bool,
    /// What it's to be told and hasn't been, and whether a thread is at
    /// that.
    due: Map<String, Value>,
    sending: bool,
}

impl Volume {
    /// What the receiver says of its own.
    fn said(&mut self, v: &Value) {
        self.fixed = v["controlType"].as_str() == Some("fixed");
        if let Some(level) = v["level"].as_f64().filter(|_| self.set.is_none_or(|s| s.elapsed() > Duration::from_secs(1))) {
            self.theirs = level as f32;
        }
    }

    /// The computer's is `level` now: what to tell the receiver.
    fn moved(&mut self, level: f32) -> Option<(&'static str, Value)> {
        let was = std::mem::replace(&mut self.ours, level);
        if self.fixed || was == level {
            return None;
        }
        if was <= 0.0 || level <= 0.0 {
            return Some(("muted", json!(level <= 0.0)));
        }
        self.theirs = (self.theirs + level - was).clamp(0.0, 1.0);
        self.set = Some(Instant::now());
        Some(("level", json!(self.theirs)))
    }
}

impl Shared {
    fn end(&self, why: &str) {
        let mut ended = self.ended.lock().unwrap();
        if ended.is_some() || self.stop.load(Relaxed) {
            return;
        }
        *ended = Some(why.to_owned());
        self.changed.notify_all();
        drop(ended);
        if let Some(trace) = &self.trace {
            trace(&format!("ended: {why}"));
        }
        if let Some(f) = &self.on_end {
            f();
        }
    }

    fn heard(&self, said: Option<(&str, &Value)>) {
        let left = |why: &str| {
            self.left.store(true, Relaxed);
            self.end(why);
        };
        let Some((from, said)) = said else { return left("the receiver can't be reached: the connection was lost") };
        let app = self.app.get();
        match said["type"].as_str().unwrap_or_default() {
            "RECEIVER_STATUS" => {
                self.volume.lock().unwrap().said(&said["status"]["volume"]);
                if app.is_some_and(|app| !app.runs(&said["status"])) {
                    left("the receiver went on to something else");
                }
            }
            "CLOSE" if app.is_some_and(|app| app.name == from) => left("it was stopped at the receiver"),
            _ => {}
        }
    }
}

/// The pictures' side: what's known of the stream so far.
#[derive(Default)]
struct Pictures {
    /// The parameter sets, put before a key frame that has none.
    sets: Vec<u8>,
    shown: bool,
    /// The last one's time (they only go forward).
    last: Option<Duration>,
}

/// The sound's: what's short of a packet, and where it goes.
struct Sound {
    coder: Live,
    held: Vec<f32>,
    /// The first held sample's time, on the stream's clock (whole: it's
    /// cut to 32 bits as it's sent).
    next: Option<i64>,
    /// How far the capture is from that, smoothed (its clock isn't quite
    /// this computer's).
    off: f64,
}

/// A screen shown on a Chromecast, until dropped.
pub struct Mirror {
    shared: Arc<Shared>,
    channel: Arc<Channel>,
    app: App,
    stream: Stream,
    screen: Screen,
    lead: Duration,
    /// Where both streams' clocks begin.
    base: Instant,
    pictures: Mutex<Pictures>,
    sound: Option<Mutex<Sound>>,
}

impl Mirror {
    /// Have the receiver at `at` ready to show a screen. Blocks: off a
    /// looper.
    pub fn begin(at: SocketAddr, options: &Options) -> Result<Mirror, Error> {
        let shared = Arc::new(Shared {
            app: OnceLock::new(),
            ended: Mutex::new(None),
            changed: Condvar::new(),
            stop: AtomicBool::new(false),
            left: AtomicBool::new(false),
            trace: options.trace.clone(),
            on_end: options.ended.clone(),
            volume: Mutex::new(Volume { ours: options.volume, theirs: 0.5, set: None, fixed: false, due: Map::new(), sending: false }),
        });
        let channel = Arc::new({
            let shared = shared.clone();
            Channel::open(at, options.wait, options.trace.clone(), Box::new(move |said| shared.heard(said)))?
        });
        let app = App::start(&channel, SCREEN, options.wait)?;
        let _ = shared.app.set(app.clone());
        // (Whatever goes wrong from here on takes the app down again.)
        let begun = (|| {
            let mut lead = options.lead.unwrap_or(LEAD);
            // (Sources as Google's senders number them: sound's lower.)
            let n = u32::from_be_bytes(random::<4>()) % 499_999;
            let offered = |source: u32, kind: u8, rate: u32| Offered { source, kind, rate, keys: Keys { key: random(), mask: random() } };
            let (picture, sound) = (offered(500_001 + n, 101, PICTURES), options.sound.then(|| offered(1 + n, 96, SOUND)));
            let ask = |lead: Duration| taken(&channel.ask(&app.name, WEBRTC, "seqNum", offer(&picture, sound.as_ref(), lead), options.wait)?);
            let mut taken = ask(lead)?;
            // (One that holds less than was asked is offered what it
            // holds: it goes by the offer it took.)
            if let Some(most) = taken.lead.filter(|most| *most < lead) {
                lead = most;
                taken = ask(lead)?;
            }
            let sound = sound.filter(|_| taken.sound.is_some());
            let coder = match taken.sound {
                Some(bits) => Some(Live::new(bits as i32).map_err(|_| Error::Unexpected("no Opus here"))?),
                None => None,
            };
            let news = {
                let (shared, ready) = (shared.clone(), options.ready.clone());
                Box::new(move |over: Option<&str>| match (over, &ready) {
                    (Some(why), _) => shared.end(&format!("the receiver can't be reached: {why}")),
                    (None, Some(ready)) => ready(),
                    (None, None) => {}
                })
            };
            // (Its address whole: a link-local one has its network in it.)
            let mut to = at;
            to.set_port(taken.port);
            let stream = Stream::open(to, picture, taken.screen.bits.unwrap_or(BITS), sound, lead, news).map_err(|e| Error::Unreachable(e.to_string()))?;
            Ok((stream, taken.screen, lead, coder))
        })();
        let (stream, screen, lead, coder) = match begun {
            Ok(begun) => begun,
            Err(e) => {
                shared.stop.store(true, Relaxed);
                if app.joined {
                    // (Another's screen is on it still, and stays there.)
                    return Err(match e {
                        Error::Silent => Error::Refused("the screen", "it's showing another sender's".into()),
                        e => e,
                    });
                }
                app.stop(&channel);
                return Err(e);
            }
        };
        // (Before anything it's given was captured.)
        let base = Instant::now().checked_sub(Duration::from_secs(60)).unwrap_or_else(Instant::now);
        let sound = coder.map(|coder| Mutex::new(Sound { coder, held: Vec::new(), next: None, off: 0.0 }));
        Ok(Mirror { shared, channel, app, stream, screen, lead, base, pictures: Mutex::default(), sound })
    }

    /// Wait for it to end, `wait` at most: why, if it has.
    pub fn wait_ended(&self, wait: Duration) -> Option<String> {
        let ended = self.shared.ended.lock().unwrap();
        self.shared.changed.wait_timeout_while(ended, wait, |e| e.is_none()).unwrap().0.clone()
    }
}

/// `d` in ticks of a clock of `rate`.
fn ticks(d: Duration, rate: u32) -> i64 {
    (d.as_nanos() * u128::from(rate) / 1_000_000_000) as i64
}

impl Sound {
    /// Samples captured `at` (since the streams' beginning): each whole
    /// packet of them, with its time on the stream's clock and when it
    /// was captured.
    fn push(&mut self, samples: &[i16], at: Duration, mut packet: impl FnMut(Vec<u8>, i64, Duration)) {
        let came = ticks(at, SOUND);
        let there = self.next.map(|next| next + self.held.len() as i64 / 2);
        match there.map(|there| came - there) {
            // On its way: its clock follows the capture's, slowly.
            Some(off) if off.abs() < GAP => self.off += (off as f64 - self.off) / 256.0,
            // Behind where it should be already: only the clock can say so.
            Some(off) if off < 0 => self.off = off as f64,
            _ => {
                self.held.clear();
                (self.next, self.off) = (Some(came), 0.0);
            }
        }
        self.held.extend(samples.iter().map(|s| f32::from(*s) / 32_768.0));
        let Some(next) = self.next.as_mut() else { return };
        let mut done = 0;
        while let Some(frame) = self.held.get(done..done + Live::FRAME * 2) {
            let captured = Duration::from_secs_f64(((*next as f64 + self.off) / f64::from(SOUND)).max(0.0));
            if let Ok(coded) = self.coder.frame(frame) {
                packet(coded, *next, captured);
            }
            *next += Live::FRAME as i64;
            done += Live::FRAME * 2;
        }
        self.held.drain(..done);
    }
}

impl Shows for Mirror {
    fn screen(&self) -> Screen {
        self.screen
    }

    fn lead(&self) -> Duration {
        self.lead
    }

    fn sounds(&self) -> Option<u32> {
        self.sound.is_some().then_some(SOUND)
    }

    fn set_volume(&self, level: f32) {
        {
            let mut volume = self.shared.volume.lock().unwrap();
            let Some((what, value)) = volume.moved(level) else { return };
            volume.due.insert(what.to_owned(), value);
            if std::mem::replace(&mut volume.sending, true) {
                return;
            }
        }
        // (The receiver may be slow to take it, and whoever tells of the
        // volume holds the sound meanwhile.)
        let (shared, channel) = (self.shared.clone(), self.channel.clone());
        let send = move || {
            loop {
                let due = {
                    let mut volume = shared.volume.lock().unwrap();
                    volume.sending = !volume.due.is_empty();
                    std::mem::take(&mut volume.due)
                };
                if due.is_empty() {
                    return;
                }
                // (One at a time: a receiver may heed only one of two.)
                for one in due {
                    let _ = channel.tell(RECEIVER, RECEIVERS, json!({ "type": "SET_VOLUME", "volume": Map::from_iter([one]) }));
                }
            }
        };
        if std::thread::Builder::new().name("cast-volume".into()).spawn(send).is_err() {
            self.shared.volume.lock().unwrap().sending = false;
        }
    }

    fn room(&self, at: Instant) -> bool {
        self.stream.room(Which::Picture, at)
    }

    fn wants_key(&self) -> bool {
        self.stream.wants_key()
    }

    fn again(&self) -> Option<Duration> {
        Some(AGAIN)
    }

    fn show(&self, annex_b: &[u8], key: bool, _size: (u32, u32), captured: Instant) -> Result<(), String> {
        if let Some(why) = self.ended() {
            return Err(why);
        }
        let mut p = self.pictures.lock().unwrap();
        if !p.shown && !key {
            return Ok(());
        }
        let sets: Vec<&[u8]> = if key { video::units(annex_b).into_iter().filter(|u| matches!(u[0] & 0x1f, 7 | 8)).collect() } else { Vec::new() };
        let coded = if key && sets.is_empty() {
            [p.sets.as_slice(), annex_b].concat()
        } else {
            if key {
                p.sets = sets.iter().flat_map(|u| [&[0, 0, 0, 1], *u].concat()).collect();
            }
            annex_b.to_vec()
        };
        let at = captured.saturating_duration_since(self.base).max(p.last.map_or(Duration::ZERO, |l| l + Duration::from_millis(1)));
        p.last = Some(at);
        p.shown |= self.stream.send(Which::Picture, key, self.base + at, ticks(at, PICTURES) as u32, coded);
        Ok(())
    }

    fn sound(&self, samples: &[i16], captured: Instant) {
        let Some(sound) = &self.sound else { return };
        sound.lock().unwrap().push(samples, captured.saturating_duration_since(self.base), |coded, time, at| {
            let at = self.base + at;
            // (Late already, more of it wouldn't be heard either.)
            if self.stream.room(Which::Sound, at) {
                self.stream.send(Which::Sound, true, at, time as u32, coded);
            }
        });
    }

    fn ended(&self) -> Option<String> {
        self.shared.ended.lock().unwrap().clone()
    }
}

impl Drop for Mirror {
    fn drop(&mut self) {
        self.shared.stop.store(true, Relaxed);
        if !self.shared.left.load(Relaxed) {
            self.app.stop(&self.channel);
        }
        self.channel.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offered(source: u32) -> Offered {
        Offered { source, kind: 101, rate: PICTURES, keys: Keys { key: [0xab; 16], mask: [1; 16] } }
    }

    #[test]
    fn an_answer_says_what_it_takes() {
        let said = json!({ "type": "ANSWER", "seqNum": 3, "result": "ok", "answer": {
            "udpPort": 50_691, "sendIndexes": [0, 1], "ssrcs": [2, 3],
            "constraints": {
                "audio": { "maxSampleRate": 48000, "maxChannels": 2, "maxBitRate": 256_000 },
                "video": { "maxPixelsPerSecond": 62_208_000, "maxDimensions": { "width": 1920, "height": 1080, "frameRate": "60" }, "maxBitRate": 6_000_000 },
            },
            "display": { "dimensions": { "width": 1920, "height": 1080, "frameRate": "60" }, "aspectRatio": "16:9", "scaling": "sender" },
        } });
        let screen = Screen { width: 1920, height: 1080, largest: (1920, 1080), fps: 30, shape: Some((16, 9)), bits: Some(6_000_000) };
        assert_eq!(taken(&said), Ok(Taken { port: 50_691, sound: Some(SOUND_BITS), lead: None, screen }));
        // One that says nothing of its screen: full HD, thirty a second,
        // in a television's shape.
        let least = json!({ "result": "ok", "answer": { "udpPort": 2000, "sendIndexes": [0], "ssrcs": [2] } });
        assert_eq!(taken(&least), Ok(Taken { port: 2000, sound: None, lead: None, screen: Screen { bits: Some(BITS), ..screen } }));
        // Bits that can't be meant.
        let none = json!({ "result": "ok", "answer": { "udpPort": 2000, "sendIndexes": [0], "constraints": { "video": { "maxBitRate": 1 } } } });
        assert_eq!(taken(&none).unwrap().screen.bits, Some(LEAST_BITS));
        // A smaller one, that puts its own bars around what it's given.
        let hub = json!({ "result": "ok", "answer": { "udpPort": 2000, "sendIndexes": [0, 1],
            "constraints": { "video": { "maxDimensions": { "width": 1280, "height": 720, "frameRate": "60000/1001" }, "maxBitRate": 90_000_000 } },
            "display": { "dimensions": { "width": 1024, "height": 600 }, "scaling": "receiver" } } });
        assert_eq!(taken(&hub).unwrap().screen, Screen { width: 1024, height: 600, largest: (1024, 600), fps: 60, shape: None, bits: Some(BITS) });
        for (bad, why) in [
            (json!({ "result": "error", "error": { "code": 101, "description": "no codec" } }), "the receiver refused the screen (no codec)"),
            (json!({ "result": "ok", "answer": { "udpPort": 0, "sendIndexes": [0] } }), "the receiver answered with something unexpected (no port to send to)"),
            (json!({ "result": "ok", "answer": { "udpPort": 9, "sendIndexes": [1] } }), "the receiver refused the screen (it takes no H.264 picture)"),
        ] {
            assert_eq!(taken(&bad).unwrap_err().to_string(), why);
        }
    }

    #[test]
    fn an_offer() {
        let o = offer(&offered(600_000), Some(&Offered { source: 9, kind: 96, rate: SOUND, ..offered(9) }), LEAD);
        let streams = o["offer"]["supportedStreams"].as_array().unwrap();
        assert_eq!((streams.len(), &streams[0]["aesKey"], &streams[0]["timeBase"], &streams[1]["timeBase"]), (2, &json!("ab".repeat(16)), &json!("1/90000"), &json!("1/48000")));
        assert_eq!(offer(&offered(1), None, LEAD)["offer"]["supportedStreams"].as_array().unwrap().len(), 1);
    }

    /// The volume keys move the receiver's by the same step, from where
    /// it is.
    #[test]
    fn the_volume_moves_by_as_much() {
        let mut v = Volume { ours: 0.8, theirs: 0.5, set: None, fixed: false, due: Map::new(), sending: false };
        v.said(&json!({ "controlType": "attenuation", "level": 0.2, "muted": false }));
        let level = |v: Option<(&str, Value)>| v.filter(|v| v.0 == "level").and_then(|v| v.1.as_f64()).map(|l| (l * 100.0).round() as i32);
        assert_eq!(level(v.moved(0.85)), Some(25));
        // (What it says of before that is older.)
        v.said(&json!({ "level": 0.2 }));
        assert_eq!(level(v.moved(0.9)), Some(30));
        assert_eq!(v.moved(0.9), None);
        assert_eq!(v.moved(0.0), Some(("muted", json!(true))));
        assert_eq!(v.moved(0.9), Some(("muted", json!(false))));
        assert_eq!(level(v.moved(0.1)), Some(0));
        v.said(&json!({ "controlType": "fixed" }));
        assert_eq!(v.moved(0.5), None);
    }

    /// Sound in whole packets, one after another, whatever it comes in;
    /// its clock follows a capture a little fast; a gap is left a gap.
    #[test]
    fn sound_goes_where_it_was_captured() {
        let mut s = Sound { coder: Live::new(SOUND_BITS as i32).unwrap(), held: Vec::new(), next: None, off: 0.0 };
        let mut got: Vec<(i64, f64)> = Vec::new();
        let second = Duration::from_secs(1);
        for n in 0..1000u32 {
            // 1024 at a time, by a clock 200 parts in a million fast.
            let at = second + Duration::from_secs_f64(f64::from(n) * 1024.0 / 48_000.0 / 1.0002);
            s.push(&[0; 2048], at, |coded, time, at| {
                assert!(!coded.is_empty());
                got.push((time, at.as_secs_f64()));
            });
        }
        assert_eq!((got.len(), got[0].0), (1_024_000 / 480, 48_000));
        assert!(got.windows(2).all(|w| w[1].0 - w[0].0 == 480));
        // (21 s in, 4.3 ms ahead of it by then: known to within one.)
        let (time, at) = *got.last().unwrap();
        let ahead = (time as f64 / 48_000.0 - at) * 1000.0;
        assert!((3.0..4.5).contains(&ahead), "{ahead}");
        got.clear();
        s.push(&[0; 2048], Duration::from_secs(60), |_, time, at| got.push((time, at.as_secs_f64())));
        assert_eq!(got, [(2_880_000, 60.0), (2_880_480, 60.01)]);
    }

    /// A picture of a test's own: a grey ground, and a white square that
    /// has moved `n` times.
    fn drawn(w: u32, h: u32, n: u32) -> Vec<u8> {
        let side = 64;
        let at = (n * 24) % (w - side);
        (0..h).flat_map(|y| (0..w).flat_map(move |x| [if (at..at + side).contains(&x) && (100..100 + side).contains(&y) { 235u8 } else { 90 }; 4])).collect()
    }

    /// Shown for `pictures`, 33 ms apart, with a tone beside them; what
    /// the encoder made of each kept.
    fn shown(mirror: &Mirror, pictures: u32) {
        shown_or_ended(mirror, pictures);
        assert_eq!(mirror.ended(), None);
    }

    /// The same, of one that may end meanwhile.
    fn shown_or_ended(mirror: &Mirror, pictures: u32) {
        let screen = mirror.screen();
        let mut coder = olo_video::H264::new(640, 360, screen.fps).unwrap();
        let began = Instant::now();
        let mut sounds = 0u32;
        for n in 0..pictures {
            let due = began + Duration::from_millis(33) * n;
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
            let tone = |i: u32| ((f64::from(i) * 440.0 * std::f64::consts::TAU / 48_000.0).sin() * 12_000.0) as i16;
            let samples: Vec<i16> = (sounds..sounds + 1584).flat_map(|i| [tone(i); 2]).collect();
            mirror.sound(&samples, began + Duration::from_secs_f64(f64::from(sounds) / 48_000.0));
            sounds += 1584;
            if !mirror.room(due) {
                continue;
            }
            if mirror.wants_key() {
                coder.key_next();
            }
            let (coded, key) = coder.encode(&drawn(640, 360, n), 640 * 4, olo_video::Order::Bgra).unwrap();
            if mirror.show(&coded, key, (640, 360), due).is_err() {
                return;
            }
        }
    }

    use crate::cast::fake::{self, Tv, streams::Shown};

    fn until(what: &str, mut is: impl FnMut() -> bool) {
        let by = Instant::now() + Duration::from_secs(10);
        while !is() {
            assert!(Instant::now() < by, "never: {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// A screen and its sound shown on a receiver that loses one packet
    /// in ten and lost its picture once: every frame gets there, in
    /// order, and decodes to what was drawn and heard, both on this
    /// computer's clock.
    #[test]
    fn a_screen_gets_there_whole_over_a_bad_network() {
        let shown_there: Arc<Mutex<Shown>> = Arc::new(Mutex::new(Shown { loses: 10, slow: Duration::from_millis(3), ..Shown::default() }));
        let tv = Arc::new(Mutex::new(Tv { shown: shown_there.clone(), ..Tv::default() }));
        let mirror = Mirror::begin(fake::serve(tv.clone()), &Options { volume: 0.5, ..Options::default() }).unwrap();
        assert_eq!((mirror.screen().fps, mirror.screen().shape, mirror.sounds(), mirror.lead()), (30, Some((16, 9)), Some(48_000), LEAD));
        shown(&mirror, 30);
        shown_there.lock().unwrap().wants_key = true;
        until("a key frame wanted", || mirror.wants_key());
        shown(&mirror, 30);
        // (All of it said to be there: nothing is left to send.)
        until("the last frames", || {
            let s = shown_there.lock().unwrap();
            s.pictures.len() >= 40 && s.sounds.len() >= 190 && mirror.room(Instant::now())
        });
        let level = |tv: &Mutex<Tv>| (tv.lock().unwrap().volume.0 * 100.0).round();
        mirror.set_volume(0.6);
        until("its volume moved by as much", || level(&tv) == 50.0);
        drop(mirror);
        let asked = fake::asked(&tv);
        assert_eq!(asked[..2], ["LAUNCH 0F5096E8", "OFFER"]);
        assert_eq!((asked.len(), asked[3..].join(" ")), (5, "STOP CLOSE".into()));

        let s = shown_there.lock().unwrap();
        assert!(s.lost > 10, "{} of {} lost", s.lost, s.packets);
        assert!(s.twice < s.lost, "{} came twice", s.twice);
        assert_eq!(s.pictures.iter().map(|p| p.0).take(1).collect::<Vec<_>>(), [true]);
        let keys = s.pictures.iter().skip(1).filter(|p| p.0).count();
        assert!((1..=2).contains(&keys), "{keys} key frames after the first");
        let mut decoder = openh264::decoder::Decoder::new().unwrap();
        for (n, (.., coded, _)) in s.pictures.iter().enumerate() {
            use openh264::formats::YUVSource as _;
            let yuv = decoder.decode(coded).unwrap().unwrap_or_else(|| panic!("picture {n} of {}", s.pictures.len()));
            assert_eq!(yuv.dimensions(), (640, 360));
            // The square is where it was drawn at some moment, whole.
            let row = &yuv.y()[130 * yuv.strides().0..][..640];
            let white = row.iter().filter(|y| **y > 180).count();
            assert!((62..=66).contains(&white), "picture {n}: {white}");
        }
        // Sound without a gap, a tone still.
        assert!(s.sounds.windows(2).filter(|w| w[1].0.wrapping_sub(w[0].0) != 480).count() <= 1);
        let mut decoder = opus_decoder::OpusDecoder::new(48_000, 2).unwrap();
        let mut heard: Vec<f32> = Vec::new();
        for (_, packet) in s.sounds.iter().take(90) {
            let mut out = vec![0f32; 5760 * 2];
            let n = decoder.decode_float(packet, &mut out, false).unwrap();
            assert_eq!(n, 480);
            heard.extend(out[..n * 2].iter().step_by(2));
        }
        let crossings = heard[4800..43_200].windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
        let loudest = heard[4800..43_200].iter().fold(0f32, |m, s| m.max(s.abs()));
        assert!((351..=353).contains(&crossings) && (0.33..0.4).contains(&loudest), "{crossings} {loudest}");
        // Both clocks say the same moment, to a few milliseconds.
        let moment = |(ntp, time): (u64, u32), rate: f64, of: u32| (ntp as f64 / 4_294_967_296.0) - f64::from(time.wrapping_sub(of) as i32) / rate;
        let clocks: Vec<_> = s.clocks.values().copied().collect();
        let (sound, picture) = (moment(clocks[0], 48_000.0, s.sounds[0].0), moment(clocks[1], 90_000.0, s.pictures[0].1));
        assert!((sound - picture).abs() < 0.005, "{sound} {picture}");
    }

    /// A receiver that answers nothing more: no room for pictures at
    /// first, which is all that's known of it.
    #[test]
    fn no_room_while_it_says_nothing() {
        let shown_there: Arc<Mutex<Shown>> = Arc::new(Mutex::new(Shown { silent: true, ..Shown::default() }));
        let tv = Arc::new(Mutex::new(Tv { shown: shown_there.clone(), ..Tv::default() }));
        let ready = Arc::new(AtomicBool::new(false));
        let told = ready.clone();
        let options = Options { sound: false, ready: Some(Arc::new(move || told.store(true, Relaxed))), ..Options::default() };
        let mirror = Mirror::begin(fake::serve(tv), &options).unwrap();
        assert_eq!(mirror.sounds(), None);
        shown(&mirror, 20);
        assert!(!mirror.room(Instant::now()) && !ready.load(Relaxed));
        assert!(shown_there.lock().unwrap().pictures.len() < 6);
        shown_there.lock().unwrap().silent = false;
        until("room again", || ready.load(Relaxed) && mirror.room(Instant::now()));
    }

    /// It goes on saying how far it is, and takes no more pictures: not
    /// shown for ever as a picture that stands still. It hears its first
    /// clock late, and catches up well before a picture's time.
    #[test]
    fn a_picture_that_stops_is_said_to() {
        let shown_there: Arc<Mutex<Shown>> = Arc::new(Mutex::new(Shown { loses_reports: 2, ..Shown::default() }));
        let tv = Arc::new(Mutex::new(Tv { shown: shown_there.clone(), ..Tv::default() }));
        let mirror = Mirror::begin(fake::serve(tv.clone()), &Options::default()).unwrap();
        let began = Instant::now();
        shown(&mirror, 5);
        until("a picture", || !shown_there.lock().unwrap().pictures.is_empty());
        {
            // (Two streams' first two lost: 100 ms, not a second.)
            let s = shown_there.lock().unwrap();
            assert!(s.reports >= 5 && s.pictures[0].3 - began < Duration::from_millis(450), "{} reports, {:?}", s.reports, s.pictures[0].3 - began);
        }
        shown_there.lock().unwrap().stuck = true;
        let mut ended = None;
        for _ in 0..12 {
            // (The sound is taken all the while.)
            shown_or_ended(&mirror, 15);
            ended = mirror.ended();
            if ended.is_some() {
                break;
            }
        }
        assert_eq!(ended.as_deref(), Some("the receiver can't be reached: the receiver stopped taking the picture"));
    }

    /// What the receiver says it takes is what it's sent: no more bits a
    /// second, sound within its own, shown no later than it can hold.
    #[test]
    fn within_what_it_takes() {
        let shown_there: Arc<Mutex<Shown>> = Arc::default();
        let takes = json!({ "constraints": {
            "video": { "maxDimensions": { "width": 1280, "height": 720, "frameRate": "30" }, "maxBitRate": 1_000_000, "maxDelay": 1500 },
            "audio": { "maxBitRate": 64_000, "maxSampleRate": 48_000, "maxChannels": 2, "maxDelay": 250 },
        } });
        let tv = Arc::new(Mutex::new(Tv { shown: shown_there.clone(), takes, ..Tv::default() }));
        let mirror = Mirror::begin(fake::serve(tv.clone()), &Options::default()).unwrap();
        assert_eq!((mirror.lead(), mirror.screen().bits), (Duration::from_millis(250), Some(1_000_000)));
        assert_eq!(tv.lock().unwrap().asked, ["LAUNCH 0F5096E8", "OFFER", "OFFER"]);
        // Pictures of 12 KB, 30 a second: near three times what it takes.
        let (began, picture) = (Instant::now(), vec![7u8; 12_000]);
        let mut samples = 0u32;
        while began.elapsed() < Duration::from_secs(2) {
            let now = Instant::now();
            if mirror.room(now) {
                mirror.show(&picture, true, (1280, 720), now).unwrap();
            }
            mirror.sound(&(0..1584 * 2).map(|i| ((i * 7919) % 9000) as i16).collect::<Vec<_>>(), began + Duration::from_secs_f64(f64::from(samples) / 48_000.0));
            samples += 1584;
            std::thread::sleep(Duration::from_millis(33));
        }
        let took = began.elapsed().as_secs_f64();
        until("the sound", || shown_there.lock().unwrap().sounds.len() > 100);
        let s = shown_there.lock().unwrap();
        let bits = |bytes: usize| bytes as f64 * 8.0;
        // (A quarter of a second's worth and one more may be ahead.)
        let pictures = bits(s.pictures.iter().map(|p| p.2.len()).sum());
        assert!((600_000.0..1_000_000.0 * (took + 0.25) + bits(12_000)).contains(&pictures), "{pictures} bits of pictures in {took} s");
        let sound = bits(s.sounds.iter().map(|s| s.1.len()).sum()) / (s.sounds.len() as f64 / 100.0);
        assert!(sound < 80_000.0, "{sound} bits of sound a second");
    }

    /// Another sender's screen is on it, and it has no answer for this
    /// one: that one isn't stopped.
    #[test]
    fn anothers_screen_stays() {
        let tv = Arc::new(Mutex::new(Tv { busy: true, ..Tv::default() }));
        let refused = Mirror::begin(fake::serve(tv.clone()), &Options { wait: Duration::from_millis(700), ..Options::default() });
        assert_eq!(refused.err().unwrap().to_string(), "the receiver refused the screen (it's showing another sender's)");
        assert_eq!(fake::asked(&tv), ["LAUNCH 0F5096E8", "OFFER", "CLOSE"]);
    }

    /// Refused, or stopped by another sender: said, with why.
    #[test]
    fn refused_or_taken_over() {
        let begin = |tv: Tv| {
            let tv = Arc::new(Mutex::new(tv));
            let at = fake::serve(tv.clone());
            (Mirror::begin(at, &Options::default()), tv, at)
        };
        let (refused, tv, _) = begin(Tv { takes: Value::Null, ..Tv::default() });
        assert_eq!(refused.err().unwrap().to_string(), "the receiver refused the screen (nothing here is taken)");
        assert_eq!(fake::asked(&tv), ["LAUNCH 0F5096E8", "OFFER", "STOP", "CLOSE"]);
        let (refused, ..) = begin(Tv { without: Some(SCREEN.into()), ..Tv::default() });
        assert_eq!(refused.err().unwrap(), Error::Refused("to start", "not_found".into()));
        let (mirror, tv, at) = begin(Tv::default());
        let mirror = mirror.unwrap();
        assert_eq!(mirror.wait_ended(Duration::from_millis(50)), None);
        // (Another sender starts an app on it: everyone is told.)
        let other = Channel::open(at, Duration::from_secs(5), None, Box::new(|_| {})).unwrap();
        App::start(&other, super::super::PLAYER, Duration::from_secs(5)).unwrap();
        assert_eq!(mirror.wait_ended(Duration::from_secs(5)).as_deref(), Some("the receiver went on to something else"));
        assert!(mirror.show(&[], true, (2, 2), Instant::now()).is_err());
        // What's there now isn't this one's to stop.
        drop(mirror);
        let asked = fake::asked(&tv);
        assert!(asked.len() >= 4 && !asked.iter().any(|a| a.starts_with("STOP")), "{asked:?}");
    }

    /// A volume moved faster than the receiver is told: it ends where the
    /// last move left it, heard again if it was silent on the way.
    #[test]
    fn the_volumes_last_word_gets_there() {
        let tv = Arc::new(Mutex::new(Tv::default()));
        let mirror = Mirror::begin(fake::serve(tv.clone()), &Options { volume: 0.5, ..Options::default() }).unwrap();
        for n in 0..200 {
            mirror.set_volume(if n == 100 { 0.0 } else { 0.5 + f32::from(n as u8 % 10) / 100.0 });
        }
        mirror.set_volume(0.7);
        let last = mirror.shared.volume.lock().unwrap().theirs;
        until("its volume", || {
            let (level, muted) = tv.lock().unwrap().volume;
            (level as f32 - last).abs() < 0.001 && !muted
        });
    }
}
