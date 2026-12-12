//! Choose Sleep in the built Deskbar's menu on a private desktop whose
//! system bus is the test's own, with a stand-in for logind on it. Nothing
//! here can reach the computer's logind.

use std::{
    path::PathBuf,
    process::{Child, Command},
    time::{Duration, Instant},
};

#[path = "../../../tools/dev/test_dir.rs"]
mod test_dir;

/// What the stand-in logind was asked, written down for the script to see.
struct Logind(PathBuf);

#[zbus::interface(name = "org.freedesktop.login1.Manager")]
impl Logind {
    fn suspend(&self, interactive: bool) {
        std::fs::write(&self.0, format!("Suspend {interactive}")).unwrap();
    }
}

struct Bus(Child);

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "live: Deskbar on a private desktop, with app_server and olo-bus built"]
fn sleep_in_the_menu_asks_logind_to_suspend() {
    let target = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../target")));
    for name in ["olo-app-server", "olo-bus"] {
        assert!(target.join("debug").join(name).is_file(), "missing {name}, run jato build -p app_server -p olo-bus");
    }
    let scratch = test_dir::new("sl");
    let dir = scratch.path();
    let socket = dir.join("system-bus");
    let address = format!("unix:path={}", socket.display());
    let _bus = Bus(Command::new(target.join("debug/olo-bus")).arg(&address).spawn().unwrap());
    let hang = Instant::now() + Duration::from_secs(75);
    while !socket.exists() {
        assert!(Instant::now() < hang, "olo-bus never listened");
        std::thread::sleep(Duration::from_millis(20));
    }
    let asked = dir.join("asked");
    let _logind = zbus::blocking::connection::Builder::address(address.as_str())
        .unwrap()
        .name("org.freedesktop.login1")
        .unwrap()
        .serve_at("/org/freedesktop/login1", Logind(asked.clone()))
        .unwrap()
        .build()
        .unwrap();
    let status = Command::new("/usr/bin/python3")
        .args(["-I", "tests/sleep.py", env!("CARGO_BIN_EXE_olo-deskbar")])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir.join("home"))
        .env("TMPDIR", dir)
        .env("TSESSION_DIR", dir)
        .env("CARGO_TARGET_DIR", target)
        .env("DBUS_SYSTEM_BUS_ADDRESS", &address)
        .env("PULSE_SERVER", format!("unix:{}/no-sound", dir.display()))
        .env("OLO_POOL_PORT", "0")
        .env("OLO_POOL_PROXY_PORT", "0")
        .env("OLO_REALTIME", "0")
        .status()
        .unwrap();
    assert!(status.success(), "Deskbar on the private desktop: {status}");
    // Asked once, and as polkit may then ask the person.
    assert_eq!(std::fs::read_to_string(&asked).unwrap(), "Suspend true");
}
