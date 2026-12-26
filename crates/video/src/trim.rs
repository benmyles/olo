//! A recording trimmed, without encoding it again (`olo-screenshot
//! --trim`, the Viewer's Trim…): its pictures copied from the key frame at
//! or before the start to the one showing at the end, an edit list
//! starting playback exactly at the start; its sound (AAC) copied from a
//! frame before the start (the decoder's overlap) with its own edit list.
//! As fast as copying the file; nothing lost. For Olo's recordings and
//! any H.264, HEVC or AV1 MP4 without reordered frames (B-frames:
//! refused): the samples and the video's sample entries (more than one
//! where a recording's encoder failed and another went on) are copied as
//! they are.

use std::{
    fs::File,
    io::BufReader,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

use crate::{Mp4, aac};

/// What was made.
#[derive(Debug, Clone, PartialEq)]
pub struct Trimmed {
    /// Visible video after clipping to the available samples, excluding preroll.
    pub seconds: f64,
    pub frames: usize,
    pub sound: bool,
}

/// `src` from `start` to `end` seconds, into `dst`.
pub fn trim(src: &Path, dst: &Path, start: f64, end: f64) -> Result<Trimmed, String> {
    trim_with(src, start, end, &AtomicBool::new(false), |w, h, scale, entry| Mp4::copying(dst, w, h, scale, entry)).map(|(made, _)| made)
}

/// Like [`trim`], writing to an empty file the caller has open for writing.
/// Returns the same file, complete and synced. On failure or cancellation
/// the caller discards the draft.
pub fn trim_into(src: &Path, out: File, start: f64, end: f64, cancel: &AtomicBool) -> Result<(Trimmed, File), String> {
    trim_with(src, start, end, cancel, |w, h, scale, entry| {
        let codec = entry.get(4..8).and_then(crate::Codec::of_entry).unwrap_or_default();
        let mut mp4 = Mp4::create_in(out, w, h, scale, codec)?;
        mp4.next_entry(entry)?;
        Ok(mp4)
    })
}

/// One stretch of a track. Playback starts at `start` seconds in the
/// movie, at tick `offset` in the media. Empty edits delay playback.
struct Playback {
    start: f64,
    end: f64,
    offset: u64,
    scale: u32,
}

impl Playback {
    fn of(track: &mp4::Mp4Track, movie_scale: u32, end: f64) -> Result<Self, &'static str> {
        const UNSUPPORTED: &str = "Trim needs one continuous edit at normal speed on each track";
        if movie_scale == 0 || track.timescale() == 0 {
            return Err("a movie or track clock is missing");
        }
        let mut play = Self { start: 0.0, end, offset: 0, scale: track.timescale() };
        if let Some(edits) = &track.trak.edts {
            let list = edits.elst.as_ref().ok_or(UNSUPPORTED)?;
            let (media, gaps) = list.entries.split_last().ok_or(UNSUPPORTED)?;
            // The reader gives us the unsigned bits of a signed media
            // time. Only -1 means an empty edit.
            let (empty, max) = match list.version {
                0 => (u64::from(u32::MAX), i32::MAX as u64),
                1 => (u64::MAX, i64::MAX as u64),
                _ => return Err(UNSUPPORTED),
            };
            if media.media_time > max || gaps.iter().any(|e| e.media_time != empty) || list.entries.iter().any(|e| e.media_rate != 1 || e.media_rate_fraction != 0) {
                return Err(UNSUPPORTED);
            }
            let before = gaps.iter().try_fold(0u64, |sum, e| sum.checked_add(e.segment_duration)).ok_or("edit duration overflow")?;
            let until = before.checked_add(media.segment_duration).ok_or("edit duration overflow")?;
            play.start = before as f64 / f64::from(movie_scale);
            play.end = end.min(until as f64 / f64::from(movie_scale));
            play.offset = media.media_time;
        }
        // Check the requested end even if the edit or sample EOF clips it.
        play.ticks(end)?;
        Ok(play)
    }

    fn ticks(&self, seconds: f64) -> Result<u64, &'static str> {
        const OUT_OF_RANGE: &str = "the trim range doesn't fit the track's clock";
        let ticks = ((seconds - self.start).max(0.0) * f64::from(self.scale)).round();
        if ticks >= u64::MAX as f64 {
            return Err(OUT_OF_RANGE);
        }
        (ticks as u64).checked_add(self.offset).ok_or(OUT_OF_RANGE)
    }

    fn seconds(&self, tick: u64) -> f64 {
        self.start + (tick - self.offset) as f64 / f64::from(self.scale)
    }
}

/// Wait for a usable key frame before creating or truncating a destination.
fn trim_with(src: &Path, start: f64, end: f64, cancel: &AtomicBool, create: impl FnOnce(u32, u32, u32, Vec<u8>) -> std::io::Result<Mp4>) -> Result<(Trimmed, File), String> {
    let check = || if cancel.load(Ordering::Relaxed) { Err("cancelled") } else { Ok(()) };
    check()?;
    if !start.is_finite() || !end.is_finite() || start < 0.0 || end <= start {
        return Err("the end must come after the start".into());
    }
    let f = File::open(src).map_err(|e| format!("{}: {e}", src.display()))?;
    let size = f.metadata().map_err(|e| e.to_string())?.len();
    let mut r = mp4::Mp4Reader::read_header(BufReader::new(f), size).map_err(|e| format!("not a video Olo can read: {e}"))?;
    let movie_scale = r.moov.mvhd.timescale;
    let (&vt, video) = r.tracks().iter().find(|(_, t)| t.track_type().ok() == Some(mp4::TrackType::Video)).ok_or("no video in it")?;
    let play = Playback::of(video, movie_scale, end)?;
    let from_ticks = play.ticks(start)?;
    let to_ticks = play.ticks(play.end)?;
    if from_ticks >= to_ticks {
        return Err("nothing between the start and the end".into());
    }
    let entries = video_entries(src).ok_or("no video Olo can trim in it (H.264, HEVC or AV1)")?;
    // (The sample entry sample `i` is in.)
    let entry_of = |i: u32| entries.iter().rev().find(|(from, _)| *from <= i).map_or(&entries[0].1, |(_, e)| e);
    let entry = entries[0].1.clone();
    let (vscale, vcount) = (video.timescale(), video.sample_count());
    // (The entry's width and height: the mp4 crate knows them only for
    // the codecs it reads.)
    let (w, h) = (u32::from(u16::from_be_bytes([entry[32], entry[33]])), u32::from(u16::from_be_bytes([entry[34], entry[35]])));
    let mut visible_end = 0;
    let mut samples = Vec::new();
    for i in 1..=vcount {
        check()?;
        let Some(s) = r.read_sample(vt, i).map_err(|e| e.to_string())? else { break };
        if s.rendering_offset != 0 {
            return Err("this video's frames are reordered (B-frames): it can't be trimmed without encoding it again".into());
        }
        let ends = s.start_time.checked_add(u64::from(s.duration)).ok_or("video sample time overflow")?;
        if ends <= from_ticks {
            if s.is_sync {
                samples.clear();
                samples.push((i, s));
            } else if !samples.is_empty() {
                samples.push((i, s));
            }
            continue;
        }
        if s.start_time >= to_ticks {
            break;
        }
        visible_end = ends.min(to_ticks);
        samples.push((i, s));
    }
    // (Before the start: only from its last key frame.)
    let first_key = samples.iter().position(|(_, s)| s.is_sync).ok_or("no key frame before the start")?;
    samples.drain(..first_key);
    let Some((first_i, first)) = samples.first() else { return Err("nothing between the start and the end".into()) };
    // A key frame retained for decoding can be all that's left at EOF.
    let visible_start = from_ticks.max(first.start_time);
    if visible_end <= visible_start {
        return Err("nothing between the start and the end".into());
    }
    if visible_end - first.start_time > u64::from(u32::MAX) {
        return Err("the trimmed video is too long for this MP4".into());
    }
    let lead = (visible_start - first.start_time) as u32;
    let seconds = (visible_end - visible_start) as f64 / f64::from(vscale);
    let mut entry_now = entry_of(*first_i);
    // Keep the audio clock's precision. Convert a video sample time back
    // to playback time only when a missing key frame or EOF cut the range.
    let mut audio_samples = Vec::new();
    let sound = r.tracks().iter().find(|(_, t)| t.track_type().ok() == Some(mp4::TrackType::Audio) && t.media_type().ok() == Some(mp4::MediaType::AAC));
    let audio = if let Some((&at, t)) = sound {
        let from = if visible_start > from_ticks { play.seconds(visible_start) } else { start.max(play.start) };
        let to = if visible_end < to_ticks { play.seconds(visible_end) } else { play.end };
        let sound = Playback::of(t, movie_scale, end)?;
        let frame = aac::FRAME as u64;
        let m0 = sound.ticks(from)?;
        let m1 = sound.ticks(to.min(sound.end))?.min(u64::from(t.sample_count()) * frame);
        // Include a packet of decoder overlap only if some sound will play.
        if m0 >= m1 {
            None
        } else {
            if sound.start > from {
                return Err("Trim can't keep a gap before the sound starts".into());
            }
            let aot = t.audio_profile().map(|p| p as u8).unwrap_or(2);
            let freq = t.sample_freq_index().map(|f| f as u8).unwrap_or(3);
            let chans = t.channel_config().map(|c| c as u8).unwrap_or(2);
            let config = vec![(aot << 3) | (freq >> 1), ((freq & 1) << 7) | (chans << 3)];
            let bitrate = t.bitrate();
            let a0 = (m0 / frame).saturating_sub(1);
            let a1 = m1.div_ceil(frame);
            let track = aac::Track { config, channels: u32::from(chans), delay: (m0 - a0 * frame) as u32 };
            for i in a0..a1 {
                check()?;
                if let Some(s) = r.read_sample(at, i as u32 + 1).map_err(|e| e.to_string())? {
                    audio_samples.push(s.bytes.to_vec());
                }
            }
            Some((track, sound.scale, bitrate))
        }
    } else {
        None
    };
    check()?;
    let mut mp4 = create(w, h, vscale, entry_now.clone()).map_err(|e| e.to_string())?;
    if crate::made_by_olo(src) {
        mp4.mark_olo();
    }
    if let Some((track, rate, bitrate)) = audio {
        mp4.with_sound(&track, rate, bitrate);
    }
    let has_sound = !audio_samples.is_empty();
    // Written: the pictures as they were, each shown its time, the last
    // cut at the end; the sound between them.
    let n = samples.len();
    let mut sound = audio_samples.into_iter();
    let per = sound.len().div_ceil(n.max(1)).max(1);
    for (k, (i, s)) in samples.iter().enumerate() {
        check()?;
        let shown_till = (s.start_time + u64::from(s.duration)).min(to_ticks);
        let duration = shown_till.saturating_sub(s.start_time).max(1) as u32;
        // (Another encoder's stream from here: its entry too.)
        if entry_of(*i) != entry_now {
            entry_now = entry_of(*i);
            mp4.next_entry(entry_now.clone()).map_err(|e| e.to_string())?;
        }
        mp4.add_sample(&s.bytes, k == 0 || s.is_sync, duration).map_err(|e| e.to_string())?;
        for au in sound.by_ref().take(per) {
            check()?;
            mp4.add_sound(&au).map_err(|e| e.to_string())?;
        }
    }
    for au in sound {
        check()?;
        mp4.add_sound(&au).map_err(|e| e.to_string())?;
    }
    check()?;
    mp4.start_at(lead);
    let file = mp4.finish_file().map_err(|e| e.to_string())?;
    check()?;
    Ok((Trimmed { seconds, frames: n, sound: has_sound }, file))
}

/// The video track's first sample entry (the whole box: `avc1`, `hvc1`,
/// `av01`, …), read from the file's boxes.
#[cfg(test)]
pub(crate) fn video_entry(path: &Path) -> Option<Vec<u8>> {
    video_entries(path)?.into_iter().next().map(|(_, e)| e)
}

/// The video track's sample entries (whole boxes), each from its first
/// sample (counted from 1): one, or more where a recording's encoder
/// failed and another's stream went on (`Mp4::new_entry`). Read from
/// `moov` alone.
pub(crate) fn video_entries(path: &Path) -> Option<Vec<(u32, Vec<u8>)>> {
    let moov = moov(path)?;
    let u32_at = |b: &[u8], at: usize| b.get(at..at + 4).and_then(|x| x.try_into().ok()).map(u32::from_be_bytes);
    let mut at = 0;
    while let Some((kind, body, next)) = child(&moov, at) {
        at = next;
        if kind != *b"trak" {
            continue;
        }
        let mdia = find(body, b"mdia")?;
        if find(mdia, b"hdlr").and_then(|h| h.get(8..12)) != Some(b"vide") {
            continue;
        }
        let stbl = find(mdia, b"minf").and_then(|m| find(m, b"stbl"))?;
        let stsd = find(stbl, b"stsd")?;
        // Version, flags and the count, then the entries, whole.
        let mut entries = Vec::new();
        let mut e = 8;
        for _ in 0..u32_at(stsd, 4)? {
            let size = u32_at(stsd, e)? as usize;
            entries.push(stsd.get(e..e + size)?.to_vec());
            e += size;
        }
        let first = entries.first()?;
        if crate::Codec::of_entry(first.get(4..8)?).is_none() || first.len() < 36 + 8 {
            return None;
        }
        // stsc's runs (first chunk, samples a chunk, entry) to each
        // entry's first sample.
        let chunks = find(stbl, b"stco").or_else(|| find(stbl, b"co64")).and_then(|c| u32_at(c, 4)).unwrap_or(0);
        let stsc = find(stbl, b"stsc")?;
        let runs: Vec<(u32, u32, u32)> = (0..u32_at(stsc, 4)? as usize).filter_map(|i| Some((u32_at(stsc, 8 + i * 12)?, u32_at(stsc, 12 + i * 12)?, u32_at(stsc, 16 + i * 12)?))).collect();
        let mut out: Vec<(u32, Vec<u8>)> = Vec::new();
        let mut sample = 1u32;
        for (i, &(chunk, per, entry)) in runs.iter().enumerate() {
            let entry = entries.get(entry.saturating_sub(1) as usize)?;
            if out.last().is_none_or(|(_, last)| last != entry) {
                out.push((sample, entry.clone()));
            }
            let end = runs.get(i + 1).map_or(chunks + 1, |r| r.0);
            sample += end.saturating_sub(chunk) * per;
        }
        if out.is_empty() {
            out.push((1, first.clone()));
        }
        return Some(out);
    }
    None
}

/// An MP4's `moov` box, read on its own (seeking past the pictures).
pub(crate) fn moov(path: &Path) -> Option<Vec<u8>> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let mut at = 0u64;
    while at + 8 <= len {
        f.seek(SeekFrom::Start(at)).ok()?;
        let mut h = [0u8; 16];
        f.read_exact(&mut h[..8]).ok()?;
        let (mut size, mut head) = (u64::from(u32::from_be_bytes(h[0..4].try_into().ok()?)), 8u64);
        if size == 1 {
            f.read_exact(&mut h[8..16]).ok()?;
            size = u64::from_be_bytes(h[8..16].try_into().ok()?);
            head = 16;
        } else if size == 0 {
            size = len - at;
        }
        if size < head {
            return None;
        }
        if &h[4..8] == b"moov" {
            let mut body = vec![0u8; (size - head) as usize];
            f.read_exact(&mut body).ok()?;
            return Some(body);
        }
        at += size;
    }
    None
}

/// Each track's edit list's media start (`elst`'s first media time), by
/// handler: 1 for video, 2 for sound. Read from the file's boxes.
pub(crate) fn edit_starts(path: &Path) -> Option<std::collections::HashMap<u8, u32>> {
    let moov = moov(path)?;
    let moov = moov.as_slice();
    let mut out = std::collections::HashMap::new();
    let mut at = 0;
    while let Some((kind, body, next)) = child(moov, at) {
        at = next;
        if kind != *b"trak" {
            continue;
        }
        let handler = find(body, b"mdia").and_then(|m| find(m, b"hdlr")).and_then(|h| h.get(8..12)).map(|t| match t {
            b"vide" => 1,
            b"soun" => 2,
            _ => 0,
        })?;
        if let Some(elst) = find(body, b"edts").and_then(|e| find(e, b"elst")) {
            // version 0: flags, count, then duration and media time.
            if elst.len() >= 16 && elst[0] == 0 {
                out.insert(handler, u32::from_be_bytes([elst[12], elst[13], elst[14], elst[15]]));
            }
        }
    }
    Some(out)
}

/// The first box `kind` among `data`'s children: its body.
pub(crate) fn find<'a>(data: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    let mut at = 0;
    while let Some((k, body, next)) = child(data, at) {
        if k == *kind {
            return Some(body);
        }
        at = next;
    }
    None
}

/// The box at `at` in `data`: its kind, body and where the next starts.
fn child(data: &[u8], at: usize) -> Option<([u8; 4], &[u8], usize)> {
    let head = data.get(at..at + 8)?;
    let mut size = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
    let kind = [head[4], head[5], head[6], head[7]];
    let mut body_at = at + 8;
    if size == 1 {
        let large = data.get(at + 8..at + 16)?;
        size = u64::from_be_bytes(large.try_into().ok()?) as usize;
        body_at = at + 16;
    } else if size == 0 {
        size = data.len() - at;
    }
    let end = at.checked_add(size)?.min(data.len());
    Some((kind, data.get(body_at..end)?, end))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::{H264, Order};

    /// Four seconds, a picture a second and a key frame every two seconds.
    fn recording(src: &Path, sound: bool) {
        recording_with_audio(src, if sound { 190 } else { 0 }, 1024);
    }

    fn recording_with_audio(src: &Path, packets: u32, delay: u32) {
        let (w, h) = (64u32, 48u32);
        let mut enc = H264::new(w, h, 1).unwrap();
        let mut mp4 = Mp4::create(src, w, h, 1000).unwrap();
        for i in 0..4u8 {
            let px: Vec<u8> = (0..w * h).flat_map(|_| [i * 60, i * 60, i * 60, 255]).collect();
            let (bits, key) = enc.encode(&px, w as usize * 4, Order::Bgra).unwrap();
            mp4.add(&bits, key, 1000).unwrap();
        }
        if packets != 0 {
            // Mark each AAC packet with its index so we can check which ones Trim copied.
            mp4.with_sound(&aac::Track { config: vec![0x11, 0x90], channels: 2, delay }, 48_000, 128_000);
            for i in 0..packets {
                mp4.add_sound(&i.to_be_bytes()).unwrap();
            }
        }
        mp4.finish().unwrap();
    }

    #[test]
    fn a_recording_trimmed() {
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (dir.path().join("r.mp4"), dir.path().join("t.mp4"));
        recording(&src, false);
        let t = trim(&src, &dst, 1.5, 3.2).unwrap();
        assert!(t.frames >= 3, "{t:?}");
        let f = std::fs::File::open(&dst).unwrap();
        let size = f.metadata().unwrap().len();
        let r = mp4::Mp4Reader::read_header(std::io::BufReader::new(f), size).unwrap();
        let v = r.tracks().values().next().unwrap();
        // The copy starts at a key frame at or before 1.5 s, and plays
        // from 1.5 s by its edit list: 1.7 s long.
        let starts = edit_starts(&dst).unwrap();
        assert!(starts.get(&1).is_some_and(|&s| s == 500 || s == 1500), "{starts:?}");
        assert!((1650..=1750).contains(&r.duration().as_millis()), "{:?}", r.duration());
        assert!(v.sample_count() >= 3);
    }

    #[test]
    fn trim_into_keeps_writing_the_open_file_when_its_name_changes() {
        use std::os::fd::AsRawFd as _;
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        recording(&path("input"), false);
        let expected = trim(&path("input"), &path("expected"), 1.5, 3.2).unwrap();
        let out = File::create_new(path("draft")).unwrap();
        let fd = out.as_raw_fd();
        std::fs::rename(path("draft"), path("moved")).unwrap();
        std::fs::write(path("draft"), b"other file").unwrap();
        let (made, file) = trim_into(&path("input"), out, 1.5, 3.2, &AtomicBool::new(false)).unwrap();
        assert_eq!(file.as_raw_fd(), fd);
        assert_eq!(made, expected);
        assert_eq!(std::fs::read(path("moved")).unwrap(), std::fs::read(path("expected")).unwrap());
        assert_eq!(std::fs::read(path("draft")).unwrap(), b"other file");
    }

    #[test]
    fn trim_regression_recut_keeps_the_same_pictures_and_audio_as_a_direct_cut() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        recording(&path("src"), true);
        trim(&path("src"), &path("first"), 1.5, 3.2).unwrap();
        assert!(edit_starts(&path("first")).unwrap()[&1] > 0);
        for start in [0.0, 0.75] {
            let direct = trim(&path("src"), &path("direct"), 1.5 + start, 2.75).unwrap();
            let out = File::create(path("recut")).unwrap();
            let (recut, _) = trim_into(&path("first"), out, start, 1.25, &AtomicBool::new(false)).unwrap();
            assert_eq!(edit_starts(&path("recut")), edit_starts(&path("direct")));
            assert_eq!(recut, direct);
            assert!(std::fs::read(path("recut")).unwrap() == std::fs::read(path("direct")).unwrap());
        }
    }

    #[test]
    fn trim_regression_reports_the_visible_length_at_eof() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        recording(&path("src"), false);
        assert_eq!(trim(&path("src"), &path("last"), 3.0, 8.0).unwrap().seconds, 1.0);
        trim(&path("src"), &path("first"), 1.5, 3.2).unwrap();
        assert_eq!(trim(&path("first"), &path("last"), 1.0, 8.0).unwrap().seconds, 0.7);
    }

    /// Both writers must make the same copy or leave both destinations alone.
    fn cut(src: &Path, start: f64, end: f64) -> Result<(Trimmed, PathBuf), String> {
        let dst = src.with_extension("copy");
        let draft = src.with_extension("draft");
        std::fs::write(&dst, b"earlier copy").unwrap();
        let saved = trim(src, &dst, start, end);
        let open = trim_into(src, File::create(&draft).unwrap(), start, end, &AtomicBool::new(false)).map(|(made, _)| made);
        assert_eq!(saved, open, "{start}..{end}");
        if saved.is_err() {
            assert!(std::fs::read(&dst).unwrap() == b"earlier copy", "{start}..{end}");
            assert_eq!(draft.metadata().unwrap().len(), 0, "{start}..{end}");
        } else {
            assert!(std::fs::read(&dst).unwrap() == std::fs::read(&draft).unwrap());
        }
        saved.map(|made| (made, dst))
    }

    fn rejected_ranges(sound: bool, ranges: &[(f64, f64)]) {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        recording(&src, sound);
        for &(start, end) in ranges {
            assert!(cut(&src, start, end).is_err(), "{start}..{end}");
        }
    }

    /// Replace the recording's final moov box. Each edit gives the duration
    /// on the movie clock, the start on its track's clock and the rate.
    fn edits(src: &Path, version: u8, movie_scale: u32, video: &[(u64, i64, u16)], audio: &[(u64, i64, u16)]) {
        use mp4::WriteBox as _;
        let mut index = mp4::read_mp4(File::open(src).unwrap()).unwrap().moov;
        index.mvhd.timescale = movie_scale;
        for (track, rows) in index.traks.iter_mut().zip([video, audio]) {
            if rows.is_empty() {
                track.edts = None;
                continue;
            }
            track.tkhd.duration = rows.iter().map(|e| e.0).sum();
            let list = track.edts.get_or_insert_default().elst.get_or_insert_default();
            list.version = version;
            list.entries.resize_with(rows.len(), Default::default);
            for (e, &(duration, start, rate)) in list.entries.iter_mut().zip(rows) {
                e.segment_duration = duration;
                e.media_time = start as u64;
                e.media_rate = rate;
            }
        }
        index.mvhd.duration = index.traks.iter().map(|t| t.tkhd.duration).max().unwrap();
        let mut bytes = std::fs::read(src).unwrap();
        bytes.truncate(bytes.len() - moov(src).unwrap().len() - 8);
        index.write_box(&mut bytes).unwrap();
        std::fs::write(src, bytes).unwrap();
    }

    #[test]
    fn trim_regression_edit_skips_empty_movie_time_before_video() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        recording(&src, false);
        for (version, scale, rows) in [(0, 1000, &[(500, -1, 1), (4000, 0, 1)][..]), (1, 60_000, &[(12_000, -1, 1), (18_000, -1, 1), (240_000, 0, 1)][..])] {
            edits(&src, version, scale, rows, &[]);
            assert!(cut(&src, 0.1, 0.5).is_err());
            let (made, dst) = cut(&src, 1.0, 2.0).unwrap();
            assert_eq!(made.seconds, 1.0);
            assert_eq!(edit_starts(&dst).unwrap()[&1], 500);
            assert_eq!(mp4::read_mp4(File::open(dst).unwrap()).unwrap().tracks()[&1].trak.mdia.mdhd.duration, 1500);
            assert_eq!(cut(&src, 0.0, 1.0).unwrap().0.seconds, 0.5);
        }
    }

    #[test]
    fn trim_regression_edit_clips_video_and_audio_before_hidden_samples() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        recording(&src, true);
        for version in [0, 1] {
            edits(&src, version, 1000, &[(2000, 1000, 1)], &[(4000, 1024, 1)]);
            let (made, dst) = cut(&src, 1.0, 3.0).unwrap();
            assert_eq!(made.seconds, 1.0);
            let mut copy = mp4::read_mp4(File::open(dst).unwrap()).unwrap();
            let mut original = mp4::read_mp4(File::open(&src).unwrap()).unwrap();
            let last = copy.read_sample(1, copy.sample_count(1).unwrap()).unwrap().unwrap();
            assert_eq!(last.bytes, original.read_sample(1, 3).unwrap().unwrap().bytes);
            let last = copy.read_sample(2, copy.sample_count(2).unwrap()).unwrap().unwrap();
            assert_eq!(last.bytes[..], 94u32.to_be_bytes());
        }
    }

    #[test]
    fn trim_regression_edit_uses_the_audio_tracks_own_window() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        recording(&src, true);
        for version in [0, 1] {
            edits(&src, version, 1000, &[(4000, 0, 1)], &[(500, -1, 1), (1000, 1024, 1)]);
            let (made, dst) = cut(&src, 1.0, 2.0).unwrap();
            assert!(made.sound);
            let mut copy = mp4::read_mp4(File::open(dst).unwrap()).unwrap();
            // Audible time 0.5..1.0 s in the audio edit, plus its priming and one packet of overlap.
            assert_eq!(copy.read_sample(2, 1).unwrap().unwrap().bytes[..], 23u32.to_be_bytes());
            assert_eq!(copy.read_sample(2, copy.sample_count(2).unwrap()).unwrap().unwrap().bytes[..], 47u32.to_be_bytes());
            assert!(!cut(&src, 0.0, 0.5).unwrap().0.sound);
            assert!(!cut(&src, 1.5, 2.0).unwrap().0.sound);
        }
    }

    #[test]
    fn trim_regression_edit_never_moves_delayed_sound_earlier() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        recording(&src, true);
        let audio = [(500, -1, 1), (3500, 1024, 1)];
        edits(&src, 0, 1000, &[(4000, 0, 1)], &audio);
        assert!(cut(&src, 0.0, 1.0).is_err());
        // If both tracks start late, the same half second comes off both.
        edits(&src, 0, 1000, &[(500, -1, 1), (3500, 0, 1)], &audio);
        let (made, dst) = cut(&src, 0.0, 1.0).unwrap();
        assert_eq!(made.seconds, 0.5);
        let mut copy = mp4::read_mp4(File::open(dst).unwrap()).unwrap();
        assert_eq!(copy.read_sample(2, 1).unwrap().unwrap().bytes[..], 0u32.to_be_bytes());
        assert_eq!(copy.read_sample(2, copy.sample_count(2).unwrap()).unwrap().unwrap().bytes[..], 24u32.to_be_bytes());
    }

    #[test]
    fn trim_regression_edit_refuses_a_cut_entirely_past_the_movie() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        recording(&src, false);
        edits(&src, 0, 1000, &[(2000, 1000, 1)], &[]);
        assert!(cut(&src, 2.1, 2.8).is_err());
    }

    #[test]
    fn trim_regression_edit_refuses_unsupported_lists_before_writing() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        recording(&src, true);
        for rows in [&[(1000, 0, 1), (1000, 2000, 1)][..], &[(2000, 0, 2)], &[(2000, -1, 1)], &[(2000, -2, 1)]] {
            edits(&src, 0, 1000, rows, &[]);
            assert!(cut(&src, 0.0, 1.0).is_err());
            edits(&src, 1, 1000, &[(4000, 0, 1)], rows);
            assert!(cut(&src, 0.0, 1.0).is_err());
        }
    }

    #[test]
    fn trim_regression_edit_omits_audio_when_only_decoder_overlap_remains() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        recording_with_audio(&src, 48, 0);
        edits(&src, 0, 1000, &[], &[]);
        assert!(cut(&src, 1.023, 2.0).unwrap().0.sound);
        let (made, dst) = cut(&src, 1.024, 2.0).unwrap();
        assert!(!made.sound);
        assert_eq!(mp4::read_mp4(File::open(dst).unwrap()).unwrap().tracks().len(), 1);
    }

    #[test]
    fn trim_regression_preroll_alone_is_not_a_clip() {
        rejected_ranges(false, &[(5.0, 6.0), (4.0, 5.0), (3.0001, 3.0002)]);
    }

    #[test]
    fn trim_regression_checks_bounds_before_writing_or_adding_audio_delay() {
        let ranges = [(0.0, f64::INFINITY), (0.0, f64::MAX), (f64::NAN, 1.0), (0.0, f64::NAN), (f64::NEG_INFINITY, 1.0)];
        rejected_ranges(true, &ranges);
        rejected_ranges(false, &ranges);
        // Fits a 1000 Hz video clock but overflows the 48 kHz audio clock.
        rejected_ranges(true, &[(0.0, 1e16)]);
    }

    #[test]
    fn refuses_backwards() {
        let dir = tempfile::tempdir().unwrap();
        let dst = dir.path().join("saved.mp4");
        std::fs::write(&dst, b"earlier copy").unwrap();
        assert!(trim(&dir.path().join("missing"), &dst, 3.0, 1.0).is_err());
        assert_eq!(std::fs::read(dst).unwrap(), b"earlier copy");
    }
}
