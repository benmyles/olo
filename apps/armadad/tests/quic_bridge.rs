//! The QUIC bridge an app starts over SSH ends with that SSH channel.

use std::io::{BufRead as _, BufReader};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Once its SSH channel closes (the app gone, or the app giving up on QUIC), the bridge
/// ends at once and frees its port. It served on for a minute, till QUIC gave up, holding
/// a port the host had fixed: an app reconnecting meanwhile found it "already in use" and
/// fell back to SSH.
#[test]
fn the_quic_bridge_ends_when_its_ssh_channel_closes() {
    let dir = std::path::PathBuf::from("/var/tmp").join(format!("olo-quic-bridge-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut bridge = Command::new(env!("CARGO_BIN_EXE_olo-armadad"))
        .args(["quic-bridge", "--user", "sam", "--email", "sam@example.com", "--name", "Sam"])
        .env("HOME", &dir)
        .env("OLO_ARMADA_QUIC_BIND", "127.0.0.1:0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut ready = String::new();
    BufReader::new(bridge.stdout.take().unwrap()).read_line(&mut ready).unwrap();
    assert!(ready.contains("\"ready\":true"), "the bridge didn't say it was ready: {ready}");

    drop(bridge.stdin.take());
    let deadline = Instant::now() + Duration::from_secs(5);
    let ended = loop {
        if let Some(status) = bridge.try_wait().unwrap() {
            break Some(status);
        }
        if Instant::now() > deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    if ended.is_none() {
        let _ = bridge.kill();
        let _ = bridge.wait();
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(ended.is_some(), "the bridge still served 5 s after its SSH channel closed");
}
