//! The service: answers on the ticked networks' own addresses while
//! Remote Desktop is on and nothing otherwise, runs each connection's
//! handshake, gives one device the session at a time, and says what it
//! is doing (`olo_protocol::remote_desktop::State`). It waits on what
//! changes (its settings, the networks, connections) and on nothing else.

use std::{
    collections::{BTreeMap, HashMap},
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use ironrdp_server::{PendingSession, RdpServer, ServerError, ServerEvent};
use olo_protocol::remote_desktop::{self as rd, CantListen, Connected, Connection, Device, Listening, Network, Present, Recent, Refusal, Settings, State, Status};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{mpsc, watch},
    task::JoinHandle,
};
use zeroize::Zeroizing;

use crate::{cert, limits::Limits, net, secret, server, session::Session, tailscale};

/// What wakes the service from other threads.
#[derive(Debug)]
pub enum Wake {
    /// The settings, or the keyring's lock, changed.
    Settings,
    /// An address or a link changed.
    Network,
    /// The Wi-Fi network joined: its adapter and its name.
    Wifi(Option<(String, String)>),
    /// `olo-remote-desktop --disconnect` (SIGUSR1).
    Disconnect,
    /// The service is asked to end (SIGTERM, SIGINT).
    Stop,
}

/// What the service's own tasks tell it.
enum Done {
    Accepted(TcpStream, SocketAddr, Network),
    Handshake {
        peer: SocketAddr,
        network: Network,
        session: Arc<Session>,
        server: Box<RdpServer>,
        result: Result<Box<PendingSession>, Failed>,
    },
    Ended {
        id: u64,
    },
    /// A handshake's task ended without saying how (a panic in IronRDP).
    Lost,
}

/// Held by a handshake's task: if the task ends without its answer (a
/// panic on what a client sent), the service still gives back its place
/// among those waiting at the password.
struct Handshaking(Option<mpsc::UnboundedSender<Done>>);

impl Handshaking {
    fn answer(mut self, done: Done) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(done);
        }
    }
}

impl Drop for Handshaking {
    fn drop(&mut self) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(Done::Lost);
        }
    }
}

/// Held by a session's task: however it ends (a panic too), the session
/// stops and the service hears it ended.
struct Over {
    id: u64,
    session: Arc<Session>,
    ended: watch::Sender<bool>,
    done: mpsc::UnboundedSender<Done>,
}

impl Drop for Over {
    fn drop(&mut self) {
        self.session.stop();
        let _ = self.ended.send(true);
        let _ = self.done.send(Done::Ended { id: self.id });
    }
}

enum Failed {
    /// A wrong user name or password.
    WrongPassword,
    /// Anything else: a dropped connection, a client that doesn't speak
    /// NLA, the time up.
    Other,
}

/// The device connected now.
struct Current {
    id: u64,
    session: Arc<Session>,
    address: IpAddr,
    since: u64,
    connected: Connected,
    /// True once its connection has ended and app_server has given the
    /// computer back.
    ended: watch::Receiver<bool>,
}

/// What NLA checks and TLS shows, while Remote Desktop is on.
pub struct Keys {
    pub tls: Arc<rustls::ServerConfig>,
    pub public_key: Vec<u8>,
    pub fingerprint: String,
    pub credential: Zeroizing<String>,
}

/// Every network the computer is on and its addresses, given the Wi-Fi
/// network joined (its adapter and name).
pub type Addresses = dyn Fn(Option<(&str, &str)>) -> BTreeMap<Network, Vec<IpAddr>> + Send + Sync;

/// What the service reads and reaches outside itself: the person's
/// files and sockets, the system's addresses, the keyring. A test gives
/// it a world of its own, so it touches nothing of the person's session.
pub struct World {
    pub settings: PathBuf,
    pub state: PathBuf,
    pub recent: PathBuf,
    /// app_server's Remote Desktop socket.
    pub app_server: PathBuf,
    /// The Wayland display REMOTE-1 is captured from (None:
    /// `WAYLAND_DISPLAY`'s).
    pub wayland: Option<String>,
    pub port: u16,
    pub present: Box<Addresses>,
    pub keys: Box<dyn Fn() -> Result<Keys, String> + Send + Sync>,
    pub tailscale_name: Box<dyn Fn() -> Option<String> + Send + Sync>,
    pub whois: Box<dyn Fn(SocketAddr) -> Option<String> + Send + Sync>,
    /// Keep the computer awake until what it returns is dropped.
    pub keep_awake: Box<dyn Fn() -> Option<Box<dyn Send>> + Send + Sync>,
    /// Told each state as it's published.
    pub published: Box<dyn Fn(&State) + Send + Sync>,
}

impl World {
    /// The person's own.
    pub fn real() -> World {
        World {
            settings: Settings::path(),
            state: State::path(),
            recent: Recent::path(),
            app_server: rd::socket(&olo_xdg::runtime_dir(), &olo_xdg::display_name()),
            wayland: None,
            port: rd::PORT,
            present: Box::new(net::present),
            keys: Box::new(|| {
                let identity = cert::load_or_make(&rd::kept_dir())?;
                let password = secret::load_or_make()?;
                Ok(Keys { tls: identity.tls, public_key: identity.public_key, fingerprint: identity.fingerprint, credential: secret::credential(&password) })
            }),
            tailscale_name: Box::new(tailscale::own_name),
            whois: Box::new(tailscale::whois),
            keep_awake: Box::new(|| {
                let mut c = olo_protocol::Client::connect().ok()?;
                c.request(&olo_protocol::Request::KeepAwake { why: "Remote Desktop".into() }).ok()?;
                Some(Box::new(c) as Box<dyn Send>)
            }),
            published: Box::new(|_| {}),
        }
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The account's user name, which a device signs in with.
pub fn user() -> String {
    // SAFETY: getpwuid_r into a buffer of ours.
    unsafe {
        let mut pw: libc::passwd = std::mem::zeroed();
        let mut out: *mut libc::passwd = std::ptr::null_mut();
        let mut buf = vec![0 as libc::c_char; 4096];
        if libc::getpwuid_r(libc::getuid(), &mut pw, buf.as_mut_ptr(), buf.len(), &mut out) == 0 && !out.is_null() {
            return std::ffi::CStr::from_ptr(pw.pw_name).to_string_lossy().into_owned();
        }
    }
    std::env::var("USER").unwrap_or_default()
}

/// Whether a handshake ended on a wrong user name or password: sspi's
/// `LogonDenied` or `NoCredentials`, anywhere in the error's chain.
pub fn wrong_password(error: &ServerError) -> bool {
    let mut at: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(e) = at {
        if let Some(sspi) = e.downcast_ref::<sspi::Error>() {
            return matches!(sspi.error_type, sspi::ErrorKind::LogonDenied | sspi::ErrorKind::NoCredentials);
        }
        at = e.source();
    }
    false
}

/// TCP keepalive: a device that vanished (a laptop shut) is noticed in
/// about a minute.
fn keepalive(stream: &TcpStream) {
    use std::os::fd::AsRawFd as _;
    let fd = stream.as_raw_fd();
    let set = |level, name, value: libc::c_int| {
        // SAFETY: an int option on our own socket.
        unsafe { libc::setsockopt(fd, level, name, (&raw const value).cast(), size_of::<libc::c_int>() as libc::socklen_t) };
    };
    set(libc::SOL_SOCKET, libc::SO_KEEPALIVE, 1);
    set(libc::IPPROTO_TCP, libc::TCP_KEEPIDLE, 30);
    set(libc::IPPROTO_TCP, libc::TCP_KEEPINTVL, 10);
    set(libc::IPPROTO_TCP, libc::TCP_KEEPCNT, 3);
}

pub struct Service {
    settings: Settings,
    wifi: Option<(String, String)>,
    present: BTreeMap<Network, Vec<IpAddr>>,
    listeners: HashMap<SocketAddr, (Network, JoinHandle<()>)>,
    cant: Option<(String, CantListen)>,
    keys: Option<Keys>,
    password_unreadable: bool,
    tailscale_name: Option<String>,
    limits: Limits,
    current: Option<Current>,
    next_id: u64,
    done: mpsc::UnboundedSender<Done>,
    awake: Option<Box<dyn Send>>,
    user: String,
    world: Arc<World>,
}

impl Service {
    /// Run until asked to stop. `wake` carries what other threads saw.
    pub async fn run(world: World, mut wake: mpsc::UnboundedReceiver<Wake>) {
        let (done_tx, mut done) = mpsc::unbounded_channel();
        let mut s = Service {
            settings: Settings::load_from(&world.settings),
            wifi: None,
            present: BTreeMap::new(),
            listeners: HashMap::new(),
            cant: None,
            keys: None,
            password_unreadable: false,
            tailscale_name: None,
            limits: Limits::default(),
            current: None,
            next_id: 1,
            done: done_tx,
            awake: None,
            user: user(),
            world: Arc::new(world),
        };
        s.apply().await;
        loop {
            tokio::select! {
                w = wake.recv() => match w {
                    Some(Wake::Stop) | None => break,
                    Some(Wake::Settings) => {
                        s.settings = Settings::load_from(&s.world.settings);
                        if !s.settings.enabled {
                            s.keys = None;
                        }
                        s.apply().await;
                    }
                    Some(Wake::Network) => s.apply().await,
                    Some(Wake::Wifi(wifi)) => {
                        s.wifi = wifi;
                        s.apply().await;
                    }
                    Some(Wake::Disconnect) => s.disconnect(),
                },
                Some(d) = done.recv() => s.done(d).await,
            }
        }
        s.settings.enabled = false;
        s.disconnect();
        s.listen();
        if let Some(c) = s.current.take() {
            let mut ended = c.ended;
            let _ = tokio::time::timeout(Duration::from_secs(30), ended.wait_for(|e| *e)).await;
        }
        let _ = std::fs::remove_file(&s.world.state);
    }

    /// Bring everything in line with the settings and the networks.
    async fn apply(&mut self) {
        let wifi = self.wifi.as_ref().map(|(i, s)| (i.as_str(), s.as_str()));
        self.present = (self.world.present)(wifi);
        if self.settings.enabled && self.keys.is_none() {
            let world = Arc::clone(&self.world);
            let keys = tokio::task::spawn_blocking(move || (world.keys)()).await.map_err(|e| e.to_string()).and_then(|k| k);
            self.keys = keys.map_err(|e| eprintln!("olo-remote-desktop: {e}")).ok();
            self.password_unreadable = self.keys.is_none();
        }
        if !self.settings.enabled {
            self.disconnect();
        }
        self.listen();
        self.keep_awake();
        self.tailscale_name = if self.present.contains_key(&Network::Tailscale) {
            let world = Arc::clone(&self.world);
            tokio::task::spawn_blocking(move || (world.tailscale_name)()).await.ok().flatten()
        } else {
            None
        };
        self.publish();
    }

    /// Listen on exactly the ticked networks' addresses while on and able
    /// to check a password; on none otherwise.
    fn listen(&mut self) {
        let mut wanted: Vec<(SocketAddr, Network)> = Vec::new();
        if self.settings.enabled && self.keys.is_some() {
            for network in self.settings.ticked() {
                for ip in self.present.get(&network).into_iter().flatten() {
                    wanted.push((SocketAddr::new(*ip, self.world.port), network.clone()));
                }
            }
        }
        self.listeners.retain(|addr, (network, task)| {
            let keep = wanted.iter().any(|(a, n)| a == addr && n == network);
            if !keep {
                task.abort();
            }
            keep
        });
        self.cant = None;
        for (addr, network) in wanted {
            if self.listeners.contains_key(&addr) {
                continue;
            }
            match bind(addr) {
                Ok(listener) => {
                    let done = self.done.clone();
                    let n = network.clone();
                    let task = tokio::task::spawn_local(async move {
                        while let Ok((stream, peer)) = listener.accept().await {
                            if done.send(Done::Accepted(stream, peer, n.clone())).is_err() {
                                break;
                            }
                        }
                    });
                    self.listeners.insert(addr, (network, task));
                }
                Err(e) => {
                    let why = if e.kind() == std::io::ErrorKind::AddrInUse { CantListen::PortTaken } else { CantListen::Refused };
                    eprintln!("olo-remote-desktop: {addr} can't be listened on: {e}");
                    self.cant.get_or_insert((addr.ip().to_string(), why));
                }
            }
        }
    }

    /// Whether a connection over `network` may go on now.
    fn answers_on(&self, network: &Network) -> bool {
        self.settings.enabled && self.settings.ticked().contains(network)
    }

    fn keep_awake(&mut self) {
        let want = self.settings.enabled && self.settings.keep_awake;
        if want && self.awake.is_none() {
            self.awake = (self.world.keep_awake)();
        } else if !want {
            self.awake = None;
        }
    }

    fn disconnect(&mut self) {
        if let Some(c) = &self.current {
            c.session.send(ServerEvent::Quit("disconnected at this computer".into()));
        }
    }

    async fn done(&mut self, d: Done) {
        match d {
            Done::Accepted(stream, peer, network) => self.accepted(stream, peer, network),
            Done::Handshake { peer, network, session, server, result } => {
                self.limits.done();
                match result {
                    Err(Failed::WrongPassword) => {
                        if self.limits.wrong(peer.ip(), Instant::now()) {
                            self.record(|r| {
                                r.connections.push(Connection { at: now(), from: peer.ip().to_string(), address: peer.ip().to_string(), network, ended: None, refused: Some(Refusal::WrongPasswords) })
                            });
                            self.publish();
                        }
                    }
                    Err(Failed::Other) => {}
                    // (Turned off, or its network unticked, while it was
                    // at the password: let it go.)
                    Ok(_) if !self.answers_on(&network) => {}
                    Ok(pending) => {
                        self.limits.right(peer.ip());
                        self.begin(peer, network, session, server, pending).await;
                    }
                }
            }
            Done::Lost => self.limits.done(),
            Done::Ended { id } => {
                if self.current.as_ref().is_some_and(|c| c.id == id) {
                    let c = self.current.take().unwrap();
                    self.record(|r| {
                        if let Some(e) = r.connections.iter_mut().rev().find(|e| e.at == c.since && e.address == c.address.to_string() && e.refused.is_none()) {
                            e.ended = Some(now());
                        }
                    });
                }
                self.publish();
            }
        }
    }

    fn accepted(&mut self, stream: TcpStream, peer: SocketAddr, network: Network) {
        // (Refused: the address gave too many wrong passwords, or enough
        // connections are at the password already. Closed at once.)
        if !self.answers_on(&network) || !self.limits.admit(peer.ip(), Instant::now()) {
            return;
        }
        let Some(keys) = &self.keys else {
            self.limits.done();
            return;
        };
        keepalive(&stream);
        let device = Device { name: peer.ip().to_string(), network: net::label(&network) };
        let Ok(session) = Session::new(device, self.settings.sound, self.settings.clipboard, self.world.app_server.clone(), self.world.wayland.clone()) else {
            self.limits.done();
            return;
        };
        let identity = server::Identity { tls: Arc::clone(&keys.tls), public_key: keys.public_key.clone(), user: &self.user, credential: &keys.credential };
        let mut server = Box::new(server::build(&identity, &session, crate::limits::HANDSHAKE));
        let handshaking = Handshaking(Some(self.done.clone()));
        tokio::task::spawn_local(async move {
            let result = match tokio::time::timeout(crate::limits::HANDSHAKE, server.run_connection_handshake(stream)).await {
                Ok(Ok(pending)) => Ok(Box::new(pending)),
                Ok(Err(e)) if wrong_password(&e) => Err(Failed::WrongPassword),
                _ => Err(Failed::Other),
            };
            handshaking.answer(Done::Handshake { peer, network, session, server, result });
        });
    }

    /// A device passed the password: the one before it is let go, then
    /// this one gets the session.
    async fn begin(&mut self, peer: SocketAddr, network: Network, session: Arc<Session>, mut server: Box<RdpServer>, pending: Box<PendingSession>) {
        let before = self.current.take().map(|c| {
            c.session.send(ServerEvent::EvictedByOtherConnection);
            c.ended
        });
        let id = self.next_id;
        self.next_id += 1;
        let name = if network == Network::Tailscale {
            let world = Arc::clone(&self.world);
            tokio::task::spawn_blocking(move || (world.whois)(peer)).await.ok().flatten()
        } else {
            None
        };
        let name = name.unwrap_or_else(|| peer.ip().to_string());
        // (The curtain names it; the name an RDP client claims is never used.)
        session.set_device(Device { name: name.clone(), network: net::label(&network) });
        let since = now();
        let connected = Connected { name: name.clone(), address: peer.ip().to_string(), network: network.clone(), since };
        self.record(|r| r.connections.push(Connection { at: since, from: name, address: peer.ip().to_string(), network, ended: None, refused: None }));
        let (ended_tx, ended) = watch::channel(false);
        self.current = Some(Current { id, session: Arc::clone(&session), address: peer.ip(), since, connected, ended });
        self.publish();
        let over = Over { id, session: Arc::clone(&session), ended: ended_tx, done: self.done.clone() };
        tokio::task::spawn_local(async move {
            // app_server takes one remote session at a time.
            if let Some(mut before) = before {
                let _ = tokio::time::timeout(Duration::from_secs(30), before.wait_for(|e| *e)).await;
            }
            let _ = server.run_connection_session(*pending).await;
            session.stop();
            let _ = tokio::time::timeout(Duration::from_secs(30), session.closed()).await;
            // (Sound comes back as the server's handlers go.)
            drop(server);
            drop(over);
        });
    }

    /// Change the connections of late, newest last, at most
    /// [`Recent::MOST`].
    fn record(&self, change: impl FnOnce(&mut Recent)) {
        let mut recent = Recent::load_from(&self.world.recent);
        change(&mut recent);
        let extra = recent.connections.len().saturating_sub(Recent::MOST);
        recent.connections.drain(..extra);
        if let Err(e) = recent.save_to(&self.world.recent) {
            eprintln!("olo-remote-desktop: recent connections can't be written: {e}");
        }
    }

    fn publish(&self) {
        let status = if !self.settings.enabled {
            Status::Off
        } else if self.settings.ticked().is_empty() {
            Status::NoNetwork
        } else if let Some((address, why)) = &self.cant {
            Status::CantListen { address: address.clone(), why: *why }
        } else if self.listeners.is_empty() {
            Status::Waiting { network: self.settings.ticked()[0].clone() }
        } else {
            Status::Listening
        };
        let mut listening: Vec<Listening> = self.listeners.iter().map(|(a, (n, _))| Listening { network: n.clone(), address: a.ip().to_string() }).collect();
        listening.sort_by(|a, b| (&a.network, &a.address).cmp(&(&b.network, &b.address)));
        let state = State {
            pid: std::process::id(),
            status,
            listening,
            networks: self.present.iter().map(|(n, a)| Present { network: n.clone(), addresses: a.iter().map(ToString::to_string).collect() }).collect(),
            tailscale_name: self.tailscale_name.clone(),
            user: self.user.clone(),
            fingerprint: self.keys.as_ref().map(|k| k.fingerprint.clone()),
            connected: self.current.as_ref().map(|c| c.connected.clone()),
            password_unreadable: self.settings.enabled && self.password_unreadable,
        };
        if let Err(e) = state.save_to(&self.world.state) {
            eprintln!("olo-remote-desktop: the state can't be written: {e}");
        }
        (self.world.published)(&state);
    }
}

/// A listener on exactly `addr`.
fn bind(addr: SocketAddr) -> std::io::Result<TcpListener> {
    let std = std::net::TcpListener::bind(addr)?;
    std.set_nonblocking(true)?;
    TcpListener::from_std(std)
}
