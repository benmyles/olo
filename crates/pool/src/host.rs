//! The Token Pool on a Rex host: the pool's own gateway and proxy, run
//! for one account there by `olo-pool-host` (`src/bin`), with no
//! desktop under it (the crate without its `desktop` feature), and
//! what the desktop's pool says to it.
//!
//! They speak over a socket in the account's own state folder
//! (`pool-host.sock`, the account's alone: what may speak to it is
//! whoever may read the account's files), a line of JSON asked and a
//! line answered ([`Ask`]). The desktop reaches it over SSH, through
//! the host's own `olo-pool-host ctl`, which passes its input to the
//! socket and the answer back: no port, no token.

use std::{
    io::Write,
    os::unix::net::{UnixListener, UnixStream},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::gateway::{Carried, Claimed, Shared};
use crate::model::{ObservedLimit, Provider, RemoteClaim};

/// What the host's program speaks: raised when the desktop must put a
/// newer one there before speaking to it (v2 adds `Ask::Redeem` with
/// keeper-owned claiming and durable op-id reconciliation).
pub const VERSION: u32 = 2;

/// Where the service listens for the desktop's pool.
pub fn socket() -> PathBuf {
    olo_xdg::state_dir().join("pool-host.sock")
}

/// One thing asked of a host's pool.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum Ask {
    /// How it stands ([`Shared::hosted_status`]).
    Status,
    /// The accounts as they are to be there ([`Shared::carried`]).
    Carry { carried: Carried },
    /// An account's sign-in for a borrower ([`Shared::lend`]).
    Lend { id: String, at_least: i64 },
    /// An account's sign-in given back whole ([`Shared::give_back`]); the
    /// number of the sign-in asked for (`Account::login`), where the asker
    /// knows it. The answer says the number of the one given back.
    GiveBack {
        id: String,
        to: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        login: Option<i64>,
    },
    /// Claim a reset credit on this keeper: either a specific account (`id`,
    /// manual) or any account of `provider` kept here for `family` (automatic,
    /// serialized under this pool's claim gate with durable `op_id` deduplication).
    Redeem {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        credit: Option<String>,
        #[serde(default)]
        provider: Option<Provider>,
        #[serde(default)]
        family: Option<String>,
        #[serde(default)]
        op_id: Option<String>,
        /// Relative timeout in seconds stamped with the keeper's monotonic clock
        /// on receipt (immune to cross-machine wall-clock skew).
        #[serde(default)]
        timeout_secs: Option<u64>,
        #[serde(default)]
        reconcile_only: bool,
        #[serde(default)]
        observed: Vec<ObservedLimit>,
    },
    /// The service ends (before it is removed, or replaced).
    Stop,
    /// The version the account's folder now links takes over, beside this
    /// one, with nothing under way cut ([`hand_over`]): answered
    /// `{"upgrading": true}`, or an error where it couldn't start.
    Upgrade,
}

/// Set for a copy started by [`hand_over`]: when it hands over in turn it
/// ends once it has finished, the service's own process (its keeper)
/// following the newer copy.
pub const KEPT_ENV: &str = "OLO_POOL_HOST_KEPT";

/// Answers one asking (public for unit/integration tests over the wire).
pub fn answer(shared: &Arc<Shared>, ask: Ask) -> Value {
    let failed = |why: String| json!({"error": why});
    match ask {
        Ask::Status => shared.hosted_status(),
        Ask::Carry { carried } => shared.carried(carried).unwrap_or_else(failed),
        Ask::Lend { id, at_least } => {
            if !shared.has_runtime() {
                return failed("the pool gateway isn’t running yet".into());
            }
            let s = shared.clone();
            match shared.wait(async move { s.lend(&id, at_least).await }) {
                Some(Ok(credential)) => json!({"credential": credential}),
                Some(Err(why)) => failed(why),
                None => failed("the pool there didn’t answer in time".into()),
            }
        }
        Ask::GiveBack { id, to, .. } => {
            if !shared.has_runtime() {
                return failed("the pool gateway isn’t running yet".into());
            }
            let s = shared.clone();
            match shared.wait(async move { s.give_back(&id, &to).await }) {
                Some(Ok((credential, login))) => json!({"credential": credential, "login": login}),
                Some(Err(why)) => failed(why),
                None => failed("the pool there didn’t answer in time".into()),
            }
        }
        Ask::Redeem { id, credit, provider, family, op_id, timeout_secs, reconcile_only, observed } => {
            let err_json = |e: Claimed| match e {
                Claimed::Refused(why) => json!({"error": why, "kind": "refused"}),
                Claimed::NotNow(why) | Claimed::Unsupported(why) => json!({"error": why, "kind": "not_now"}),
                Claimed::NoRecord(why) => json!({"error": why, "kind": "no_record"}),
                Claimed::Unreachable(why) => json!({"error": why, "kind": "unreachable"}),
                Claimed::Unclear(why) => json!({"error": why, "kind": "unclear"}),
            };
            if !shared.has_runtime() {
                return err_json(Claimed::NotNow("the pool gateway isn’t running yet".into()));
            }
            let s = shared.clone();
            let res = shared.wait(async move { s.handle_remote_redeem(id, credit, provider, family, op_id, timeout_secs, reconcile_only, observed).await });
            match res {
                Some(Ok(claim)) => {
                    let redeemed = matches!(claim, RemoteClaim::Redeemed { .. });
                    let mut v = serde_json::to_value(&claim).unwrap_or_else(|_| json!({"error": "encoding failed", "kind": "unclear"}));
                    if let Some(obj) = v.as_object_mut() {
                        obj.insert("redeemed".into(), json!(redeemed));
                    }
                    v
                }
                Some(Err(e)) => err_json(e),
                None => json!({"error": "the pool there didn’t answer in time", "kind": "unclear"}),
            }
        }
        Ask::Stop => {
            // Flush pending writes BEFORE retiring drain (`save_once` skips writes once retired).
            shared.flush();
            shared.drain.retire();
            json!({"stopping": true})
        }
        // (Done once answered: `serve`'s loop.)
        Ask::Upgrade => json!({"upgrading": true}),
    }
}

/// The new version put beside this one (`Ask::Upgrade`, as the desktop's
/// pool upgrades the host's): started from the program the account's
/// folder now links (`olo-pool-host` beside this one's file, which the
/// upgrade removed), handed the listening sockets, the gateway's and the
/// proxy's (`Drain::for_a_copy`), and this socket's name, so it answers
/// every new request and asking at once; this one retires and finishes
/// what it has under way, streams too, then ends, or, where it is the
/// service's own process, becomes its keeper (`olo-pool-host keep`):
/// systemd follows that process, and the copy is its child. Every stream
/// through a host was cut at each upgrade of the desktop's pool, which
/// stopped the program and restarted its service ("API Error: Connection
/// lost mid-response", Ben, 2026-11-25). The new copy's pid.
enum HandOverError {
    Deferred(String),
    Failed(String),
}

fn hand_over(shared: &Arc<Shared>) -> Result<u32, HandOverError> {
    use std::os::{fd::AsRawFd as _, unix::process::CommandExt as _};
    let here = std::env::current_exe().map_err(|e| HandOverError::Failed(e.to_string()))?;
    let next = PathBuf::from(here.to_string_lossy().trim_end_matches(" (deleted)")).with_file_name("olo-pool-host");
    // Hold every provider's claim gate from before the final flush until this
    // copy has retired, so no reset claim can start or stay in flight across
    // the successor reading the vault (matching `apps/pool/src/ui.rs`).
    let _claims_held = shared.claims_closed(Duration::from_secs(30)).ok_or_else(|| HandOverError::Deferred("a reset credit claim is still under way; deferring upgrade".into()))?;
    let mut cmd = std::process::Command::new(&next);
    cmd.arg("serve").env(KEPT_ENV, "1");
    // (The sockets and the pipe inherited by the copy alone, never made
    // inheritable here: `Drain::for_a_copy`.)
    if !shared.drain.for_a_copy(&mut cmd) {
        return Err(HandOverError::Failed("nothing listens to hand over".into()));
    }
    // (The asking socket's name is the copy's from now: it won't start
    // while something answers there.)
    let _ = std::fs::remove_file(socket());
    let finishing = shared.drain.finishing();
    shared.flush();
    match &finishing {
        Some(fd) => {
            cmd.env(crate::drain::FINISHING_ENV, fd.as_raw_fd().to_string());
            crate::drain::inherited_by(&mut cmd, vec![fd.as_raw_fd()]);
        }
        // (No pipe to tell it by: its pid, so the copy still knows another
        // finishes beside it, and renews under the store's lock, as the
        // desktop's does; Astra's second review, 2026-11-28, #10.)
        None => {
            cmd.env(crate::drain::PREDECESSOR_ENV, std::process::id().to_string());
        }
    }
    let started = cmd.spawn();
    drop(finishing);
    let child = match started {
        Ok(child) => child,
        Err(e) => {
            shared.drain.finished();
            // (Asked here again, as before.)
            let _ = serve(shared.clone());
            return Err(HandOverError::Failed(format!("the new version couldn’t start: {e}")));
        }
    };
    shared.drain.retire();
    drop(_claims_held);
    let (shared, kept) = (shared.clone(), std::env::var_os(KEPT_ENV).is_some());
    let _ = std::thread::Builder::new().name("pool-host-handed-over".into()).spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        while shared.drain.busy() {
            std::thread::sleep(Duration::from_millis(250));
        }
        shared.drain.finished();
        if kept {
            std::process::exit(0);
        }
        let e = std::process::Command::new(&next).arg("keep").exec();
        eprintln!("olo-pool-host: couldn’t become the keeper ({e}); ending");
        std::process::exit(0);
    });
    Ok(child.id())
}

/// Listens on [`socket`] and answers the desktop's pool, on a thread of
/// its own, for as long as the service runs. An asking to stop ends the
/// process once it is answered. Long-running asks (`Lend`, `GiveBack`,
/// `Redeem`) are dispatched onto worker threads so a slow claim never blocks
/// `Status`, `Carry`, `Lend`, `Upgrade`, or `Stop`.
pub fn serve(shared: Arc<Shared>) -> std::io::Result<()> {
    serve_at(shared, socket())
}

/// Same as [`serve`], bound to `path` (for integration tests).
pub fn serve_at(shared: Arc<Shared>, path: PathBuf) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // (One left by a service that ended badly: nobody listens on it.)
    if UnixStream::connect(&path).is_ok() {
        return Err(std::io::Error::new(std::io::ErrorKind::AddrInUse, "a Token Pool already serves this account"));
    }
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    std::thread::Builder::new().name("pool-host".into()).spawn(move || {
        let reply = |stream: &mut UnixStream, said: Value| {
            let _ = stream.write_all(format!("{said}\n").as_bytes());
            let _ = stream.flush();
        };
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            // (Whole within its time, and no longer than an asking is: one
            // that dribbles in, or never ends, holds this, the only thread
            // that takes them, no longer; Astra's second review, #43.)
            let Ok(line) = read_said(&stream, SAID_WITHIN) else { continue };
            let ask = match serde_json::from_str::<Ask>(line.trim()) {
                Ok(ask) => ask,
                Err(e) => {
                    reply(&mut stream, json!({"error": format!("not understood: {e}")}));
                    continue;
                }
            };
            match ask {
                Ask::Stop => {
                    let said = answer(&shared, Ask::Stop);
                    reply(&mut stream, said);
                    let _ = std::fs::remove_file(&path);
                    std::process::exit(0);
                }
                Ask::Upgrade => {
                    // (An upgrade is said to have begun only once the new version
                    // has: the asker restarts the service otherwise.)
                    let said = match hand_over(&shared) {
                        Ok(pid) => json!({"upgrading": true, "pid": pid}),
                        Err(HandOverError::Deferred(why)) => json!({"error": why, "deferred": true}),
                        Err(HandOverError::Failed(why)) => json!({"error": why}),
                    };
                    let upgrading = said["upgrading"] == true;
                    reply(&mut stream, said);
                    if upgrading {
                        // (This socket is the copy's now: nothing more is heard here.)
                        return;
                    }
                }
                Ask::Status | Ask::Carry { .. } => {
                    let said = answer(&shared, ask);
                    reply(&mut stream, said);
                }
                slow @ (Ask::Lend { .. } | Ask::GiveBack { .. } | Ask::Redeem { .. }) => {
                    let s = shared.clone();
                    let _ = std::thread::Builder::new().name("pool-host-req".into()).spawn(move || {
                        let said = answer(&s, slow);
                        let _ = stream.write_all(format!("{said}\n").as_bytes());
                        let _ = stream.flush();
                    });
                }
            }
        }
    })?;
    Ok(())
}

/// One asking put to the service on this machine, and its answer: what
/// `olo-pool-host ctl` does with its input.
pub fn ask_here(line: &str) -> Result<String, String> {
    let mut stream = UnixStream::connect(socket()).map_err(|e| format!("The Token Pool isn’t running here ({e})."))?;
    stream.write_all(format!("{}\n", line.trim()).as_bytes()).map_err(|e| e.to_string())?;
    let said = read_said(&stream, Duration::from_secs(120))?;
    if said.trim().is_empty() { Err("The Token Pool here ended before it answered.".into()) } else { Ok(format!("{said}\n")) }
}

/// The most one asking or answer on the control socket holds: every
/// account's sign-in carried, with room to spare. Longer is refused before
/// it's decoded (Astra's second review, 2026-11-28, #43).
pub const MOST_SAID: usize = 16 << 20;

/// How long an asking has to come whole.
const SAID_WITHIN: Duration = Duration::from_secs(30);

/// One line from `stream` (its newline left off): [`MOST_SAID`] bytes at
/// most, whole within `within` (each read waits what's left of it), or why
/// not. What follows the line, if anything, isn't read.
pub fn read_said(stream: &UnixStream, within: Duration) -> Result<String, String> {
    use std::io::Read as _;
    let until = std::time::Instant::now() + within;
    let mut said = Vec::new();
    let mut chunk = vec![0u8; 64 << 10];
    loop {
        let left = until.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return Err("It didn’t answer in time.".into());
        }
        stream.set_read_timeout(Some(left)).map_err(|e| e.to_string())?;
        match (&mut &*stream).read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if let Some(end) = chunk[..n].iter().position(|&b| b == b'\n') {
                    said.extend_from_slice(&chunk[..end]);
                    break;
                }
                said.extend_from_slice(&chunk[..n]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => return Err("It didn’t answer in time.".into()),
            Err(e) => return Err(e.to_string()),
        }
        if said.len() > MOST_SAID {
            return Err("What it said is longer than an asking is.".into());
        }
    }
    if said.len() > MOST_SAID {
        return Err("What it said is longer than an asking is.".into());
    }
    String::from_utf8(said).map_err(|_| "What it said isn’t text.".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An asking on the control socket is read whole within its time and
    /// no longer than one is, never to its end however long it runs, nor
    /// waited on however slowly it comes (Astra's second review,
    /// 2026-11-28, #43).
    #[test]
    fn an_asking_is_read_whole_in_its_time_and_no_longer() {
        use std::io::Write as _;
        let (mut a, b) = UnixStream::pair().unwrap();
        a.write_all(b"{\"do\":\"status\"}\nmore").unwrap();
        assert_eq!(read_said(&b, Duration::from_secs(5)).unwrap(), "{\"do\":\"status\"}");
        // Too long: refused once it's past the most, never read to its end.
        let (a, b) = UnixStream::pair().unwrap();
        let writer = std::thread::spawn(move || {
            let mut a = a;
            let chunk = vec![b'x'; 1 << 20];
            while a.write_all(&chunk).is_ok() {}
        });
        assert!(read_said(&b, Duration::from_secs(30)).unwrap_err().contains("longer"));
        drop(b);
        writer.join().unwrap();
        // Slow: given up once its time is out, whatever it still sends.
        let (mut a, b) = UnixStream::pair().unwrap();
        a.write_all(b"{\"do\"").unwrap();
        let started = std::time::Instant::now();
        assert!(read_said(&b, Duration::from_millis(300)).unwrap_err().contains("in time"));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    /// What the desktop's pool asks over SSH reads as written: the upgrade
    /// it asks first (a program from before answers "not understood", and
    /// the service is stopped and restarted as it was), and a stop.
    #[test]
    fn the_desktops_askings_read_as_written() {
        assert!(matches!(serde_json::from_str::<Ask>(r#"{"do":"upgrade"}"#), Ok(Ask::Upgrade)));
        assert!(matches!(serde_json::from_str::<Ask>(r#"{"do":"stop"}"#), Ok(Ask::Stop)));
        assert!(matches!(
            serde_json::from_str::<Ask>(r#"{"do":"redeem","id":"a","credit":"g1"}"#),
            Ok(Ask::Redeem { id: Some(ref id), credit: Some(ref c), provider: None, family: None, .. }) if id == "a" && c == "g1"
        ));
        assert!(matches!(
            serde_json::from_str::<Ask>(r#"{"do":"redeem","provider":"claude","family":"opus","op_id":"op-1","timeout_secs":90}"#),
            Ok(Ask::Redeem { id: None, credit: None, provider: Some(Provider::Claude), family: Some(ref f), op_id: Some(ref op), timeout_secs: Some(90), .. }) if f == "opus" && op == "op-1"
        ));
        assert!(serde_json::from_str::<Ask>(r#"{"do":"reboot"}"#).is_err());
    }
}
