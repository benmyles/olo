//! Mail as it's sent (RFC 5322, MIME): its headers (names and subjects
//! that aren't ASCII as encoded words, RFC 2047; long ones folded), its
//! text as quoted-printable UTF-8, and its attachments base64, each named
//! (RFC 2231 where the name isn't ASCII). And what a reply, a reply to
//! all and a forward start with: who to, the subject, the conversation's
//! ids, the message quoted.

use base64::Engine as _;

use crate::mime::{Mail, Person};

/// `id` where it's a message id as one may be written (printable, no
/// space, no angle bracket, no line break); else "".
pub fn id_or_none(id: &str) -> &str {
    if !id.is_empty() && id.len() <= 998 && id.bytes().all(|b| b.is_ascii_graphic() && b != b'<' && b != b'>') { id } else { "" }
}

/// Whether `kind` is a media type as a header may say it ("image/png"):
/// two tokens, a slash between, nothing else (a line break in one made
/// a header of its own).
pub fn media_type(kind: &str) -> bool {
    let token = |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$&-^_.+".contains(&b));
    kind.len() <= 255 && kind.split_once('/').is_some_and(|(a, b)| token(a) && token(b))
}

/// A message to send.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Outgoing {
    pub from: Person,
    pub to: Vec<Person>,
    pub cc: Vec<Person>,
    /// Sent to, never written in the message.
    pub bcc: Vec<Person>,
    pub subject: String,
    pub text: String,
    /// The Message-ID it answers, and the conversation's (References).
    pub in_reply_to: String,
    pub references: Vec<String>,
    pub attachments: Vec<Attached>,
    /// Its own Message-ID, without brackets ([`new_id`]).
    pub id: String,
    /// When it's written (Unix seconds), and the sender's zone (minutes
    /// east of UTC) for its Date.
    pub date: i64,
    pub zone: i32,
}

/// A file sent with a message.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Attached {
    pub name: String,
    pub kind: String,
    pub bytes: Vec<u8>,
}

impl Outgoing {
    /// Every address it goes to (To, Cc and Bcc), each once.
    pub fn recipients(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for p in self.to.iter().chain(&self.cc).chain(&self.bcc) {
            if !p.address.is_empty() && !out.iter().any(|a| a.eq_ignore_ascii_case(&p.address)) {
                out.push(p.address.clone());
            }
        }
        out
    }
}

/// A Message-ID no other message has: when, this program, a random
/// number, at the sender's domain.
pub fn new_id(from: &str) -> String {
    use std::hash::{BuildHasher as _, Hasher as _};
    static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(now.as_nanos());
    h.write_u32(std::process::id());
    h.write_u64(COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    let domain = from.rsplit_once('@').map(|(_, d)| d.trim()).filter(|d| !d.is_empty() && !d.contains(['<', '>', ' '])).unwrap_or("olo.mail");
    format!("{:x}.{:016x}@{domain}", now.as_secs(), h.finish())
}

/// A Date header's words ("Tue, 17 Nov 2026 13:45:02 +0100"), for `secs`
/// at `zone` minutes east of UTC.
pub fn date_header(secs: i64, zone: i32) -> String {
    let local = secs + i64::from(zone) * 60;
    let days = local.div_euclid(86_400);
    let rest = local.rem_euclid(86_400);
    // (Howard Hinnant's civil_from_days.)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    let weekday = DAYS[days.rem_euclid(7) as usize];
    let sign = if zone < 0 { '-' } else { '+' };
    let z = zone.unsigned_abs();
    format!("{weekday}, {day} {} {year} {:02}:{:02}:{:02} {sign}{:02}{:02}", MONTHS[(month - 1) as usize], rest / 3600, rest % 3600 / 60, rest % 60, z / 60, z % 60)
}

/// Words for a header: as they are where they're ASCII, else encoded
/// words (base64 UTF-8, each at most 45 bytes of text, at a character's
/// edge), folded onto lines of their own.
pub fn header_words(value: &str) -> String {
    let value = value.replace(['\r', '\n'], " ");
    if value.is_ascii() {
        return value;
    }
    let mut out = Vec::new();
    let mut piece = String::new();
    for c in value.chars() {
        if piece.len() + c.len_utf8() > 45 {
            out.push(format!("=?utf-8?B?{}?=", base64::engine::general_purpose::STANDARD.encode(&piece)));
            piece.clear();
        }
        piece.push(c);
    }
    if !piece.is_empty() {
        out.push(format!("=?utf-8?B?{}?=", base64::engine::general_purpose::STANDARD.encode(&piece)));
    }
    out.join("\r\n ")
}

/// Someone as a header has them: `Ada Lovelace <ada@example.com>`, the
/// name quoted where it must be, encoded where it isn't ASCII. A line
/// break or a NUL in a name or an address is a space (one would end the
/// header, the rest a header of its own: a Bcc, say).
pub fn person_header(p: &Person) -> String {
    let clean = |s: &str| s.chars().map(|c| if matches!(c, '\r' | '\n' | '\0') { ' ' } else { c }).collect::<String>();
    let (name, address) = (clean(p.name.trim()), clean(&p.address).trim().to_owned());
    let name = name.trim();
    if name.is_empty() {
        return address;
    }
    if !name.is_ascii() {
        return format!("{} <{address}>", header_words(name));
    }
    if name.chars().any(|c| "()<>[]:;@\\,.\"".contains(c)) { format!("\"{}\" <{address}>", name.replace('\\', "\\\\").replace('"', "\\\"")) } else { format!("{name} <{address}>") }
}

/// People as a header lists them, a line each after the first.
fn people(list: &[Person]) -> String {
    list.iter().map(person_header).collect::<Vec<_>>().join(",\r\n ")
}

/// Text as quoted-printable (RFC 2045): lines of at most 76, `=` and
/// what isn't printable ASCII as `=XX`, a space or tab ending a line too.
pub fn quoted_printable(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 8);
    for (n, line) in text.split('\n').enumerate() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if n > 0 {
            out.push_str("\r\n");
        }
        let bytes = line.as_bytes();
        let mut col = 0;
        for (i, &b) in bytes.iter().enumerate() {
            let last = i + 1 == bytes.len();
            let encode = match b {
                b'=' => true,
                b' ' | b'\t' => last,
                // (A line's leading "." is SMTP's to stuff; "From " is left.)
                33..=126 => false,
                _ => true,
            };
            let piece = if encode { format!("={b:02X}") } else { char::from(b).to_string() };
            if col + piece.len() > 75 {
                out.push_str("=\r\n");
                col = 0;
            }
            out.push_str(&piece);
            col += piece.len();
        }
    }
    out
}

/// A boundary no part has.
fn boundary() -> String {
    format!("olo-{}", new_id("x").split('@').next().unwrap_or("b").replace('.', "-"))
}

/// An attachment's name for its headers: `name="…"` (and RFC 2231's
/// `name*=utf-8''…` where it isn't ASCII), `param` the parameter's name.
fn named(param: &str, name: &str) -> String {
    let clean = name.replace(['"', '\\', '\r', '\n', '/'], "_");
    if clean.is_ascii() {
        return format!("{param}=\"{clean}\"");
    }
    let mut encoded = String::new();
    for b in clean.bytes() {
        if b.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&b) {
            encoded.push(char::from(b));
        } else {
            encoded.push_str(&format!("%{b:02X}"));
        }
    }
    format!("{param}*=utf-8''{encoded}")
}

/// The message's bytes, as they're sent (CRLF lines).
pub fn message(o: &Outgoing) -> Vec<u8> {
    written(o, false)
}

/// [`message`] as a draft is kept on a server: its Bcc written too, so
/// another program (or this one, elsewhere) takes it up as it was.
pub fn draft(o: &Outgoing) -> Vec<u8> {
    written(o, true)
}

fn written(o: &Outgoing, with_bcc: bool) -> Vec<u8> {
    let mut h = String::new();
    let mut header = |name: &str, value: &str| {
        if !value.is_empty() {
            h.push_str(&format!("{name}: {value}\r\n"));
        }
    };
    header("Date", &date_header(o.date, o.zone));
    header("From", &person_header(&o.from));
    header("To", &people(&o.to));
    header("Cc", &people(&o.cc));
    if with_bcc {
        header("Bcc", &people(&o.bcc));
    }
    header("Subject", &header_words(&o.subject));
    // (Ids as a message id may be: one read from another's header with
    // a line break in it was written into this one's, a header of its
    // own: Astra's review. One that isn't, left out.)
    // (None at all for one that isn't: "<>" is no id: Astra's and Neon's
    // reviews.)
    if !id_or_none(&o.id).is_empty() {
        header("Message-ID", &format!("<{}>", o.id));
    }
    if !id_or_none(&o.in_reply_to).is_empty() {
        header("In-Reply-To", &format!("<{}>", o.in_reply_to));
    }
    header("References", &o.references.iter().filter(|r| !id_or_none(r).is_empty()).map(|r| format!("<{r}>")).collect::<Vec<_>>().join("\r\n "));
    header("MIME-Version", "1.0");
    header("User-Agent", "Olo Mail");
    let text_part = |out: &mut String| {
        out.push_str("Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n");
        out.push_str(&quoted_printable(&o.text));
        out.push_str("\r\n");
    };
    let mut out = h;
    if o.attachments.is_empty() {
        text_part(&mut out);
        return out.into_bytes();
    }
    let b = boundary();
    out.push_str(&format!("Content-Type: multipart/mixed; boundary=\"{b}\"\r\n\r\nThis is a message in parts.\r\n--{b}\r\n"));
    text_part(&mut out);
    for a in &o.attachments {
        let kind = if media_type(&a.kind) { a.kind.as_str() } else { kind_of(&a.name) };
        out.push_str(&format!(
            "--{b}\r\nContent-Type: {kind}; {}\r\nContent-Disposition: attachment; {}\r\nContent-Transfer-Encoding: base64\r\n\r\n",
            named("name", &a.name),
            named("filename", &a.name)
        ));
        let encoded = base64::engine::general_purpose::STANDARD.encode(&a.bytes);
        for chunk in encoded.as_bytes().chunks(76) {
            out.push_str(std::str::from_utf8(chunk).unwrap_or_default());
            out.push_str("\r\n");
        }
    }
    out.push_str(&format!("--{b}--\r\n"));
    out.into_bytes()
}

/// A file's type by its name's extension (what's sent most).
pub fn kind_of(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "heic" => "image/heic",
        "svg" => "image/svg+xml",
        "txt" | "md" => "text/plain",
        "csv" => "text/csv",
        "html" | "htm" => "text/html",
        "ics" => "text/calendar",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        "json" => "application/json",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "odt" => "application/vnd.oasis.opendocument.text",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "eml" => "message/rfc822",
        _ => "application/octet-stream",
    }
}

/// A reply's subject: "Re: " before it, once.
pub fn reply_subject(subject: &str) -> String {
    let s = subject.trim();
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("re:") || lower.starts_with("aw:") || lower.starts_with("sv:") { s.to_owned() } else { format!("Re: {s}") }
}

/// A forward's subject: "Fwd: " before it, once.
pub fn forward_subject(subject: &str) -> String {
    let s = subject.trim();
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("fwd:") || lower.starts_with("fw:") { s.to_owned() } else { format!("Fwd: {s}") }
}

/// The conversation's ids after `m`: its References, then its own id.
pub fn references_after(m: &Mail) -> Vec<String> {
    let mut refs = m.references.clone();
    if refs.is_empty() && !m.in_reply_to.is_empty() {
        refs.push(m.in_reply_to.clone());
    }
    if !m.id.is_empty() && !refs.contains(&m.id) {
        refs.push(m.id.clone());
    }
    // (A long conversation's first and its last few: RFC 5322's advice.)
    if refs.len() > 20 {
        let first = refs[0].clone();
        let mut rest = refs.split_off(refs.len() - 19);
        rest.insert(0, first);
        refs = rest;
    }
    refs
}

/// Who a reply goes to: the message's Reply-To, else who sent it (one
/// of `me` sent it: to whom it went); with `all`, everyone else it went
/// to as well, in Cc: never `me`, nobody twice.
pub fn reply_to(m: &Mail, me: &[String], all: bool) -> (Vec<Person>, Vec<Person>) {
    let mine = |p: &Person| me.iter().any(|a| a.eq_ignore_ascii_case(&p.address));
    let sent_by_me = mine(&m.from);
    let mut to: Vec<Person> = if sent_by_me {
        m.to.clone()
    } else if !m.reply_to.is_empty() {
        m.reply_to.clone()
    } else {
        vec![m.from.clone()]
    };
    to.retain(|p| !p.address.is_empty());
    let mut cc = Vec::new();
    if all {
        for p in m.to.iter().chain(&m.cc) {
            if !mine(p) && !to.iter().chain(&cc).any(|q: &Person| q.address.eq_ignore_ascii_case(&p.address)) {
                cc.push(p.clone());
            }
        }
    }
    if to.is_empty() {
        to = std::mem::take(&mut cc);
    }
    (to, cc)
}

/// The message quoted under a reply: who wrote it and when (`said`, "On
/// Tue, Nov 17 at 9:02 AM, Ada Lovelace wrote:"), then each of its lines
/// after "> ".
pub fn quoted(text: &str, said: &str) -> String {
    let mut out = format!("\n\n{said}\n");
    for line in text.lines() {
        if line.starts_with('>') {
            out.push('>');
        } else {
            out.push_str("> ");
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// The message as a forward has it under the person's words: its
/// headers, then its text.
pub fn forwarded(m: &Mail, when: &str) -> String {
    let list = |ps: &[Person]| ps.iter().map(person_header).collect::<Vec<_>>().join(", ");
    let mut out = String::from("\n\n---------- Forwarded message ----------\n");
    out.push_str(&format!("From: {}\n", person_header(&m.from)));
    if !when.is_empty() {
        out.push_str(&format!("Date: {when}\n"));
    }
    out.push_str(&format!("Subject: {}\n", m.subject));
    if !m.to.is_empty() {
        out.push_str(&format!("To: {}\n", list(&m.to)));
    }
    if !m.cc.is_empty() {
        out.push_str(&format!("Cc: {}\n", list(&m.cc)));
    }
    out.push('\n');
    out.push_str(&m.text);
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mime;

    fn ada() -> Person {
        Person::new("Ada Lovelace", "ada@example.com")
    }

    /// A message with an attachment, written and read back: the same
    /// people, subject (not ASCII: encoded words), text (long lines and
    /// "é" through quoted-printable), ids and attachment.
    #[test]
    fn written_and_read_back() {
        let o = Outgoing {
            from: ada(),
            to: vec![Person::new("Böb, Jr.", "bob@example.org")],
            cc: vec![Person::new("", "cy@example.net")],
            bcc: vec![Person::new("", "dee@example.net")],
            subject: "Café plans — Thursday".into(),
            text: format!("Hi Bob,\n\nLet's meet at the café = {}\nend \n", "long ".repeat(30)),
            in_reply_to: "a1@example.org".into(),
            references: vec!["a0@example.org".into(), "a1@example.org".into()],
            attachments: vec![Attached { name: "Plan é.pdf".into(), kind: String::new(), bytes: (0..=255u8).collect() }],
            id: new_id("ada@example.com"),
            date: 1_794_923_102,
            zone: 60,
        };
        assert!(o.id.ends_with("@example.com"));
        let raw = message(&o);
        let text = String::from_utf8(raw.clone()).unwrap();
        assert!(text.contains("Date: Tue, 17 Nov 2026 14:45:02 +0100\r\n"), "{text}");
        assert!(text.lines().all(|l| l.len() <= 998) && !text.contains("dee@example.net"), "no Bcc in the message");
        let m = mime::read(&raw);
        assert_eq!((m.from.clone(), m.to.clone(), m.cc.clone()), (ada(), o.to.clone(), o.cc.clone()));
        assert_eq!(m.subject, "Café plans — Thursday");
        assert_eq!(m.text, o.text.trim_end().replace("end ", "end"));
        assert_eq!((m.id.as_str(), m.in_reply_to.as_str(), m.references.clone()), (o.id.as_str(), "a1@example.org", o.references.clone()));
        assert_eq!(m.date, Some(1_794_923_102));
        assert_eq!(m.attachments.len(), 1);
        assert_eq!((m.attachments[0].name.as_str(), m.attachments[0].kind.as_str(), m.attachments[0].size), ("Plan é.pdf", "application/pdf", 256));
        assert_eq!(mime::part(&raw, &m.attachments[0].part).unwrap().1, (0..=255u8).collect::<Vec<_>>());
        assert_eq!(o.recipients(), ["bob@example.org", "cy@example.net", "dee@example.net"]);
    }

    #[test]
    fn replies_start_right() {
        let m = mime::read(b"From: Bob <bob@example.org>\r\nReply-To: list@example.org\r\nTo: ada@example.com, Cy <cy@example.net>\r\nCc: dee@example.net, ADA@example.com\r\nSubject: Plans\r\nMessage-ID: <b2@example.org>\r\nReferences: <b0@example.org> <b1@example.org>\r\n\r\nHello\r\n> earlier\r\n");
        let me = ["ada@example.com".to_owned()];
        let (to, cc) = reply_to(&m, &me, false);
        assert_eq!((to, cc), (vec![Person::new("", "list@example.org")], vec![]));
        let (to, cc) = reply_to(&m, &me, true);
        assert_eq!(to, vec![Person::new("", "list@example.org")]);
        assert_eq!(cc.iter().map(|p| p.address.as_str()).collect::<Vec<_>>(), ["cy@example.net", "dee@example.net"]);
        assert_eq!(references_after(&m), ["b0@example.org", "b1@example.org", "b2@example.org"]);
        assert_eq!(
            (reply_subject("Plans"), reply_subject("RE: Plans"), forward_subject("Plans"), forward_subject("Fwd: x")),
            ("Re: Plans".into(), "RE: Plans".into(), "Fwd: Plans".into(), "Fwd: x".into())
        );
        assert_eq!(quoted("Hello\n> earlier", "On Tue, Bob wrote:"), "\n\nOn Tue, Bob wrote:\n> Hello\n>> earlier\n");
        // One I sent: a reply goes to whom it went.
        let mine = mime::read(b"From: Ada <ada@example.com>\r\nTo: bob@example.org\r\nSubject: x\r\n\r\ny");
        assert_eq!(reply_to(&mine, &me, false).0, vec![Person::new("", "bob@example.org")]);
    }

    #[test]
    fn ids_and_kinds_written_whole() {
        // An id read from another's header with a line break in it isn't
        // written into this one's (it would be a header of its own), nor a
        // media type that isn't one.
        let o = Outgoing {
            from: Person::new("Ada", "ada@example.com"),
            to: vec![Person::new("", "bob@example.org")],
            subject: "Hi".into(),
            text: "x".into(),
            id: "new@example.com".into(),
            in_reply_to: "a@b\r\nBcc: eve@evil.example".into(),
            references: vec!["r1@x".into(), "r2@x\r\nX-Evil: 1".into()],
            attachments: vec![Attached { name: "a.txt".into(), kind: "text/plain\r\nX-Evil: 1".into(), bytes: b"hi".to_vec() }],
            ..Outgoing::default()
        };
        let raw = String::from_utf8(message(&o)).unwrap();
        assert!(!raw.contains("eve@evil") && !raw.contains("X-Evil"), "{raw}");
        assert!(raw.contains("References: <r1@x>") && raw.contains("Content-Type: text/plain;"));
        assert_eq!(id_or_none("a@b c"), "");
        assert!(media_type("image/png") && !media_type("image/png; x=1") && !media_type("png"));
        // (An id that isn't one: no Message-ID at all, never "<>".)
        let raw = String::from_utf8(message(&Outgoing { id: "not one".into(), ..o })).unwrap();
        assert!(!raw.contains("Message-ID"), "{raw}");
    }

    #[test]
    fn header_words_and_names() {
        assert_eq!(header_words("Plain words"), "Plain words");
        assert_eq!(mime::decode_words(&header_words(&"Ünïcödé ".repeat(10))), "Ünïcödé ".repeat(10));
        assert_eq!(person_header(&Person::new("Lovelace, Ada", "ada@example.com")), "\"Lovelace, Ada\" <ada@example.com>");
        assert_eq!(person_header(&Person::new("", "ada@example.com")), "ada@example.com");
        // (A line break in a name or an address is no header of its own.)
        assert_eq!(person_header(&Person::new("Ada\r\nBcc: eve@example.net", "ada@example.com")), "\"Ada  Bcc: eve@example.net\" <ada@example.com>");
        assert!(!person_header(&Person::new("", "ada@example.com\r\nBcc: eve@example.net")).contains(['\r', '\n']));
        assert_eq!(named("filename", "a\"b.txt"), "filename=\"a_b.txt\"");
        assert_eq!(named("filename", "é.txt"), "filename*=utf-8''%C3%A9.txt");
        assert_eq!(quoted_printable("a=b \nx"), "a=3Db=20\r\nx");
        assert_eq!(date_header(0, -480), "Wed, 31 Dec 1969 16:00:00 -0800");
    }
}
