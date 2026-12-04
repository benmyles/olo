//! Cross-platform clipboard fallback for non-Linux targets (macOS ARM64).

use std::sync::Arc;

pub type Clip = Vec<(String, Arc<[u8]>)>;

pub const FILES: [&str; 2] = ["x-special/gnome-copied-files", "text/uri-list"];

pub fn text(text: &str) -> Clip {
    vec![("text/plain;charset=utf-8".into(), Arc::from(text.as_bytes()))]
}

pub fn files(paths: &[std::path::PathBuf], _cut: bool) -> Clip {
    let list = paths.iter().map(|p| format!("file://{}", p.display())).collect::<Vec<_>>().join("\r\n");
    vec![("text/uri-list".into(), Arc::from(list.as_bytes()))]
}

pub fn copied_files(_mime: &str, _data: &[u8]) -> Option<(Vec<std::path::PathBuf>, bool)> {
    None
}

pub fn hold(clip: Clip) -> Result<(), String> {
    hold_then(clip, || {})
}

pub fn hold_then(clip: Clip, ready: impl FnOnce()) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    if let Some((_, bytes)) = clip.iter().find(|(m, _)| m.starts_with("text/")) {
        use std::io::Write as _;
        if let Ok(mut child) = std::process::Command::new("pbcopy").stdin(std::process::Stdio::piped()).spawn() {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(bytes);
            }
            let _ = child.wait();
        }
    }
    let _ = clip;
    ready();
    Ok(())
}

pub fn read(_types: &[&str]) -> Result<Option<Vec<u8>>, String> {
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("pbpaste").output()
            && out.status.success()
        {
            return Ok(Some(out.stdout));
        }
    }
    Ok(None)
}

pub fn read_all(_display: Option<&str>) -> Result<Option<Clip>, String> {
    Ok(read(&["text/plain"])?.map(|b| vec![("text/plain;charset=utf-8".into(), Arc::from(b))]))
}

pub struct Watch;

pub fn watch(_display: Option<&str>, _now: bool, _copied: impl FnMut(Clip) + Send + 'static) -> Result<Watch, String> {
    Ok(Watch)
}

pub struct Held;

pub fn hold_on(_display: Option<&str>, clip: Clip) -> Result<Held, String> {
    let _ = hold(clip);
    Ok(Held)
}
