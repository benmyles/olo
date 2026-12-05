//! The host's Agent Screens, as the daemon runs them.
//!
//! A screen is one of Olo's real Agent Screens: a headless Olo session of its own on the
//! host, drawn in software, that an agent runs a graphical app or a browser on and a
//! person watches and can take over. Olo's release is under the account
//! (`~/.local/share/olo/desktop`, put there from the app's Agent Screens tab), and its
//! `olo-screen` is what starts, stops, lists and types into screens. The daemon runs that
//! program and nothing of its own: it adds whose a screen is (the agent it was started
//! for: the tree's vault fills into it, and an agent has no more of them than its policy
//! allows), kept in the database by the screen's name.
//!
//! An agent drives its screen with `olo-screen` itself, which is on its PATH
//! ([`ScreenManager::bin_dir`]). The app shows a screen live through Olo's helper on the
//! host (`apps/armada/src/screens_host.rs`), not through the daemon.
//!
//! (Until 2026-12-04 this painted a grey picture with an arrow on it and called it a
//! screen: no session was ever started.)

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use olo_armada_proto::{RemoteScreenInfo, now_ms};
use olo_sync::Mutex;

use crate::db::Db;

/// How long a listing answers for: what asks for the screens several times in one request
/// (a vault's sync of each) runs the host's program once.
const LISTED_FOR: Duration = Duration::from_millis(800);

/// What `olo-screen` says of itself where it takes typed text from its input (`type NAME
/// --stdin`): looked for in the program before a password is given to it, since one from
/// before would type the words "--stdin".
const TYPES_FROM_INPUT: &[u8] = b"type NAME --stdin";

pub struct ScreenManager {
    db: Arc<Db>,
    state_dir: PathBuf,
    /// Where Olo is on this host, for its screens.
    prefix: PathBuf,
    /// The runtime folder the host's screens are kept in ([`runtime_dir`]).
    runtime: PathBuf,
    listed: Mutex<Option<(Instant, Vec<RemoteScreenInfo>)>>,
    /// Whether the program there types from its input, by the file it was asked of.
    types_from_input: Mutex<Option<((u64, std::time::SystemTime), bool)>>,
}

/// The runtime folder of the account the daemon runs as: the one it was given
/// (`XDG_RUNTIME_DIR`: a service of the account's own has it), else, as `olo-screen`
/// itself falls back, the account's `/run/user/UID` where that is there and its own (a
/// lingering account's is), else a private one on disk. A daemon run as a system service
/// is given none, and what it starts would each have to guess: the daemon says it once,
/// to `olo-screen` and to every agent, so that a screen an agent starts is the one the
/// daemon lists and the app shows.
fn runtime_dir() -> PathBuf {
    use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
    if let Some(given) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(given);
    }
    // SAFETY: `geteuid()` has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let logins = PathBuf::from(format!("/run/user/{uid}"));
    if std::fs::symlink_metadata(&logins).is_ok_and(|m| m.file_type().is_dir() && m.uid() == uid && (m.mode() & 0o077) == 0) {
        return logins;
    }
    let own = PathBuf::from(format!("/var/tmp/olo-runtime-{uid}"));
    if std::fs::symlink_metadata(&own).is_err() {
        let _ = std::fs::DirBuilder::new().mode(0o700).create(&own);
    }
    own
}

/// A name the host's screens take, of what was asked for: letters, digits, '-' and '_'.
pub fn screen_name(asked: &str) -> String {
    let name: String = asked.trim().chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c.to_ascii_lowercase() } else { '-' }).collect();
    name.trim_matches('-').to_owned()
}

impl ScreenManager {
    pub fn new(db: Arc<Db>, state_dir: PathBuf, home_dir: &Path) -> Self {
        // (`OLO_HOST_DESKTOP`: another place, as Olo's helper for hosts reads it.)
        let prefix = std::env::var_os("OLO_HOST_DESKTOP").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| home_dir.join(".local/share/olo/desktop"));
        Self { db, state_dir, prefix, runtime: runtime_dir(), listed: Mutex::new(None), types_from_input: Mutex::new(None) }
    }

    fn program(&self) -> PathBuf {
        self.prefix.join("bin/olo-screen")
    }

    /// Olo's programs on this host, for an agent's PATH (`olo-screen`, and what it runs
    /// on a screen: `olo-chrome`); none until Agent Screens are set up here.
    pub fn bin_dir(&self) -> Option<PathBuf> {
        self.program().is_file().then(|| self.prefix.join("bin"))
    }

    /// The runtime folder the host's screens are kept in, for what the daemon runs (an
    /// agent's `XDG_RUNTIME_DIR`).
    pub fn runtime(&self) -> &Path {
        &self.runtime
    }

    /// The host's `olo-screen`, to be run with `args`: Olo's own programs first on its
    /// path, as Olo's helper runs it.
    fn tool(&self, args: &[&str]) -> Result<Command, String> {
        let program = self.program();
        if !program.is_file() {
            return Err("Agent Screens aren’t set up on this host yet: open Olo Agent Armada’s Agent Screens tab and choose Set Up Agent Screens.".into());
        }
        let path = std::env::var_os("PATH").unwrap_or_default();
        let path = std::env::join_paths(std::iter::once(self.prefix.join("bin")).chain(std::env::split_paths(&path))).unwrap_or(path);
        let mut tool = Command::new(program);
        tool.args(args).env("PATH", path).env("XDG_RUNTIME_DIR", &self.runtime).stdin(Stdio::null());
        Ok(tool)
    }

    /// Run it, and what it answered: its output, or its own words of why not.
    fn run(&self, args: &[&str]) -> Result<Vec<u8>, String> {
        let out = self.tool(args)?.output().map_err(|e| format!("olo-screen: {e}"))?;
        *self.listed.lock().unwrap_or_else(|e| e.into_inner()) = None;
        if out.status.success() {
            return Ok(out.stdout);
        }
        let said = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        Err(if said.is_empty() { format!("olo-screen {} failed", args.first().copied().unwrap_or("")) } else { said })
    }

    /// The host's screens, running and stopped, each with whose it is.
    pub fn list(&self) -> Vec<RemoteScreenInfo> {
        if let Some((at, listed)) = &*self.listed.lock().unwrap_or_else(|e| e.into_inner())
            && at.elapsed() < LISTED_FOR
        {
            return listed.clone();
        }
        let owned = self.db.list_screens().unwrap_or_default();
        // (None: the host couldn't be asked, or has no Olo yet.)
        let answered: Option<Vec<serde_json::Value>> = match self.tool(&["list"]).and_then(|mut tool| tool.output().map_err(|e| e.to_string())) {
            Ok(out) if out.status.success() => serde_json::from_slice(&out.stdout).ok(),
            _ => None,
        };
        let said = answered.clone().unwrap_or_default();
        let mut screens: Vec<RemoteScreenInfo> = said
            .iter()
            .filter_map(|s| {
                let name = s["name"].as_str()?.to_owned();
                if s["state"].as_str() == Some("archived") {
                    return None;
                }
                let kept = owned.iter().find(|o| o.screen_id == name);
                Some(RemoteScreenInfo {
                    screen_id: name.clone(),
                    name: s["title"].as_str().filter(|t| !t.is_empty()).map(str::to_owned).unwrap_or(name),
                    width: s["width"].as_u64().unwrap_or(0) as u32,
                    height: s["height"].as_u64().unwrap_or(0) as u32,
                    scale_pct: (s["scale"].as_f64().unwrap_or(1.0) * 100.0).round() as u32,
                    running: s["state"].as_str() == Some("running"),
                    assigned_agent: kept.and_then(|o| o.assigned_agent.clone()),
                    active_app: None,
                    pid: s["pid"].as_u64().map(|pid| pid as u32),
                    created_at: kept.map_or_else(|| s["started"].as_i64().map_or(0, |secs| secs.saturating_mul(1000)), |o| o.created_at),
                })
            })
            .collect();
        screens.sort_by(|a, b| (!a.running, a.screen_id.as_str()).cmp(&(!b.running, b.screen_id.as_str())));
        // (Whose a screen was is forgotten with the screen, one deleted on the host; a host
        // that couldn't be asked has forgotten nothing.)
        if answered.is_some() {
            for gone in owned.iter().filter(|o| !said.iter().any(|s| s["name"].as_str() == Some(o.screen_id.as_str()))) {
                let _ = self.db.remove_screen(&gone.screen_id);
            }
        }
        *self.listed.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), screens.clone()));
        screens
    }

    pub fn get(&self, screen_id: &str) -> Option<RemoteScreenInfo> {
        self.list().into_iter().find(|s| s.screen_id == screen_id)
    }

    /// The daemon's own folder for a screen: what of the tree's vault its agent may use.
    pub fn screen_dir(&self, screen_id: &str) -> PathBuf {
        self.state_dir.join("screens").join(screen_name(screen_id))
    }

    /// The screens that are an agent's, by what the daemon keeps (no program run).
    pub fn screens_for_agent(&self, agent_handle: &str) -> Vec<String> {
        self.db.list_screens().unwrap_or_default().into_iter().filter(|s| s.assigned_agent.as_deref() == Some(agent_handle)).map(|s| s.screen_id).collect()
    }

    pub fn count_assigned_to(&self, agent_handle: &str) -> u32 {
        self.list().iter().filter(|s| s.running && s.assigned_agent.as_deref() == Some(agent_handle)).count() as u32
    }

    /// A screen started (or one that was stopped, started again), the agent's it is for,
    /// and a program run on it if one was asked for.
    pub fn create(&self, name: String, width: u32, height: u32, assign_agent: Option<String>, initial_command: Option<Vec<String>>) -> Result<RemoteScreenInfo, String> {
        let name = screen_name(&name);
        if name.is_empty() {
            return Err("a screen needs a name (letters, digits, - and _)".into());
        }
        let size = format!("{}x{}", width.clamp(640, 3840), height.clamp(400, 2160));
        self.run(&["start", &name, "--size", &size])?;
        if let Some(command) = initial_command.filter(|c| !c.is_empty()) {
            let mut args = vec!["run", name.as_str()];
            args.extend(command.iter().map(String::as_str));
            self.run(&args)?;
        }
        let mut info = self.get(&name).ok_or_else(|| format!("the screen `{name}` was started and isn’t listed"))?;
        info.assigned_agent = assign_agent;
        info.created_at = now_ms();
        let _ = self.db.upsert_screen(&info);
        *self.listed.lock().unwrap_or_else(|e| e.into_inner()) = None;
        Ok(info)
    }

    pub fn stop(&self, screen_id: &str) -> Result<RemoteScreenInfo, String> {
        let before = self.get(screen_id).ok_or_else(|| format!("screen `{screen_id}` not found"))?;
        self.run(&["stop", screen_id])?;
        Ok(self.get(screen_id).unwrap_or(RemoteScreenInfo { running: false, pid: None, ..before }))
    }

    pub fn assign(&self, screen_id: &str, agent_handle: Option<String>) -> Result<RemoteScreenInfo, String> {
        let mut info = self.get(screen_id).ok_or_else(|| format!("screen `{screen_id}` not found"))?;
        info.assigned_agent = agent_handle;
        if info.created_at == 0 {
            info.created_at = now_ms();
        }
        let _ = self.db.upsert_screen(&info);
        *self.listed.lock().unwrap_or_else(|e| e.into_inner()) = None;
        Ok(info)
    }

    /// Whether the host's `olo-screen` takes what it types from its input.
    fn types_from_input(&self) -> bool {
        let program = self.program();
        let Ok(meta) = std::fs::metadata(&program) else { return false };
        let key = (meta.len(), meta.modified().unwrap_or(std::time::UNIX_EPOCH));
        let mut known = self.types_from_input.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((of, yes)) = &*known
            && *of == key
        {
            return *yes;
        }
        let yes = std::fs::read(&program).is_ok_and(|bytes| bytes.windows(TYPES_FROM_INPUT.len()).any(|w| w == TYPES_FROM_INPUT));
        *known = Some((key, yes));
        yes
    }

    /// Type a secret into what has the keyboard on a screen, as a person's keys. It goes
    /// to the host's program by its input: on no command line, in no environment, in no
    /// history of the screen's, and never back to whoever asked. What it was typed into,
    /// in words.
    pub fn paste_secret(&self, screen_id: &str, secret_value: &str) -> Result<String, String> {
        if secret_value.is_empty() {
            return Err("empty secret".into());
        }
        let info = self.get(screen_id).ok_or_else(|| format!("screen `{screen_id}` not found"))?;
        if !info.running {
            return Err(format!("screen `{screen_id}` is stopped"));
        }
        if !self.types_from_input() {
            return Err("not supported: the Olo on this host is from before passwords could be typed into a screen. Set up Agent Screens again from Olo Agent Armada’s Agent Screens tab.".into());
        }
        let mut child = self.tool(&["type", screen_id, "--stdin"])?.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().map_err(|e| format!("olo-screen: {e}"))?;
        if let Some(mut input) = child.stdin.take() {
            let _ = input.write_all(secret_value.as_bytes());
        }
        let out = child.wait_with_output().map_err(|e| format!("olo-screen: {e}"))?;
        if !out.status.success() {
            // (Its own words: they name the screen and why, never what was to be typed.)
            let said = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            return Err(if said.is_empty() { "the screen didn’t take it".to_owned() } else { said });
        }
        Ok(format!("the focused field of {}", info.name))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A stand-in for Olo on a host, under `home`: an `olo-screen` that keeps its screens
    /// as files beside it, answers `list` as the real one does, and writes what it is
    /// told to type, and how it was told, where a test can read it.
    pub(crate) fn stand_in_olo(home: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let bin = home.join(".local/share/olo/desktop/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let kept = home.join("screens-kept");
        std::fs::create_dir_all(&kept).unwrap();
        let script = format!(
            r#"#!/bin/sh
# (olo-screen type NAME --stdin: the words the daemon looks for.)
kept='{kept}'
case "$1" in
  list)
    printf '['; sep=''
    for f in "$kept"/*.state; do
      [ -e "$f" ] || continue
      name=$(basename "$f" .state)
      printf '%s{{"name":"%s","state":"%s","width":1280,"height":800,"scale":1.0,"title":null}}' "$sep" "$name" "$(cat "$f")"; sep=','
    done
    printf ']\n';;
  start) echo running > "$kept/$2.state"; printf '{{"name":"%s"}}\n' "$2";;
  stop) [ -e "$kept/$2.state" ] || {{ echo "no screen $2" >&2; exit 1; }}; echo stopped > "$kept/$2.state";;
  run) shift; echo "$@" >> "$kept/ran";;
  type)
    echo "$@" >> "$kept/argv"
    [ "$3" = "--stdin" ] && cat > "$kept/$2.typed";;
  *) exit 2;;
esac
"#,
            kept = kept.display()
        );
        let program = bin.join("olo-screen");
        std::fs::write(&program, script).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        kept
    }
}
