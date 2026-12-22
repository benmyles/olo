//! `olo-remote-desktop`: Remote Desktop, the person's own RDP server
//! (issue #152). One of the session's shell services: asleep while
//! Remote Desktop is off, and answering on the ticked networks' own
//! addresses while it's on.
//!
//! ```text
//! olo-remote-desktop                  the service
//! olo-remote-desktop --before-sign-in the service, as the person's unit
//! olo-remote-desktop --status [--json]
//! olo-remote-desktop --disconnect     let the connected device go
//! olo-remote-desktop --off            turn Remote Desktop off
//! olo-remote-desktop --restore-sound  put sound back if a crash left it
//! ```
//!
//! Nothing here turns Remote Desktop on, adds a network or shows the
//! password: only Preferences does, for the person at the computer.

mod cert;
mod clipboard;
mod desktop;
mod display;
mod input;
mod limits;
mod net;
mod notices;
mod secret;
mod server;
mod service;
mod session;
mod sound;
mod tailscale;
#[cfg(test)]
mod tests;

use std::process::ExitCode;

use olo_protocol::remote_desktop::{Recent, Refusal, Settings, State, Status};
use tokio::sync::mpsc;

use crate::service::{Mode, Wake};

const USAGE: &str = "usage: olo-remote-desktop [--before-sign-in | --status [--json] | --disconnect | --off | --restore-sound]";

fn main() -> ExitCode {
    olo_crash::install();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let done = match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [] => return run(Mode::Session),
        ["--before-sign-in"] => return run(Mode::Unit),
        ["--status"] => status(false),
        ["--status", "--json"] => status(true),
        ["--disconnect"] => disconnect(),
        ["--off"] => off(),
        ["--restore-sound"] => sound::restore(),
        ["--help"] => {
            println!("{USAGE}");
            Ok(())
        }
        ["--version"] => {
            println!("olo-remote-desktop {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => Err(USAGE.to_owned()),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("olo-remote-desktop: {e}");
            ExitCode::FAILURE
        }
    }
}

/// What the service says it is doing (design 6.7): on or off and why,
/// the addresses it answers on, whether it answers before sign-in, the
/// device connected and since when, and the recent connections.
fn status(json: bool) -> Result<(), String> {
    let settings = Settings::load();
    let state = State::load();
    let recent = Recent::load();
    if json {
        let report = serde_json::json!({ "on": settings.enabled, "before_sign_in": settings.before_sign_in, "state": state, "recent": recent.connections });
        println!("{}", serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?);
        return Ok(());
    }
    let said = match &state.status {
        Status::Off => "Off. Nothing is listening.".to_owned(),
        Status::NoNetwork => "On, but no network is ticked in Listen On.".to_owned(),
        Status::Waiting { network } => format!("On, waiting for {}.", net::label(network)),
        Status::Listening => "On, listening.".to_owned(),
        Status::CantListen { address, .. } => format!("On, but {address} can't be listened on."),
        Status::Unavailable => "Remote Desktop isn't available on this screen.".to_owned(),
    };
    println!("Remote Desktop: {said}");
    for l in &state.listening {
        println!("  {}: {}", net::label(&l.network), l.address);
    }
    println!("Before sign-in: {}", if settings.before_sign_in { "answers" } else { "doesn't answer" });
    let when = |secs: u64| olo_kit_base::clock::full(i64::try_from(secs).unwrap_or(i64::MAX), olo_kit_base::clock::twenty_four_hour());
    match &state.connected {
        Some(c) => println!("Connected: {} ({}, over {}) since {}", c.name, c.address, net::label(&c.network), when(c.since)),
        None => println!("Connected: no device"),
    }
    if !recent.connections.is_empty() {
        println!("Recent connections:");
    }
    for c in recent.connections.iter().rev().take(10) {
        let what = match (&c.refused, c.ended) {
            (Some(Refusal::WrongPasswords), _) => "refused after five wrong passwords".to_owned(),
            (Some(Refusal::SomeoneSignedIn), _) => "refused: someone else is signed in".to_owned(),
            (None, _) if c.failed == 1 => "1 wrong password".to_owned(),
            (None, _) if c.failed > 1 => format!("{} wrong passwords", c.failed),
            (None, Some(ended)) if c.did_not_sign_in => format!("did not sign in, ended {}", when(ended)),
            (None, Some(ended)) => format!("ended {}", when(ended)),
            (None, None) if state.connected.as_ref().is_some_and(|d| d.since == c.at && d.address == c.address) => "connected now".to_owned(),
            (None, None) => "ended when the service stopped".to_owned(),
        };
        let from = if c.from == c.address { c.address.clone() } else { format!("{} ({})", c.from, c.address) };
        println!("  {}  {from} over {}: {what}", when(c.at), net::label(&c.network));
    }
    Ok(())
}

/// The service's process, if it's this user's `olo-remote-desktop`.
fn service_pid() -> Option<i32> {
    let state = State::load();
    let pid = i32::try_from(state.pid).ok().filter(|p| *p > 0)?;
    let exe = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    let name = exe.file_name()?.to_string_lossy().into_owned();
    let ours = name.trim_end_matches(" (deleted)") == olo_protocol::remote_desktop::PROGRAM;
    use std::os::unix::fs::MetadataExt as _;
    // SAFETY: getuid has no failure.
    let mine = std::fs::metadata(format!("/proc/{pid}")).is_ok_and(|m| m.uid() == unsafe { libc::getuid() });
    (ours && mine).then_some(pid)
}

fn disconnect() -> Result<(), String> {
    if State::load().connected.is_none() {
        println!("No device is connected.");
        return Ok(());
    }
    let pid = service_pid().ok_or("Remote Desktop's service isn't running")?;
    // SAFETY: a signal to our own service.
    if unsafe { libc::kill(pid, libc::SIGUSR1) } != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(())
}

/// Turn Remote Desktop off: the service sees its settings change, lets
/// the device go and stops listening.
fn off() -> Result<(), String> {
    let mut settings = Settings::load();
    if settings.enabled {
        settings.enabled = false;
        settings.save().map_err(|e| format!("{}: {e}", Settings::path().display()))?;
    }
    println!("Remote Desktop is off.");
    Ok(())
}

/// The service, until SIGTERM (or, as the unit, until it isn't wanted).
fn run(mode: Mode) -> ExitCode {
    // Not on an Agent Screen: its app_server offers no Remote Desktop.
    if olo_xdg::screen().is_some() {
        return ExitCode::from(olo_xdg::SERVICE_NOT_WANTED as u8);
    }
    // (A crash left sound with Remote Desktop: put it back.)
    if let Err(e) = sound::restore() {
        eprintln!("olo-remote-desktop: sound couldn't be put back: {e}");
    }
    let (wake_tx, wake) = mpsc::unbounded_channel();
    watch(&wake_tx, mode);
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("olo-remote-desktop: {e}");
            return ExitCode::FAILURE;
        }
    };
    let local = tokio::task::LocalSet::new();
    local.block_on(&runtime, async move {
        signals(wake_tx);
        service::Service::run(service::World::real(mode), wake).await;
    });
    ExitCode::SUCCESS
}

/// What wakes the service from outside: its settings and the keyring's
/// lock (files), the lock screen's wrong passwords and the person's
/// coming back (files), addresses and links (the kernel), the Wi-Fi
/// network joined (NetworkManager). The unit also follows its password's
/// file; the session's copy, the state file (the unit's, while it
/// serves).
fn watch(wake: &mpsc::UnboundedSender<Wake>, mode: Mode) {
    use olo_protocol::remote_desktop as rd;
    let settings = Settings::path();
    let keyring = olo_xdg::runtime_dir().join("olo-secrets.json");
    let state = State::path();
    let (lock_wrong, seen) = (rd::lock_wrong_path(), rd::seen_path());
    let mut watched = vec![settings, keyring];
    if mode == Mode::Unit {
        watched.push(rd::nla_path());
    }
    let mut dirs: Vec<_> = watched.iter().chain([&state, &lock_wrong, &seen]).filter_map(|p| p.parent()).map(|d| d.to_path_buf()).collect();
    dirs.sort();
    dirs.dedup();
    let tx = wake.clone();
    if let Some(w) = olo_watch::watch(dirs, move |changed| {
        if changed.contains(&state) && mode == Mode::Session {
            let _ = tx.send(Wake::Unit);
        }
        if changed.contains(&lock_wrong) {
            let _ = tx.send(Wake::WrongAtLockScreen);
        }
        if changed.contains(&seen) {
            let _ = tx.send(Wake::Seen);
        }
        if changed.iter().any(|p| watched.contains(p)) {
            let _ = tx.send(Wake::Settings);
        }
    }) {
        // (Kept for the service's life.)
        std::mem::forget(w);
    }
    let tx = wake.clone();
    olo_net::on_change(move || {
        let _ = tx.send(Wake::Network);
    });
    let tx = wake.clone();
    std::thread::Builder::new()
        .name("rd-links".into())
        .spawn(move || {
            let r = olo_system::network::watch_links(move |links| {
                let wifi = links.wifi.and_then(|w| w.ssid).zip(links.wifi_device.map(|d| d.interface)).map(|(ssid, interface)| (interface, ssid));
                let _ = tx.send(Wake::Wifi(wifi));
            });
            if let Err(e) = r {
                eprintln!("olo-remote-desktop: NetworkManager can't be followed (Wi-Fi networks aren't known by name): {e}");
            }
        })
        .expect("a thread");
}

fn signals(wake: mpsc::UnboundedSender<Wake>) {
    use tokio::signal::unix::{SignalKind, signal};
    for (kind, what) in [(SignalKind::terminate(), 0), (SignalKind::interrupt(), 0), (SignalKind::user_defined1(), 1)] {
        let Ok(mut s) = signal(kind) else { continue };
        let tx = wake.clone();
        tokio::task::spawn_local(async move {
            while s.recv().await.is_some() {
                let _ = tx.send(if what == 1 { Wake::Disconnect } else { Wake::Stop });
            }
        });
    }
}
