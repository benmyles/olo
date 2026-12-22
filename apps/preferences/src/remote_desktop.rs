//! Remote Desktop (issue #152): using this computer from another device
//! with any RDP app. Olo's own service (`olo-remote-desktop`) answers on
//! the networks ticked here. This panel turns it on and off, says how it
//! stands and which device is connected, shows what another device needs
//! to connect, and lists the connections of late.
//!
//! The panel reads what the service publishes (its state, in the runtime
//! folder), its recent connections and its certificate, and writes its
//! settings. Those files are followed (inotify), so a change shows at
//! once. The password is read from the keyring on a worker thread, only
//! to be shown or copied, and the panel forgets it when its window
//! closes. Agents and scripts can't turn Remote Desktop on, tick a
//! network, allow connections before sign-in or read the password
//! (the design's invariant 11): on an Agent Screen the panel offers none
//! of it.

use std::{
    io::Read as _,
    path::PathBuf,
    sync::{Arc, OnceLock, mpsc},
    time::Duration,
};

use olo_kit::{
    FontWeight, InteractiveElement as _, IntoElement as _, ParentElement as _, Styled as _, WindowCx, canvas, div, metrics as m, px, style, theme,
    widgets::{Button, CheckBox, Column, ColumnListView, Light, ListModel, StringView, Tone, inline_warning, light, list::list_height, open_alert},
};
use olo_protocol::remote_desktop::{self as rd, CantListen, Connection, Network, Recent, Refusal, Settings, State as Published, Status};
use olo_sync::Mutex;
use zeroize::Zeroizing;

use crate::{Msg, PanelView, form::Ui};

/// The right column's width (Listen On and the options).
const RIGHT: f32 = 330.0;
/// Between the two columns.
const COLUMN_GAP: f32 = 24.0;
/// A row of To Connect, and the room between two (one row's buttons
/// clear of the next's).
const ROW: f32 = 20.0;
const ROW_GAP: f32 = m::TIGHT;
/// A row of Listen On's list: its check box, and room to the next.
const NETWORK_ROW: f32 = m::MARK_ROW + m::TIGHT;
/// Recent Connections' columns (From has the rest), and the rows it
/// shows before it scrolls.
const WHEN: f32 = 150.0;
const LASTED: f32 = 200.0;
const RECENT_ROWS: usize = 3;
/// The device's panel: its inset (across, down) and its monitor's side.
const DEVICE_INSET: (f32, f32) = (14.0, 12.0);
const DEVICE_MARK: f32 = 32.0;

/// What the panel knows, read from the service's files.
#[derive(Default)]
struct Shared {
    settings: Settings,
    published: Published,
    recent: Recent,
    /// The certificate's SHA-256 (None: none made yet, so Remote Desktop
    /// was never on).
    fingerprint: Option<String>,
    /// Who may answer before sign-in on this computer.
    enrolled: Option<String>,
    /// Olo's login screen runs on this computer.
    login_screen: bool,
    /// The home folder can't be read until its owner signs in
    /// (systemd-homed).
    home_locked: bool,
    /// The password, while it's shown.
    password: Option<Zeroizing<String>>,
    /// An administrator's password is being asked for.
    enrolling: bool,
    /// What went wrong last, said under the control it was about.
    said: Option<(Said, String)>,
}

/// Which control a problem is said under.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Said {
    Password,
    BeforeSignIn,
}

enum Job {
    Save(Settings),
    /// Read the password to show it.
    Show,
    /// Read the password and copy it, for this many seconds.
    Copy(u32),
    NewPassword,
}

struct Link {
    shared: Arc<Mutex<Shared>>,
    jobs: mpsc::Sender<Job>,
    proxy: olo_kit::Proxy,
}

impl Link {
    fn redraw(&self) {
        self.proxy.send(Msg::Redraw);
    }

    /// The settings changed here: shown at once, saved on the worker.
    fn change(&self, f: impl FnOnce(&mut Settings)) {
        let settings = {
            let mut s = self.shared.lock().unwrap();
            f(&mut s.settings);
            s.settings.clone()
        };
        let _ = self.jobs.send(Job::Save(settings));
        self.redraw();
    }
}

/// The certificate's file (public: its key is another).
fn cert_path() -> PathBuf {
    rd::kept_dir().join("cert.pem")
}

/// The certificate's SHA-256 as `AA:BB:…`, as the service gives it.
fn fingerprint_of(pem: &str) -> Option<String> {
    use base64::Engine as _;
    use sha2::Digest as _;
    let body: String = pem.lines().skip_while(|l| !l.starts_with("-----BEGIN CERTIFICATE")).skip(1).take_while(|l| !l.starts_with("-----END")).collect();
    let der = base64::engine::general_purpose::STANDARD.decode(body.trim()).ok()?;
    Some(sha2::Sha256::digest(&der).iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":"))
}

/// The home folder is one systemd-homed keeps locked until sign-in.
fn home_locked() -> bool {
    olo_system::auth::current_user().is_some_and(|user| std::path::Path::new("/var/lib/systemd/home").join(format!("{user}.identity")).exists())
}

/// Everything read again from the files.
fn read(s: &mut Shared) {
    s.settings = Settings::load();
    s.published = Published::load();
    s.recent = Recent::load();
    s.fingerprint = std::fs::read_to_string(cert_path()).ok().and_then(|pem| fingerprint_of(&pem));
    s.enrolled = olo_greet::remote::enrolled(std::path::Path::new("/"), true);
    s.login_screen = std::path::Path::new(olo_greet::remote::SOCKET).exists();
    s.home_locked = home_locked();
}

/// Test data (the layout lint): a device connected over Tailscale, the
/// Wi-Fi present and not ticked, Ethernet not connected, and connections
/// of the week with a refusal among them; never the real files.
fn test_shared() -> Shared {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    // (A name as long as Wi-Fi allows: the row cuts it short.)
    let wifi = Network::Wifi { ssid: "Harbor Lane Guest Network 5 GHz".into() };
    let published = Published {
        pid: std::process::id(),
        status: Status::Listening,
        listening: vec![rd::Listening { network: Network::Tailscale, address: "100.101.102.103".into() }],
        networks: vec![rd::Present { network: Network::Tailscale, addresses: vec!["100.101.102.103".into()] }, rd::Present { network: wifi, addresses: vec!["192.168.1.24".into()] }],
        tailscale_name: Some("studio.tail1a2b.ts.net".into()),
        user: "sam".into(),
        fingerprint: None,
        connected: Some(rd::Connected { name: "sam-macbook".into(), address: "100.88.7.21".into(), network: Network::Tailscale, since: now - 1_800 }),
        password_unreadable: false,
    };
    let row = |at: u64, from: &str, address: &str, ended: Option<u64>, failed: u32| Connection {
        at,
        from: from.into(),
        address: address.into(),
        network: Network::Tailscale,
        ended,
        refused: None,
        did_not_sign_in: false,
        failed,
    };
    let recent = Recent {
        connections: vec![
            row(now - 400_000, "100.77.20.5", "100.77.20.5", None, 3),
            row(now - 60_000, "sam-phone", "100.90.3.8", Some(now - 59_640), 0),
            row(now - 1_800, "sam-macbook", "100.88.7.21", None, 0),
        ],
    };
    Shared {
        settings: Settings { enabled: true, before_sign_in: true, ..Settings::default() },
        published,
        recent,
        fingerprint: Some("3A:9F:12:C4:7B:E0:55:D1:08:6E:9A:2F:41:B7:CC:13:F2:60:8D:3E:A5:19:74:0B:E8:D6:21:9C:5F:B0:47:AE".into()),
        enrolled: Some("sam".into()),
        login_screen: true,
        ..Shared::default()
    }
}

/// The panel's link to the files and the keyring (one for the app),
/// telling the windows through `proxy` when anything changes.
fn link(proxy: olo_kit::Proxy) -> &'static Link {
    static LINK: OnceLock<Link> = OnceLock::new();
    LINK.get_or_init(|| {
        let (jobs, todo) = mpsc::channel();
        if cfg!(test) {
            return Link { shared: Arc::new(Mutex::new(test_shared())), jobs, proxy };
        }
        let mut first = Shared::default();
        read(&mut first);
        let shared = Arc::new(Mutex::new(first));
        let (sh, out) = (shared.clone(), proxy.clone());
        let followed = [Settings::path(), Published::path(), Recent::path(), cert_path(), olo_greet::remote::enrolled_path(std::path::Path::new("/"))];
        let watch = olo_kit::watch::watch(followed, move |_| {
            read(&mut sh.lock().unwrap());
            out.send(Msg::Redraw);
        });
        // (The app's for as long as it runs, as the link is.)
        std::mem::forget(watch);
        let (sh, out) = (shared.clone(), proxy.clone());
        let _ = std::thread::Builder::new().name("remote-desktop".into()).spawn(move || work(&sh, &out, &todo));
        Link { shared, jobs, proxy }
    })
}

/// The worker: what touches the disk or the keyring, in turn.
fn work(shared: &Mutex<Shared>, proxy: &olo_kit::Proxy, todo: &mpsc::Receiver<Job>) {
    use olo_system::remote_desktop as password;
    let said = |what: Said, text: String| {
        shared.lock().unwrap().said = Some((what, text));
        proxy.send(Msg::Redraw);
    };
    while let Ok(job) = todo.recv() {
        match job {
            Job::Save(settings) => {
                if let Err(e) = settings.save() {
                    tracing::warn!("remote desktop: the settings can't be saved: {e}");
                }
            }
            Job::Show => match password::read() {
                Ok(Some(p)) => {
                    shared.lock().unwrap().password = Some(p);
                    proxy.send(Msg::Redraw);
                }
                _ => said(Said::Password, olo_kit::words::tr("The Remote Desktop password could not be read.").into()),
            },
            Job::Copy(seconds) => match password::read() {
                Ok(Some(p)) => olo_kit::copy::secret(&p, Duration::from_secs(u64::from(seconds))),
                _ => said(Said::Password, olo_kit::words::tr("The Remote Desktop password could not be read.").into()),
            },
            Job::NewPassword => match password::renew() {
                Ok(p) => {
                    {
                        let mut s = shared.lock().unwrap();
                        if s.password.is_some() {
                            s.password = Some(p);
                        }
                        s.said = None;
                    }
                    // (Saved again, the settings tell the service to read
                    // its password again.)
                    if let Err(e) = Settings::load().save() {
                        tracing::warn!("remote desktop: the settings can't be saved: {e}");
                    }
                    proxy.send(Msg::Redraw);
                }
                Err(e) => {
                    tracing::warn!("remote desktop: no new password: {e}");
                    said(Said::Password, olo_kit::words::tr("A new password could not be made.").into());
                }
            },
        }
    }
}

/// Let the person's Remote Desktop answer before sign-in: Olo Doctor
/// asks for an administrator's password and enrols them, on a thread of
/// its own (the question can stay open a while). Ticked once it has.
fn enrol(link: &'static Link) {
    {
        let mut s = link.shared.lock().unwrap();
        if s.enrolling {
            return;
        }
        s.enrolling = true;
        s.said = None;
    }
    link.redraw();
    let _ = std::thread::Builder::new().name("remote-desktop-enrol".into()).spawn(move || {
        let done = run_enrolment();
        {
            let mut s = link.shared.lock().unwrap();
            s.enrolling = false;
            match done {
                Enrolment::Done => {}
                // (Cancelled: it stays unticked, and nothing is said.)
                Enrolment::NotGiven => {}
                Enrolment::Failed => s.said = Some((Said::BeforeSignIn, olo_kit::words::tr("Connections before sign-in could not be allowed.").into())),
            }
        }
        if done == Enrolment::Done {
            link.change(|s| s.before_sign_in = true);
        }
        link.redraw();
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Enrolment {
    Done,
    NotGiven,
    Failed,
}

/// `olo-doctor --remote-desktop-before-sign-in`, waited for (it exits 3
/// when no administrator's password was given).
fn run_enrolment() -> Enrolment {
    let Some(doctor) = olo_xdg::find_program("olo-doctor") else { return Enrolment::Failed };
    let child =
        std::process::Command::new(doctor).arg("--remote-desktop-before-sign-in").stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped()).spawn();
    let Ok(mut child) = child else { return Enrolment::Failed };
    let mut told = String::new();
    if let Some(mut err) = child.stderr.take() {
        let _ = err.read_to_string(&mut told);
    }
    match child.wait().map(|s| s.code()) {
        Ok(Some(0)) => Enrolment::Done,
        Ok(Some(3)) => Enrolment::NotGiven,
        _ => {
            tracing::warn!("remote desktop: olo-doctor: {}", told.trim());
            Enrolment::Failed
        }
    }
}

pub struct State {
    recent: ListModel,
    link: &'static Link,
}

impl State {
    pub fn new() -> State {
        State { recent: ListModel::new(false), link: link(olo_kit::proxy()) }
    }
}

impl Drop for State {
    /// The password shown is hidden again as the window closes.
    fn drop(&mut self) {
        self.link.shared.lock().unwrap().password = None;
    }
}

/// The person at the computer, by name.
fn me(published: &Published) -> String {
    if published.user.is_empty() { olo_system::auth::current_user().unwrap_or_default() } else { published.user.clone() }
}

/// Network names in a sentence: “Tailscale”, “Tailscale and Wi-Fi
/// “Harbor””.
fn said_list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => olo_kit::tr!("{} and {}", rest.join(", "), last),
    }
}


/// The status line: its light, its words, a second line under them, and
/// whether the words are a problem's.
fn status(s: &Shared, here: bool) -> (Light, String, Option<String>, bool) {
    use olo_kit::words::tr;
    let words = |t: &'static str| tr(t).to_owned();
    if !here || s.published.status == Status::Unavailable {
        return (Light::Off, words("Remote Desktop isn’t available on this screen."), None, false);
    }
    if !s.settings.enabled {
        return (Light::Off, words("Off. Nothing is listening."), None, false);
    }
    if s.published.password_unreadable {
        return (Light::Down, words("Can’t listen"), Some(words("The Remote Desktop password could not be read.")), true);
    }
    match &s.published.status {
        Status::NoNetwork => (Light::Off, words("Tick a network under Listen On. Nothing is listening."), None, false),
        Status::Waiting { network } => (Light::Waiting, olo_kit::tr!("Waiting for {} to connect. Nothing is listening.", olo_kit::remote_desktop::network(network)), None, false),
        Status::CantListen { address, why } => {
            let why = match why {
                CantListen::PortTaken => olo_kit::tr!("Another program is using port {} on {}.", rd::PORT, address),
                CantListen::Refused => olo_kit::tr!("This computer refused port {} on {}.", rd::PORT, address),
            };
            (Light::Down, words("Can’t listen"), Some(why), true)
        }
        Status::Listening => match &s.published.connected {
            Some(c) => (Light::On, olo_kit::tr!("In use by {} since {}.", c.name, olo_kit::remote_desktop::time(c.since)), None, false),
            None => {
                let mut names: Vec<String> = Vec::new();
                for l in &s.published.listening {
                    let name = olo_kit::remote_desktop::network(&l.network);
                    if !names.contains(&name) {
                        names.push(name);
                    }
                }
                (Light::On, olo_kit::tr!("Ready. Listening on {}.", said_list(&names)), None, false)
            }
        },
        // (Turned on a moment ago: the service hasn't said yet.)
        Status::Off | Status::Unavailable => (Light::Waiting, words("Starting…"), None, false),
    }
}

/// The status line under the main check box, set in to its label.
fn status_line(light_is: Light, words: String, more: Option<String>, problem: bool) -> olo_kit::Element {
    let p = theme::palette();
    let ink = if problem { style::c(olo_theme::readable(p.failure, p.panel_background, 4.5)) } else { style::secondary_text(&p) };
    let line = div().flex().flex_row().items_center().gap(px(6.0)).child(light(light_is)).child(StringView::new(words).color(ink));
    let mut block = div().pl(px(m::MARK_SIZE + m::MARK_GAP)).flex().flex_col().gap(px(m::TIGHT)).child(line);
    if let Some(more) = more {
        block = block.child(div().pl(px(olo_kit::widgets::LIGHT + 6.0)).child(StringView::new(more).dim(true).wrap(true)));
    }
    block.into_element()
}

/// The device connected: who, since when and from where, and Disconnect.
fn device_panel(c: &rd::Connected, sound: bool) -> olo_kit::Element {
    let network = olo_kit::remote_desktop::network(&c.network);
    let line = if sound {
        olo_kit::tr!("Since {}, from {} over {}. This computer’s own screens stay dark and its speakers silent.", olo_kit::remote_desktop::time(c.since), c.address, network)
    } else {
        olo_kit::tr!("Since {}, from {} over {}. This computer’s own screens stay dark.", olo_kit::remote_desktop::time(c.since), c.address, network)
    };
    let title = olo_kit::tr!("{} is using this computer", c.name);
    let back = canvas(move |g, b| {
        let p = theme::palette();
        style::fill_rect(g, b, style::c(Tone::Note.fill(&p)));
        style::frame_rect(g, b, style::c(p.keyboard_navigation));
    })
    .paint_key(style::key("remote-desktop-device"))
    .absolute()
    .inset_0();
    let mark = canvas(|g, b| {
        let at = style::snap_centred(g, b.center(), DEVICE_MARK, DEVICE_MARK);
        olo_kit::monitor_mark(g, at.origin, DEVICE_MARK, style::neutral_bar(&theme::palette()));
    })
    .paint_key(style::key("remote-desktop-device-mark"))
    .w(px(DEVICE_MARK))
    .h(px(DEVICE_MARK))
    .flex_shrink_0();
    let words = div().flex_1().min_w_0().flex().flex_col().gap(px(2.0)).child(StringView::new(title).bold(true).wrap(true)).child(StringView::new(line).dim(true).wrap(true));
    let disconnect = Button::new("Disconnect").on_click(|_, _| {
        let _ = olo_xdg::spawn_detached("olo-remote-desktop --disconnect");
    });
    div()
        .relative()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(m::SPACING))
        .px(px(DEVICE_INSET.0))
        .py(px(DEVICE_INSET.1))
        .child(back)
        .child(mark)
        .child(words)
        .child(div().flex_shrink_0().child(disconnect))
        .into_element()
}

/// One row of To Connect: its label right-aligned in a column
/// `label_w` wide, then what it says, then its buttons at the right.
/// `n`'s name as its Listen On row shows it, in `room` points with its
/// check box: a Wi-Fi network's own name cut short with "…" where the
/// whole doesn't fit, and then the whole name too, for the tip.
fn network_label(n: &Network, room: f32) -> (String, Option<String>) {
    let whole = olo_kit::remote_desktop::network(n);
    let Network::Wifi { ssid } = n else { return (whole, None) };
    if olo_kit::widgets::check_box_width(&whole) <= room {
        return (whole, None);
    }
    let mut chars: Vec<char> = ssid.chars().collect();
    while chars.pop().is_some() {
        let cut = format!("{}…", chars.iter().collect::<String>().trim_end());
        let label = olo_kit::remote_desktop::network(&Network::Wifi { ssid: cut });
        if chars.is_empty() || olo_kit::widgets::check_box_width(&label) <= room {
            return (label, Some(whole));
        }
    }
    (whole, None)
}

fn connect_row(label: &str, label_w: f32, value: olo_kit::Element, buttons: Vec<Button>) -> olo_kit::Element {
    let label = div().w(px(label_w)).flex_shrink_0().h(px(ROW)).flex().items_center().justify_end().child(StringView::new(olo_kit::words::of_text(label)).dim(true));
    let mut row = div().flex().flex_row().items_start().gap(px(m::SPACING)).child(label).child(div().flex_1().min_w_0().child(value));
    if !buttons.is_empty() {
        row = row.child(div().flex().flex_row().flex_shrink_0().gap(px(8.0)).children(buttons));
    }
    row.into_element()
}

pub fn ui(ui: &mut Ui, st: &mut State) {
    let link = st.link;
    let here = olo_xdg::screen().is_none();
    let (light_is, words, more, problem) = status(&link.shared.lock().unwrap(), here);
    let s = link.shared.lock().unwrap();
    let settings = s.settings.clone();
    let published = s.published.clone();
    let recent = s.recent.clone();
    let fingerprint = s.fingerprint.clone();
    let shown = s.password.as_ref().map(|p| p.to_string());
    let (enrolled, login_screen, home_locked, enrolling, said) = (s.enrolled.clone(), s.login_screen, s.home_locked, s.enrolling, s.said.clone());
    drop(s);
    let me = me(&published);
    let clear_seconds = ui.s.security.passwords.clear_seconds;

    ui.add(StringView::new("Use this computer from another device with any Remote Desktop (RDP) app. Olo runs the server itself.").dim(true).wrap(true));

    // On and off; off with a device connected asks first.
    let connected = published.connected.clone();
    let main = CheckBox::new("Allow Remote Desktop connections to this computer", settings.enabled).enabled(here).on_toggle(move |on: &bool, cx: &mut WindowCx| {
        if *on {
            link.change(|s| s.enabled = true);
            return;
        }
        match &connected {
            Some(c) => {
                let message = format!("{}\n\n{}", olo_kit::words::tr("Turn off Remote Desktop?"), olo_kit::tr!("{} is connected and will be disconnected. This computer stays locked.", c.name));
                let _ = open_alert(cx, "Remote Desktop", "warning", &message, &["Turn Off", "Cancel"], move |chosen, _| {
                    if *chosen == Some(0) {
                        link.change(|s| s.enabled = false);
                    }
                });
            }
            None => link.change(|s| s.enabled = false),
        }
    });
    ui.add(main);
    ui.add(div().mt(px(m::TIGHT - m::SPACING)).child(status_line(light_is, words, more, problem)));
    if let Some(c) = &published.connected
        && settings.enabled
        && here
    {
        ui.add(device_panel(c, settings.sound));
    }

    // The two columns: To Connect; Listen On and the options.
    // (On an Agent Screen nothing of it can be used: agents never read
    // the password.)
    let left = ui.collect(|ui| to_connect(ui, link, &published, &me, fingerprint.as_deref(), shown.as_deref(), settings.enabled && here, said.as_ref(), clear_seconds));
    let right = ui.collect(|ui| listen_on(ui, link, &settings, &published, here, &me, enrolled.as_deref(), login_screen, home_locked, enrolling, said.as_ref()));
    let column = |items: Vec<olo_kit::Element>| div().flex().flex_col().gap(px(m::SPACING)).children(items);
    ui.add(div().flex().flex_row().items_start().gap(px(COLUMN_GAP)).child(column(left).flex_1().min_w_0()).child(column(right).w(px(RIGHT)).flex_shrink_0()));

    recent_connections(ui, st, &recent, &published);
}

/// The box of what another device needs: the address, the user name,
/// the password and the certificate's fingerprint.
#[allow(clippy::too_many_arguments)]
fn to_connect(ui: &mut Ui, link: &'static Link, published: &Published, me: &str, fingerprint: Option<&str>, shown: Option<&str>, on: bool, said: Option<&(Said, String)>, clear_seconds: u32) {
    let p = theme::palette();
    // (Off, it is what a device will need: in the disabled ink.)
    let ink = if on { style::c(p.panel_text) } else { style::disabled_text(&p) };
    let never = fingerprint.is_none();
    let labels = ["Address:", "User name:", "Password:", "Fingerprint:"];
    let font = style::ui_font(FontWeight::NORMAL);
    let label_w = labels.iter().map(|l| f32::from(style::text_width(olo_kit::words::of_text(l).to_string(), style::PLAIN_SIZE, font.clone()))).fold(0.0, f32::max).ceil();
    // The room left of the fingerprint's Copy: the left column, less the
    // box's insets, the label and the row's two gaps.
    let print_room = ui.width() - 2.0 * m::WINDOW_INSET - COLUMN_GAP - RIGHT - 2.0 * m::BOX_INSET - label_w - 2.0 * m::SPACING - olo_kit::widgets::button_width_of(olo_kit::words::tr("Copy"), true);
    ui.bbox("To Connect", |ui| {
        let mut rows = Vec::new();
        // The address: the Tailscale name (its address and the port
        // under it), else the first address it answers on. (Off or
        // waiting, the service still says the networks here.)
        let tailscale = published.networks.iter().find(|n| n.network == Network::Tailscale).and_then(|n| n.addresses.first().cloned());
        let listening = published.listening.first().map(|l| l.address.clone());
        let address = published.tailscale_name.clone().or_else(|| listening.clone());
        let under = match (&published.tailscale_name, tailscale) {
            (Some(_), Some(a)) => olo_kit::tr!("{}, port {}", a, rd::PORT),
            _ => olo_kit::tr!("Port {}", rd::PORT),
        };
        let name = address.clone().unwrap_or_else(|| "—".into());
        let value = div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(div().h(px(ROW)).flex().items_center().child(StringView::new(name).bold(true).color(ink)))
            .child(StringView::new(under).size(style::SMALL_SIZE).dim(true));
        let copy_address = Button::new("Copy").small().enabled(on && address.is_some()).on_click(move |_, _| {
            if let Some(a) = &address {
                olo_kit::clipboard::write(olo_kit::ClipboardItem::new_string(a.clone()));
            }
        });
        rows.push(connect_row("Address:", label_w, value.into_element(), vec![copy_address]));
        let user = div().h(px(ROW)).flex().items_center().child(StringView::new(me.to_owned()).color(ink));
        rows.push(connect_row("User name:", label_w, user.into_element(), Vec::new()));
        if never {
            let made = |t: &str| div().h(px(ROW)).flex().items_center().child(StringView::new(t.to_owned()).color(style::disabled_text(&p))).into_element();
            rows.push(connect_row("Password:", label_w, made("Made when Remote Desktop is first turned on"), Vec::new()));
            rows.push(connect_row("Fingerprint:", label_w, made("Made with the password"), Vec::new()));
        } else {
            // (Agents read it as “hidden” until the person shows it.)
            let password = match shown {
                Some(pw) => div().child(StringView::new(pw.to_owned()).mono(true).color(ink)),
                None => div().agent("Label", olo_kit::words::tr("Password")).agent_value("hidden").child(StringView::new("••••••••").color(ink).unlabelled()),
            };
            let show = Button::new(if shown.is_some() { "Hide" } else { "Show" }).small().enabled(on).on_click(move |_, _| {
                let showing = link.shared.lock().unwrap().password.take().is_some();
                if showing {
                    link.redraw();
                } else {
                    let _ = link.jobs.send(Job::Show);
                }
            });
            let copy = Button::new("Copy").small().enabled(on).on_click(move |_, _| {
                let _ = link.jobs.send(Job::Copy(clear_seconds));
            });
            let renew = Button::new("New Password…").small().enabled(on).on_click(move |_, cx| {
                let message = format!(
                    "{}\n\n{}",
                    olo_kit::words::tr("Make a new Remote Desktop password?"),
                    olo_kit::words::tr("Devices that saved the old one will need the new one. A device connected now stays connected.")
                );
                let _ = open_alert(cx, "Remote Desktop", "warning", &message, &["Make New Password", "Cancel"], move |chosen, _| {
                    if *chosen == Some(0) {
                        let _ = link.jobs.send(Job::NewPassword);
                    }
                });
            });
            rows.push(connect_row("Password:", label_w, div().h(px(ROW)).flex().items_center().child(password).into_element(), vec![show, copy, renew]));
            // Two lines of sixteen pairs, or four of eight where sixteen
            // don't fit beside Copy (a longer word for it, a narrow tile).
            let pairs: Vec<&str> = fingerprint.unwrap_or_default().split(':').collect();
            let mono = |t: &str| f32::from(style::text_width(t.to_owned(), style::PLAIN_SIZE, style::mono_font(FontWeight::NORMAL)));
            let mut per_line = pairs.len().div_ceil(2).max(1);
            if mono(&pairs[..per_line.min(pairs.len())].join(":")) > print_room {
                per_line = pairs.len().div_ceil(4).max(1);
            }
            let lines: Vec<String> = pairs.chunks(per_line).map(|c| c.join(":")).collect();
            let all = fingerprint.unwrap_or_default().to_owned();
            let text = div().flex().flex_col().children(lines.into_iter().map(|l| div().h(px(ROW)).flex().items_center().child(StringView::new(l).mono(true).color(ink))));
            let copy_print = Button::new("Copy").small().enabled(on).on_click(move |_, _| olo_kit::clipboard::write(olo_kit::ClipboardItem::new_string(all.clone())));
            rows.push(connect_row("Fingerprint:", label_w, text.into_element(), vec![copy_print]));
        }
        ui.add(div().flex().flex_col().gap(px(ROW_GAP)).children(rows));
        if let Some((Said::Password, text)) = said {
            ui.problem_note(text.clone());
        }
        ui.note("The app on the other device shows a fingerprint the first time it connects. Check that it matches this one.");
    });
}

/// The networks to answer on, and the four options under them.
#[allow(clippy::too_many_arguments)]
fn listen_on(
    ui: &mut Ui,
    link: &'static Link,
    settings: &Settings,
    published: &Published,
    here: bool,
    me: &str,
    enrolled: Option<&str>,
    login_screen: bool,
    home_locked: bool,
    enrolling: bool,
    said: Option<&(Said, String)>,
) {
    let ticked = settings.ticked();
    // Tailscale and Ethernet always, and each Wi-Fi network that is here
    // or ticked.
    let mut networks = vec![Network::Tailscale];
    for n in published.networks.iter().map(|p| &p.network).chain(ticked.iter()) {
        if matches!(n, Network::Wifi { .. }) && !networks.contains(n) {
            networks.push(n.clone());
        }
    }
    networks.push(Network::Ethernet);
    ui.bbox("Listen On", |ui| {
        let rows: Vec<olo_kit::Element> = networks
            .iter()
            .map(|n| {
                let on = ticked.contains(n);
                let address = published.networks.iter().find(|p| p.network == *n).and_then(|p| p.addresses.first().cloned());
                let toggled = n.clone();
                // (A long Wi-Fi name cut short to the room beside its
                // address, its whole in the tip.)
                let where_w = match &address {
                    Some(a) => style::text_width(a.clone(), style::PLAIN_SIZE, style::mono_font(FontWeight::NORMAL)),
                    None => style::text_width(olo_kit::words::tr("Not connected"), style::PLAIN_SIZE, style::ui_font(FontWeight::NORMAL)),
                };
                let room = RIGHT - 2.0 * m::BOX_INSET - 2.0 * m::CELL_INSET - m::SPACING - f32::from(where_w).ceil();
                let (label, cut) = network_label(n, room);
                let mut check = CheckBox::new(label, on);
                if let Some(whole) = cut {
                    check = check.tip(whole);
                }
                let check = check.enabled(here).on_toggle(move |now: &bool, _| {
                    let toggled = toggled.clone();
                    let now = *now;
                    link.change(move |s| {
                        let mut list = s.ticked();
                        list.retain(|t| *t != toggled);
                        if now {
                            list.push(toggled);
                        }
                        s.networks = Some(list);
                    });
                });
                let where_ = match address {
                    Some(a) => StringView::new(a).mono(true),
                    None => StringView::new("Not connected").dim(true),
                };
                div()
                    .h(px(NETWORK_ROW))
                    .px(px(m::CELL_INSET))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(m::SPACING))
                    .child(div().flex_1().min_w_0().child(check))
                    .child(div().flex_shrink_0().child(where_))
                    .into_element()
            })
            .collect();
        let well = canvas(|g, b| {
            let p = theme::palette();
            style::fill_rect(g, b, style::c(p.document_background));
            style::sunken(g, b, &p, false);
        })
        .paint_key(style::key("remote-desktop-networks"))
        .absolute()
        .inset_0();
        ui.add(div().relative().py(px(2.0)).flex().flex_col().child(well).children(rows));
        let open: Vec<String> = ticked.iter().filter(|n| **n != Network::Tailscale).map(olo_kit::remote_desktop::network).collect();
        if open.is_empty() {
            ui.note("Remote Desktop answers only on the networks ticked here.");
        } else {
            for name in open {
                ui.add(inline_warning(olo_kit::tr!("Anyone on {} can reach Remote Desktop’s sign-in.", name)));
            }
        }
    });

    // Before sign-in: Olo's login screen, and a home folder readable
    // before sign-in.
    let possible = login_screen && !home_locked;
    let before = settings.before_sign_in && enrolled == Some(me);
    let other = enrolled.filter(|e| *e != me).map(str::to_owned);
    let me_owned = me.to_owned();
    let before_box = CheckBox::new("Allow connections before sign-in", before).wrap().enabled(here && possible && !enrolling).on_toggle(move |on: &bool, cx: &mut WindowCx| {
        if !*on {
            link.change(|s| s.before_sign_in = false);
            return;
        }
        match &other {
            Some(other) if other != &me_owned => {
                let message = format!(
                    "{}\n\n{}",
                    olo_kit::tr!("Answer before sign-in for {} instead of {}?", me_owned, other),
                    olo_kit::tr!("Only one person’s Remote Desktop can answer before sign-in on this computer. {}’s will stop.", other)
                );
                let _ = open_alert(cx, "Remote Desktop", "warning", &message, &["Switch", "Cancel"], move |chosen, _| {
                    if *chosen == Some(0) {
                        enrol(link);
                    }
                });
            }
            _ if enrolled_is_me(link, &me_owned) => link.change(|s| s.before_sign_in = true),
            _ => enrol(link),
        }
    });
    let option = |label: &'static str, on: bool, set: fn(&mut Settings, bool)| {
        CheckBox::new(label, on).wrap().enabled(here).on_toggle(move |now: &bool, _| {
            let now = *now;
            link.change(move |s| set(s, now));
        })
    };
    // (Stacked as a box stacks its controls, each note under its own.)
    let options = ui.collect(|ui| {
        ui.add_mark(before_box);
        if !login_screen {
            ui.note("Needs Olo’s login screen on this computer.");
        } else if home_locked {
            ui.note("Your home folder is locked until you sign in.");
        } else if let Some((Said::BeforeSignIn, text)) = said {
            ui.problem_note(text.clone());
        }
        ui.add_mark(option("Play sound on the other device", settings.sound, |s, on| s.sound = on));
        ui.add_mark(option("Share the clipboard’s text", settings.clipboard, |s, on| s.clipboard = on));
        ui.add_mark(option("Keep this computer awake while Remote Desktop is on", settings.keep_awake, |s, on| s.keep_awake = on));
    });
    ui.add(div().flex().flex_col().gap(px(m::STACK)).children(options));
    // (About every connection, not the last box: under them all.)
    ui.add(StringView::new("Every connection also needs your account password, at the lock screen or the login screen.").dim(true).wrap(true));
}

/// The person is enrolled already: ticking needs no administrator.
fn enrolled_is_me(link: &'static Link, me: &str) -> bool {
    link.shared.lock().unwrap().enrolled.as_deref() == Some(me)
}

/// How long a connection lasted, or why it didn't, and whether that is a
/// problem's (in the failure ink).
fn lasted(c: &Connection, published: &Published) -> (String, bool) {
    use olo_kit::words::{count, tr};
    let failed = |n: u32| count(u64::from(n), "1 failed sign-in", "{n} failed sign-ins");
    match (&c.refused, c.ended) {
        (Some(Refusal::WrongPasswords), _) => (failed(c.failed.max(WRONG)), true),
        (Some(Refusal::SomeoneSignedIn), _) => (tr("Refused: someone else is signed in").into(), true),
        (None, _) if c.failed > 0 => (failed(c.failed), true),
        (None, Some(_)) if c.did_not_sign_in => (tr("Did not sign in").into(), false),
        (None, Some(ended)) => {
            let secs = ended.saturating_sub(c.at);
            let text = match secs {
                0..60 => tr("Less than a minute").into(),
                60..3600 => olo_kit::tr!("{} min", secs / 60),
                _ => olo_kit::tr!("{} h {} min", secs / 3600, secs % 3600 / 60),
            };
            (text, false)
        }
        (None, None) if published.connected.as_ref().is_some_and(|d| d.since == c.at && d.address == c.address) => (tr("Connected now").into(), false),
        (None, None) => (tr("Interrupted").into(), false),
    }
}

/// Five wrong passwords turn an address away (the service's limit).
const WRONG: u32 = 5;

/// The connections of late, newest first.
fn recent_connections(ui: &mut Ui, st: &mut State, recent: &Recent, published: &Published) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let rows: Vec<Connection> = recent.connections.iter().rev().cloned().collect();
    let week = rows.iter().filter(|c| now.saturating_sub(c.at) < 7 * 86_400).count();
    let mut heading = div().flex().flex_row().items_center().child(div().flex_1().child(olo_kit::widgets::heading("Recent Connections")));
    if week > 0 {
        // (On the heading's line, as tall as the heading: the list stays
        // where it is when the first connection comes.)
        heading = heading.child(StringView::new(olo_kit::words::count(week as u64, "1 this week", "{n} this week")).small(true).beside(style::PLAIN_SIZE).dim(true).height(m::LABEL_ROW));
    }
    ui.add(heading);
    let cells: Vec<(String, String, String, bool)> = rows
        .iter()
        .map(|c| {
            let from = if c.from == c.address { c.address.clone() } else { format!("{} · {}", c.from, c.address) };
            let (lasted, problem) = lasted(c, published);
            (olo_kit::remote_desktop::day_and_time(c.at, now), from, lasted, problem)
        })
        .collect();
    // (From has what the list holds inside its rims and its scroll bar.)
    let scale = ui.cx.scale_factor();
    let rims = 2.0 * (2.0 * style::line_pixels(scale) / scale);
    let inside = ui.width() - 2.0 * m::WINDOW_INSET - olo_kit::widgets::SCROLL_BAR - rims - 2.0;
    let columns = vec![Column::new("When", WHEN).no_sort(), Column::new("From", (inside - WHEN - LASTED).floor().max(120.0)).no_sort(), Column::new("Lasted", LASTED).no_sort()];
    let list = ColumnListView::new(ui.cx, "remote-desktop-recent", &st.recent, columns, cells.len(), move |_: &PanelView, cell, g| {
        let (when, from, lasted, problem) = &cells[cell.row];
        match cell.column {
            0 => cell.text(g, when.clone()),
            1 => cell.text(g, from.clone()),
            _ if *problem && !cell.selected => {
                let p = theme::palette();
                cell.text_with(g, lasted.clone(), style::ui_font(FontWeight::NORMAL), style::c(olo_theme::readable(p.failure, p.document_background, 4.5)));
            }
            _ => cell.text(g, lasted.clone()),
        }
    })
    .empty_text("No device has connected yet.");
    ui.add(div().h(px(list_height(RECENT_ROWS, m::LIST_ROW, true))).flex_shrink_0().child(list));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The fingerprint the panel shows is the one the service gives
    /// devices: the SHA-256 of the certificate's DER, as `AA:BB:…`. A
    /// panel that hashed the PEM's text would show a fingerprint no
    /// device ever matches.
    #[test]
    fn the_fingerprint_is_the_certificates_sha256() {
        let pem = "-----BEGIN CERTIFICATE-----\nAAEC\n-----END CERTIFICATE-----\n";
        // SHA-256 of the bytes 00 01 02.
        assert_eq!(fingerprint_of(pem).as_deref(), Some("AE:4B:32:80:E5:6E:2F:AF:83:F4:14:A6:E3:DA:BE:9D:5F:BE:18:97:65:44:C0:5F:ED:12:1A:CC:B8:5B:53:FC"));
    }
}
