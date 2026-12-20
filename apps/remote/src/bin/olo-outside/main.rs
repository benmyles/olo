//! olo-outside: runs a program on this computer and shows its windows on
//! another one (docs/designs/remote-windows.md). An Olo app does the showing
//! itself, and has only its session from this.
//!
//! `olo-remote` starts it over ssh. The program itself runs in a session of
//! its own here, which outlives the connection; what ssh holds is a relay to
//! it. A session nobody shows goes on, and can be gone back to
//! ([`sessions`]).

mod follow;
mod notes;
mod screen;
mod sessions;

use std::{
    fs::{self, DirBuilder, File},
    io::{ErrorKind, Read as _, Write as _},
    os::{
        fd::OwnedFd,
        unix::{
            fs::{DirBuilderExt as _, MetadataExt as _},
            net::{UnixListener, UnixStream},
            process::CommandExt as _,
        },
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Context as _, bail};

const USAGE: &str = "Usage: olo-outside --new TOKEN PROGRAM [ARGUMENT...]
       olo-outside --again SESSION
       olo-outside --sessions
       olo-outside --follow
       olo-outside --plan PATH

Runs PROGRAM here and shows its windows to the olo-remote that started this
over ssh. The same TOKEN is the same one again, never another. --again goes
back to a session. --sessions answers what olo-remote asks of all of them.
--follow tells it of this computer for as long as it listens. --plan says
what would open PATH here, as a line of JSON.";

/// What a connection to a session says first, and what it's told: that it
/// will show the program; to say how the session stands; to close it.
const AGAIN: u8 = b'!';
const STANDING: u8 = b'i';
const CLOSE: u8 = b'x';
const YES: u8 = b'y';

fn main() {
    if let Err(e) = run() {
        eprintln!("olo-outside: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let folder = folder()?;
    match &args[..] {
        [again, session] if again == "--again" => {
            let at = folder.join(format!("{}.sock", named(session)));
            relay(asked(&at, AGAIN).context("that session has ended")?, &folder)
        }
        // (By this program itself, below.)
        [serve, session, program @ ..] if serve == "--serve" && !program.is_empty() => screen::serve(&folder, session, program),
        [new, token, program @ ..] if new == "--new" && !program.is_empty() => {
            let name: String = named(program[0].rsplit('/').next().unwrap_or_default()).chars().take(24).collect();
            let session = format!("{name}-{}", named(token).chars().take(12).collect::<String>());
            let to = start(&folder, &session, program)?;
            let its = folder.clone();
            std::thread::spawn(move || sessions::tell_of_others(&its, &session));
            relay(to, &folder)
        }
        [all] if all == "--sessions" => sessions::serve(&folder),
        [follow] if follow == "--follow" => follow::serve(&folder),
        [plan, path] if plan == "--plan" => {
            let command = olo_xdg::open::command_for(&olo_xdg::open::Target::Path(path.into()))?;
            let words: Vec<String> = command.into_iter().map(|w| w.into_string().map_err(|_| anyhow::anyhow!("its command isn't text"))).collect::<anyhow::Result<_>>()?;
            println!("{}", serde_json::to_string(&words)?);
            Ok(())
        }
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    }
}

/// A session's name holds nothing a path could trip on, and is short: a
/// socket's whole path has room for 107 bytes.
fn named(what: &str) -> String {
    what.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')).take(40).collect()
}

/// Where the sessions' sockets are, the person's alone. (Not the runtime
/// folder: that can go when the last login ends, and these stay.)
fn folder() -> anyhow::Result<PathBuf> {
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty()).context("no HOME")?;
    let cache = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| Path::new(&home).join(".cache"));
    let folder = cache.join("olo-outside");
    DirBuilder::new().recursive(true).mode(0o700).create(&folder).with_context(|| format!("couldn't make {}", folder.display()))?;
    let its = fs::symlink_metadata(&folder)?;
    if !its.is_dir() || its.mode() & 0o077 != 0 || its.uid() != rustix::process::getuid().as_raw() {
        bail!("{} isn't a folder only you can open", folder.display());
    }
    Ok(folder)
}

/// A session's answer to being asked for.
fn asked(at: &Path, how: u8) -> Option<UnixStream> {
    let mut to = UnixStream::connect(at).ok()?;
    to.write_all(&[how]).ok()?;
    let mut answer = [0];
    to.set_read_timeout(Some(Duration::from_secs(10))).ok()?;
    to.read_exact(&mut answer).ok()?;
    to.set_read_timeout(None).ok()?;
    (answer[0] == YES).then_some(to)
}

/// Starts a session, with nothing of this connection's; or goes to it, if
/// a connection lost before it heard so had started it.
fn start(folder: &Path, session: &str, args: &[String]) -> anyhow::Result<UnixStream> {
    let log = folder.join(format!("{session}.log"));
    let at = folder.join(format!("{session}.sock"));
    let said = match File::options().append(true).create_new(true).open(&log) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::AlreadyExists => return comes(&at, &log, || Ok(())),
        Err(e) => return Err(e.into()),
    };
    // (Beside what runs this: packed, that is the loader, and the name
    // beside it the script that calls it.)
    let me = std::env::current_exe()?.with_file_name("olo-outside");
    let program = Path::new(&args[0]);
    let olo = program.file_name().is_some_and(|n| n.as_encoded_bytes().starts_with(b"olo-"));
    let mut command = if olo {
        // (One named alone is the one that came with this.)
        let beside = me.with_file_name(program);
        Command::new(if program.components().count() == 1 && beside.exists() { &beside } else { program })
    } else {
        Command::new(me)
    };
    if olo {
        // (Its own socket, as its input: `olo_interface::remote`. Nothing of
        // a desktop here.)
        let listener = UnixListener::bind(&at).with_context(|| format!("couldn't listen at {}", at.display()))?;
        command.args(&args[1..]).stdin(OwnedFd::from(listener)).env("OLO_REMOTE", "session").env_remove("WAYLAND_DISPLAY").env_remove("OLO_SOCKET");
    } else {
        command.arg("--serve").arg(session).args(args).stdin(Stdio::null());
    }
    // (Its notifications go by the same bus as this computer's others.)
    if let Some(bus) = notes::session_bus() {
        command.env("DBUS_SESSION_BUS_ADDRESS", bus);
    }
    command.stdout(said.try_clone()?).stderr(said);
    // SAFETY: setsid alone, between fork and exec.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = command.spawn().context("couldn't start its session")?;
    // (It has the socket; this is to hear if it ends.)
    drop(command);
    comes(&at, &log, || match child.try_wait()? {
        Some(status) => bail!("its session ended ({status}): {}", fs::read_to_string(&log).unwrap_or_default().trim()),
        None => Ok(()),
    })
}

/// Waits for a session that is starting, for as long as it `may` yet come.
fn comes(at: &Path, log: &Path, mut may: impl FnMut() -> anyhow::Result<()>) -> anyhow::Result<UnixStream> {
    let patience = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(to) = asked(at, AGAIN) {
            return Ok(to);
        }
        may()?;
        if Instant::now() > patience {
            bail!("its session didn't start in 20 seconds (see {})", log.display());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Standard input and output are the session's until either ends. Whoever
/// follows this computer hears of both.
fn relay(session: UnixStream, folder: &Path) -> anyhow::Result<()> {
    came_or_went(folder);
    let ended = relayed(session);
    came_or_went(folder);
    ended
}

/// Something is seen to change in the folder ([`follow`]).
fn came_or_went(folder: &Path) {
    let at = folder.join(format!("seen-{}", std::process::id()));
    let _ = File::create(&at).and_then(|_| fs::remove_file(&at));
}

fn relayed(session: UnixStream) -> anyhow::Result<()> {
    let mut to = session.try_clone()?;
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut std::io::stdin().lock(), &mut to);
        let _ = to.shutdown(std::net::Shutdown::Both);
    });
    let (mut from, mut out) = (session, std::io::stdout().lock());
    let mut bytes = vec![0; 1 << 16];
    loop {
        let n = from.read(&mut bytes)?;
        if n == 0 {
            return Ok(());
        }
        out.write_all(&bytes[..n])?;
        out.flush()?;
    }
}

/// Opens a socket at `at`, in place of one left there.
fn listen(at: &Path) -> anyhow::Result<UnixListener> {
    let _ = fs::remove_file(at);
    let listener = UnixListener::bind(at).with_context(|| format!("couldn't listen at {}", at.display()))?;
    listener.set_nonblocking(true)?;
    Ok(listener)
}
