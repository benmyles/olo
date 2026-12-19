//! The folders a person keeps at hand: the standard ones (Home, Desktop,
//! Documents, …), favourites they add, and the ones gone to lately. Every
//! file panel's folder pop-up and Tracker's Go menu show them, from one
//! file, `~/.config/olo/places.json` (agents can read and change it too),
//! as BeOS's file panel kept Favorites and Recent Folders. It also keeps
//! the folder a panel was last in for each app that asked through the
//! portal, for opening and for saving, so the next opens there.

use std::path::{Path, PathBuf};

/// How many recent folders are kept.
const RECENT: usize = 8;

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Places {
    #[serde(default)]
    pub favorites: Vec<PathBuf>,
    /// Most recent first.
    #[serde(default)]
    pub recent: Vec<PathBuf>,
    /// The folder a panel was last in for each app (by its id), opening
    /// and saving.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub apps: std::collections::BTreeMap<String, AppFolders>,
}

/// Where an app's panels were last.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AppFolders {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub save: Option<PathBuf>,
    /// How its panels' list was last sorted: the column's title
    /// ("Modified") and whether upwards (A to Z, oldest first).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<(String, bool)>,
}

/// One change to the file at a time in a program: each is the file read,
/// changed and written whole, and two at once (a panel's folder noted as
/// visited on one thread, where it was left on another) lost one.
static CHANGING: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn change(f: impl FnOnce(&mut Places) -> bool) {
    let _one = CHANGING.lock().unwrap_or_else(|e| e.into_inner());
    let mut p = load();
    if f(&mut p) {
        save(&p);
    }
}

fn path() -> PathBuf {
    crate::config_dir().join("places.json")
}

/// What is kept now (nothing, if the file can't be read).
pub fn load() -> Places {
    std::fs::read(path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save(p: &Places) {
    let _ = std::fs::create_dir_all(crate::config_dir());
    if let Ok(json) = serde_json::to_vec_pretty(p) {
        let tmp = path().with_extension("json.tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(tmp, path());
        }
    }
}

/// `dir` a favourite, or (`on` false) not.
pub fn set_favorite(dir: &Path, on: bool) {
    change(|p| {
        p.favorites.retain(|f| f != dir);
        if on {
            p.favorites.push(dir.to_path_buf());
        }
        true
    });
}

/// `dir` was gone to: the most recent folder.
pub fn visited(dir: &Path) {
    change(|p| {
        if p.recent.first().is_some_and(|r| r == dir) {
            return false;
        }
        p.recent.retain(|r| r != dir);
        p.recent.insert(0, dir.to_path_buf());
        p.recent.truncate(RECENT);
        true
    });
}

/// The folder `app`'s panel was last in (`saving`: a Save panel's), if
/// it's still there.
pub fn last_for(app: &str, saving: bool) -> Option<PathBuf> {
    let p = load();
    let f = p.apps.get(app)?;
    if saving { f.save.clone() } else { f.open.clone() }.filter(|d| d.is_dir())
}

/// `app`'s panel was left in `dir` (`saving`: a Save panel).
pub fn left_in(app: &str, saving: bool, dir: &Path) {
    if app.is_empty() {
        return;
    }
    change(|p| {
        let f = p.apps.entry(app.to_owned()).or_default();
        let slot = if saving { &mut f.save } else { &mut f.open };
        if slot.as_deref() == Some(dir) {
            return false;
        }
        *slot = Some(dir.to_path_buf());
        true
    });
}

/// How `app`'s panels' list was last sorted (the column's title, and
/// whether upwards), if the person ever sorted one.
pub fn sorted_for(app: &str) -> Option<(String, bool)> {
    load().apps.get(app)?.sort.clone()
}

/// `app`'s panel was sorted by the column titled `column`, upwards or
/// not: its next opens so.
pub fn sorted(app: &str, column: &str, up: bool) {
    if app.is_empty() {
        return;
    }
    change(|p| {
        let f = p.apps.entry(app.to_owned()).or_default();
        let now = Some((column.to_owned(), up));
        if f.sort == now {
            return false;
        }
        f.sort = now;
        true
    });
}

/// The standard folders that are there: Home, then Desktop, Documents,
/// Downloads, Pictures, Music and Videos (as `user-dirs.dirs` names them).
pub fn standard() -> Vec<(String, PathBuf)> {
    // (Asked for whenever a window's menus are said again, which is
    // whenever the window is: every step of a resize. Looked up afresh
    // at most every two seconds: it reads the environment and
    // user-dirs.dirs and looks at each folder on the disk.)
    static KEPT: std::sync::Mutex<Option<(std::time::Instant, Vec<(String, PathBuf)>)>> = std::sync::Mutex::new(None);
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, list)) = kept.as_ref()
        && at.elapsed() < std::time::Duration::from_secs(2)
    {
        return list.clone();
    }
    let list = standard_now();
    *kept = Some((std::time::Instant::now(), list.clone()));
    list
}

fn standard_now() -> Vec<(String, PathBuf)> {
    let home = std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from);
    let mut out = vec![("Home".to_owned(), home.clone())];
    for (key, label, fallback) in [
        ("DESKTOP", "Desktop", "Desktop"),
        ("DOCUMENTS", "Documents", "Documents"),
        ("DOWNLOAD", "Downloads", "Downloads"),
        ("PICTURES", "Pictures", "Pictures"),
        ("MUSIC", "Music", "Music"),
        ("VIDEOS", "Videos", "Videos"),
    ] {
        let dir = olo_xdg::user_dir(key).unwrap_or_else(|| home.join(fallback));
        if dir != home && dir.is_dir() && !out.iter().any(|(_, d)| *d == dir) {
            out.push((label.to_owned(), dir));
        }
    }
    out
}

/// The Documents folder, whether or not it's there.
pub fn documents() -> PathBuf {
    olo_xdg::user_dir("DOCUMENTS").unwrap_or_else(|| home().join("Documents"))
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from)
}

/// The folder a setting names: a full path, or one from "~" (the home
/// folder). None: neither.
pub fn named(said: &str) -> Option<PathBuf> {
    let said = said.trim();
    match said.strip_prefix('~') {
        Some("") => Some(home()),
        Some(rest) => rest.strip_prefix('/').map(|rest| home().join(rest.trim_start_matches('/'))),
        None => said.starts_with('/').then(|| PathBuf::from(said)),
    }
}

/// `dir`, or the nearest folder above it that's there: where a file
/// panel opens for it.
pub fn nearest(dir: &Path) -> PathBuf {
    dir.ancestors().find(|d| d.is_dir()).map_or_else(home, Path::to_path_buf)
}

/// How a folder to save in stands ([`standing`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Standing {
    /// It's there, and can be written in.
    Ready,
    /// It isn't there, and can be made.
    NotYet,
    /// It, or something on the way to it, is a file.
    File,
    /// It can't be written in, or reached.
    Refused,
    /// It isn't there, and can't be made.
    CantMake,
    /// Anything else, in the system's words.
    Other(String),
}

/// How `dir` stands as a folder to save in. It looks at the disk, which
/// can take seconds (a network's): call it on a worker.
pub fn standing(dir: &Path) -> Standing {
    use std::io::ErrorKind;
    let mut at = dir;
    loop {
        match std::fs::metadata(at) {
            Ok(m) if !m.is_dir() => return Standing::File,
            Ok(_) => {
                let (writes, refuses) = if at == dir { (Standing::Ready, Standing::Refused) } else { (Standing::NotYet, Standing::CantMake) };
                return match writable(at) {
                    Ok(()) => writes,
                    Err(e) if e.kind() == ErrorKind::PermissionDenied => refuses,
                    Err(e) => Standing::Other(e.to_string()),
                };
            }
            Err(e) if e.kind() == ErrorKind::NotFound => match at.parent() {
                Some(up) => at = up,
                None => return Standing::Other(e.to_string()),
            },
            Err(e) if e.kind() == ErrorKind::NotADirectory => return Standing::File,
            Err(e) if e.kind() == ErrorKind::PermissionDenied => return Standing::Refused,
            Err(e) => return Standing::Other(e.to_string()),
        }
    }
}

fn writable(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt as _;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes())?;
    // SAFETY: a valid C string.
    if unsafe { libc::access(path.as_ptr(), libc::W_OK | libc::X_OK) } == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

/// A folder's name to show: its own, or "/" for the root.
pub fn label(dir: &Path) -> String {
    dir.file_name().map_or_else(|| "/".to_owned(), |n| n.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An app's panel's sorting is kept beside its folders, and a file
    /// from before it reads as before.
    #[test]
    fn an_apps_sorting_is_kept() {
        let old: Places = serde_json::from_str(r#"{"apps":{"olo.slack":{"open":"/a"}}}"#).unwrap();
        assert_eq!(old.apps["olo.slack"], AppFolders { open: Some("/a".into()), save: None, sort: None });
        let mut p = old.clone();
        p.apps.get_mut("olo.slack").unwrap().sort = Some(("Modified".into(), false));
        let text = serde_json::to_string(&p).unwrap();
        assert!(text.contains(r#""sort":["Modified",false]"#), "{text}");
        assert_eq!(serde_json::from_str::<Places>(&text).unwrap(), p);
        // (One never sorted writes nothing of it.)
        assert!(!serde_json::to_string(&old).unwrap().contains("sort"));
    }

    /// What Preferences says of a folder to save in, against real ones.
    #[test]
    fn a_save_folders_standing() {
        use std::os::unix::fs::PermissionsExt as _;
        let tmp = crate::test_dir::new("places-");
        let (ready, shut, file) = (tmp.path().join("ready"), tmp.path().join("shut"), tmp.path().join("file"));
        std::fs::create_dir(&ready).unwrap();
        std::fs::create_dir(&shut).unwrap();
        std::fs::write(&file, "").unwrap();
        assert_eq!(standing(&ready), Standing::Ready);
        assert_eq!(standing(&ready.join("a/b")), Standing::NotYet);
        assert_eq!(standing(&file), Standing::File);
        assert_eq!(standing(&file.join("a")), Standing::File);
        // (Root may write anywhere: nothing is refused it.)
        // SAFETY: asks for the process's own user.
        if unsafe { libc::geteuid() } != 0 {
            std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o500)).unwrap();
            assert_eq!(standing(&shut), Standing::Refused);
            assert_eq!(standing(&shut.join("a")), Standing::CantMake);
            std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        assert_eq!(named("notes"), None);
        assert_eq!(named("~mira/notes"), None);
        assert_eq!(named(" /srv/notes "), Some("/srv/notes".into()));
    }

    #[test]
    fn standard_folders_start_at_home() {
        let s = standard();
        assert_eq!(s[0].0, "Home");
        assert!(s.iter().all(|(_, d)| d.is_dir()));
        assert_eq!(label(Path::new("/")), "/");
        assert_eq!(label(Path::new("/a/bc")), "bc");
    }

    /// A file from before apps' folders were kept still reads; they're
    /// kept by app, opening and saving apart, and written only if any.
    #[test]
    fn apps_folders_kept() {
        let old: Places = serde_json::from_str(r#"{"favorites":["/a"],"recent":["/b"]}"#).unwrap();
        assert!(old.apps.is_empty() && old.favorites == [PathBuf::from("/a")]);
        assert!(!serde_json::to_string(&old).unwrap().contains("apps"));
        let mut p = old;
        p.apps.insert("com.slack.Slack".into(), AppFolders { open: Some("/home/x/Pictures".into()), save: None, sort: None });
        let back: Places = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        assert_eq!(back, p);
        assert_eq!(back.apps["com.slack.Slack"].save, None);
    }
}
