//! Token Pool's demo (`OLO_POOL_DEMO`: made-up accounts, for pictures and
//! the lint) is no pool, and writes nothing of the person's, whatever
//! home it runs in. `olo-pool --put-back` in it, the built program run as
//! a person runs it (every folder of its own, in scratch, no display):
//! refused, the clients' settings and the pool's record of them left byte
//! for byte, and nothing made beside them. Until 2026-12-09 it put the
//! clients back as the pool does: Claude Code's settings and the record
//! written, and the record's lock made (found-8).

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Command,
};

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A directory of the test's own under /var/tmp: made new (never one
/// that was there, so never another's removed with it).
fn scratch() -> Scratch {
    use std::os::unix::fs::DirBuilderExt as _;
    for n in 0u32.. {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().subsec_nanos();
        let root = PathBuf::from(format!("/var/tmp/olo-pool-demo-{}-{nanos}-{n}", std::process::id()));
        match std::fs::DirBuilder::new().mode(0o700).create(&root) {
            Ok(()) => return Scratch(root),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => panic!("{}: {e}", root.display()),
        }
    }
    unreachable!()
}

/// Everything under `root`: each folder (None) and each file with what
/// it holds.
fn everything(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut found = BTreeMap::new();
    let mut folders = vec![root.to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                found.insert(path.clone(), None);
                folders.push(path);
            } else {
                found.insert(path.clone(), Some(std::fs::read(&path).unwrap()));
            }
        }
    }
    found
}

#[test]
fn the_demo_puts_no_client_back() {
    let s = scratch();
    let at = |p: &str| s.0.join(p);
    for d in ["home/.claude", "home/.codex", "config/olo", "state", "cache", "data", "run"] {
        std::fs::create_dir_all(at(d)).unwrap();
    }
    std::fs::set_permissions(at("run"), std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    // (Sam's clients pointed at the pool, as a pool here left them, and
    // its record of the proxy they had before.)
    std::fs::write(at("home/.claude/settings.json"), "{\n  \"env\": {\n    \"HTTPS_PROXY\": \"http://127.0.0.1:17892\",\n    \"NO_PROXY\": \"localhost,127.0.0.1,::1\"\n  }\n}\n").unwrap();
    std::fs::write(at("home/.codex/.env"), "HTTPS_PROXY=http://127.0.0.1:17892\nNO_PROXY=localhost,127.0.0.1,::1\n").unwrap();
    std::fs::write(at("config/olo/pool-clients.json"), "{\n  \"claude\": {\n    \"HTTPS_PROXY\": \"http://proxy.example:3128\",\n    \"NO_PROXY\": null\n  },\n  \"codex\": {\n    \"HTTPS_PROXY\": \"http://proxy.example:3128\",\n    \"NO_PROXY\": null\n  }\n}\n").unwrap();
    let before = everything(&s.0);
    for client in ["claude", "codex"] {
        let out = Command::new(env!("CARGO_BIN_EXE_olo-pool"))
            .args(["--put-back", client])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", at("home"))
            .env("XDG_CONFIG_HOME", at("config"))
            .env("XDG_STATE_HOME", at("state"))
            .env("XDG_CACHE_HOME", at("cache"))
            .env("XDG_DATA_HOME", at("data"))
            .env("XDG_RUNTIME_DIR", at("run"))
            .env("OLO_POOL_DEMO", "1")
            .output()
            .unwrap();
        assert!(!out.status.success(), "{client}: refused in the demo: {}", String::from_utf8_lossy(&out.stdout));
        assert!(everything(&s.0) == before, "{client}: every file as it was, and none made");
    }
}
