//! Remote Desktop before sign-in, through `olo-login --daemon --test DIR`
//! (unprivileged, a stand-in PAM stack as in `flow.rs`): this test plays
//! the greeter, the person's Remote Desktop service and the login
//! screen's app_server.

use std::{
    io::{BufRead, BufReader, Read, Write},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use olo_greet::{
    Event, PromptKind, Request, Way,
    remote::{FromLogin, Refusal, RemoteDevice, ToLogin},
};

/// Only ends a broken test.
const HANG_GUARD: Duration = Duration::from_secs(75);
const OTHER: &str = "olo-test-other";

fn me() -> String {
    // SAFETY: getpwuid's static entry, copied at once.
    unsafe { std::ffi::CStr::from_ptr((*libc::getpwuid(libc::getuid())).pw_name).to_string_lossy().into_owned() }
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn wait_for(path: &Path) -> bool {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        if path.exists() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

struct Greeter {
    out: UnixStream,
    lines: BufReader<UnixStream>,
}

impl Greeter {
    fn ask(&mut self, r: &Request) {
        writeln!(self.out, "{}", serde_json::to_string(r).unwrap()).unwrap();
    }

    fn next(&mut self) -> Event {
        let mut line = String::new();
        self.lines.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line:?}"))
    }

    /// The people offered, by name, sorted.
    fn users(&mut self) -> Vec<String> {
        let Event::Users { users } = self.next() else { panic!("not the users") };
        let mut names: Vec<String> = users.into_iter().map(|u| u.name).collect();
        names.sort();
        names
    }
}

/// The daemon, and its folder: gone when the test ends, whichever way.
struct Daemon(std::process::Child, PathBuf);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

/// The person's service asking for the login screen: olo-login's answer,
/// and the connection that came with it.
fn ask(dir: &Path) -> (UnixStream, FromLogin, Option<UnixStream>) {
    let stream = UnixStream::connect(dir.join("remote-desktop.sock")).unwrap();
    stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
    let device = RemoteDevice { name: "laptop".into(), network: "Tailscale".into() };
    // (Refused as it connects, it may find the connection closed before
    // it asks: the answer is there to read all the same.)
    let _ = (&stream).write_all(&olo_greet::remote::line(&ToLogin::LoginScreen { device }));
    let (line, fd) = olo_protocol::remote_desktop::read_line_with_fd(&stream, 4096).unwrap();
    let said = serde_json::from_slice(&line).unwrap();
    (stream, said, fd.map(UnixStream::from))
}

fn said(stream: &UnixStream) -> Option<FromLogin> {
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    (!line.is_empty()).then(|| serde_json::from_str(&line).unwrap())
}

/// Invariants 12, 13 and 14 (#152), as `olo-login` keeps them: only the
/// enrolled person's service gets the login screen, as a connection to
/// the login screen's app_server and nothing else; while its device is
/// there only that person can sign in, and a wrong password is all the
/// service hears until the sign-in; the session begun from it starts
/// held for the device; and nobody else's session is handed over.
#[test]
fn the_login_screen_goes_only_to_the_enrolled_persons_device() {
    let dir = PathBuf::from(format!("/var/tmp/olo-login-remote-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let user = me();
    let check = dir.join("check.sh");
    write(&check, "#!/bin/sh\nread -r p\n[ \"$p\" = \"open sesame\" ]\n");
    std::fs::set_permissions(&check, std::fs::Permissions::from_mode(0o755)).unwrap();
    write(
        &dir.join("pam/olo-login"),
        &format!("auth required pam_exec.so type=auth expose_authtok quiet {}\nauth required pam_permit.so\naccount required pam_permit.so\nsession required pam_permit.so\n", check.display()),
    );
    // SAFETY: getuid has no failure.
    let uid = unsafe { libc::getuid() };
    write(&dir.join("root/etc/passwd"), &format!("{user}:x:{uid}:{uid}:The Tester:/var/tmp:/bin/sh\n{OTHER}:x:{o}:{o}:Someone Else:/var/tmp:/bin/sh\n", o = uid + 1));
    // A session that says whether it began held, and runs until told.
    let (held, fifo) = (dir.join("held"), dir.join("end"));
    let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
    write(
        &dir.join("root/usr/share/wayland-sessions/test.desktop"),
        &format!("[Desktop Entry]\nName=Test Desktop\nExec=/bin/sh -c \"echo held=$OLO_REMOTE_HELD > {}; cat {} > /dev/null\"\n", held.display(), fifo.display()),
    );
    // SAFETY: a FIFO at a path of ours.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    let enrolled = dir.join("root/etc/olo/remote-desktop-before-sign-in");
    write(&enrolled, &format!("{OTHER}\n"));
    // The login screen's app_server: where olo-login connects for a device.
    let login_screen = UnixListener::bind(dir.join("remote-greeter.sock")).unwrap();

    let _daemon = Daemon(std::process::Command::new(env!("CARGO_BIN_EXE_olo-login")).args(["--daemon", "--test"]).arg(&dir).spawn().unwrap(), dir.clone());
    let mut everyone = [user.clone(), OTHER.to_owned()];
    everyone.sort();
    assert!(wait_for(&dir.join("remote-desktop.sock")), "the daemon's socket");
    let out = UnixStream::connect(dir.join("greeter.sock")).unwrap();
    out.set_read_timeout(Some(HANG_GUARD)).unwrap();
    let mut g = Greeter { lines: BufReader::new(out.try_clone().unwrap()), out };
    g.ask(&Request::Users);
    assert_eq!(g.users(), everyone);

    // Someone else enrolled: refused.
    let (_, answer, fd) = ask(&dir);
    assert_eq!(answer, FromLogin::Refused { why: Refusal::NotEnrolled });
    assert!(fd.is_none());

    // This person enrolled: a connection to the login screen's
    // app_server, and the login screen is theirs alone.
    write(&enrolled, &format!("{user}\n"));
    let (service, answer, fd) = ask(&dir);
    assert_eq!(answer, FromLogin::Attached);
    let (mut accepted, _) = login_screen.accept().unwrap();
    accepted.write_all(b"capture").unwrap();
    let mut passed = fd.expect("a connection with the answer");
    let mut got = [0u8; 7];
    passed.read_exact(&mut got).unwrap();
    assert_eq!(&got, b"capture", "the connection passed isn't the login screen's");
    assert_eq!(g.next(), Event::Remote { device: Some(RemoteDevice { name: "laptop".into(), network: "Tailscale".into() }) });
    assert_eq!(g.users(), std::slice::from_ref(&user));
    // (olo-login refuses the others itself, whatever the greeter shows.)
    g.ask(&Request::Begin { user: OTHER.into() });
    assert!(matches!(g.next(), Event::Error { .. }));

    // The device goes: everyone's again.
    drop(service);
    assert_eq!(g.next(), Event::Remote { device: None });
    assert_eq!(g.users(), everyone);

    // A password accepted at the computer just before a device came
    // doesn't let the device in: that login stops as it attaches.
    g.ask(&Request::Begin { user: user.clone() });
    assert!(matches!(g.next(), Event::Prompt { by: Way::Password, .. }));
    g.ask(&Request::Answer { text: Some("open sesame".into()) });
    assert_eq!(g.next(), Event::Authenticated { by: Way::Password });
    let (service, answer, _) = ask(&dir);
    assert_eq!(answer, FromLogin::Attached);
    let _ = login_screen.accept().unwrap();
    assert!(matches!(g.next(), Event::Remote { device: Some(_) }));
    assert_eq!(g.users(), std::slice::from_ref(&user));
    g.ask(&Request::Start { session: "test".into() });
    assert!(matches!(g.next(), Event::Error { .. }), "a login from before the device came started");
    g.ask(&Request::Begin { user: user.clone() });
    assert!(matches!(g.next(), Event::Prompt { by: Way::Password, kind: PromptKind::Secret, .. }));
    g.ask(&Request::Answer { text: Some("open sesame!".into()) });
    assert!(matches!(g.next(), Event::Failed { by: Way::Password, .. }));
    assert_eq!(said(&service), Some(FromLogin::WrongPassword));
    g.ask(&Request::Begin { user: user.clone() });
    assert!(matches!(g.next(), Event::Prompt { by: Way::Password, .. }));
    g.ask(&Request::Answer { text: Some("open sesame".into()) });
    assert_eq!(g.next(), Event::Authenticated { by: Way::Password });
    g.ask(&Request::Start { session: "test".into() });
    assert_eq!(said(&service), Some(FromLogin::SignedIn));
    assert_eq!(said(&service), None, "olo-login kept the connection open after the sign-in");
    assert_eq!(g.next(), Event::Started);
    assert!(wait_for(&held), "the session didn't start");
    assert_eq!(std::fs::read_to_string(&held).unwrap().trim(), "held=1");

    // Someone is signed in now: no login screen.
    let (_, answer, _) = ask(&dir);
    assert_eq!(answer, FromLogin::Refused { why: Refusal::SomeoneSignedIn });

    drop(std::fs::OpenOptions::new().write(true).open(&fifo).unwrap());
    assert!(wait_for(&dir.join("ended")), "ended");
}
