//! The connection to a Cast receiver: TLS, and messages both ways
//! ([`super::message`]) for as long as it's open. One thread reads
//! them: the receiver's PINGs are answered there (it closes a connection
//! that doesn't), answers go to whoever asked, and the rest is told to
//! whoever opened the connection.
//!
//! **Who's there isn't proved.** A receiver's certificate is one it
//! signed itself, made again every day or two, so there is nothing to
//! check it against, and Cast has no pairing. Google's own sender asks
//! the device to sign for its certificate with a key of Google's, which
//! says it's a device Google licensed, not that it's this person's. So
//! what is said here is enciphered against whoever listens, and whoever
//! on the person's own network answers as the receiver is taken for it.

use std::{
    collections::HashMap,
    io::{ErrorKind, Read as _, Write as _},
    net::{Shutdown, SocketAddr, TcpStream},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
        mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use rustls::{
    ClientConnection, Connection, DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use serde_json::{Value, json};

use super::{Error, message::Message};
use crate::play::Trace;

/// This side, and the receiver itself (an app it runs has a name of its
/// own, its `transportId`).
const US: &str = "sender-0";
pub(crate) const RECEIVER: &str = "receiver-0";

/// The namespaces spoken here.
pub(super) const CONNECTION: &str = "urn:x-cast:com.google.cast.tp.connection";
pub(super) const HEARTBEAT: &str = "urn:x-cast:com.google.cast.tp.heartbeat";
pub(crate) const RECEIVERS: &str = "urn:x-cast:com.google.cast.receiver";

/// Quiet for this long, the receiver is asked whether it's there; for
/// four of them, it's gone.
const BEAT: Duration = Duration::from_secs(5);

/// Something the receiver said that wasn't only an answer to a question,
/// or that the connection is over (None).
pub(crate) type Heard = Box<dyn Fn(Option<(&str, &Value)>) + Send + Sync>;

/// A TLS connection's state, and the socket what it says goes to. (What
/// comes is read from the socket without holding this.)
pub(super) struct Tls {
    pub conn: Connection,
    pub tcp: TcpStream,
}

impl Tls {
    pub fn say(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.conn.writer().write_all(bytes)?;
        while self.conn.wants_write() {
            self.conn.write_tls(&mut self.tcp)?;
        }
        Ok(())
    }
}

struct Shared {
    tls: Mutex<Tls>,
    /// Questions not answered yet, by their number.
    asked: Mutex<HashMap<u64, mpsc::Sender<Value>>>,
    number: AtomicU64,
    /// What the receiver last said of itself (`RECEIVER_STATUS`: the app
    /// it runs, its volume).
    status: Mutex<Value>,
    changed: Condvar,
    closed: AtomicBool,
    heard: Heard,
    trace: Option<Trace>,
}

/// Any certificate (above).
#[derive(Debug)]
struct Anyone;

impl ServerCertVerifier for Anyone {
    fn verify_server_cert(&self, _: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(&self, _: &[u8], _: &CertificateDer<'_>, _: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(&self, _: &[u8], _: &CertificateDer<'_>, _: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        use SignatureScheme as S;
        vec![S::ECDSA_NISTP256_SHA256, S::ECDSA_NISTP384_SHA384, S::ED25519, S::RSA_PSS_SHA256, S::RSA_PSS_SHA384, S::RSA_PSS_SHA512, S::RSA_PKCS1_SHA256, S::RSA_PKCS1_SHA384, S::RSA_PKCS1_SHA512]
    }
}

pub(crate) struct Channel {
    shared: Arc<Shared>,
    tcp: TcpStream,
    local: SocketAddr,
    reader: Option<JoinHandle<()>>,
}

impl Channel {
    /// The receiver at `at` connected to, `wait` at most for each step.
    /// What it says by itself is told to `heard`, on a thread that waits
    /// for nothing else (never ask it something from there).
    pub fn open(at: SocketAddr, wait: Duration, trace: Option<Trace>, heard: Heard) -> Result<Channel, Error> {
        let io = |e: std::io::Error| Error::Unreachable(e.to_string());
        let mut tcp = TcpStream::connect_timeout(&at, wait).map_err(io)?;
        let _ = tcp.set_nodelay(true);
        tcp.set_read_timeout(Some(wait)).map_err(io)?;
        tcp.set_write_timeout(Some(wait)).map_err(io)?;
        let config = rustls::ClientConfig::builder_with_provider(Arc::new(olo_pqc::tls::provider()))
            .with_safe_default_protocol_versions()
            .map_err(|e| Error::Unreachable(e.to_string()))?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Anyone))
            .with_no_client_auth();
        let mut conn = Connection::from(ClientConnection::new(Arc::new(config), ServerName::from(at.ip())).map_err(|e| Error::Unreachable(e.to_string()))?);
        while conn.is_handshaking() {
            conn.complete_io(&mut tcp).map_err(io)?;
        }
        let local = tcp.local_addr().map_err(io)?;
        // (From here on, how long the reader waits before it asks.)
        tcp.set_read_timeout(Some(BEAT)).map_err(io)?;
        let shared = Arc::new(Shared {
            tls: Mutex::new(Tls { conn, tcp: tcp.try_clone().map_err(io)? }),
            asked: Mutex::default(),
            number: AtomicU64::new(1),
            status: Mutex::new(Value::Null),
            changed: Condvar::new(),
            closed: AtomicBool::new(false),
            heard,
            trace,
        });
        let reader = {
            let (shared, tcp) = (shared.clone(), tcp.try_clone().map_err(io)?);
            std::thread::Builder::new().name("cast-read".into()).spawn(move || read(&shared, tcp)).map_err(io)?
        };
        let channel = Channel { shared, tcp, local, reader: Some(reader) };
        channel.connect(RECEIVER)?;
        Ok(channel)
    }

    /// This computer's address, as the receiver reaches it.
    pub fn local(&self) -> SocketAddr {
        self.local
    }

    pub fn say(&self, to: &str, namespace: &str, what: &Value) -> Result<(), Error> {
        self.shared.say(to, namespace, what)
    }

    /// Something asked, its answer not waited for.
    #[cfg(feature = "show")]
    pub fn tell(&self, to: &str, namespace: &str, mut what: Value) -> Result<(), Error> {
        what["requestId"] = json!(self.shared.number.fetch_add(1, Relaxed));
        self.say(to, namespace, &what)
    }

    /// Whoever is called `to` over there will be spoken to (it hears
    /// nothing before).
    pub fn connect(&self, to: &str) -> Result<(), Error> {
        self.say(to, CONNECTION, &json!({ "type": "CONNECT", "origin": {} }))
    }

    /// A question, and its answer (`wait` at most). Its number goes in
    /// `field`: `requestId`, or a mirroring session's `seqNum`.
    pub fn ask(&self, to: &str, namespace: &str, field: &str, mut what: Value, wait: Duration) -> Result<Value, Error> {
        let number = self.shared.number.fetch_add(1, Relaxed);
        what[field] = json!(number);
        let (tx, rx) = mpsc::channel();
        self.shared.asked.lock().unwrap().insert(number, tx);
        // (Closed meanwhile: whoever waits then has been let go already.)
        let answer = match self.shared.closed.load(Relaxed) {
            true => Err(Error::Closed),
            false => self.say(to, namespace, &what).and_then(|()| {
                rx.recv_timeout(wait).map_err(|e| match e {
                    mpsc::RecvTimeoutError::Timeout => Error::Silent,
                    mpsc::RecvTimeoutError::Disconnected => Error::Closed,
                })
            }),
        };
        self.shared.asked.lock().unwrap().remove(&number);
        answer
    }

    /// The receiver's status once `ready` finds in it what's waited for.
    pub fn status<T>(&self, wait: Duration, mut ready: impl FnMut(&Value) -> Option<T>) -> Result<T, Error> {
        let deadline = Instant::now() + wait;
        let mut status = self.shared.status.lock().unwrap();
        loop {
            if let Some(found) = ready(&status) {
                return Ok(found);
            }
            if self.shared.closed.load(Relaxed) {
                return Err(Error::Closed);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Error::Silent);
            }
            status = self.shared.changed.wait_timeout(status, left).unwrap().0;
        }
    }
}

impl Channel {
    /// Goodbye, and the connection over: whoever waits on it is let go.
    pub fn close(&self) {
        if !self.shared.closed.load(Relaxed) {
            let _ = self.say(RECEIVER, CONNECTION, &json!({ "type": "CLOSE" }));
        }
        self.shared.closed.store(true, Relaxed);
        let _ = self.tcp.shutdown(Shutdown::Both);
    }
}

impl Drop for Channel {
    fn drop(&mut self) {
        self.close();
        // (Let go by its own thread, it can't wait for itself.)
        if let Some(reader) = self.reader.take().filter(|r| r.thread().id() != std::thread::current().id()) {
            let _ = reader.join();
        }
    }
}

impl Shared {
    fn say(&self, to: &str, namespace: &str, what: &Value) -> Result<(), Error> {
        self.tell(|| format!("to {to}: {}", brief(what)), namespace);
        let m = Message { from: US.into(), to: to.into(), namespace: namespace.into(), text: what.to_string() };
        self.tls.lock().unwrap().say(&m.write()).map_err(|e| Error::Unreachable(e.to_string()))
    }

    /// The trace told of what's said (the heartbeats aside).
    fn tell(&self, line: impl FnOnce() -> String, namespace: &str) {
        if let Some(trace) = self.trace.as_ref().filter(|_| namespace != HEARTBEAT) {
            trace(&line());
        }
    }

    fn took(&self, m: &Message) {
        let Ok(said) = serde_json::from_str::<Value>(&m.text) else { return };
        let kind = said["type"].as_str().unwrap_or_default();
        self.tell(|| format!("{} says: {}", m.from, brief(&said)), &m.namespace);
        match (m.namespace.as_str(), kind) {
            (HEARTBEAT, "PING") => return drop(self.say(&m.from, HEARTBEAT, &json!({ "type": "PONG" }))),
            (HEARTBEAT, _) => return,
            (RECEIVERS, "RECEIVER_STATUS") => {
                *self.status.lock().unwrap() = said["status"].clone();
                self.changed.notify_all();
            }
            _ => {}
        }
        // (Told before the answer goes to whoever asked: they find what
        // it changed already changed.)
        (self.heard)(Some((&m.from, &said)));
        if let Some(number) = said["requestId"].as_u64().or(said["seqNum"].as_u64())
            && let Some(asked) = self.asked.lock().unwrap().remove(&number)
        {
            let _ = asked.send(said);
        }
    }
}

/// The reading thread's work, until the connection is over.
fn read(shared: &Shared, mut tcp: TcpStream) {
    let mut came = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    let mut quiet = 0;
    let why = loop {
        // (What came with the handshake first: nothing more may come.)
        match take(shared, &mut came) {
            Ok(messages) => messages.iter().for_each(|m| shared.took(m)),
            Err(why) => break why,
        }
        match tcp.read(&mut buf) {
            Ok(0) => break "it closed the connection".to_owned(),
            Ok(n) => {
                quiet = 0;
                let mut tls = shared.tls.lock().unwrap();
                let mut rest = &buf[..n];
                let fed = loop {
                    if rest.is_empty() {
                        break Ok(());
                    }
                    if let Err(e) = tls.conn.read_tls(&mut rest) {
                        break Err(e.to_string());
                    }
                    if let Err(e) = tls.conn.process_new_packets() {
                        break Err(e.to_string());
                    }
                    if let Err(e) = plain(&mut tls.conn, &mut came) {
                        break Err(e);
                    }
                };
                if let Err(why) = fed {
                    break why;
                }
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                quiet += 1;
                if quiet >= 4 {
                    break "it stopped answering".to_owned();
                }
                let _ = shared.say(RECEIVER, HEARTBEAT, &json!({ "type": "PING" }));
            }
            Err(e) => break e.to_string(),
        }
    };
    if !shared.closed.swap(true, Relaxed)
        && let Some(trace) = &shared.trace
    {
        trace(&format!("the connection is over: {why}"));
    }
    // Everyone who waits on it let go.
    shared.asked.lock().unwrap().clear();
    drop(shared.status.lock().unwrap());
    shared.changed.notify_all();
    (shared.heard)(None);
}

/// What was deciphered and not read yet, added to `came`.
pub(super) fn plain(conn: &mut Connection, came: &mut Vec<u8>) -> Result<(), String> {
    let mut buf = [0u8; 4096];
    loop {
        match conn.reader().read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => came.extend(&buf[..n]),
            Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(()),
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// The whole messages in what came.
fn take(shared: &Shared, came: &mut Vec<u8>) -> Result<Vec<Message>, String> {
    plain(&mut shared.tls.lock().unwrap().conn, came)?;
    let mut messages = Vec::new();
    while let Some(m) = Message::next(came)? {
        messages.push(m);
    }
    Ok(messages)
}

/// A message in a line, for the trace: not all of a long one, and never
/// a stream's keys or where a film is served.
fn brief(said: &Value) -> String {
    fn hide(v: &mut Value) {
        match v {
            Value::Object(o) => {
                for (k, v) in o.iter_mut() {
                    if matches!(k.as_str(), "aesKey" | "aesIvMask" | "contentId" | "contentUrl") {
                        *v = json!("…");
                    } else {
                        hide(v);
                    }
                }
            }
            Value::Array(a) => a.iter_mut().for_each(hide),
            _ => {}
        }
    }
    let mut said = said.clone();
    hide(&mut said);
    let text = said.to_string();
    if text.chars().count() > 900 { text.chars().take(900).chain(['…']).collect() } else { text }
}
