//! `oa prune TREE HANDLE [--yes]`: an agent and all the host keeps of it removed, for good
//! (D4). What goes is said first, as the daemon lists it ([`Request::AgentPruneWhat`]); at a
//! terminal a person is then asked, `--yes` answering for them; with no terminal (an agent's
//! shell, a script) it goes on, the list printed first as its record. With `--json` nothing
//! is asked: the list alone without `--yes` (a person would be asked blind, and a script
//! must not wait on a question). A daemon from before the list prunes only with `--yes`,
//! said to remove less.

use std::io::{BufRead as _, IsTerminal as _, Write as _};
use std::path::Path;

use olo_armada_core::jobs::plain;
use olo_armada_proto::files::size_said;
use olo_armada_proto::{PruneList, Request, ResponseData, RpcEnvelope, RpcReply};

const USAGE: &str = "oa prune TREE HANDLE [--yes] [--json]";

/// `oa prune`, run (`args` after `prune`): the exit code.
pub fn run(args: &[String], json: bool) -> i32 {
    match crate::server::client_socket_path() {
        Ok(sock) => run_at(&sock, args, json, asks()),
        Err(why) => {
            eprintln!("error: {why}");
            2
        }
    }
}

/// Whether a person is there to be asked: the question goes to the terminal's errors and the
/// answer comes from its input. (Either one taken by a program, it is no person's.)
fn asks() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

/// [`run`] on the daemon at `sock`, a person asked where `ask`.
pub fn run_at(sock: &Path, args: &[String], json: bool, ask: bool) -> i32 {
    let mut words = Vec::new();
    let mut yes = false;
    for a in args {
        match a.as_str() {
            "--yes" | "-y" => yes = true,
            flag if flag.starts_with('-') => {
                eprintln!("error: `oa prune` doesn't take {flag}: {USAGE}");
                return 2;
            }
            word => words.push(word),
        }
    }
    let [tree, handle] = words[..] else {
        eprintln!("usage: {USAGE}");
        return 2;
    };
    let caller = crate::cli::local_caller();
    let call = |request| crate::server::unix_rpc(sock, &RpcEnvelope { id: 1, caller: caller.clone(), request });
    let list = match call(Request::AgentPruneWhat { tree_id: tree.into(), handle: handle.into() }) {
        Ok(RpcReply { ok: true, data: Some(ResponseData::PruneWhat(list)), .. }) => Some(list),
        // (A daemon from before the list can't read its ask.)
        Ok(r) if !r.ok && r.error_code.as_deref() == Some("invalid_json") && r.error.as_deref().is_some_and(|e| e.contains("unknown variant")) => None,
        Ok(r) => return failed(&r, json),
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    match &list {
        Some(list) => {
            if !json {
                print_list(tree, handle, list);
            }
            let not = list.refused.clone().or_else(|| {
                (json && !yes).then(|| format!("with --json nothing is asked: only `oa prune {tree} {handle} --json --yes` prunes, the list above its record"))
            });
            if let Some(why) = not {
                if json {
                    println!("{}", serde_json::to_string_pretty(&serde_json::json!({ "list": list, "pruned": null })).unwrap_or_default());
                }
                eprintln!("error: not pruned: {}", one_line(&why));
                return 1;
            }
        }
        None => {
            eprintln!(
                "this host's olo-armadad is older than this `oa prune`: it doesn't say what a prune removes, and it removes less than a newer one, which removes all the host keeps of the agent (its screens' state, its jobs' logs and records among it)"
            );
            if !yes {
                eprintln!("error: not pruned: with this daemon only `oa prune {tree} {handle} --yes` prunes (or update it: the app's \"Daemon update ready\")");
                return 1;
            }
        }
    }
    if list.is_some() && !yes && ask && !asked_yes() {
        eprintln!("Nothing was removed.");
        return 1;
    }
    // (The agent its list named: one made since in its name, whose list nobody read, is
    // refused, `another_agent`. An older daemon's list names none, and it prunes by name.)
    let agent_id = list.as_ref().and_then(|list| list.agent_id.clone());
    let reply = match call(Request::AgentPrune { tree_id: tree.into(), handle: handle.into(), agent_id }) {
        Ok(reply) => reply,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&serde_json::json!({ "list": list, "pruned": reply })).unwrap_or_default());
        return if reply.ok { 0 } else { 1 };
    }
    if !reply.ok {
        return failed(&reply, false);
    }
    println!("Pruned {tree}/{handle}.");
    0
}

/// A refusal said: the exit code.
fn failed(reply: &RpcReply, json: bool) -> i32 {
    if json {
        println!("{}", serde_json::to_string_pretty(reply).unwrap_or_default());
    } else {
        eprintln!("error ({}): {}", one_line(reply.error_code.as_deref().unwrap_or("error")), one_line(reply.error.as_deref().unwrap_or("unknown error")));
    }
    1
}

/// `text` as one line a terminal shows as it is: its escapes and control characters dropped
/// ([`plain`]), a line end or a tab a space. Every string the list prints is so: some are
/// not the daemon's own words (its working folder's path, its jobs' names), and the list
/// ends in a question a person answers.
fn one_line(text: &str) -> String {
    plain(text).replace(['\n', '\t'], " ")
}

/// The person asked, on the terminal: whether they said yes.
fn asked_yes() -> bool {
    eprint!("Remove it all, for good? [y/N] ");
    let _ = std::io::stderr().flush();
    let mut said = String::new();
    if std::io::stdin().lock().read_line(&mut said).is_err() {
        return false;
    }
    matches!(said.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// What goes and what stays, as a person reads it.
fn print_list(tree: &str, handle: &str, list: &PruneList) {
    let size = |part: &olo_armada_proto::PrunePart| {
        part.bytes.map(|b| format!("{}{}", if part.at_least { "at least " } else { "" }, size_said(b))).unwrap_or_default()
    };
    println!("Pruning {tree}/{handle} removes, for good:");
    for part in &list.goes {
        let (what, held) = (one_line(&part.what), size(part));
        let held = if held.is_empty() { String::new() } else { format!(", {held}") };
        match (&part.path, part.within) {
            (_, true) => println!("    {what}{held}"),
            (Some(path), false) => println!("  {what}{held}: {}", one_line(path)),
            (None, false) => println!("  {what}"),
        }
    }
    println!("It leaves:");
    for stays in &list.stays {
        println!("  {}", one_line(stays));
    }
}
