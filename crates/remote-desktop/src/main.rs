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

use std::{
    path::{Path, PathBuf},
    process::ExitCode,
};

use olo_protocol::remote_desktop::{CantStart, Recent, Refusal, Settings, State, Status};
use tokio::sync::mpsc;

use crate::service::{Exit, Mode, Wake};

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
        Status::CantStart { why: CantStart::Password } => "On, but its password can't be read from the keyring.".to_owned(),
        Status::CantStart { why: CantStart::Certificate } => "On, but its certificate can't be read.".to_owned(),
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
            (None, None) if state.connected.as_ref().is_some_and(|d| if c.id != 0 { d.id == c.id } else { d.since == c.at && d.address == c.address }) => "connected now".to_owned(),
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
/// the device go and stops listening. (Settings that can't be read are
/// left alone: written again from nothing, they would lose the rest.)
fn off() -> Result<(), String> {
    let path = Settings::path();
    let mut settings = Settings::read_from(&path).map_err(|e| format!("{}: {e}; Remote Desktop wasn't turned off", path.display()))?;
    if settings.enabled {
        settings.enabled = false;
        settings.save().map_err(|e| format!("{}: {e}", Settings::path().display()))?;
    }
    println!("Remote Desktop is off.");
    Ok(())
}

/// The service, until SIGTERM (or, as the unit, until it isn't wanted).
/// How long the service waits, as it ends, for its connections to give
/// the sound back.
const SOUND_BACK_GUARD: std::time::Duration = std::time::Duration::from_secs(10);

fn run(mode: Mode) -> ExitCode {
    // Not on an Agent Screen: its app_server offers no Remote Desktop.
    if olo_xdg::screen().is_some() {
        return ExitCode::from(olo_xdg::SERVICE_NOT_WANTED as u8);
    }
    // One copy of each at a time: a second would put back the sound the
    // first holds, and write over its state.
    let _instance = match instance(mode) {
        Ok(lock) => lock,
        Err(e) => {
            eprintln!("olo-remote-desktop: {e}");
            return ExitCode::FAILURE;
        }
    };
    // (A crash left sound with Remote Desktop: put it back. Not while
    // another copy holds it for a device.)
    if let Err(e) = sound::restore() {
        eprintln!("olo-remote-desktop: sound couldn't be put back: {e}");
    }
    follow_language();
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
    let exit = local.block_on(&runtime, async move {
        signals(wake_tx);
        service::Service::run(service::World::real(mode), wake).await
    });
    // (Their handlers gone, the connections' sound threads put the sound
    // back: the process doesn't end with the computer's speakers silent.)
    drop(local);
    drop(runtime);
    sound::settle(SOUND_BACK_GUARD);
    if exit == Exit::Upgrade {
        // The program's new file, in this process: systemd still follows
        // it, and nothing runs after it stops (`ExecStopPost`).
        use std::os::unix::process::CommandExt as _;
        let exe = match std::env::current_exe() {
            Ok(exe) => PathBuf::from(exe.to_string_lossy().trim_end_matches(" (deleted)")),
            Err(e) => {
                eprintln!("olo-remote-desktop: the new program can't be found: {e}");
                return ExitCode::FAILURE;
            }
        };
        let e = std::process::Command::new(&exe).arg("--before-sign-in").exec();
        // (systemd starts the unit again, as the new file.)
        eprintln!("olo-remote-desktop: {} can't be started: {e}", exe.display());
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

/// This mode's lock, held while the process lives (closed as it ends or
/// starts another program). Waits for a copy still running to end.
fn instance(mode: Mode) -> Result<std::fs::File, String> {
    use std::os::unix::{fs::OpenOptionsExt as _, io::AsRawFd as _};
    let name = match mode {
        Mode::Session => "olo-remote-desktop.lock",
        Mode::Unit => "olo-remote-desktop-unit.lock",
    };
    let path = olo_xdg::runtime_dir().join(name);
    let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).mode(0o600).open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    // SAFETY: flock on a descriptor we hold.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(file);
    }
    eprintln!("olo-remote-desktop: another copy is running; this one starts once it ends");
    loop {
        // SAFETY: as above, waiting.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
            return Ok(file);
        }
        let e = std::io::Error::last_os_error();
        if e.kind() != std::io::ErrorKind::Interrupted {
            return Err(format!("{}: {e}", path.display()));
        }
    }
}

/// Where app_server keeps the settings the service shares: the language
/// and the clock.
fn app_server_settings() -> PathBuf {
    olo_xdg::config_dir().join("app_server.json")
}

/// The language and the clock's hours, as Olo's settings say (notices
/// and `--status` follow them).
fn follow_language() {
    let settings = std::fs::read(app_server_settings()).ok().and_then(|b| serde_json::from_slice::<olo_protocol::Settings>(&b).ok());
    olo_kit_base::words::start(settings.as_ref().map_or("", |s| s.language.as_str()));
    if let Some(s) = settings {
        olo_kit_base::clock::set_twenty_four_hour(s.clock.twenty_four_hour);
    }
}

/// What wakes the service from outside. Files (each followed itself, not
/// its folder, which changes for many other reasons): its settings, the
/// keyring's lock, a new password, who may answer before sign-in, the
/// lock screen's wrong passwords, the person's coming back, the language;
/// the unit also its password's file and its own program, and the
/// session's copy the state file (the unit's, while it serves). Besides:
/// addresses and links (the kernel) and the Wi-Fi networks joined
/// (NetworkManager). Files the kernel's queue overflowed for are all
/// reported, so nothing is missed.
fn watch(wake: &mpsc::UnboundedSender<Wake>, mode: Mode) {
    use olo_protocol::remote_desktop as rd;
    let settings = Settings::path();
    let keyring = olo_xdg::runtime_dir().join("olo-secrets.json");
    let state = State::path();
    let (lock_wrong, seen) = (rd::lock_wrong_path(), rd::seen_path());
    let enrolled = olo_greet::remote::enrolled_path(Path::new("/"));
    let language = app_server_settings();
    let password = match mode {
        Mode::Session => rd::new_password_path(),
        Mode::Unit => rd::nla_path(),
    };
    let exe = std::env::current_exe().ok().map(|e| PathBuf::from(e.to_string_lossy().trim_end_matches(" (deleted)"))).filter(|_| mode == Mode::Unit);
    let mut paths = vec![settings.clone(), keyring.clone(), state.clone(), lock_wrong.clone(), seen.clone(), enrolled.clone(), language.clone(), password.clone()];
    paths.extend(exe.clone());
    let tx = wake.clone();
    let watched = olo_watch::watch(paths, move |changed| {
        let has = |p: &PathBuf| changed.contains(p);
        let send = |w| {
            let _ = tx.send(w);
        };
        if has(&settings) {
            send(Wake::Settings);
        }
        if has(&keyring) {
            send(Wake::Keyring);
        }
        if has(&password) {
            send(Wake::NewPassword);
        }
        if has(&enrolled) {
            send(Wake::Enrolled);
        }
        if has(&state) && mode == Mode::Session {
            send(Wake::Unit);
        }
        if has(&lock_wrong) {
            send(Wake::WrongAtLockScreen);
        }
        if has(&seen) {
            send(Wake::Seen);
        }
        if has(&language) {
            follow_language();
        }
        if let Some(exe) = exe.as_ref().filter(|e| has(e))
            && replaced(exe)
        {
            send(Wake::Upgrade);
        }
    });
    match watched {
        // (Kept for the service's life.)
        Some(w) => std::mem::forget(w),
        None => eprintln!("olo-remote-desktop: files can't be followed (inotify): changes to the settings are seen at the next start"),
    }
    let tx = wake.clone();
    olo_net::on_change(move || {
        let _ = tx.send(Wake::Network);
    });
    let tx = wake.clone();
    let started = std::thread::Builder::new().name("rd-links".into()).spawn(move || {
        // (Only the networks joined: a signal's strength or a link's rate
        // changes every few seconds and matters to nothing here.)
        let last: std::sync::Mutex<Option<Vec<(String, String)>>> = std::sync::Mutex::new(None);
        let tx_links = tx.clone();
        let on_links = move |links: olo_system::network::Links| {
            let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
            if last.as_ref() != Some(&links.joined) {
                *last = Some(links.joined.clone());
                let _ = tx_links.send(Wake::Wifi(links.joined));
            }
        };
        let on_links = std::sync::Arc::new(on_links);
        let mut told = false;
        loop {
            let on_links = std::sync::Arc::clone(&on_links);
            match olo_system::network::watch_links(move |links| on_links(links)) {
                Ok(()) => return,
                Err(e) => {
                    if !told {
                        eprintln!("olo-remote-desktop: NetworkManager can't be followed yet (Wi-Fi networks aren't known by name until it is): {e}");
                        told = true;
                    }
                    // (Until NetworkManager is on the bus; then again.)
                    if let Err(e) = olo_system::network::until_up() {
                        eprintln!("olo-remote-desktop: NetworkManager can't be waited for: {e}");
                        return;
                    }
                }
            }
        }
    });
    if let Err(e) = started {
        eprintln!("olo-remote-desktop: Wi-Fi networks can't be followed: {e}");
    }
}

/// Whether the program's file at `path` is another than the one running
/// (an upgrade renamed a new one into place).
fn replaced(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    let (Ok(now), Ok(running)) = (std::fs::metadata(path), std::fs::metadata("/proc/self/exe")) else { return false };
    (now.dev(), now.ino()) != (running.dev(), running.ino())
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
