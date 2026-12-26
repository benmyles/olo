//! The computer's human presence sensor: whether someone is in front of
//! it, and looking at the screen. A ThinkPad P1 Gen 9's is in its camera
//! module (a HID sensor hub: the kernel's `hid_sensor_prox`, an IIO
//! device named "prox" with `proximity0`, someone there, and
//! `attention`, looking). Its buffer (`/dev/iio:deviceN`) carries a
//! sample as either changes; Olo's udev rule (`73-olo-presence.rules`,
//! Olo Doctor installs it) gives it to the session and turns the buffer
//! on. Nothing polls: `_raw` is read once at the start (each read asks
//! the sensor), then the buffer is waited on.

use std::path::{Path, PathBuf};

/// What the sensor says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Presence {
    /// Someone is in front of the computer.
    pub present: bool,
    /// They're looking at the screen (None: the sensor doesn't say).
    pub attentive: Option<bool>,
}

/// The presence sensor's IIO device name, if this computer has one.
pub fn sensor() -> Option<PathBuf> {
    use olo_pal_sys::capabilities::{SysCapabilityProvider, SysCapabilityProviderTrait as _};
    use olo_pal_sys::devices::{IioSensorProvider, IioSensorProviderTrait as _};
    if !SysCapabilityProvider::capabilities().human_presence_sensor {
        return None;
    }
    IioSensorProvider::presence_sensor_name().ok()?.map(PathBuf::from)
}

/// Whether the session may read it (Olo's udev rule is in).
pub fn readable(_sensor: &Path) -> bool {
    use olo_pal_sys::capabilities::{SysCapabilityProvider, SysCapabilityProviderTrait as _};
    use olo_pal_sys::devices::{IioSensorProvider, IioSensorProviderTrait as _};
    SysCapabilityProvider::capabilities().human_presence_sensor
        && IioSensorProvider::presence_sensor_readable()
}

fn read(p: impl AsRef<Path>) -> Option<String> {
    std::fs::read_to_string(p).ok().map(|s| s.trim().to_owned())
}

/// What it says now (each `_raw` read asks the sensor: at the start only).
pub fn now(sensor: &Path) -> Presence {
    if !sensor.is_absolute() {
        use olo_pal_sys::devices::{IioSensorProvider, IioSensorProviderTrait as _};
        return IioSensorProvider::read_presence()
            .ok()
            .flatten()
            .map(|r| Presence { present: r.present, attentive: r.attentive })
            .unwrap_or_default();
    }
    let num = |f: &str| read(sensor.join(f)).and_then(|v| v.parse::<f64>().ok());
    Presence { present: num("in_proximity0_raw").is_some_and(|v| v > 0.0), attentive: num("in_attention_input").map(|v| v > 0.0) }
}

/// One element of a buffered sample: where it is and how it's stored.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq)]
struct Element {
    name: String,
    offset: usize,
    bytes: usize,
    signed: bool,
    bits: u32,
    shift: u32,
    big_endian: bool,
}

/// "le:s8/32>>0": little-endian, signed, 8 bits stored in 32, shifted 0.
#[cfg(test)]
fn parse_type(name: &str, ty: &str) -> Option<Element> {
    let (endian, rest) = ty.split_once(':')?;
    let signed = rest.starts_with('s');
    let rest = &rest[1..];
    let (bits, rest) = rest.split_once('/')?;
    let (storage, shift) = rest.split_once(">>").unwrap_or((rest, "0"));
    let storage: usize = storage.split('X').next()?.parse().ok()?;
    Some(Element { name: name.to_owned(), offset: 0, bytes: storage / 8, signed, bits: bits.parse().ok()?, shift: shift.parse().ok()?, big_endian: endian == "be" })
}

#[cfg(test)]
fn value(e: &Element, sample: &[u8]) -> Option<i64> {
    let b = sample.get(e.offset..e.offset + e.bytes)?;
    let mut raw: u64 = 0;
    for (i, byte) in b.iter().enumerate() {
        let at = if e.big_endian { e.bytes - 1 - i } else { i };
        raw |= u64::from(*byte) << (8 * at);
    }
    raw >>= e.shift;
    let mask = if e.bits >= 64 { u64::MAX } else { (1u64 << e.bits) - 1 };
    raw &= mask;
    Some(if e.signed && e.bits < 64 && raw >> (e.bits - 1) & 1 == 1 { (raw | !mask) as i64 } else { raw as i64 })
}

/// Call `changed` with what the sensor says now and as it changes, on a
/// thread of its own, until `changed` answers false. None if there's no
/// sensor the session can read.
pub fn watch(mut changed: impl FnMut(Presence) -> bool + Send + 'static) -> Option<std::thread::JoinHandle<()>> {
    use olo_pal_sys::capabilities::{SysCapabilityProvider, SysCapabilityProviderTrait as _};
    use olo_pal_sys::devices::{PresenceReading, PresenceStream, PresenceStreamTrait as _};
    if !SysCapabilityProvider::capabilities().human_presence_sensor {
        return None;
    }
    let sensor = sensor()?;
    let mut stream = PresenceStream::open().ok()?;
    std::thread::Builder::new()
        .name("presence".into())
        .spawn(move || {
            let mut last = now(&sensor);
            if !changed(last) {
                return;
            }
            loop {
                let prev = PresenceReading { present: last.present, attentive: last.attentive };
                let next = match stream.next_reading(prev) {
                    Ok(Some(r)) => Presence { present: r.present, attentive: r.attentive },
                    Ok(None) | Err(_) => return,
                };
                if next != last {
                    last = next;
                    if !changed(next) {
                        return;
                    }
                }
            }
        })
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_are_read_as_the_kernel_lays_them_out() {
        let p = parse_type("in_proximity0", "le:s8/32>>0").unwrap();
        assert_eq!((p.bytes, p.bits, p.signed), (4, 8, true));
        let a = Element { offset: 4, ..parse_type("in_attention", "le:s8/32>>0").unwrap() };
        let p16 = parse_type("in_proximity1", "le:s16/32>>0").unwrap();
        assert_eq!(p16.bits, 16);
        // Someone there (1), attention 100; then -1 as s8.
        let sample = [1, 0, 0, 0, 100, 0, 0, 0];
        assert_eq!(value(&p, &sample), Some(1));
        assert_eq!(value(&a, &sample), Some(100));
        assert_eq!(value(&p, &[0xff, 0, 0, 0]), Some(-1));
    }

    /// This computer's sensor (`cargo test -p olo-system presence -- --ignored --nocapture`).
    #[test]
    #[ignore]
    fn live() {
        let s = sensor();
        eprintln!("{s:?} readable {:?} now {:?}", s.as_deref().map(readable), s.as_deref().map(now));
    }
}
