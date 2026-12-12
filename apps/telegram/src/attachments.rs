//! Paste chooses representations from one offer. The worker checks files
//! and decodes pictures before the composer sees them.
use std::{
    io::{self, Cursor, Write},
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    sync::Arc,
};

use image::ImageFormat;
use olo_kit::{clipboard::TEXT_TYPES, held_clipboard::FILES};

use crate::conv::Staged;

const LIST_LIMIT: usize = 1024 * 1024;
const IMAGE_LIMIT: usize = 16 * 1024 * 1024;
const PICTURES: [(&str, ImageFormat, &str); 4] =
    [("image/png", ImageFormat::Png, ".png"), ("image/jpeg", ImageFormat::Jpeg, ".jpg"), ("image/webp", ImageFormat::WebP, ".webp"), ("image/gif", ImageFormat::Gif, ".gif")];

pub enum Paste {
    Files(Vec<Staged>),
    Text(String),
}

pub fn choose(types: &[String]) -> Vec<(&'static str, usize)> {
    let offered = |name: &&str| types.iter().any(|t| t == *name);
    let mut wanted = Vec::new();
    if let Some(list) = FILES.into_iter().rev().find(offered) {
        wanted.push((list, LIST_LIMIT));
    }
    // A browser may offer a remote URI and a link as text. Read both
    // now so a later Copy cannot supply the fallback.
    if let Some(text) = TEXT_TYPES.into_iter().find(offered) {
        wanted.push((text, LIST_LIMIT));
    }
    if wanted.is_empty()
        && let Some((mime, _, _)) = PICTURES.into_iter().find(|(mime, _, _)| offered(mime))
    {
        wanted.push((mime, IMAGE_LIMIT));
    }
    wanted
}

pub fn prepare(data: Vec<(&str, Option<Vec<u8>>)>) -> io::Result<Paste> {
    for (mime, bytes) in data {
        if let Some((_, format, suffix)) = PICTURES.iter().find(|p| p.0 == mime) {
            let bytes = bytes.ok_or(io::ErrorKind::InvalidData)?;
            let dir = olo_tg::account::private_dir()?;
            return picture(&dir, &bytes, *format, suffix).map(|file| Paste::Files(vec![file]));
        }
        let Some(bytes) = bytes else { continue };
        if FILES.contains(&mime) {
            let Ok(list) = std::str::from_utf8(&bytes) else { continue };
            let paths = list.lines().filter_map(local_file).collect();
            let staged = files(paths);
            if !staged.is_empty() {
                return Ok(Paste::Files(staged));
            }
        } else if TEXT_TYPES.contains(&mime)
            && let Ok(text) = String::from_utf8(bytes)
        {
            return Ok(Paste::Text(text.replace("\r\n", "\n")));
        }
    }
    Ok(Paste::Files(Vec::new()))
}

fn local_file(line: &str) -> Option<PathBuf> {
    let uri = line.strip_prefix("file://")?;
    let (host, path) = uri.split_once('/')?;
    if !(host.is_empty() || host.eq_ignore_ascii_case("localhost")) || path.contains(['?', '#']) {
        return None;
    }
    let mut bytes = vec![b'/'];
    let mut chars = path.bytes();
    while let Some(b) = chars.next() {
        let b = if b == b'%' {
            let mut digit = || (chars.next()? as char).to_digit(16);
            (digit()? * 16 + digit()?) as u8
        } else {
            b
        };
        if b == 0 {
            return None;
        }
        bytes.push(b);
    }
    Some(std::ffi::OsString::from_vec(bytes).into())
}

pub fn files(paths: Vec<PathBuf>) -> Vec<Staged> {
    paths
        .into_iter()
        .filter_map(|path| {
            let meta = std::fs::metadata(&path).ok()?;
            meta.is_file().then(|| Staged::new(path, meta.len(), None))
        })
        .collect()
}

/// Transfer ownership with the paths so clearing the draft cannot delete
/// a picture while Telegram is uploading it.
pub fn outgoing(staged: Vec<Staged>, mut message: olo_tg::Outgoing) -> olo_tg::Outgoing {
    message.files.reserve(staged.len());
    for file in staged {
        message.files.push(file.path);
        message.pasted.extend(file.owner);
    }
    message
}

fn picture(root: &Path, bytes: &[u8], format: ImageFormat, suffix: &str) -> io::Result<Staged> {
    let invalid = |_| io::Error::from(io::ErrorKind::InvalidData);
    if bytes.len() > IMAGE_LIMIT || image::guess_format(bytes).map_err(invalid)? != format {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), format);
    let (w, h) = image::ImageReader::with_format(Cursor::new(bytes), format).into_dimensions().map_err(invalid)?;
    if u64::from(w) * u64::from(h) > 16_777_216 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().map_err(invalid)?;
    let mut file = tempfile::Builder::new().prefix("Picture-").rand_bytes(16).suffix(suffix).tempfile_in(root)?;
    file.write_all(bytes)?;
    let owner = file.into_temp_path();
    Ok(Staged::new(owner.to_path_buf(), bytes.len() as u64, Some(Arc::new(owner))))
}

/// Only Telegram's own pasted pictures transfer cleanup responsibility
/// across a reload. An attached local file always belongs to its sender.
#[derive(serde::Serialize, serde::Deserialize)]
pub enum SavedFile {
    Local(Vec<u8>, u64),
    Picture(String, u64),
}

impl SavedFile {
    pub fn save(file: &Staged) -> Self {
        if file.pasted() {
            Self::Picture(file.path.file_name().unwrap_or_default().to_string_lossy().into_owned(), file.size)
        } else {
            Self::Local(file.path.as_os_str().as_bytes().to_vec(), file.size)
        }
    }

    pub fn restore(self, root: &Path) -> Option<Staged> {
        match self {
            Self::Local(path, size) => Some(Staged::new(std::ffi::OsString::from_vec(path).into(), size, None)),
            Self::Picture(name, size) => {
                let (key, ext) = name.strip_prefix("Picture-")?.split_once('.')?;
                if key.len() != 16 || !key.bytes().all(|c| c.is_ascii_alphanumeric()) || !PICTURES.iter().any(|p| p.2.strip_prefix('.') == Some(ext)) {
                    return None;
                }
                let path = root.join(name);
                let owner = tempfile::TempPath::try_from_path(path.clone()).ok()?;
                Some(Staged::new(path, size, Some(Arc::new(owner))))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn copied_files_must_be_local_and_regular_or_the_link_pastes_as_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("one two");
        std::fs::write(&path, b"three").unwrap();
        let escaped = path.to_str().unwrap().replace(' ', "%20");
        let remote = format!("file://another{escaped}\r\nrex://host{escaped}\r\nfile://{}\r\n", dir.path().display());
        let paste = |s: String| prepare(vec![("text/uri-list", Some(s.into_bytes())), ("text/plain", Some(b"original".to_vec()))]).unwrap();
        assert!(matches!(paste(remote.clone()), Paste::Text(t) if t == "original"));
        let Paste::Files(files) = paste(format!("{remote}file://localhost{escaped}")) else { panic!("no local file") };
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, path);
        assert_eq!(files[0].size, 5);
        assert!(!files[0].pasted());
    }

    #[test]
    fn only_a_decoded_picture_reaches_the_upload_and_it_lives_until_send_finishes() {
        let dir = tempfile::tempdir().unwrap();
        let mut data = Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(2, 3).write_to(&mut data, ImageFormat::Png).unwrap();
        let bytes = data.into_inner();
        assert!(picture(dir.path(), &bytes, ImageFormat::Jpeg, ".jpg").is_err());
        assert!(picture(dir.path(), &bytes[..33], ImageFormat::Png, ".png").is_err());
        let mut wide = Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(8193, 1).write_to(&mut wide, ImageFormat::Png).unwrap();
        assert!(picture(dir.path(), wide.get_ref(), ImageFormat::Png, ".png").is_err());
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
        let file = picture(dir.path(), &bytes, ImageFormat::Png, ".png").unwrap();
        let path = file.path.clone();
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        let saved = SavedFile::save(&file);
        Arc::try_unwrap(file.owner.unwrap()).unwrap().keep().unwrap();
        let restored = saved.restore(dir.path()).unwrap();
        let pending = outgoing(vec![restored], Default::default());
        assert_eq!(std::fs::read(&pending.files[0]).unwrap(), bytes);
        drop(pending);
        assert!(!path.exists());
    }
}
