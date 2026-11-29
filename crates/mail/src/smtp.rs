//! Mail sent: SMTP submission (RFC 6409), native as the reading is.
//! Gmail's and Fastmail's servers take it over TLS from the first byte
//! (port 465), or on 587 after STARTTLS (RFC 3207); a Google account
//! signs in with its token (`AUTH XOAUTH2`), an app password with `AUTH
//! PLAIN`. The message goes as it's written (`compose::message`), its
//! lines' leading dots doubled (RFC 5321 4.5.2). A test's stand-in
//! (`OLO_MAIL_SMTP`, `HOST:PORT`) is plain TCP on loopback
//! (`standin::Smtp`).

use std::{
    io::{self, BufRead, BufReader, Read as _, Write},
    net::TcpStream,
};

use base64::Engine as _;

use crate::{Account, Auth, PATIENCE, Provider, Stream, connect, tls_config};

/// The most a server's answer is read of.
const MOST_REPLY: usize = 64 << 10;

/// Where mail is handed over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Submission {
    /// TLS from the first byte (port 465).
    Tls(String, u16),
    /// Plain, then TLS once the server says it's ready (port 587).
    StartTls(String, u16),
    /// A stand-in, plain on loopback.
    Plain(String),
}

impl Provider {
    /// Its submission server.
    pub fn smtp_host(self) -> &'static str {
        match self {
            Provider::Gmail => "smtp.gmail.com",
            Provider::Fastmail => "smtp.fastmail.com",
        }
    }

    /// It puts what's sent in Sent Mail itself (Gmail does: a copy
    /// appended too would be there twice).
    pub fn keeps_sent(self) -> bool {
        matches!(self, Provider::Gmail)
    }
}

impl Submission {
    /// The account's provider's server, or the stand-in this process or
    /// a test names (`OLO_MAIL_SMTP`, only beside `OLO_MAIL_IMAP`: one
    /// alone is Err, nothing sent).
    pub fn of(account: &Account) -> Result<Submission, String> {
        Ok(match crate::standin_smtp()? {
            Some(at) => Submission::Plain(at),
            None => Submission::Tls(account.provider.smtp_host().to_owned(), 465),
        })
    }
}

/// A connection to a submission server.
struct Conn {
    stream: BufReader<Stream>,
}

impl Conn {
    fn open(at: &Submission) -> Result<Conn, String> {
        let raw = match at {
            Submission::Plain(addr) => {
                let (host, port) = addr.rsplit_once(':').ok_or("no port")?;
                if !crate::loopback(host) {
                    return Err(format!("{host} isn’t this computer: a stand-in is only spoken to on loopback"));
                }
                Stream::Plain(connect(host, port.parse().map_err(|_| "no port")?)?)
            }
            Submission::StartTls(host, port) => Stream::Plain(connect(host, *port)?),
            Submission::Tls(host, port) => tls(host, connect(host, *port)?)?,
        };
        if let Stream::Plain(s) = &raw {
            s.set_read_timeout(Some(PATIENCE)).map_err(|e| e.to_string())?;
            s.set_write_timeout(Some(PATIENCE)).map_err(|e| e.to_string())?;
        }
        Ok(Conn { stream: BufReader::new(raw) })
    }

    /// The server's answer: its code and its lines' words (at most
    /// [`MOST_REPLY`] bytes of them, each line at most 4 KB: past that
    /// it's no mail server's, and the answer is let go of).
    fn reply(&mut self) -> Result<(u16, String), String> {
        let mut said = String::new();
        // (So many lines at most: empty ones "250-" for ever grew nothing,
        // and were read for ever: Astra's review.)
        for _ in 0..MOST_REPLY_LINES {
            let mut line = String::new();
            let n = io::Read::by_ref(&mut self.stream).take(4096).read_line(&mut line).map_err(|e| format!("the mail server stopped answering ({e})"))?;
            if n == 0 {
                return Err("the mail server closed the connection".into());
            }
            if !line.ends_with('\n') || said.len() + line.len() > MOST_REPLY {
                return Err("the mail server said too much to read".into());
            }
            let line = line.trim_end();
            let code: u16 = line.get(..3).and_then(|c| c.parse().ok()).ok_or_else(|| format!("the mail server said something unexpected: {line}"))?;
            if !said.is_empty() {
                said.push('\n');
            }
            said.push_str(line.get(4..).unwrap_or_default());
            // ("250-" goes on; "250 " is the last line.)
            if line.as_bytes().get(3) != Some(&b'-') {
                return Ok((code, said));
            }
        }
        Err("the mail server said too much to read".into())
    }

    fn send(&mut self, line: &str) -> Result<(), String> {
        let s = self.stream.get_mut();
        s.write_all(format!("{line}\r\n").as_bytes()).map_err(|e| format!("couldn’t write to the mail server ({e})"))?;
        s.flush().map_err(|e| e.to_string())
    }

    /// Send `line`, and want an answer of `ok` (its first digit's kind:
    /// 2 or 3).
    fn ask(&mut self, line: &str, ok: &[u16]) -> Result<(u16, String), String> {
        self.send(line)?;
        let (code, said) = self.reply()?;
        if ok.contains(&code) { Ok((code, said)) } else { Err(format!("{code} {said}")) }
    }

    /// TLS over what was plain, after STARTTLS.
    fn upgrade(self, host: &str) -> Result<Conn, String> {
        if !self.stream.buffer().is_empty() {
            return Err("the mail server spoke before TLS began".into());
        }
        match self.stream.into_inner() {
            Stream::Plain(s) => Ok(Conn { stream: BufReader::new(tls(host, s)?) }),
            tls @ Stream::Tls(_) => Ok(Conn { stream: BufReader::new(tls) }),
        }
    }
}

/// `socket` with TLS over it, the system's certificates checking `host`.
fn tls(host: &str, socket: TcpStream) -> Result<Stream, String> {
    socket.set_read_timeout(Some(PATIENCE)).map_err(|e| e.to_string())?;
    socket.set_write_timeout(Some(PATIENCE)).map_err(|e| e.to_string())?;
    let name = rustls::pki_types::ServerName::try_from(host.to_owned()).map_err(|e| e.to_string())?;
    let mut session = rustls::ClientConnection::new(tls_config()?, name).map_err(|e| e.to_string())?;
    let mut sock = socket.try_clone().map_err(|e| e.to_string())?;
    while session.is_handshaking() {
        session.complete_io(&mut sock).map_err(|e| format!("{host}: {e}"))?;
    }
    Ok(Stream::Tls(Box::new(rustls::StreamOwned::new(session, socket))))
}

/// The message's lines as DATA sends them: CRLF each, a leading dot
/// doubled, then the lone dot that ends it.
pub fn stuffed(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 64);
    let mut start = true;
    let mut i = 0;
    while i < data.len() {
        let b = data[i];
        if start && b == b'.' {
            out.push(b'.');
        }
        if b == b'\n' && (i == 0 || data[i - 1] != b'\r') {
            out.push(b'\r');
        }
        out.push(b);
        start = b == b'\n';
        i += 1;
    }
    if !out.ends_with(b"\r\n") {
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b".\r\n");
    out
}

/// The most lines one reply is read to.
const MOST_REPLY_LINES: usize = 1000;

/// What an Err of [`send`] begins with where the message was given to
/// the server whole but its answer never came (the connection went):
/// it may have been sent, so it isn't sent again unasked (twice to
/// each: Astra's review).
pub const MAYBE_SENT: &str = "it may have been sent";

/// How a submission went wrong.
enum Failure {
    /// The server couldn't be reached: nothing was said to it.
    Unreachable(String),
    /// It said no, or went before it was given the message: not sent.
    Refused(String),
    /// The message was given whole; whether it was taken wasn't heard.
    Unknown(String),
}

impl Failure {
    fn said(self) -> String {
        match self {
            Failure::Unreachable(e) | Failure::Refused(e) => e,
            Failure::Unknown(e) => format!("{MAYBE_SENT}: the server was given it, but the connection went before it said it took it ({e}); look in Sent before sending it again"),
        }
    }
}

/// Send `data` (a whole message) from `from` to each of `to`, signed in
/// to the account's submission server. Blocking: a worker's. Err: why,
/// beginning [`MAYBE_SENT`] where that's so.
pub fn send(account: &Account, auth: &Auth, from: &str, to: &[String], data: &[u8]) -> Result<(), String> {
    let at = Submission::of(account)?;
    match submit(&at, account, auth, from, to, data) {
        // (Port 465 unreachable where 587 may not be: a network that lets
        // only the usual one through. Only when nothing was said to 465:
        // a refusal there whose words held "couldn't be reached" sent it
        // again through 587: Astra's review. 587's own answer is told
        // unless it couldn't be reached either.)
        Err(Failure::Unreachable(e)) if matches!(at, Submission::Tls(..)) => match submit(&Submission::StartTls(account.provider.smtp_host().to_owned(), 587), account, auth, from, to, data) {
            Err(Failure::Unreachable(_)) => Err(e),
            r => r.map_err(Failure::said),
        },
        r => r.map_err(Failure::said),
    }
}

/// An envelope's address as SMTP takes it: one with a line break, a NUL,
/// a space or angle brackets in it is refused (it would end the command
/// it's in, and say another), nothing written.
fn envelope(address: &str) -> Result<&str, String> {
    let bad = address.is_empty() || address.contains(['\r', '\n', '\0', '<', '>', ' ', '\t']) || !address.contains('@');
    if bad { Err(format!("“{}” isn’t an address mail can be sent to", address.escape_debug())) } else { Ok(address) }
}

/// [`send`] through `at`.
pub fn send_at(at: &Submission, account: &Account, auth: &Auth, from: &str, to: &[String], data: &[u8]) -> Result<(), String> {
    submit(at, account, auth, from, to, data).map_err(Failure::said)
}

fn submit(at: &Submission, account: &Account, auth: &Auth, from: &str, to: &[String], data: &[u8]) -> Result<(), Failure> {
    let refused = Failure::Refused;
    if to.is_empty() {
        return Err(refused("there’s no one to send it to".into()));
    }
    let from = envelope(from).map_err(refused)?;
    let to = to.iter().map(|r| envelope(r)).collect::<Result<Vec<_>, _>>().map_err(refused)?;
    let c = Conn::open(at).map_err(Failure::Unreachable)?;
    let mut c = greeted(at, c).map_err(refused)?;
    told(account, auth, from, &to, &mut c).map_err(refused)?;
    let body = stuffed(data);
    let s = c.stream.get_mut();
    s.write_all(&body).map_err(|e| Failure::Unknown(format!("couldn’t write all of it to the mail server ({e})")))?;
    s.flush().map_err(|e| Failure::Unknown(e.to_string()))?;
    let (code, said) = c.reply().map_err(Failure::Unknown)?;
    if code != 250 {
        return Err(refused(format!("the message wasn’t taken ({code} {said})")));
    }
    let _ = c.ask("QUIT", &[221]);
    Ok(())
}

/// The server's greeting, and ours (over TLS from here, where it's
/// STARTTLS).
fn greeted(at: &Submission, mut c: Conn) -> Result<Conn, String> {
    let (code, said) = c.reply()?;
    if code != 220 {
        return Err(format!("the mail server didn’t greet ({code} {said})"));
    }
    c.ask("EHLO olo.local", &[250])?;
    if let Submission::StartTls(host, _) = at {
        c.ask("STARTTLS", &[220])?;
        c = c.upgrade(host)?;
        c.ask("EHLO olo.local", &[250])?;
    }
    Ok(c)
}

/// The talk before a message's words: signed in, who it's from and to,
/// and DATA's go-ahead. Err: nothing was sent.
fn told(account: &Account, auth: &Auth, from: &str, to: &[&str], c: &mut Conn) -> Result<(), String> {
    let refused =
        |e: String| -> String { if e.starts_with('5') || e.starts_with('4') { format!("{} didn’t take the account’s sign-in for sending ({})", account.provider.name(), e.trim()) } else { e } };
    let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
    match auth {
        Auth::Token(token) => {
            let said = b64(&format!("user={}\x01auth=Bearer {token}\x01\x01", account.address));
            c.send(&format!("AUTH XOAUTH2 {said}"))?;
            let (code, why) = c.reply()?;
            match code {
                235 => {}
                // (Refused: why, in a line of its own, answered with an
                // empty one before the server says no.)
                334 => {
                    c.send("")?;
                    let (code, said) = c.reply()?;
                    return Err(refused(format!("{code} {said} {why}")));
                }
                _ => return Err(refused(format!("{code} {why}"))),
            }
        }
        Auth::Password(password) => {
            let pass: String = password.chars().filter(|c| !c.is_whitespace()).collect();
            c.ask(&format!("AUTH PLAIN {}", b64(&format!("\0{}\0{pass}", account.address))), &[235]).map_err(refused)?;
        }
    }
    c.ask(&format!("MAIL FROM:<{from}>"), &[250])?;
    for r in to {
        c.ask(&format!("RCPT TO:<{r}>"), &[250, 251]).map_err(|e| format!("{r} was refused ({e})"))?;
    }
    c.ask("DATA", &[354])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::standin;

    #[test]
    fn dots_and_lines() {
        assert_eq!(stuffed(b".hidden\nplain\r\n..two\n"), b"..hidden\r\nplain\r\n...two\r\n.\r\n");
        assert_eq!(stuffed(b"no end"), b"no end\r\n.\r\n");
    }

    /// Sent through the stand-in: signed in (an app password, a Google
    /// token), each recipient told, the message as it was written, its
    /// dots undone; a wrong password and a stale token said plainly.
    #[test]
    fn sends_through_the_standin() {
        let smtp = standin::Smtp::start();
        let at = Submission::Plain(smtp.address());
        let me = Account { provider: Provider::Fastmail, address: "ada@example.org".into() };
        let msg = b"From: ada@example.org\r\nTo: bob@example.com\r\nSubject: Hi\r\n\r\n.a dot first\r\nBye\r\n";
        send_at(&at, &me, &Auth::Password("app pass".into()), "ada@example.org", &["bob@example.com".into(), "cy@example.net".into()], msg).unwrap();
        let sent = smtp.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!((sent[0].user.as_str(), sent[0].from.as_str()), ("ada@example.org", "ada@example.org"));
        assert_eq!(sent[0].to, ["bob@example.com", "cy@example.net"]);
        assert_eq!(sent[0].data, String::from_utf8_lossy(msg));
        let gmail = Account { provider: Provider::Gmail, address: "ada@example.com".into() };
        send_at(&at, &gmail, &Auth::Token(standin::TOKEN.into()), "ada@example.com", &["bob@example.com".into()], msg).unwrap();
        assert_eq!(smtp.sent()[1].user, "ada@example.com");
        let e = send_at(&at, &me, &Auth::Password("wrong".into()), "ada@example.org", &["bob@example.com".into()], msg).unwrap_err();
        assert!(e.starts_with("Fastmail didn’t take the account’s sign-in for sending"), "{e}");
        let e = send_at(&at, &gmail, &Auth::Token("stale".into()), "ada@example.com", &["bob@example.com".into()], msg).unwrap_err();
        assert!(e.starts_with("Gmail didn’t take"), "{e}");
        assert_eq!(smtp.sent().len(), 2, "nothing sent without signing in");
        // An envelope address with a line break (a command of its own
        // after it) or brackets: refused before anything's written.
        let before = smtp.sent().len();
        for bad in ["bob@example.com>\r\nRCPT TO:<eve@example.net", "bob@example.com\nDATA", "<bob@example.com>", "bob example.com"] {
            let e = send_at(&at, &me, &Auth::Password("app pass".into()), "ada@example.org", &[bad.into()], msg).unwrap_err();
            assert!(e.contains("isn’t an address"), "{e}");
        }
        assert!(send_at(&at, &me, &Auth::Password("app pass".into()), "ada@example.org\r\nRSET", &["bob@example.com".into()], msg).is_err());
        assert_eq!(smtp.sent().len(), before);
        // Plain words only to this computer: a stand-in somewhere else
        // is never spoken to.
        let e = send_at(&Submission::Plain("192.0.2.1:25".into()), &me, &Auth::Password("app pass".into()), "ada@example.org", &["bob@example.com".into()], msg).unwrap_err();
        assert!(e.contains("isn’t this computer"), "{e}");
        assert!(crate::loopback("127.0.0.1") && crate::loopback("[::1]") && crate::loopback("localhost") && !crate::loopback("smtp.example.com"));
    }
}
