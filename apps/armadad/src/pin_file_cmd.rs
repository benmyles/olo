//! `oa pin file TREE NAME …`: files an agent puts on a pin of its own for the person to save
//! (ARMADA-HOST-3 F). Each file is opened and read here, by the agent's own `oa`, as the
//! agent: what it can't read is refused here, and the daemon is given the bytes, never a
//! path ([`crate::file_cmd::sent`], as `oa file send`'s). `--get` fetches one back, for its
//! owner or its project's lead, into a folder of the asker's: made new, as any file the
//! asker makes (its umask, never runnable), never over anything there nor through a link,
//! and kept only where its bytes are what the pin says.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use olo_armada_proto::files::{self as f, FileAnswer, FileAsk, FileHeader, size_said};
use olo_armada_proto::{PinFile, PinInfo, Request, ResponseData, RpcEnvelope, RpcReply};
use sha2::Digest as _;

const USAGE: &str = "usage: oa pin file TREE NAME [PATH… [--note TEXT] | --rm KEY… | --get KEY… [--out DIR]]";

/// What `oa pin file` was asked.
#[derive(Debug, PartialEq)]
enum Asked {
    List,
    Put { paths: Vec<String>, note: String },
    Remove(Vec<String>),
    Get { keys: Vec<String>, out: Option<String> },
}

/// A file's line: its name, size, when, by whom, and its note.
pub fn file_said(file: &PinFile) -> String {
    let note = file.note.lines().next().filter(|l| !l.trim().is_empty()).map(|l| format!(": {l}")).unwrap_or_default();
    format!("{}, {}, put by {} {}, SHA-256 {}…{note}", file.name, size_said(file.size), file.by, crate::cli::ago(file.at_ms), file.sha256.get(..12).unwrap_or(&file.sha256))
}

/// `oa pin file`'s words after `pin file`, run: the exit code.
pub fn run(args: &[String], json: bool) -> i32 {
    let (tree, pin, asked) = match parse(args) {
        Ok(parsed) => parsed,
        Err(why) => {
            eprintln!("error: {why}\n{USAGE}");
            return 2;
        }
    };
    let sock = match crate::server::client_socket_path() {
        Ok(sock) => sock,
        Err(why) => {
            eprintln!("error: {why}");
            return 2;
        }
    };
    match run_at(&sock, &tree, &pin, asked, json, Path::new(".")) {
        Ok(()) => 0,
        Err(why) => {
            eprintln!("error: {why}");
            1
        }
    }
}

fn parse(args: &[String]) -> Result<(String, String, Asked), String> {
    let mut words = args.iter();
    let (Some(tree), Some(pin)) = (words.next(), words.next()) else { return Err("say the project and the pin".into()) };
    // (Bare words are paths, or after --rm or --get keys.)
    let (mut paths, mut note, mut rm, mut get, mut out) = (Vec::new(), None, None::<Vec<String>>, None::<Vec<String>>, None);
    while let Some(word) = words.next() {
        match word.as_str() {
            "--note" => note = Some(words.next().ok_or("--note wants its text after it")?.clone()),
            "--out" => out = Some(words.next().ok_or("--out wants a folder after it")?.clone()),
            "--rm" => {
                rm.get_or_insert_with(Vec::new);
            }
            "--get" => {
                get.get_or_insert_with(Vec::new);
            }
            other if other.starts_with("--") => return Err(format!("`{other}` isn't an option of `oa pin file`")),
            word => match (&mut rm, &mut get) {
                (Some(keys), None) | (None, Some(keys)) => keys.push(word.to_owned()),
                _ => paths.push(word.to_owned()),
            },
        }
    }
    let asked = match (rm, get) {
        (Some(_), Some(_)) => return Err("--rm or --get, not both".into()),
        (Some(keys), None) | (None, Some(keys)) if keys.is_empty() => return Err("name the files by their keys (oa pin file TREE NAME lists them)".into()),
        (Some(keys), None) => Asked::Remove(keys),
        (None, Some(keys)) => Asked::Get { keys, out: out.take() },
        (None, None) if paths.is_empty() => Asked::List,
        (None, None) => Asked::Put { paths: std::mem::take(&mut paths), note: note.take().unwrap_or_default() },
    };
    if !paths.is_empty() {
        return Err("files to put, or --rm or --get: one at a time".into());
    }
    if out.is_some() || note.is_some() {
        return Err("--note goes with files put, and --out with --get".into());
    }
    Ok((tree.clone(), pin.clone(), asked))
}

/// [`run`], of the daemon at `sock`; `here`: where `--get` writes without `--out`.
fn run_at(sock: &Path, tree: &str, pin: &str, asked: Asked, json: bool, here: &Path) -> Result<(), String> {
    // (A daemon older than files on pins would take a file for a picture: asked first.)
    if asked != Asked::List {
        let status = call(sock, Request::DaemonStatus)?;
        match status.data {
            Some(ResponseData::DaemonStatus(status)) if status.pin_files >= 1 => {}
            Some(ResponseData::DaemonStatus(_)) => return Err("olo-armadad here is older than files on pins (`oa status` says its version): update Olo on this host".into()),
            _ => return Err(format!("({}) {}", status.error_code.as_deref().unwrap_or("error"), status.error.as_deref().unwrap_or("the daemon didn’t say its status"))),
        }
    }
    match asked {
        Asked::List if json => {
            // (As JSON, the reply whole, as every `oa … --json` gives it: the project's pins.)
            let reply = call(sock, Request::PinList { tree_id: tree.to_owned() })?;
            println!("{}", serde_json::to_string_pretty(&reply).unwrap_or_default());
            reply.ok.then_some(()).ok_or_else(|| reply.error.unwrap_or_default())
        }
        Asked::List => {
            let on = files_of(sock, tree, pin)?;
            if on.is_empty() {
                println!("pin {pin} holds no files (put some with: oa pin file {tree} {pin} PATH… --note TEXT)");
            }
            for file in &on {
                println!("{}  {}", file.key, file_said(file));
            }
            Ok(())
        }
        Asked::Put { paths, note } => put(sock, tree, pin, &paths, &note, json),
        Asked::Remove(keys) => {
            let reply = call(sock, Request::PinFileRemove { tree_id: tree.to_owned(), name: pin.to_owned(), keys: keys.clone() })?;
            if !reply.ok {
                return Err(format!("({}) {}", reply.error_code.as_deref().unwrap_or("error"), reply.error.as_deref().unwrap_or("unknown error")));
            }
            if json {
                println!("{}", serde_json::to_string_pretty(&reply).unwrap_or_default());
            } else {
                println!("took {} off pin {pin}: gone from the host", keys.join(", "));
            }
            Ok(())
        }
        Asked::Get { keys, out } => {
            let on = files_of(sock, tree, pin)?;
            let mut chosen = Vec::new();
            for key in &keys {
                chosen.push(on.iter().find(|f| &f.key == key).ok_or_else(|| format!("pin {pin} has no file `{key}` (oa pin file {tree} {pin} lists them)"))?);
            }
            let folder = out.map_or_else(|| here.to_owned(), PathBuf::from);
            let mut got = Vec::new();
            for file in chosen {
                let path = get_one(sock, tree, file, &folder).map_err(|why| format!("{}: {why}", file.key))?;
                if !json {
                    println!("{} saved as {} ({}, SHA-256 {}… as the pin says)", file.key, path.display(), size_said(file.size), file.sha256.get(..12).unwrap_or(&file.sha256));
                }
                got.push(serde_json::json!({ "key": file.key, "path": path, "size": file.size, "sha256": file.sha256 }));
            }
            if json {
                println!("{}", serde_json::to_string_pretty(&got).unwrap_or_default());
            }
            Ok(())
        }
    }
}

/// Pin `pin`'s files, as the daemon lists the project's pins (refused where the asker may
/// not see them; said where there is no such pin).
fn files_of(sock: &Path, tree: &str, pin: &str) -> Result<Vec<PinFile>, String> {
    let reply = call(sock, Request::PinList { tree_id: tree.to_owned() })?;
    match reply.data {
        Some(ResponseData::Pins(pins)) if reply.ok => pins.into_iter().find(|p| p.name == pin).map(|p: PinInfo| p.files).ok_or_else(|| format!("project `{tree}` has no pin `{pin}`")),
        _ => Err(format!("({}) {}", reply.error_code.as_deref().unwrap_or("error"), reply.error.as_deref().unwrap_or("unknown error"))),
    }
}

/// `paths` put on pin `pin`, every one read and checked here before any is sent; one
/// refused stops the rest, and what was put before it stays (said).
fn put(sock: &Path, tree: &str, pin: &str, paths: &[String], note: &str, json: bool) -> Result<(), String> {
    // (The pin there, in this project, before a byte: another project's is refused here.)
    files_of(sock, tree, pin)?;
    let mut read = Vec::new();
    for path in paths {
        // (Opened without waiting, then looked at: a pipe's open waits for a writer, forever.)
        let file = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(path).map_err(|e| format!("{path}: {e}"))?;
        let meta = file.metadata().map_err(|e| format!("{path}: {e}"))?;
        if meta.is_dir() {
            return Err(format!("{path}: a folder: put its files on the pin, or one archive of it (tar czf NAME.tar.gz FOLDER)"));
        }
        if !meta.is_file() {
            return Err(format!("{path}: not a file"));
        }
        if meta.len() > f::DELIVERY_FILE_MAX {
            return Err(format!("{path}: a file sent is {} at most, and this one is {}", size_said(f::DELIVERY_FILE_MAX), size_said(meta.len())));
        }
        let name = Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
        read.push((path, file, meta.len(), name));
    }
    let mut put = Vec::new();
    for (path, file, size, name) in read {
        let ask = FileAsk::Send { name, size, note: note.to_owned(), pin: Some(pin.to_owned()), file: true };
        match crate::file_cmd::sent(sock, ask, &mut &file, size) {
            Ok(item) => {
                let key = item.owner.pin_file().map(|(_, key)| key.to_owned()).unwrap_or_default();
                if !json {
                    println!("pinned {} ({}) on pin {pin} as `{key}`", item.name, size_said(item.size));
                }
                put.push(item);
            }
            Err(why) => {
                if json {
                    println!("{}", serde_json::to_string_pretty(&put).unwrap_or_default());
                }
                let kept = if put.is_empty() { String::new() } else { format!(" (those before it stay on the pin: oa pin file {tree} {pin} --rm KEY takes one off)") };
                return Err(format!("{path}: {why}{kept}"));
            }
        }
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&put).unwrap_or_default());
    } else {
        println!("The person sees them on the pin in Olo Agent Armada, and saves them from there; they are kept as long as the pin has them.");
    }
    Ok(())
}

/// File `file` of project `tree` fetched into `folder`, under its name (the next free one
/// where it is taken: "report 2.md"), made new and never through a link, as the asker makes
/// any file; where it is.
fn get_one(sock: &Path, tree: &str, file: &PinFile, folder: &Path) -> Result<PathBuf, String> {
    let mut stream = UnixStream::connect(sock).map_err(|e| crate::server::connect_failed(sock, &e))?;
    let header = serde_json::to_string(&FileHeader { ask: FileAsk::Get { tree_id: tree.to_owned(), item_id: file.item_id.clone() }, user: None }).map_err(|e| e.to_string())?;
    stream.write_all(format!("{} {header}\n", f::FILES_HEADER).as_bytes()).map_err(|e| e.to_string())?;
    let mut from = BufReader::new(stream);
    let mut line = String::new();
    from.by_ref().take(f::MAX_FILES_HEADER as u64).read_line(&mut line).map_err(|e| e.to_string())?;
    let answer: FileAnswer = serde_json::from_str(&line).map_err(|_| "the daemon ended it".to_owned())?;
    if !answer.ok {
        return Err(answer.why());
    }
    if answer.size != file.size || answer.sha256.as_deref() != Some(file.sha256.as_str()) {
        return Err("the host’s copy isn’t what the pin says (its size or its SHA-256 differs)".into());
    }
    let name = f::bare_name(&file.name);
    let (path, mut out) = (1..=10_000)
        .find_map(|n| {
            let path = folder.join(f::numbered(&name, n));
            // (New, its mode as the asker's umask makes it but never runnable; never over a
            // file there, and never through a link where its name is.)
            match std::fs::OpenOptions::new().write(true).create_new(true).mode(0o666).custom_flags(libc::O_NOFOLLOW).open(&path) {
                Ok(out) => Some(Ok((path, out))),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => None,
                Err(e) => Some(Err(format!("{}: {e}", path.display()))),
            }
        })
        .unwrap_or_else(|| Err(format!("no free name for {name} in {}", folder.display())))?;
    let kept = (|| -> Result<(), String> {
        let mut hash = sha2::Sha256::new();
        let mut buf = vec![0u8; 64 * 1024];
        let mut got = 0u64;
        while got < file.size {
            let want = usize::try_from((file.size - got).min(buf.len() as u64)).unwrap_or(buf.len());
            let n = from.read(&mut buf[..want]).map_err(|e| e.to_string())?;
            if n == 0 {
                return Err(format!("the host stopped sending it ({} of {})", size_said(got), size_said(file.size)));
            }
            hash.update(&buf[..n]);
            out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            got += n as u64;
        }
        let digest: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
        if digest != file.sha256 {
            return Err("what came isn’t what the pin says (its SHA-256 differs): nothing was kept".into());
        }
        out.sync_all().map_err(|e| e.to_string())
    })();
    if let Err(why) = kept {
        drop(out);
        let _ = std::fs::remove_file(&path);
        return Err(why);
    }
    Ok(path)
}

/// `req` asked of the daemon at `sock` as this `oa`'s caller.
fn call(sock: &Path, req: Request) -> Result<RpcReply, String> {
    crate::server::unix_rpc(sock, &RpcEnvelope { id: 1, caller: crate::cli::local_caller(), request: req })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha(bytes: &[u8]) -> String {
        sha2::Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
    }

    /// A stand-in daemon at `sock` whose pins can hold files where `pin_files`: pin `docs`
    /// holds report.md (item `good`, sent as it is) and bad.md (item `bad`, sent with a
    /// byte changed). What it was asked, each line.
    fn daemon(sock: &Path, pin_files: u32, report: &'static [u8]) -> std::sync::mpsc::Receiver<String> {
        let listener = std::os::unix::net::UnixListener::bind(sock).unwrap();
        let (told, heard) = std::sync::mpsc::channel();
        let file = |key: &str, item: &str| PinFile { key: key.into(), item_id: item.into(), name: key.into(), size: report.len() as u64, sha256: sha(report), note: String::new(), at_ms: 1, by: "w".into() };
        let docs: PinInfo = serde_json::from_value(serde_json::json!({ "tree_id": "t", "name": "docs", "title": "Docs", "owner": "w", "created_at": 1, "updated_at": 1, "data_updated_at": 1, "files": [file("report.md", "good"), file("bad.md", "bad")] })).unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut line = String::new();
                if BufReader::new(&stream).read_line(&mut line).is_err() {
                    continue;
                }
                let _ = told.send(line.clone());
                let mut out = &stream;
                if let Some(header) = line.strip_prefix("FILES ") {
                    let Ok(FileHeader { ask: FileAsk::Get { item_id, .. }, .. }) = serde_json::from_str(header) else { continue };
                    let answer = FileAnswer { ok: true, size: report.len() as u64, sha256: Some(sha(report)), ..FileAnswer::default() };
                    let mut bytes = report.to_vec();
                    if item_id == "bad" {
                        bytes[0] ^= 1;
                    }
                    let _ = out.write_all(format!("{}\n", serde_json::to_string(&answer).unwrap()).as_bytes());
                    let _ = out.write_all(&bytes);
                    continue;
                }
                let Ok(env) = serde_json::from_str::<RpcEnvelope>(&line) else { continue };
                let data = match env.request {
                    Request::DaemonStatus => ResponseData::DaemonStatus(
                        serde_json::from_value(serde_json::json!({ "version": "test", "protocol_version": 1, "pid": 1, "user": "u", "home": "/var/tmp", "uptime_secs": 1, "trees": 1, "live_agents": 1, "connected_users": 0, "pin_files": pin_files })).unwrap(),
                    ),
                    Request::PinList { .. } => ResponseData::Pins(vec![docs.clone()]),
                    _ => ResponseData::Ok,
                };
                let _ = out.write_all(format!("{}\n", serde_json::to_string(&RpcReply::ok(env.id, data)).unwrap()).as_bytes());
            }
        });
        heard
    }

    /// `--get` makes its file new beside one of that name, never over it nor through a link
    /// standing at the next name, as the asker makes a file (never runnable), and keeps
    /// nothing of bytes that aren't what the pin says; a daemon older than files on pins is
    /// asked its status and sent nothing.
    #[test]
    fn a_pins_file_got_back_is_made_new_and_checked_and_an_older_daemon_is_sent_none() {
        const REPORT: &[u8] = b"#!/bin/sh\necho the report\n";
        let dir = crate::test_dir::TestDir::new("pin-file-get");
        let (folder, elsewhere) = (dir.join("here"), dir.join("elsewhere"));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(folder.join("report.md"), "mine").unwrap();
        std::os::unix::fs::symlink(elsewhere.join("taken.md"), folder.join("report 2.md")).unwrap();
        let sock = dir.join("d.sock");
        let _heard = daemon(&sock, 1, REPORT);

        run_at(&sock, "t", "docs", Asked::Get { keys: vec!["report.md".into()], out: None }, false, &folder).unwrap();
        assert_eq!(std::fs::read(folder.join("report 3.md")).unwrap(), REPORT);
        assert_eq!(std::fs::read_to_string(folder.join("report.md")).unwrap(), "mine", "a file there was replaced");
        assert!(!elsewhere.join("taken.md").exists(), "it was written through a link");
        let mode = std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(folder.join("report 3.md")).unwrap().permissions());
        assert_eq!(mode & 0o111, 0, "a file got back can be run: {mode:o}");

        let bad = run_at(&sock, "t", "docs", Asked::Get { keys: vec!["bad.md".into()], out: None }, false, &folder).unwrap_err();
        assert!(bad.contains("isn’t what the pin says"), "{bad}");
        let mut names: Vec<String> = std::fs::read_dir(&folder).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        assert_eq!(names, ["report 2.md", "report 3.md", "report.md"], "something was kept of bytes that weren't the pin's");

        let older = dir.join("older.sock");
        let heard = daemon(&older, 0, REPORT);
        std::fs::write(dir.join("a.txt"), "a").unwrap();
        let put = Asked::Put { paths: vec![dir.join("a.txt").to_string_lossy().into_owned()], note: String::new() };
        assert!(run_at(&older, "t", "docs", put, false, &folder).unwrap_err().contains("older than files on pins"));
        let asked: Vec<String> = heard.try_iter().collect();
        assert!(asked.len() == 1 && asked[0].contains("daemon_status"), "more than its status was asked: {asked:?}");
    }
}
