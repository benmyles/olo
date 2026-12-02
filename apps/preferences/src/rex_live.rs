//! The link to a running Olo Rex Client: what its pane shows of the
//! hosts as they stand now (their connections, the ports, remote access,
//! diagnostics), and what its buttons ask of the app.
//!
//! The app holds the connections and says how they stand over its
//! manage socket (`olo-rex-manage`); here is what it last said, kept for
//! the pane's pages to draw from. A page says which of the app's pages
//! it draws ([`showing`], at each drawing: asked of the app only when
//! that changes), and the app says each as it stands, and again when it
//! stands otherwise: the pane is drawn again then, and at no other time.
//! Nothing is read or waited for on the window's thread.
//!
//! No Olo Rex Client running: [`there`] is false, the pages say so with
//! a button that opens it, and the runtime folder is watched for its
//! socket (no polling), so the pane fills in the moment the app is up.

use std::{collections::HashMap, sync::OnceLock};

use olo_rex_manage::{Access, Ask, Client, Diagnostics, Do, Hosts, Page, Ports, Tell};
use olo_sync::Mutex;

/// How something asked from a page went, as far as the app has said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Said {
    /// It couldn't be done: in a few words, and what went wrong.
    Problem(String, Option<String>),
    /// A word of how it went.
    Word(String),
}

#[derive(Default)]
struct Live {
    client: Option<Client>,
    /// Which connection this is: a word from one before it is nobody's.
    epoch: u64,
    /// The app's pages the pane draws now, as last told to the app.
    shows: Vec<Page>,
    hosts: Option<Hosts>,
    ports: Option<Ports>,
    access: Option<Access>,
    diagnostics: Option<Diagnostics>,
    next: u64,
    /// The page each thing asked was asked from, and the last word of
    /// what was asked from each page.
    asks: HashMap<u64, Page>,
    said: HashMap<Page, Said>,
    /// The runtime folder watched for the app's socket, while no app
    /// answers and a page wants one.
    watch: Option<olo_kit::watch::Watch>,
    /// Made-up pages are shown ([`made_up`]): no app is looked for or
    /// asked; and whether one is to seem there.
    demo: Option<bool>,
}

static LIVE: OnceLock<Mutex<Live>> = OnceLock::new();

fn live() -> olo_sync::MutexGuard<'static, Live> {
    LIVE.get_or_init(|| {
        let mut live = Live::default();
        // Pictures and the lint: what an app would say, made up, and no
        // app looked for (`OLO_PREFS_DEMO_REX`: `away`, none running;
        // `signin`, `paired`, remote access at those steps; `problem`,
        // something asked that couldn't be done; anything else, as it
        // stands on an ordinary day). A test never speaks to the person's
        // own Olo Rex Client.
        let named = std::env::var("OLO_PREFS_DEMO_REX").ok().or_else(|| cfg!(test).then(String::new));
        if let Some(named) = named {
            made_up(&mut live, &named);
        }
        Mutex::new(live)
    })
    .lock()
    .unwrap_or_else(|e| e.into_inner())
}

fn redraw() {
    olo_kit::proxy().send(crate::Msg::Redraw);
}

fn heard(epoch: u64, tell: Tell) {
    {
        let mut live = live();
        if live.epoch != epoch {
            return;
        }
        match tell {
            Tell::Hello { .. } => return,
            Tell::Hosts(hosts) => live.hosts = Some(hosts),
            Tell::Ports(ports) => live.ports = Some(ports),
            Tell::Access(access) => live.access = Some(access),
            Tell::Diagnostics(diagnostics) => live.diagnostics = Some(diagnostics),
            // (Taken up: what it did shows on the page.)
            Tell::Done { .. } => return,
            Tell::Failed { id, title, why } => {
                let Some(page) = live.asks.get(&id).copied() else { return };
                live.said.insert(page, Said::Problem(title, why));
            }
            Tell::Said { id, text } => {
                let Some(page) = live.asks.get(&id).copied() else { return };
                live.said.insert(page, Said::Word(text));
            }
        }
    }
    redraw();
}

fn gone(epoch: u64) {
    {
        let mut live = live();
        if live.epoch != epoch {
            return;
        }
        *live = Live { epoch: live.epoch, shows: std::mem::take(&mut live.shows), next: live.next, ..Live::default() };
        if !live.shows.is_empty() {
            wait_for_the_app(&mut live);
        }
    }
    redraw();
}

/// The runtime folder watched for the app's socket to appear.
fn wait_for_the_app(live: &mut Live) {
    if live.watch.is_some() {
        return;
    }
    let socket = olo_rex_manage::socket_path();
    let Some(folder) = socket.parent().map(std::path::Path::to_path_buf) else { return };
    live.watch = olo_kit::watch::watch(vec![folder], move |changed| {
        // (That folder is everybody's: only the socket's own coming is news.)
        if changed.is_empty() || changed.contains(&socket) {
            let mut live = self::live();
            if live.client.is_none() && !live.shows.is_empty() && connect(&mut live) {
                drop(live);
                redraw();
            }
        }
    });
}

/// Connects, and says which pages are shown. False where no app answers.
fn connect(live: &mut Live) -> bool {
    live.epoch += 1;
    let epoch = live.epoch;
    let Some(client) = Client::connect(move |tell| heard(epoch, tell), move || gone(epoch)) else { return false };
    if !client.say(&Ask::Show(live.shows.clone())) {
        return false;
    }
    live.client = Some(client);
    live.watch = None;
    true
}

/// The app's pages the pane draws now (none: the pane shows a page of
/// settings only, or has closed). Asked of the app when it isn't what was
/// last asked; the first time, the app is looked for.
pub fn showing(pages: &[Page]) {
    let mut live = live();
    if live.shows == pages || live.demo.is_some() {
        return;
    }
    live.shows = pages.to_vec();
    match &live.client {
        // (Where the app has gone, its reading thread says so, and the
        // app is waited for.)
        Some(client) => {
            let _ = client.say(&Ask::Show(pages.to_vec()));
        }
        None if pages.is_empty() => live.watch = None,
        None => {
            if !connect(&mut live) {
                wait_for_the_app(&mut live);
            }
        }
    }
}

/// Whether an Olo Rex Client answers.
pub fn there() -> bool {
    let live = live();
    live.demo.unwrap_or(live.client.is_some())
}

pub fn hosts() -> Option<Hosts> {
    live().hosts.clone()
}

pub fn ports() -> Option<Ports> {
    live().ports.clone()
}

pub fn access() -> Option<Access> {
    live().access.clone()
}

pub fn diagnostics() -> Option<Diagnostics> {
    live().diagnostics.clone()
}

/// Asks the app for `what`, from `page`: what was last said of something
/// asked there goes, and how this goes is [`said`] of that page.
pub fn ask(page: Page, what: Do) {
    let mut live = live();
    if live.demo.is_some() {
        return;
    }
    live.next += 1;
    let id = live.next;
    live.said.remove(&page);
    if live.asks.len() >= 64 {
        let oldest = live.asks.keys().copied().min();
        if let Some(oldest) = oldest {
            live.asks.remove(&oldest);
        }
    }
    live.asks.insert(id, page);
    let sent = live.client.as_ref().is_some_and(|client| client.say(&Ask::Do { id, what }));
    if !sent {
        live.said.insert(page, Said::Problem(olo_kit::words::tr("Olo Rex Client isn’t running").into(), None));
    }
}

/// The last word of what was asked from `page`, if the app said one.
pub fn said(page: Page) -> Option<Said> {
    live().said.get(&page).cloned()
}

/// What was last said of something asked from `page` is no longer
/// shown: another host or port is chosen there, and it was of the one
/// before.
pub fn forget(page: Page) {
    live().said.remove(&page);
}

/// Opens Olo Rex Client (the pages fill in when it is up).
pub fn open_the_app() {
    if let Err(e) = olo_xdg::spawn_detached("olo-rex") {
        tracing::warn!("olo-rex: {e}");
    }
}

/// Made-up pages (`OLO_PREFS_DEMO_REX`): what an app would say of a few
/// hosts and ports. Nothing is asked of anybody.
fn made_up(live: &mut Live, named: &str) {
    use olo_rex_manage::{HostRow, Light, PortKind, PortRow, Step};
    let host = |key: &str, name: &str, address: &str, light: Light, state: &str, line: &str, trouble: Option<&str>| HostRow {
        key: key.into(),
        name: name.into(),
        address: address.into(),
        light,
        state: state.into(),
        trouble: trouble.map(str::to_owned),
        local: key == "local",
        connects: matches!(light, Light::Off | Light::Down),
        disconnects: matches!(light, Light::On | Light::Waiting),
        far: key != "local",
        managed: key != "local",
        line: line.into(),
    };
    let port = |kind: PortKind, port: &str, here: &str, program: &str, host: &str, made: &str, kept: bool, light: Light, state: &str, line: &str| PortRow {
        kind,
        port: port.into(),
        here: here.into(),
        program: program.into(),
        host: host.into(),
        made: made.into(),
        kept,
        light,
        state: state.into(),
        line: line.into(),
        trouble: None,
    };
    if named == "away" {
        live.demo = Some(false);
        return;
    }
    live.hosts = Some(Hosts {
        rows: vec![
            host("local", "This computer", "Local", Light::On, "Connected", "Rex’s own server. It can’t be disconnected or removed.", None),
            host("dev", "dev-box", "ben@dev-box.example.org", Light::On, "Connected", "3 sessions there. 1 port forwarded here.", None),
            host("build", "build", "ci@build.example.org", Light::Waiting, "Connecting…", "1 forwarded port is waiting.", None),
            host("nas", "nas", "admin@nas.example.org", Light::Down, "Failed", "", Some("The host didn’t answer: connection timed out after 20 seconds.")),
            host("old", "old-laptop", "ben@old-laptop.example.org", Light::Off, "Disconnected", "Sessions there keep running.", None),
        ],
    });
    live.ports = Some(Ports {
        rows: vec![
            port(
                PortKind::Forwarded { id: "f1".into(), local_port: 49152, failed: false },
                "5432",
                "49152",
                "",
                "dev-box",
                "You",
                true,
                Light::On,
                "Forwarded",
                "Forwarded by you. Rex sets it up again when it restarts; Stop removes it.",
            ),
            port(
                PortKind::Forwarded { id: "f2".into(), local_port: 8080, failed: false },
                "8080",
                "8080",
                "",
                "build",
                "Agent",
                true,
                Light::Waiting,
                "Waiting for host",
                "Made with olo forward. Rex sets it up again when it restarts; Stop removes it.",
            ),
            port(
                PortKind::Listening { host_key: "dev".into(), session_id: "s1".into(), port: 3000, here: false },
                "3000",
                "",
                "node",
                "dev-box",
                "",
                false,
                Light::On,
                "Listening",
                "A program in a pane listens on it there. Forward and Open brings it here.",
            ),
            port(
                PortKind::Listening { host_key: "local".into(), session_id: "s0".into(), port: 5173, here: true },
                "5173",
                "5173",
                "vite",
                "This computer",
                "",
                false,
                Light::On,
                "Listening",
                "A program in a pane listens on it on this computer.",
            ),
        ],
        from: vec![("dev".into(), "dev-box".into())],
    });
    let access = |on: bool, light: Light, stands: &str, step: Step| Access { known: true, on, light, stands: stands.into(), step };
    live.access = Some(match named {
        "signin" => access(true, Light::Waiting, "Waiting for you to sign in…", Step::SignIn(Some("https://login.tailscale.example/a/1f2e3d4c5b6a".into()))),
        "paired" => access(true, Light::On, "Your other devices on Tailscale can reach these sessions.", Step::Pair("https://this-computer.tail1234.ts.example".into())),
        _ => access(false, Light::Off, "Only this computer can reach these sessions.", Step::Off),
    });
    live.diagnostics = Some(Diagnostics {
        rows: [
            ("Server:", "0.1.0-preview.23 (commit 1a2b3c4, API rev 7)"),
            ("Process:", "PID 3535"),
            ("Instance:", "5192690f-3d26-4d58-b9a8-08d26162f950"),
            ("Sessions:", "4 on this server"),
            ("Hosts:", "5 configured"),
            ("Listeners:", "unix:///run/user/1000/rex/server.sock"),
            ("SSH agent:", "3 keys, at /run/user/1000/olo-keys/agent.sock"),
            ("VT engine:", "libghostty-vt (12 live panes)"),
            ("Memory:", "18.4 MiB of resident grid pages"),
            ("Kitty images:", "None"),
        ]
        .into_iter()
        .map(|(label, value)| (label.to_owned(), value.to_owned()))
        .collect(),
        version_info: "Olo Rex Client 0.1.0\nRex server 0.1.0-preview.23 (commit 1a2b3c4, API rev 7)".into(),
        debug_info: "Olo Rex Client 0.1.0".into(),
    });
    if named == "problem" {
        live.said.insert(Page::Ports, Said::Problem("Couldn’t forward the port".into(), Some("Port 8080 is taken on this computer by another program.".into())));
    }
    live.demo = Some(true);
}
