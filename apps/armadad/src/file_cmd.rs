//! `oa file send PATH… [--note TEXT]`: files an agent sends to the people of its tree, kept
//! on the host for them ([`olo_armada_proto::files`]). Each file is opened and read here, by the
//! agent's own `oa`, as the agent: what it can't read is refused here, and the daemon is
//! given the bytes, never a path to open.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::net::UnixStream;
use std::path::Path;

use olo_armada_proto::files::{self as f, Delivery, FileAnswer, FileAsk, FileHeader, size_said};

/// `oa file send`'s words after `send`, run: the exit code.
pub fn send(args: &[String], json: bool) -> i32 {
    let mut note = String::new();
    let mut paths = Vec::new();
    let mut words = args.iter();
    while let Some(word) = words.next() {
        match word.as_str() {
            "--note" => match words.next() {
                Some(text) => note = text.clone(),
                None => {
                    eprintln!("error: --note wants its text after it");
                    return 2;
                }
            },
            other if other.starts_with("--") => {
                eprintln!("error: `{other}` isn't an option of `oa file send`");
                return 2;
            }
            path => paths.push(path.to_owned()),
        }
    }
    if paths.is_empty() {
        eprintln!("usage: oa file send PATH… [--note TEXT]");
        return 2;
    }
    let sock = match crate::server::client_socket_path() {
        Ok(sock) => sock,
        Err(why) => {
            eprintln!("error: {why}");
            return 2;
        }
    };
    let mut sent = Vec::new();
    let mut failed = false;
    for path in &paths {
        match send_one(&sock, Path::new(path), &note) {
            Ok(item) => {
                if !json {
                    println!("sent {} ({}) to the people of tree {}: item {}", item.name, size_said(item.size), item.tree_id, item.item_id);
                }
                sent.push(item);
            }
            Err(why) => {
                eprintln!("error: {path}: {why}");
                failed = true;
            }
        }
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&sent).unwrap_or_default());
    } else if !sent.is_empty() {
        println!("The people of the tree see it in Olo Agent Armada, and save it from there; it is kept on the host till one of them removes it, or the tree's retention_days pass.");
    }
    i32::from(failed)
}

/// The file at `path`, opened and read here, sent on the agent's socket `sock`: the item
/// the daemon kept, or why not. Nothing is asked of the daemon for a path that can't be
/// read here, or isn't a file.
pub fn send_one(sock: &Path, path: &Path, note: &str) -> Result<Delivery, String> {
    // (Opened without waiting, then looked at: a pipe's open waits for a writer, forever.)
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if meta.is_dir() {
        return Err("a folder: send its files, or one archive of it (tar czf NAME.tar.gz FOLDER)".into());
    }
    if !meta.is_file() {
        return Err("not a file".into());
    }
    let size = meta.len();
    if size > f::DELIVERY_FILE_MAX {
        return Err(format!("a file sent is {} at most, and this one is {}", size_said(f::DELIVERY_FILE_MAX), size_said(size)));
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
    sent(sock, FileAsk::Send { name, size, note: note.to_owned(), pin: None }, &mut &file, size)
}

/// `size` bytes of `bytes` sent as `ask` (a `FileAsk::Send`) on the agent's socket `sock`:
/// the item the daemon kept, or why not.
pub fn sent(sock: &Path, ask: FileAsk, bytes: &mut dyn std::io::Read, size: u64) -> Result<Delivery, String> {
    let mut stream = UnixStream::connect(sock).map_err(|e| crate::server::connect_failed(sock, &e))?;
    let header = serde_json::to_string(&FileHeader { ask, user: None }).map_err(|e| e.to_string())?;
    stream.write_all(format!("{} {header}\n", f::FILES_HEADER).as_bytes()).map_err(|e| e.to_string())?;
    let mut answers = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
    let first = answer(&mut answers)?;
    if !first.ok {
        return Err(first.why());
    }
    let copied = std::io::copy(&mut bytes.take(size), &mut stream).map_err(|e| e.to_string())?;
    if copied != size {
        return Err(format!("it changed as it was read: {} of {} came", size_said(copied), size_said(size)));
    }
    let last = answer(&mut answers)?;
    match last.item {
        Some(item) if last.ok => Ok(item),
        _ => Err(last.why()),
    }
}

/// A person's files `paths` (this computer's) put in agent `handle`'s own folder for a
/// message that names them, as the app's message bar puts them: each read here and given
/// to the daemon on its own socket `sock`, one after another. The names the host gave them
/// there, or why not, those already put taken away again (all or none).
pub fn put_for_message(sock: &Path, user: Option<&olo_armada_proto::UserIdentity>, tree_id: &str, handle: &str, paths: &[String]) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    for path in paths {
        match put_one(sock, user, tree_id, handle, Path::new(path)) {
            Ok(name) => names.push(name),
            Err(why) => {
                if !names.is_empty() {
                    let caller = olo_armada_proto::CallerContext { user: user.cloned(), pid: Some(std::process::id()), ..Default::default() };
                    let take = olo_armada_proto::RpcEnvelope { id: 3, caller, request: olo_armada_proto::Request::PastedRemove { tree_id: tree_id.to_owned(), handle: handle.to_owned(), names, all: false } };
                    let _ = crate::server::unix_rpc(sock, &take);
                }
                return Err(format!("{path}: {why}"));
            }
        }
    }
    Ok(names)
}

/// The file at `path` put in `handle`'s own folder: its name there.
fn put_one(sock: &Path, user: Option<&olo_armada_proto::UserIdentity>, tree_id: &str, handle: &str, path: &Path) -> Result<String, String> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("not a file".into());
    }
    let size = meta.len();
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
    let mut stream = UnixStream::connect(sock).map_err(|e| format!("can't reach olo-armadad at {}: {e}", sock.display()))?;
    let ask = FileAsk::Put { tree_id: tree_id.to_owned(), handle: handle.to_owned(), name, size, confirms: true };
    let header = serde_json::to_string(&FileHeader { ask, user: user.cloned() }).map_err(|e| e.to_string())?;
    stream.write_all(format!("{} {header}\n", f::FILES_HEADER).as_bytes()).map_err(|e| e.to_string())?;
    let mut answers = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
    let first = answer(&mut answers)?;
    if !first.ok {
        return Err(first.why());
    }
    let copied = std::io::copy(&mut (&file).take(size), &mut stream).map_err(|e| e.to_string())?;
    if copied != size {
        return Err(format!("it changed as it was read: {} of {} came", size_said(copied), size_said(size)));
    }
    let last = answer(&mut answers)?;
    if !last.ok {
        return Err(last.why());
    }
    // (Kept once we say we have its path.)
    if last.confirm {
        stream.write_all(format!("{}\n", f::TAKEN).as_bytes()).map_err(|e| e.to_string())?;
        let kept = answer(&mut answers)?;
        if !kept.ok {
            return Err(kept.why());
        }
    }
    let there = last.path.ok_or("the host said no path")?;
    Ok(Path::new(&there).file_name().map_or(there.clone(), |n| n.to_string_lossy().into_owned()))
}

fn answer(from: &mut BufReader<UnixStream>) -> Result<FileAnswer, String> {
    let mut line = String::new();
    from.by_ref().take(f::MAX_FILES_HEADER as u64).read_line(&mut line).map_err(|e| e.to_string())?;
    if line.trim().is_empty() {
        return Err("olo-armadad said nothing: is it older than `oa file`? (`oa status` says its version)".into());
    }
    serde_json::from_str(&line).map_err(|e| format!("olo-armadad's answer wasn't understood: {e}"))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    /// What the agent can't read here (a file of no one's reading, one not there, a folder, a
    /// device, a pipe) is refused by its own `oa`, at once: no connection is made to the
    /// daemon, which is never given a path.
    #[test]
    fn what_the_agent_cant_read_is_refused_without_asking_the_daemon() {
        let dir = std::path::PathBuf::from(format!("/var/tmp/olo-oa-file-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("folder")).unwrap();
        let sock = dir.join("d.sock");
        let daemon = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        daemon.set_nonblocking(true).unwrap();
        let unreadable = dir.join("secret.txt");
        std::fs::write(&unreadable, "not the agent's").unwrap();
        std::fs::set_permissions(&unreadable, std::os::unix::fs::PermissionsExt::from_mode(0o000)).unwrap();
        // (Where the account reads every file whatever its mode, as root does, that one says nothing.)
        let mode_holds = std::fs::File::open(&unreadable).is_err();
        let pipe = dir.join("pipe");
        let c = std::ffi::CString::new(pipe.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a path of ours.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let mut tried = vec![dir.join("not-there.pdf"), dir.join("folder"), PathBuf::from("/dev/null"), pipe];
        if mode_holds {
            tried.push(unreadable);
        }
        for path in tried {
            // (Each with a deadline: a pipe opened to be read waits for a writer that never comes.)
            let (said, heard) = std::sync::mpsc::channel();
            let at = sock.clone();
            let shown = path.display().to_string();
            std::thread::spawn(move || said.send(send_one(&at, &path, "").is_err()));
            assert_eq!(heard.recv_timeout(std::time::Duration::from_secs(5)), Ok(true), "{shown} was sent, or hung");
        }
        assert!(daemon.accept().is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock), "the daemon was asked");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
