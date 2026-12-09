//! The host's projects as the window shows them (ARMADA-HOST-12; Ben, 2026-12-08: "change
//! this so that it is projects list instead, and require a project being created/selected
//! before i can start lead or open terminal so everything should be in a project"). A
//! project is what the daemon and `oa` call a tree: its name is the person's, its id the
//! daemon's (`olo_armada_proto::project`).

use olo_armada_proto::TreeSummary;
use olo_armada_proto::project::{OLD_TERMINALS, OLD_TERMINALS_NAME};
use olo_kit::menu::{DetailText, DetailTone};

/// What the status line says where a terminal or a lead is asked for with no project.
pub(crate) fn no_project() -> String {
    olo_kit::words::tr("Create a project first: Project ▸ New Project…").to_owned()
}

/// What Project Folder… says at its right, disabled with Rename Project…, on a host whose
/// daemon is older than projects (it can't change one: Armada ▸ Set Up This Host Again…
/// updates it).
pub(crate) fn update_first() -> &'static str {
    olo_kit::words::tr("update the host first")
}

/// The projects shown, in the host's order. Where the host's daemon makes projects
/// (`makes_projects`), every one it lists: it has taken the empty tree of terminals away
/// already, and the "Terminals" it keeps with no agents holds what a person keeps there (a
/// Vault item, a pin, a job), to be reached here. On a daemon from before, all but that
/// tree of terminals an older app made, where it holds no agent.
pub(crate) fn shown(trees: &[TreeSummary], makes_projects: bool) -> impl Iterator<Item = &TreeSummary> {
    trees.iter().filter(move |t| makes_projects || !(t.tree_id == OLD_TERMINALS && t.total_agents == 0))
}

/// Whether `tree_id` is a project shown (as [`shown`] says, by the same daemon).
pub(crate) fn is_shown(trees: &[TreeSummary], tree_id: &str, makes_projects: bool) -> bool {
    shown(trees, makes_projects).any(|t| t.tree_id == tree_id)
}

/// A project's name as the window says it: that tree of terminals, on a daemon from before,
/// "Terminals" (as one that knows projects names it).
pub(crate) fn name(tree: &TreeSummary) -> &str {
    if tree.tree_id == OLD_TERMINALS && tree.name == OLD_TERMINALS { OLD_TERMINALS_NAME } else { &tree.name }
}

/// How many of a project's agents run, as its row in the picker's menu says it at its right
/// ("2 of 3 running"), and how many need the person, in the warning's tone.
pub(crate) fn running(tree: &TreeSummary) -> DetailText {
    let prefix = running_words(tree);
    let status = match tree.attention_count {
        0 => None,
        1 => Some((olo_kit::words::tr("1 needs you").into(), DetailTone::Warning)),
        n => Some((olo_kit::tr!("{} need you", n).into(), DetailTone::Warning)),
    };
    let prefix = if status.is_some() { format!("{prefix} · ") } else { prefix };
    DetailText { prefix: prefix.into(), status }
}

fn running_words(tree: &TreeSummary) -> String {
    match (tree.live_agents, tree.total_agents) {
        (_, 0) => olo_kit::words::tr("no agents").to_owned(),
        (0, _) => olo_kit::words::tr("none running").to_owned(),
        (live, total) if live >= total => olo_kit::tr!("{} running", live),
        (live, total) => olo_kit::tr!("{} of {} running", live, total),
    }
}

/// The picker's tip: the project's agents and its folder, in more words than its row has.
pub(crate) fn tip(tree: &TreeSummary) -> String {
    let agents = match (tree.live_agents, tree.total_agents) {
        (_, 0) => olo_kit::words::tr("No agents").to_owned(),
        (_, 1) => olo_kit::tr!("{} of 1 agent running", tree.live_agents.min(1)),
        (live, total) => olo_kit::tr!("{} of {} agents running", live.min(total), total),
    };
    olo_kit::tr!("{}, in {}. Its id, for oa: {}", agents, tree.root_cwd, tree.tree_id)
}

/// A host's daemon for the window's tests of projects, on a socket of its own.
#[cfg(test)]
pub(crate) mod test_host {
    use std::io::{BufRead, Write};
    use std::path::Path;
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    use olo_armada_proto::{DaemonStatus, Request, ResponseData, RpcEnvelope, RpcReply, TreeSummary};
    use olo_kit::{Cx, View, WindowHandle};

    pub(crate) const WAIT: Duration = Duration::from_secs(10);

    /// What the daemon answers a request with: its data, or its refusal's code and words.
    pub(crate) type Answer = Result<ResponseData, (String, String)>;

    /// The daemon on `sock`: each request answered by `answer`, and told, as asked, to what
    /// it gives back. Its line of news is kept open, with nothing on it.
    pub(crate) fn serve(sock: &Path, answer: impl Fn(&Request) -> Answer + Send + Sync + 'static) -> mpsc::Receiver<Request> {
        let listener = std::os::unix::net::UnixListener::bind(sock).unwrap();
        let (tx, asked) = mpsc::channel();
        let answer = Arc::new(answer);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (tx, answer) = (tx.clone(), answer.clone());
                std::thread::spawn(move || {
                    let mut out = stream.try_clone().unwrap();
                    for line in std::io::BufReader::new(stream).lines() {
                        let Ok(line) = line else { return };
                        let Ok(env) = serde_json::from_str::<RpcEnvelope>(&line) else { continue };
                        let reply = match answer(&env.request) {
                            Ok(data) => RpcReply::ok(env.id, data),
                            Err((code, words)) => RpcReply::err(env.id, code, words),
                        };
                        let _ = tx.send(env.request);
                        if out.write_all(format!("{}\n", serde_json::to_string(&reply).unwrap()).as_bytes()).is_err() {
                            return;
                        }
                    }
                });
            }
        });
        asked
    }

    /// The daemon's status, as one that makes projects says it (`projects`) or one from before.
    pub(crate) fn status(projects: bool) -> DaemonStatus {
        serde_json::from_value(serde_json::json!({
            "version": "test", "protocol_version": olo_armada_proto::PROTOCOL_VERSION, "pid": 1, "user": "ben", "home": "/home/ben",
            "uptime_secs": 1, "trees": 1, "live_agents": 0, "connected_users": 1, "ordered_views": true, "projects": projects
        }))
        .unwrap()
    }

    pub(crate) fn project(id: &str, name: &str, total: usize) -> TreeSummary {
        TreeSummary { tree_id: id.into(), name: name.into(), root_cwd: format!("/home/ben/src/{id}"), owner_role_handle: None, total_agents: total, live_agents: 0, attention_count: 0 }
    }

    /// `f` run on `window`'s looper, once what it changed is drawn.
    pub(crate) fn ask<V: View, R: Send + 'static>(window: &WindowHandle<V>, f: impl FnOnce(&mut V, &mut Cx<V>) -> R + Send + 'static) -> R {
        let (tx, rx) = mpsc::channel();
        window.update(move |view, cx| {
            let answer = f(view, cx);
            cx.after_flush(move |_| {
                let _ = tx.send(answer);
            });
        });
        rx.recv_timeout(WAIT).expect("the window's looper answers")
    }

    /// Whether `window` comes to show something named `words` (as agents read it), in time.
    pub(crate) fn comes_to_show<V: View>(window: &WindowHandle<V>, words: &str) -> bool {
        let until = std::time::Instant::now() + WAIT;
        while std::time::Instant::now() < until {
            ask(window, |_, _| ());
            if shows(window, words) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    /// Whether `window` shows something named `words`, or holding them as its value.
    pub(crate) fn shows<V: View>(window: &WindowHandle<V>, words: &str) -> bool {
        olo_kit::lint::nodes(window).into_iter().any(|n| n.name.as_deref() == Some(words) || n.value.as_deref() == Some(words))
    }

    /// `key` pressed in `window` ("enter", "escape"), as a person presses it, and what it
    /// did drawn.
    pub(crate) fn press_key<V: View>(window: &WindowHandle<V>, key: &'static str) {
        ask(window, move |_, cx| cx.headless_key(key)).recv_timeout(WAIT).expect("the display thread takes the key");
        ask(window, |_, _| ());
    }

    /// The buttons in `window`'s alert titled `title` (as agents read it), left to right, as
    /// drawn: each's name and where it is.
    pub(crate) fn alert_buttons<V: View>(window: &WindowHandle<V>, title: &str) -> Vec<olo_kit_base::commands::UiNode> {
        ask(window, |_, _| ());
        let nodes = olo_kit::lint::nodes(window);
        let Some(alert) = nodes.iter().find(|n| n.role == "Alert" && n.name.as_deref() == Some(title)) else {
            panic!("no alert “{title}”: {:?}", nodes.iter().filter(|n| n.role == "Alert").map(|n| n.name.clone()).collect::<Vec<_>>())
        };
        let inside = |n: &&olo_kit_base::commands::UiNode| n.x >= alert.x && n.x + n.width <= alert.x + alert.width + 0.5 && n.y >= alert.y && n.y + n.height <= alert.y + alert.height + 0.5;
        let mut buttons: Vec<_> = nodes.iter().filter(|n| n.role == "Button").filter(inside).cloned().collect();
        buttons.sort_by(|a, b| a.x.total_cmp(&b.x));
        buttons
    }

    /// The names of `window`'s alert `title`'s buttons, left to right.
    pub(crate) fn alert_says<V: View>(window: &WindowHandle<V>, title: &str) -> Vec<String> {
        alert_buttons(window, title).into_iter().filter_map(|n| n.name).collect()
    }

    /// The requests asked by now, past those `asked` held.
    pub(crate) fn drained(asked: &mpsc::Receiver<Request>) -> Vec<Request> {
        std::thread::sleep(Duration::from_millis(100));
        asked.try_iter().collect()
    }
}
