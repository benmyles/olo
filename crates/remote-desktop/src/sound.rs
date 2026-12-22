//! This computer's sound, on the device. While a device plays it, every
//! program's sound goes to an output of Remote Desktop's own that plays
//! nowhere here, and what reaches it is sent on as PCM. The speakers'
//! volume and mute are never touched. Sound comes back to where it was
//! on every way out: the connection's end, the service's, and a crash
//! (the session runs `olo-remote-desktop --restore-sound` as it starts,
//! and so does the service). The login screen sends no sound: it starts
//! once the device is in the person's session.

use std::{
    io::Write as _,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
        mpsc as std_mpsc,
    },
};

use ironrdp_rdpsnd::{
    pdu::{AudioFormat, WaveFormat},
    server::{NegotiatedFormat, RdpsndError, RdpsndServerHandler, RdpsndServerMessage, RdpsndTransport},
};
use ironrdp_server::{ServerEvent, ServerEventSender, SoundServerFactory};
use olo_system::audio;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::session::{Session, SoundAt};

/// Remote Desktop's own output.
pub const OUTPUT: &str = "olo.remote-desktop";
/// Blocks of sound sent and not yet confirmed by the device, at most;
/// past that, new sound is dropped rather than heard late.
const UNCONFIRMED: usize = 10;
/// Each block's length.
const BLOCK_MS: u32 = 20;

/// Where sound went before Remote Desktop took it, kept on disk until it
/// is put back (`~/.local/state/olo/remote-desktop/sound.json`).
#[derive(Serialize, Deserialize)]
struct Marker {
    default: String,
}

fn marker() -> PathBuf {
    olo_protocol::remote_desktop::kept_dir().join("sound.json")
}

/// Put sound back where it was if Remote Desktop still has it: the
/// default output it replaced made the default again, its own output
/// taken away. Nothing to do when the marker isn't there.
pub fn restore() -> Result<(), String> {
    let path = marker();
    let Ok(text) = std::fs::read(&path) else { return Ok(()) };
    let before = serde_json::from_slice::<Marker>(&text).map(|m| m.default).unwrap_or_default();
    if !before.is_empty() && before != OUTPUT {
        let there = audio::Streams::open().and_then(|mut s| s.output(&before)).map_err(|e| format!("the sound server: {e}"))?;
        if there.is_some() {
            audio::set_default_output_for_now(&before).map_err(|e| format!("the sound server: {e}"))?;
        }
    }
    audio::remove_output(OUTPUT).map_err(|e| format!("the sound server: {e}"))?;
    std::fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))
}

pub struct Sound {
    pub session: Arc<Session>,
}

impl ServerEventSender for Sound {
    fn set_sender(&mut self, sender: mpsc::UnboundedSender<ServerEvent>) {
        *self.session.events.lock().unwrap() = Some(sender);
    }
}

impl SoundServerFactory for Sound {
    fn build_backend(&self) -> Box<dyn RdpsndServerHandler> {
        Box::new(Handler { session: Arc::clone(&self.session), formats: formats(), playing: Arc::default(), waiting: None, unconfirmed: Arc::default() })
    }

    fn transport(&self) -> RdpsndTransport {
        RdpsndTransport::Dynamic
    }
}

/// 16-bit stereo PCM at 48 and 44.1 kHz: what every client plays.
fn formats() -> Vec<AudioFormat> {
    [48000u32, 44100]
        .into_iter()
        .map(|rate| AudioFormat { format: WaveFormat::PCM, n_channels: 2, n_samples_per_sec: rate, n_avg_bytes_per_sec: rate * 4, n_block_align: 4, bits_per_sample: 16, data: None })
        .collect()
}

struct Handler {
    session: Arc<Session>,
    formats: Vec<AudioFormat>,
    playing: Arc<Mutex<Option<Playing>>>,
    /// Waiting for the device to reach the person's session (the login
    /// screen sends no sound), and what calls it off.
    waiting: Option<(tokio::task::JoinHandle<()>, Arc<AtomicBool>)>,
    unconfirmed: Arc<AtomicUsize>,
}

impl Drop for Handler {
    fn drop(&mut self) {
        RdpsndServerHandler::stop(self);
    }
}

impl std::fmt::Debug for Handler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Remote Desktop's sound")
    }
}

#[derive(Debug)]
struct Failed(String);

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Failed {}

impl RdpsndServerHandler for Handler {
    fn get_formats(&self) -> &[AudioFormat] {
        &self.formats
    }

    fn choose_format<'a>(&mut self, common: &'a [NegotiatedFormat]) -> Option<&'a NegotiatedFormat> {
        common.first()
    }

    fn start(&mut self, format: &NegotiatedFormat) -> Result<(), Box<dyn RdpsndError>> {
        // (The device asked for the sound to stay here, or for none.)
        if *self.session.sound_at.lock().unwrap() != SoundAt::Device || self.playing.lock().unwrap().is_some() || self.waiting.is_some() {
            return Ok(());
        }
        let rate = format.format().n_samples_per_sec;
        if self.session.desktop().is_some() {
            *self.playing.lock().unwrap() = Some(Playing::start(Arc::clone(&self.session), rate, Arc::clone(&self.unconfirmed)).map_err(|e| Box::new(Failed(e)) as Box<dyn RdpsndError>)?);
            return Ok(());
        }
        let (session, playing, unconfirmed) = (Arc::clone(&self.session), Arc::clone(&self.playing), Arc::clone(&self.unconfirmed));
        let off = Arc::new(AtomicBool::new(false));
        let called_off = Arc::clone(&off);
        let task = tokio::spawn(async move {
            if session.in_desktop().await.is_none() {
                return;
            }
            let _ = tokio::task::spawn_blocking(move || {
                let started = Playing::start(session, rate, unconfirmed);
                // (Called off meanwhile: it stops here, on this thread.)
                let mut slot = playing.lock().unwrap();
                match started {
                    Ok(p) if !called_off.load(SeqCst) => *slot = Some(p),
                    Ok(_) => {}
                    Err(e) => eprintln!("olo-remote-desktop: sound stays here: {e}"),
                }
            })
            .await;
        });
        self.waiting = Some((task, off));
        Ok(())
    }

    fn stop(&mut self) {
        if let Some((task, off)) = self.waiting.take() {
            off.store(true, SeqCst);
            task.abort();
        }
        let playing = self.playing.lock().unwrap().take();
        drop(playing);
    }

    fn unconfirmed_waves_changed(&mut self, unconfirmed: usize) {
        self.unconfirmed.store(unconfirmed, SeqCst);
    }
}

/// What ends [`play`], from another thread.
type Stop = Box<dyn Fn() + Send + Sync>;

/// Sound going to the device, until dropped: then it comes back here.
struct Playing {
    stop: Option<Stop>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Playing {
    fn start(session: Arc<Session>, rate: u32, unconfirmed: Arc<AtomicUsize>) -> Result<Playing, String> {
        let (ready_tx, ready_rx) = std_mpsc::channel::<Result<Stop, String>>();
        let thread = std::thread::Builder::new()
            .name("rd-sound".into())
            .spawn(move || {
                let result = play(&session, rate, unconfirmed, &ready_tx);
                if let Err(e) = result {
                    let _ = ready_tx.send(Err(e.clone()));
                    eprintln!("olo-remote-desktop: sound stays here: {e}");
                }
                if let Err(e) = restore() {
                    eprintln!("olo-remote-desktop: sound couldn't be put back: {e}");
                }
            })
            .map_err(|e| e.to_string())?;
        match ready_rx.recv() {
            Ok(Ok(stop)) => Ok(Playing { stop: Some(stop), thread: Some(thread) }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = thread.join();
                Err("the sound thread ended".into())
            }
        }
    }
}

impl Drop for Playing {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            stop();
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Take the sound and send it on, until `stop` (sent back on `ready`) is
/// called. Every program's sound moved to Remote Desktop's output, new
/// ones as they come; the recording paused while none of them plays.
fn play(session: &Arc<Session>, rate: u32, unconfirmed: Arc<AtomicUsize>, ready: &std_mpsc::Sender<Result<Stop, String>>) -> Result<(), String> {
    fn e(e: impl std::fmt::Display) -> String {
        format!("the sound server: {e}")
    }
    let mut streams = audio::Streams::open().map_err(e)?;
    let before = streams.default_output().map_err(e)?;
    // The marker first, so a crash from here on still puts it back.
    if before != OUTPUT {
        let path = marker();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let text = serde_json::to_vec(&Marker { default: before }).map_err(|e| e.to_string())?;
        let mut f = std::fs::File::create(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        f.write_all(&text).and_then(|()| f.sync_all()).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    audio::remove_output(OUTPUT).map_err(e)?;
    audio::add_output(OUTPUT, olo_kit_base::words::tr("Remote Desktop")).map_err(e)?;
    audio::set_default_output_for_now(OUTPUT).map_err(e)?;
    let ours = streams.output(OUTPUT).map_err(e)?.ok_or("Remote Desktop's output didn't come")?;
    let move_all = |streams: &mut audio::Streams| -> Result<bool, String> {
        let mut playing = false;
        for s in streams.list().map_err(e)? {
            if s.output != ours {
                streams.move_to(s.index, OUTPUT).map_err(e)?;
            }
            playing |= s.playing;
        }
        Ok(playing)
    };
    let playing = move_all(&mut streams)?;

    let monitor = format!("{OUTPUT}.monitor");
    let session_for_sound = Arc::clone(session);
    let mut frames: u64 = 0;
    let capture = olo_system::recording::Capture::start_for("Olo Remote Desktop", Some(&monitor), 2, rate, BLOCK_MS, "Remote Desktop", move |samples: &[f32]| {
        if unconfirmed.load(SeqCst) >= UNCONFIRMED {
            return;
        }
        let mut data = Vec::with_capacity(samples.len() * 2);
        for s in samples {
            data.extend_from_slice(&((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
        }
        let ts = (frames * 1000 / u64::from(rate)) as u32;
        frames += samples.len() as u64 / 2;
        session_for_sound.send(ServerEvent::Rdpsnd(RdpsndServerMessage::Wave(data, ts)));
    })?;
    capture.pause(!playing)?;
    let closer = streams.closer().map_err(|e| e.to_string())?;
    let _ = ready.send(Ok(Box::new(closer)));
    // Until stopped (the closer ends the wait), or the sound server goes.
    while streams.wait().is_ok() {
        if session.stopping() {
            break;
        }
        let playing = move_all(&mut streams)?;
        capture.pause(!playing)?;
    }
    drop(capture);
    Ok(())
}
