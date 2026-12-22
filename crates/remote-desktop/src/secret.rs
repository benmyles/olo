//! The Remote Desktop password: what a device gives NLA before any part
//! of the desktop is sent. Olo makes it the first time Remote Desktop
//! turns on and keeps it in the person's keyring. It is never logged,
//! printed or put on a command line (the design's invariant 10): this
//! module hands it to the RDP server as its NT hash alone.

use olo_system::secrets;
use zeroize::Zeroizing;

/// Letters and digits no one mistakes for another (no 0 and O, 1, I and
/// L), upper case only: read aloud or off another screen, typed once.
const ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";

/// A new password: 20 characters from [`ALPHABET`] in four groups of
/// five (about 99 bits), the groups joined by hyphens.
pub fn make() -> Zeroizing<String> {
    let mut out = Zeroizing::new(String::with_capacity(23));
    let mut picked = 0;
    let mut bytes = Zeroizing::new([0u8; 64]);
    while picked < 20 {
        getrandom::fill(&mut bytes[..]).expect("the system's random numbers");
        // (Bytes past a whole number of alphabets are dropped: every
        // character as likely as any other.)
        let whole = 256 - 256 % ALPHABET.len();
        for &b in bytes.iter().filter(|&&b| usize::from(b) < whole) {
            if picked == 20 {
                break;
            }
            if picked > 0 && picked % 5 == 0 {
                out.push('-');
            }
            out.push(char::from(ALPHABET[usize::from(b) % ALPHABET.len()]));
            picked += 1;
        }
    }
    out
}

/// The password in the keyring, made and stored first if there is none.
/// Err when the keyring can't be read (it is locked, or there is none):
/// then no device can sign in, and the panel says so.
pub fn load_or_make() -> Result<Zeroizing<String>, String> {
    let kept = secrets::REMOTE_DESKTOP;
    if secrets::locked() {
        return Err("the keyring is locked".into());
    }
    match secrets::lookup(kept.attributes) {
        Ok(Some(bytes)) => {
            let bytes = Zeroizing::new(bytes);
            let text = std::str::from_utf8(&bytes).map_err(|_| "the password in the keyring isn't text".to_owned())?;
            Ok(Zeroizing::new(text.to_owned()))
        }
        Ok(None) => {
            let password = make();
            secrets::store(kept.label, kept.attributes, password.as_bytes()).map_err(|e| format!("the keyring refused the password: {e}"))?;
            Ok(password)
        }
        Err(e) => Err(format!("the keyring couldn't be read: {e}")),
    }
}

/// What NLA checks a password against, and all it needs: its NT hash,
/// MD4 of its UTF-16, written the way sspi's NTLM takes a hash in place
/// of a password (`$NTLM$:` and 32 hex digits).
pub fn credential(password: &str) -> Zeroizing<String> {
    use md4::Digest as _;
    let utf16 = Zeroizing::new(password.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>());
    let hash = Zeroizing::new(<[u8; 16]>::from(md4::Md4::digest(&utf16[..])));
    let mut out = Zeroizing::new(String::with_capacity(40));
    out.push_str("$NTLM$:");
    for b in hash.iter() {
        out.push(char::from(b"0123456789abcdef"[usize::from(b >> 4)]));
        out.push(char::from(b"0123456789abcdef"[usize::from(b & 15)]));
    }
    out
}
