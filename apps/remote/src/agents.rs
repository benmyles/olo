//! What an agent asks of the windows of a program shown here from another
//! computer (`olo-screen tree`, `click --name`, `menus`, `invoke`): this
//! viewer answers on its own socket for agents, as a kit app does. For one
//! of Olo's apps it asks the app there and passes its answer back
//! ([`olo`]); its windows' surfaces are this computer's, and the app knows
//! them by numbers of its own, which each question and answer is put into
//! and back out of. For another program, `crate::show` answers with what
//! the program tells the accessibility bus there.

use std::{
    io::{BufRead as _, BufReader, Read as _, Write as _},
    os::unix::net::{UnixListener, UnixStream},
    time::Duration,
};

use olo_interface::remote::{ask_far, far_window, surface_here};
use olo_kit::commands::{Ask, FocusIn, InvokeIn, WindowTree};

/// The longest a question waits for the app there: as long as the one
/// who asks waits for any app (`olo_kit::commands`, at most a tree's).
pub const WAIT: Duration = Duration::from_millis(1900);

/// The longest question taken.
const LONGEST: u64 = 1 << 20;

/// Answers agents on this program's socket, for as long as it runs, by
/// `answered` (None: no answer, as a program that isn't a kit app gives).
pub fn serve(answered: impl Fn(Ask) -> Option<String> + Send + Sync + 'static) {
    let answered = std::sync::Arc::new(answered);
    let path = olo_protocol::far::agent_socket(std::process::id());
    let _ = std::fs::remove_file(&path);
    let listener = match UnixListener::bind(&path) {
        Ok(listener) => listener,
        Err(e) => return eprintln!("olo-remote: agents can't read its windows: {e}"),
    };
    let _ = std::thread::Builder::new().name("remote-agents".into()).spawn(move || {
        for stream in listener.incoming().flatten() {
            // (One at a time would hold the next up by a trip there and
            // back.)
            let answered = answered.clone();
            let _ = std::thread::Builder::new().name("remote-agent".into()).spawn(move || answer(&stream, &*answered));
        }
    });
}

fn answer(stream: &UnixStream, answered: &dyn Fn(Ask) -> Option<String>) {
    let _ = stream.set_read_timeout(Some(WAIT));
    let mut line = String::new();
    if BufReader::new(stream.take(LONGEST)).read_line(&mut line).is_err() {
        return;
    }
    let Ok(ask) = serde_json::from_str::<Ask>(&line) else { return };
    if let Some(answer) = answered(ask) {
        let mut stream = stream;
        let _ = stream.write_all(answer.as_bytes());
        let _ = stream.write_all(b"\n");
    }
}

/// The answer to `ask` for one of Olo's apps, from the app there where it's
/// the app's to give.
pub fn olo(ask: Ask) -> Option<String> {
    let there = |surface: u32| far_window(surface);
    let plain = |value: serde_json::Value| Some(value.to_string());
    let ask = match ask {
        Ask::MenusIn(surface) => Ask::MenusIn(there(surface)?),
        Ask::MenusWindow(surface) => match there(surface) {
            Some(far) => Ask::MenusWindow(far),
            None => return plain(serde_json::json!({ "unscoped": true })),
        },
        Ask::InvokeIn(InvokeIn { surface, command }) => Ask::InvokeIn(InvokeIn { surface: there(surface)?, command }),
        Ask::InvokeWindow(InvokeIn { surface, command }) => match there(surface) {
            Some(far) => Ask::InvokeWindow(InvokeIn { surface: far, command }),
            None => return plain(serde_json::json!({ "ok": false, "unscoped": true })),
        },
        Ask::FieldLabels(surface) => Ask::FieldLabels(there(surface)?),
        Ask::FocusIn(FocusIn { surface, node }) => Ask::FocusIn(FocusIn { surface: there(surface)?, node }),
        Ask::About(surface) => Ask::About(there(surface)?),
        Ask::Hints(surfaces) => Ask::Hints(surfaces.into_iter().filter_map(there).collect()),
        // (A file there is no path here.)
        Ask::Path(_) => return plain(serde_json::json!({ "path": null })),
        // (What's drawn here is this computer's: nothing to wait for there.)
        Ask::WindowPicture(_) => return plain(serde_json::json!({ "ready": false })),
        // (Of this computer's displays and windows, which it hasn't.)
        Ask::Move(_) => return serde_json::to_string(&olo_kit::moving::Moved::failed(olo_kit::moving::NOT_KIT)).ok(),
        Ask::LoseGpu(_) | Ask::WindowOver(_) | Ask::WindowDropped(_) => return plain(serde_json::json!({ "ok": false })),
        ask @ (Ask::Menus(_) | Ask::Invoke(_) | Ask::Tree(_) | Ask::TreeAfterInput(_) | Ask::Focus(_) | Ask::Frames(_) | Ask::Review(_) | Ask::ReviewMenus(_)) => ask,
    };
    let trees = matches!(ask, Ask::Tree(_) | Ask::Hints(_) | Ask::TreeAfterInput(_));
    let after_input = matches!(ask, Ask::TreeAfterInput(_));
    let answer = ask_far(&serde_json::to_string(&ask).ok()?, WAIT)?;
    if !trees {
        return Some(answer);
    }
    // Each window's tree, by its surface here.
    let here = |trees: Vec<WindowTree>| -> Vec<WindowTree> {
        trees
            .into_iter()
            .filter_map(|mut tree| {
                tree.surface = Some(surface_here(tree.surface?)?);
                tree.path = None;
                Some(tree)
            })
            .collect()
    };
    if after_input {
        let mut value: serde_json::Value = serde_json::from_str(&answer).ok()?;
        if let Some(trees) = value.get_mut("trees") {
            *trees = serde_json::to_value(here(serde_json::from_value(trees.take()).ok()?)).ok()?;
        }
        return Some(value.to_string());
    }
    serde_json::to_string(&here(serde_json::from_str(&answer).ok()?)).ok()
}
