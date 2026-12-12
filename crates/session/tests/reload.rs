//! A services request must reach the session even while its main thread
//! is waiting for the old window server to exit.
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    process::{Command, Stdio},
    sync::mpsc,
    time::Duration,
};

use olo_protocol::services::{Ask, Said, socket_path};

#[path = "../../../tools/dev/test_dir.rs"]
pub mod test_dir;

const HANG_GUARD: Duration = Duration::from_secs(75);

#[test]
fn services_during_reload_report_the_replacement_server() {
    let dir = test_dir::with_limit("reload-", 107 - "/olo-session-wayland-256.sock".len());
    let home = dir.path();
    // Give the real session a stand-in for its sibling olo-app-server.
    // It tells us when reload has sent TERM, then waits for our line.
    let session = home.join("olo-session");
    let exe = env!("CARGO_BIN_EXE_olo-session");
    if fs::hard_link(exe, &session).is_err() {
        fs::copy(exe, &session).unwrap();
    }
    let server = home.join("olo-app-server");
    fs::write(&server, "#!/bin/sh\ntrap 'echo stopping; read -r go; exit 0' TERM\necho \"$WAYLAND_DISPLAY $$\"\nread -r end\n").unwrap();
    fs::set_permissions(server, fs::Permissions::from_mode(0o700)).unwrap();
    // The priority lookup starts D-Bus workers even if the bus is down.
    let bus = format!("unix:path={}/bus", home.display());
    let mut child = Command::new(session)
        .args(["--headless", "1280x800", "--no-shell"])
        .env_clear()
        .env("HOME", home)
        .env("TMPDIR", home)
        .env("XDG_RUNTIME_DIR", home)
        .env("DBUS_SYSTEM_BUS_ADDRESS", &bus)
        .env("DBUS_SESSION_BUS_ADDRESS", &bus)
        .env("OLO_NO_WAYLAND_PROXY", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id() as i32;
    let mut gate = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines().map(Result::unwrap);
    let (tx, rx) = mpsc::channel();
    let socket_dir = home.to_owned();
    let worker = std::thread::spawn(move || {
        let line = lines.find(|s| s.starts_with("wayland-")).expect("the first server");
        let (display, old) = line.split_once(' ').unwrap();
        // Address the session's main thread so even the faulty version
        // gets as far as reload before the process-wide SIGIO.
        // SAFETY: this is our child and we have not reaped it.
        assert_eq!(unsafe { libc::syscall(libc::SYS_tgkill, pid, pid, libc::SIGHUP) }, 0);
        assert_eq!(lines.next().as_deref(), Some("stopping"));

        let exposed = exposed_threads(pid);
        let mut request = UnixStream::connect(socket_path(&socket_dir, display)).unwrap();
        let sent = writeln!(request, "{}", serde_json::to_string(&Ask::List).unwrap());
        writeln!(gate, "go").unwrap();
        let next = lines.next();
        assert!(exposed.is_empty(), "session threads left signals unblocked: {exposed:?}, next server {next:?}");
        sent.unwrap();
        let next = next.expect("the replacement server");
        let (same, new) = next.split_once(' ').unwrap();
        assert_eq!(same, display);
        assert_ne!(new, old);
        let reply = BufReader::new(request).lines().next().expect("services reply").unwrap();
        let Said::Services { services } = serde_json::from_str(&reply).unwrap() else { panic!("{reply}") };
        assert_eq!(services.iter().find(|s| s.window_server).unwrap().pid, new.parse::<i32>().unwrap());
        // SAFETY: ask our child to stop, then release the replacement.
        assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
        assert_eq!(lines.next().as_deref(), Some("stopping"));
        writeln!(gate, "go").unwrap();
        assert!(lines.next().is_none());
        tx.send(()).unwrap();
    });
    let done = rx.recv_timeout(HANG_GUARD);
    if done.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().unwrap();
    assert_ne!(done, Err(mpsc::RecvTimeoutError::Timeout), "session stalled");
    assert!(status.success(), "session ended with {status}");
    worker.join().unwrap();
}

// The listener is armed. Outside sigtimedwait even the main
// thread must block the signals it takes there.
fn exposed_threads(pid: i32) -> Vec<String> {
    let signals = [libc::SIGCHLD, libc::SIGHUP, libc::SIGUSR1, libc::SIGUSR2, libc::SIGTERM, libc::SIGINT, libc::SIGIO];
    let required = signals.iter().fold(0_u64, |mask, sig| mask | (1 << (sig - 1)));
    let mut exposed = Vec::new();
    for task in fs::read_dir(format!("/proc/{pid}/task")).unwrap() {
        let task = task.unwrap();
        let status = match fs::read_to_string(task.path().join("status")) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue, // thread exited
            result => result.unwrap(),
        };
        let blocked = status.lines().find_map(|s| s.strip_prefix("SigBlk:")).unwrap();
        if u64::from_str_radix(blocked.trim(), 16).unwrap() & required != required {
            exposed.push(format!("{:?} {} {blocked}", task.file_name(), status.lines().next().unwrap()));
        }
    }
    exposed
}
