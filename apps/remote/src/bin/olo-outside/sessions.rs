//! The sessions there are here: listed, closed, and cleared away once
//! they've ended.

use std::{
    ffi::OsStr,
    fs,
    io::{BufRead as _, ErrorKind, Read as _, Write as _},
    net::Shutdown,
    os::unix::net::UnixStream,
    path::Path,
    time::{Duration, Instant},
};

use olo_interface::remote::Standing;
use olo_remote::sessions::{Answer, Ask, Running};

use crate::{CLOSE, STANDING, YES, named};

/// How long a program may take to end, asked to close: past it, it's asking
/// the person something.
const ENDS: Duration = Duration::from_secs(4);
/// How long what an ended program said is kept.
const KEPT: Duration = Duration::from_secs(7 * 24 * 3600);

/// Answers what comes on standard input, until it ends.
pub fn serve(folder: &Path) -> anyhow::Result<()> {
    for line in std::io::stdin().lock().lines() {
        let answer = match serde_json::from_str(&line?)? {
            Ask::List => Answer::List(list(folder)),
            Ask::Close(session) => Answer::Closed(close(&folder.join(format!("{}.sock", named(&session))))),
        };
        let mut out = std::io::stdout().lock();
        writeln!(out, "{}", serde_json::to_string(&answer)?)?;
        out.flush()?;
    }
    Ok(())
}

/// Says so if `mine` isn't the only session, and nobody shows another: what
/// is in it may be forgotten.
pub fn tell_of_others(folder: &Path, mine: &str) {
    let left: Vec<String> = list(folder).into_iter().filter(|r| !r.shown && r.session != mine).map(|r| r.called()).collect();
    if !left.is_empty() {
        eprintln!("Still running there, shown nowhere: {}. To reopen or close what was left, run olo-remote with the host alone.", left.join("; "));
    }
}

/// Those running, the last one left first; what's left of others is cleared
/// away.
pub fn list(folder: &Path) -> Vec<Running> {
    let Ok(files) = fs::read_dir(folder) else { return Vec::new() };
    let mut asked = Vec::new();
    for at in files.flatten().map(|f| f.path()) {
        let older = |than| fs::metadata(&at).and_then(|m| m.modified()).is_ok_and(|m| m.elapsed().is_ok_and(|e| e > than));
        match at.extension().and_then(OsStr::to_str) {
            Some("sock") => match UnixStream::connect(&at) {
                // (Each by itself: one whose line has gone takes a while to
                // know it.)
                Ok(to) => asked.push(std::thread::spawn(move || standing(to, &at))),
                Err(e) if e.kind() == ErrorKind::ConnectionRefused && older(Duration::from_secs(60)) => {
                    let _ = fs::remove_file(&at);
                    let _ = fs::remove_file(at.with_extension("way"));
                }
                Err(_) => {}
            },
            Some("log") if !at.with_extension("sock").exists() && older(KEPT) => drop(fs::remove_file(&at)),
            _ => {}
        }
    }
    let mut all: Vec<Running> = asked.into_iter().filter_map(|a| a.join().ok().flatten()).collect();
    all.sort_by(|a, b| (a.left, &a.session).cmp(&(b.left, &b.session)));
    all
}

fn standing(mut to: UnixStream, at: &Path) -> Option<Running> {
    let session = at.file_stem()?.to_str()?.to_owned();
    to.set_read_timeout(Some(Duration::from_secs(10))).ok()?;
    to.write_all(&[STANDING]).ok()?;
    let _ = to.shutdown(Shutdown::Write);
    let mut said = Vec::new();
    to.read_to_end(&mut said).ok()?;
    // (One of an older build says nothing of itself, and is still there.)
    let Standing { titles, shown, left } = serde_json::from_slice(&said).unwrap_or_default();
    let program = session.rsplit_once('-').map_or(&*session, |(program, _)| program).to_owned();
    Some(Running { session, program, titles, shown, left })
}

/// Asks a session to close: whether it has.
fn close(at: &Path) -> bool {
    let Ok(mut to) = UnixStream::connect(at) else { return true };
    let mut answer = [0];
    let heard = to.write_all(&[CLOSE]).and_then(|()| to.read_exact(&mut answer));
    if heard.is_ok() && answer[0] != YES {
        return false;
    }
    let until = Instant::now() + ENDS;
    while Instant::now() < until {
        if UnixStream::connect(at).is_err() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}
