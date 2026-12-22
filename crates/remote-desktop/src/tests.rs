//! The service end to end in a world of its own (`service::World`):
//! loopback addresses stand in for the networks, a certificate and a
//! password made here for the keyring's, a stand-in for app_server's
//! socket, and a Wayland display that isn't there. A real RDP client
//! (IronRDP's) connects, as a device would. Nothing of the person's
//! session is read or reached.

#[path = "../../../tools/dev/test_dir.rs"]
mod test_dir;

use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use olo_protocol::remote_desktop::{Ask, Network, Recent, Refusal, Said, Settings, Size, State, Status};
use tokio::{
    io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader},
    net::{TcpStream, UnixListener},
    sync::{mpsc, watch},
};

use crate::{
    cert, secret,
    service::{Keys, Service, Wake, World},
};

/// Only ends a broken test.
const HANG_GUARD: Duration = Duration::from_secs(75);
const PASSWORD: &str = "ABCDE-FGHJK-MNPQR-STUVW";

/// Loopback addresses of a test's own, standing in for its Ethernet and
/// Tailscale addresses (each test its own, so tests can run together).
fn addresses(test: u8) -> (IpAddr, IpAddr) {
    (IpAddr::V4(Ipv4Addr::new(127, 77, test, 2)), IpAddr::V4(Ipv4Addr::new(127, 77, test, 3)))
}

/// A port nothing listens on now.
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// What the stand-in for app_server saw.
#[derive(Default)]
struct Seen {
    /// Connections to its socket.
    connections: usize,
    asks: Vec<Ask>,
    /// Connections closed by the service.
    closed: usize,
}

struct Rig {
    dir: tempfile::TempDir,
    port: u16,
    ethernet: IpAddr,
    tailscale: IpAddr,
    wake: mpsc::UnboundedSender<Wake>,
    state: watch::Receiver<State>,
    seen: Arc<Mutex<Seen>>,
    seen_changed: watch::Receiver<u64>,
}

impl Rig {
    /// The service with `settings`, its own app_server stand-in, on the
    /// current LocalSet.
    async fn start(test: u8, settings: &Settings) -> Rig {
        let dir = test_dir::new("olo-rd-");
        let (ethernet, tailscale) = addresses(test);
        let port = free_port();
        settings.save_to(&dir.path().join("settings.json")).unwrap();
        let identity = cert::load_or_make(&dir.path().join("kept")).unwrap();
        let tls = identity.tls;
        let public_key = identity.public_key;
        let fingerprint = identity.fingerprint;
        let (state_tx, state) = watch::channel(State::default());
        let present = move |_: Option<(&str, &str)>| BTreeMap::from([(Network::Ethernet, vec![ethernet]), (Network::Tailscale, vec![tailscale])]);
        let world = World {
            settings: dir.path().join("settings.json"),
            state: dir.path().join("state.json"),
            recent: dir.path().join("recent.json"),
            app_server: dir.path().join("app_server"),
            wayland: Some("olo-remote-desktop-test-no-display".into()),
            port,
            present: Box::new(present),
            keys: Box::new(move || Ok(Keys { tls: Arc::clone(&tls), public_key: public_key.clone(), fingerprint: fingerprint.clone(), credential: secret::credential(PASSWORD) })),
            tailscale_name: Box::new(|| None),
            whois: Box::new(|_| None),
            keep_awake: Box::new(|| None),
            published: Box::new(move |s| {
                state_tx.send_replace(s.clone());
            }),
        };
        let (seen, seen_changed) = app_server(&world.app_server);
        let (wake, wake_rx) = mpsc::unbounded_channel();
        tokio::task::spawn_local(Service::run(world, wake_rx));
        Rig { dir, port, ethernet, tailscale, wake, state, seen, seen_changed }
    }

    fn settings(&self, settings: &Settings) {
        settings.save_to(&self.dir.path().join("settings.json")).unwrap();
        self.wake.send(Wake::Settings).unwrap();
    }

    /// Wait until the state published satisfies `ok`.
    async fn state(&mut self, what: &str, ok: impl Fn(&State) -> bool) -> State {
        let state = tokio::time::timeout(HANG_GUARD, self.state.wait_for(|s| ok(s))).await.unwrap_or_else(|_| panic!("hit the hang guard waiting for {what}"));
        state.unwrap().clone()
    }

    /// Wait until what app_server saw satisfies `ok`.
    async fn seen(&mut self, what: &str, ok: impl Fn(&Seen) -> bool) {
        let seen = Arc::clone(&self.seen);
        tokio::time::timeout(HANG_GUARD, self.seen_changed.wait_for(|_| ok(&seen.lock().unwrap()))).await.unwrap_or_else(|_| panic!("hit the hang guard waiting for {what}")).unwrap();
    }

    fn recent(&self) -> Recent {
        Recent::load_from(&self.dir.path().join("recent.json"))
    }

    fn at(&self, ip: IpAddr) -> SocketAddr {
        SocketAddr::new(ip, self.port)
    }
}

/// A stand-in for app_server's Remote Desktop socket: answers Enter with
/// REMOTE-1 at the size asked, and closes when the service does.
fn app_server(path: &Path) -> (Arc<Mutex<Seen>>, watch::Receiver<u64>) {
    let listener = UnixListener::bind(path).unwrap();
    let seen: Arc<Mutex<Seen>> = Arc::default();
    let (changed_tx, changed) = watch::channel(0u64);
    let changed_tx = Arc::new(changed_tx);
    let s = Arc::clone(&seen);
    tokio::task::spawn_local(async move {
        while let Ok((stream, _)) = listener.accept().await {
            s.lock().unwrap().connections += 1;
            changed_tx.send_modify(|n| *n += 1);
            let (s, changed_tx) = (Arc::clone(&s), Arc::clone(&changed_tx));
            tokio::task::spawn_local(async move {
                let (read, mut write) = stream.into_split();
                let mut lines = BufReader::new(read).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let ask: Ask = serde_json::from_str(&line).unwrap();
                    let reply = match &ask {
                        Ask::Enter { size, .. } => Some(Said::Entered { size: *size }),
                        _ => None,
                    };
                    let leave = ask == Ask::Leave;
                    s.lock().unwrap().asks.push(ask);
                    changed_tx.send_modify(|n| *n += 1);
                    if let Some(reply) = reply {
                        let mut out = serde_json::to_vec(&reply).unwrap();
                        out.push(b'\n');
                        let _ = write.write_all(&out).await;
                    }
                    if leave {
                        break;
                    }
                }
                drop(write);
                s.lock().unwrap().closed += 1;
                changed_tx.send_modify(|n| *n += 1);
            });
        }
    });
    (seen, changed)
}

/// How the test client signs in.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SignIn {
    /// NLA, with the right password.
    Right,
    /// NLA, with a wrong one.
    Wrong,
    /// TLS alone, no NLA: the password would be asked on the desktop.
    SkipNla,
}

#[expect(deprecated, reason = "a `Config` literal must name every field, including the deprecated one")]
fn client_config(password: &str, nla: bool) -> ironrdp_connector::Config {
    use ironrdp_connector::{Config, Credentials, DesktopSize};
    use ironrdp_pdu::{
        gcc,
        rdp::capability_sets::{MajorPlatformType, RailSupportLevel},
    };
    Config {
        desktop_size: DesktopSize { width: 1600, height: 1000 },
        monitor_layout: None,
        desktop_scale_factor: 0,
        desktop_physical_size: None,
        desktop_orientation: None,
        device_scale_factor: None,
        monitor_extended_layout: None,
        relative_mouse_input: false,
        enable_tls: true,
        enable_credssp: nla,
        enable_standard_rdp_security: false,
        credentials: Credentials::UsernamePassword { username: crate::service::user(), password: password.into() },
        domain: None,
        client_build: 0,
        client_name: "test-device".into(),
        keyboard_type: gcc::KeyboardType::IBM_ENHANCED,
        keyboard_subtype: 0,
        keyboard_functional_keys_count: 12,
        keyboard_layout: 0,
        connection_type: gcc::ConnectionType::Lan,
        ime_file_name: String::new(),
        bitmap: None,
        dig_product_id: String::new(),
        client_dir: String::new(),
        alternate_shell: String::new(),
        work_dir: String::new(),
        remote_application_mode: false,
        rail_support_level: RailSupportLevel::empty(),
        platform: MajorPlatformType::UNIX,
        hardware_id: None,
        request_data: None,
        autologon: false,
        enable_audio_playback: false,
        enable_audio_capture: false,
        redirect_multiple_audio_devices: false,
        audio_playback_mode: None,
        performance_flags: Default::default(),
        license_cache: None,
        timezone_info: Default::default(),
        dynamic_time_zone: None,
        compression_type: None,
        enable_server_pointer: false,
        pointer_software_rendering: false,
        multitransport_flags: None,
        support_dyn_vc_gfx_protocol: false,
        rdp_version: gcc::RdpVersion::V5_PLUS,
    }
}

/// Connect to `addr` as a device does, through the whole connection
/// sequence. Err with what stopped it.
async fn connect(addr: SocketAddr, how: SignIn) -> Result<(), String> {
    connect_with(addr, how, async || {}).await.map(drop)
}

/// The same, doing `between` after the first exchange (before TLS and
/// the password), and handing back the connection.
async fn connect_with(addr: SocketAddr, how: SignIn, between: impl AsyncFnOnce()) -> Result<tokio_rustls::client::TlsStream<TcpStream>, String> {
    use ironrdp_tokio::{TokioFramed, connect_begin, connect_finalize, mark_as_upgraded, reqwest::ReqwestNetworkClient};
    let password = if how == SignIn::Wrong { "WRONG-WRONG-WRONG-WRONG" } else { PASSWORD };
    let stream = TcpStream::connect(addr).await.map_err(|e| format!("connect: {e}"))?;
    let local = stream.local_addr().map_err(|e| e.to_string())?;
    let mut framed = TokioFramed::new(stream);
    let mut connector = ironrdp_connector::ClientConnector::new(client_config(password, how != SignIn::SkipNla), local);
    let should_upgrade = connect_begin(&mut framed, &mut connector).await.map_err(|e| format!("negotiation: {e}"))?;
    between().await;
    let stream = framed.into_inner_no_leftover();
    let (stream, cert) = ironrdp_tls::upgrade(stream, "localhost").await.map_err(|e| format!("TLS: {e}"))?;
    let public_key = ironrdp_tls::extract_tls_server_public_key(&cert).ok_or("no public key")?.to_owned();
    let upgraded = mark_as_upgraded(should_upgrade, &mut connector);
    let mut framed = TokioFramed::new(stream);
    connect_finalize(upgraded, connector, &mut framed, &mut ReqwestNetworkClient::new(), "localhost".into(), public_key, None).await.map_err(|e| format!("sign-in: {e}"))?;
    // (The service may have sent more already: dropped here.)
    Ok(framed.into_inner().0)
}

/// Read until the service closes the connection.
async fn until_closed(mut stream: tokio_rustls::client::TlsStream<TcpStream>) {
    use tokio::io::AsyncReadExt as _;
    let mut buf = [0u8; 4096];
    let read = async { while matches!(stream.read(&mut buf).await, Ok(n) if n > 0) {} };
    tokio::time::timeout(HANG_GUARD, read).await.expect("hit the hang guard waiting for the service to close the connection");
}

/// Whether anything answers at `addr`.
async fn answers(addr: SocketAddr) -> bool {
    match TcpStream::connect(addr).await {
        Ok(_) => true,
        Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => false,
        Err(e) => panic!("{addr}: {e}"),
    }
}

fn on(networks: &[Network]) -> Settings {
    Settings { enabled: true, networks: Some(networks.to_vec()), sound: false, clipboard: false, keep_awake: false, ..Settings::default() }
}

fn run(test: impl AsyncFnOnce()) {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&runtime, test());
}

/// Invariant 1: nothing listens while Remote Desktop is off, and never
/// on an address that isn't ticked. (A listener on every address, or one
/// left open after turning off, fails it.)
#[test]
fn nothing_listens_while_off_or_on_an_unticked_network() {
    run(async || {
        let off = Settings { enabled: false, ..on(&[Network::Ethernet]) };
        let mut rig = Rig::start(1, &off).await;
        rig.state("off", |s| s.status == Status::Off).await;
        assert!(!answers(rig.at(rig.ethernet)).await && !answers(rig.at(rig.tailscale)).await, "something listens while off");

        rig.settings(&on(&[Network::Ethernet]));
        let s = rig.state("listening on Ethernet", |s| s.status == Status::Listening).await;
        assert_eq!(s.listening.iter().map(|l| (&l.network, l.address.as_str())).collect::<Vec<_>>(), [(&Network::Ethernet, rig.ethernet.to_string().as_str())]);
        assert!(answers(rig.at(rig.ethernet)).await);
        assert!(!answers(rig.at(rig.tailscale)).await, "Tailscale's address answers while unticked");

        rig.settings(&on(&[Network::Tailscale]));
        rig.state("listening on Tailscale alone", |s| s.listening.len() == 1 && s.listening[0].network == Network::Tailscale).await;
        assert!(answers(rig.at(rig.tailscale)).await);
        assert!(!answers(rig.at(rig.ethernet)).await, "Ethernet's address answers once unticked");

        rig.settings(&off);
        rig.state("off again", |s| s.status == Status::Off && s.listening.is_empty()).await;
        assert!(!answers(rig.at(rig.ethernet)).await && !answers(rig.at(rig.tailscale)).await, "something listens after turning off");
    });
}

/// Invariant 2: nothing reaches the desktop before NLA passes. A wrong
/// password, or a client that skips NLA (which would see the desktop
/// and type the password there), never gets app_server asked; the right
/// password does, naming the device by its address and network.
#[test]
fn the_desktop_is_asked_for_only_after_the_password() {
    run(async || {
        let mut rig = Rig::start(2, &on(&[Network::Ethernet])).await;
        rig.state("listening", |s| s.status == Status::Listening).await;
        let addr = rig.at(rig.ethernet);

        assert!(connect(addr, SignIn::Wrong).await.is_err(), "a wrong password signed in");
        assert!(connect(addr, SignIn::SkipNla).await.is_err(), "a client without NLA got in");
        assert_eq!(rig.seen.lock().unwrap().connections, 0, "app_server was asked before the password passed");

        connect(addr, SignIn::Right).await.expect("the right password");
        rig.seen("Enter", |s| !s.asks.is_empty()).await;
        let Ask::Enter { device, size } = rig.seen.lock().unwrap().asks[0].clone() else { panic!("not Enter first") };
        assert_eq!((device.name.as_str(), device.network.as_str()), ("127.0.0.1", "Ethernet"));
        assert_eq!(size, Size { width: 1600, height: 1000, scale: 1.0 }.fitted());
        // (Here the capture finds no display, so the session ends: the
        // service lets app_server go, and says no device is connected.)
        rig.seen("the socket closed", |s| s.closed == 1).await;
        rig.state("no device", |s| s.connected.is_none()).await;
        let recent = rig.recent();
        assert!(recent.connections.iter().any(|c| c.address == "127.0.0.1" && c.ended.is_some() && c.refused.is_none()), "the connection isn't in Recent Connections");
    });
}

/// A device that was at the password when Remote Desktop was turned off
/// never gets the desktop, though its password was right.
#[test]
fn turning_off_stops_a_device_still_at_the_password() {
    run(async || {
        let mut rig = Rig::start(4, &on(&[Network::Ethernet])).await;
        rig.state("listening", |s| s.status == Status::Listening).await;
        let addr = rig.at(rig.ethernet);
        let off = Settings { enabled: false, ..on(&[Network::Ethernet]) };
        let between = async || {
            rig.settings(&off);
            rig.state("off", |s| s.status == Status::Off).await;
        };
        // (Signed in or not, as the service lets it go at once or
        // after the handshake: either way, app_server is never asked.)
        if let Ok(stream) = connect_with(addr, SignIn::Right, between).await {
            until_closed(stream).await;
        }
        assert_eq!(rig.seen.lock().unwrap().connections, 0, "the desktop was asked for after turning off");
    });
}

/// Five wrong passwords from an address turn it away for ten minutes:
/// the sixth connection, right password or not, is closed before TLS,
/// and Recent Connections says why.
#[test]
fn five_wrong_passwords_turn_the_address_away() {
    run(async || {
        let mut rig = Rig::start(3, &on(&[Network::Ethernet])).await;
        rig.state("listening", |s| s.status == Status::Listening).await;
        let addr = rig.at(rig.ethernet);
        for _ in 0..crate::limits::WRONG {
            assert!(connect(addr, SignIn::Wrong).await.is_err());
        }
        let dir = rig.dir.path().to_path_buf();
        rig.state("the refusal recorded", move |_| Recent::load_from(&dir.join("recent.json")).connections.iter().any(|c| c.refused == Some(Refusal::WrongPasswords))).await;
        let refused = connect(addr, SignIn::Right).await.expect_err("signed in after five wrong passwords");
        assert!(refused.starts_with("negotiation"), "turned away later than it should be: {refused}");
        assert_eq!(rig.seen.lock().unwrap().connections, 0);
    });
}

/// Invariant 16: a crash that left sound with Remote Desktop's own
/// output (its marker written, the output the default) gets it back
/// from `--restore-sound`: the speakers the default again, Remote
/// Desktop's output gone, their volume untouched.
#[test]
#[ignore = "live: a private sound server (tools/dev/pw-sandbox DIR start, then the test binary run under its env)"]
fn sound_comes_back_after_a_crash() {
    use crate::sound::OUTPUT;
    use olo_system::audio;
    assert!(std::env::var("PULSE_RUNTIME_PATH").is_ok_and(|s| s.starts_with("/var/tmp/")), "only in a pw-sandbox");
    /// Wait for the sound server to get there (WirePlumber makes a new
    /// default the default a moment after it's asked).
    fn until(what: &str, ok: impl Fn(&mut audio::Streams) -> bool + Send + 'static) {
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut streams = audio::Streams::open().unwrap();
            while !ok(&mut streams) {
                streams.wait().unwrap();
            }
            let _ = done.send(());
        });
        finished.recv_timeout(HANG_GUARD).unwrap_or_else(|_| panic!("hit the hang guard waiting for {what}"));
    }
    let mut streams = audio::Streams::open().unwrap();
    let speakers = streams.default_output().unwrap();
    let volume = streams.default_volume().unwrap();
    // What a crash in the middle of a connection leaves.
    let marker = olo_protocol::remote_desktop::kept_dir().join("sound.json");
    std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
    std::fs::write(&marker, format!("{{\"default\":\"{speakers}\"}}")).unwrap();
    audio::add_output(OUTPUT, "Remote Desktop").unwrap();
    audio::set_default_output_for_now(OUTPUT).unwrap();
    until("Remote Desktop's output the default", |s| s.default_output().unwrap() == OUTPUT);

    crate::sound::restore().unwrap();
    let back = speakers.clone();
    until("the speakers the default again", move |s| s.default_output().unwrap() == back && s.output(OUTPUT).unwrap().is_none());
    assert!(!marker.exists());
    assert_eq!(streams.default_volume().unwrap(), volume);
}
