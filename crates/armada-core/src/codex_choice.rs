//! A Codex list can take its shortcut immediately. Return after that
//! shortcut would accept whatever Codex draws next.

use super::{ArmadaEngine, PersonsDialog, StoredAgent, codex_wait::key};
use olo_armada_proto::{AgentState, CliKind, new_id};
use olo_armada_pty::{InputScreen, PtySession};
use std::time::{Duration, Instant};

/// One budget for all the moves of an answer. A lost redraw leaves the
/// dialog open for the person at the terminal.
const CODEX_CHOICE_REDRAW: Duration = Duration::from_secs(2);
const CHANGED: &str = "Codex changed the list or someone typed. Check the current choices in the terminal.";
const UNCLEAR: &str = "I can't read one complete Codex list with a marked choice. Answer in the terminal.";

/// The printed numbers matter. Disabled entries can have no shortcut,
/// and a scrolled list can start at a number other than one.
#[derive(Clone, Debug)]
pub(super) struct Standing {
    terminal: String,
    id: String,
    contents: String,
    taken: bool,
}

fn contents(screen: &str) -> String {
    screen.lines().map(|line| {
        let line = line.trim();
        line.strip_prefix("› ").unwrap_or(line)
    }).collect::<Vec<_>>().join("\n").trim().to_owned()
}

impl ArmadaEngine {
    pub(super) fn observe_codex_question(&self, sess: &PtySession, screen: &str, state: &mut AgentState, previous: &AgentState) {
        let AgentState::WaitingQuestion(q) = state else { return };
        if q.dialog.is_some() {
            return;
        }
        let body = contents(screen);
        self.with_run(&(sess.tree_id.clone(), sess.handle.clone()), |run| {
            if let Some(old) = &run.codex_question
                && matches!(previous, AgentState::WaitingQuestion(prev) if prev.question_id == old.id)
                && old.terminal == sess.pty_id && old.contents == body
            {
                q.question_id.clone_from(&old.id);
                return;
            }
            q.question_id = new_id();
            run.codex_question = Some(Standing { terminal: sess.pty_id.clone(), id: q.question_id.clone(), contents: body, taken: false });
        });
    }

    fn check_codex_keys(&self, ag: &StoredAgent) -> Result<(), &'static str> {
        if ag.lineage.started_with.as_ref().is_some_and(|s| s.codex_default_keys && !s.entry_changed)
            && crate::harness::codex_has_default_picker_keys(&ag.manifest, &self.store_of(&ag.manifest).codex, None)
        {
            Ok(())
        } else {
            Err("I can't verify the default Codex keys for this run. Answer in the terminal.")
        }
    }

    pub(super) fn answer_codex(&self, ag: &StoredAgent, id: &str, answer: &str) -> Result<(), &'static str> {
        let m = &ag.manifest;
        let sess = self.ptys.get(&m.tree_id, &m.handle).ok_or("The Codex terminal closed. Check the current run.")?;
        self.check_codex_keys(ag)?;
        let input = sess.input_screen().ok_or(UNCLEAR)?;
        if PersonsDialog::on_screen(CliKind::Codex, &input.text).is_some() {
            return Err("Codex needs a person at the terminal. Answer there.");
        }
        let body = contents(&input.text);
        let run_key = (m.tree_id.clone(), m.handle.clone());
        let claimed = self.with_run(&run_key, |run| {
            let Some(q) = &mut run.codex_question else { return false };
            if q.terminal != sess.pty_id || q.id != id || q.contents != body || q.taken {
                return false;
            }
            q.taken = true;
            true
        });
        if !claimed {
            return Err(CHANGED);
        }
        let result = choose(&sess, input, answer.trim());
        if result.is_err() {
            self.with_run(&run_key, |run| {
                if let Some(q) = &mut run.codex_question && q.id == id {
                    q.taken = false;
                }
            });
        }
        result
    }
}

struct List<'a> {
    labels: Vec<&'a str>,
    marked: usize,
    confirm: bool,
}

impl<'a> List<'a> {
    fn read(screen: &'a str) -> Result<Self, &'static str> {
        let mut labels = Vec::new();
        let mut mark = None;
        let mut footer = "";
        let mut header = "";
        for line in screen.lines().map(str::trim).filter(|s| !s.is_empty()) {
            footer = line;
            let selected = line.strip_prefix("› ");
            let row = selected.unwrap_or(line);
            if let Some((number, text)) = row.split_once(". ")
                && let Ok(n) = number.parse::<usize>()
            {
                if n != labels.len() + 1 || text.trim().is_empty() {
                    return Err(UNCLEAR);
                }
                if selected.is_some() && mark.replace(labels.len()).is_some() {
                    return Err(UNCLEAR);
                }
                labels.push(text.trim());
            } else if selected.is_some() || line == "↓" || line == "↑" {
                return Err(UNCLEAR);
            } else if labels.is_empty() && header.is_empty() {
                header = line;
            }
        }
        let marked = mark.ok_or(UNCLEAR)?;
        // Only the list surfaces with known shortcuts. In particular,
        // search and text editors may take digits as input.
        let standard = matches!(footer,
            "enter select · esc back" | "enter open · esc back" | "enter toggle · esc back"
            | "enter details · esc back" | "enter details · space set default · esc back"
            | "tab / ↑ ↓ move · enter select · esc close"
            | "enter continue · esc use session · ⌃c quit" | "enter continue · esc cancel"
            | "enter/esc confirm · ⌃c quit" | "Press enter to confirm or esc to cancel")
            || (header.starts_with("Field ") && footer.starts_with("enter to submit | "))
            || (header == "Plugins" && footer == "esc close");
        if !standard || header.is_empty() {
            return Err(UNCLEAR);
        }
        let confirm = header == "TUI mode for next launch" || header == "Chat paused as a precaution"
            || labels.iter().any(|s| s.starts_with("Delete") || s.starts_with("Replace preset ") || s.starts_with("Save preset "));
        Ok(Self { labels, marked, confirm })
    }

    fn row(&self, answer: &str) -> Result<usize, &'static str> {
        let mut found = self.labels.iter().enumerate().filter(|(i, text)| {
            answer == (i + 1).to_string() || answer == **text || text.split_once("  ").is_some_and(|(label, _)| label == answer)
        });
        if let Some((at, _)) = found.next() && found.next().is_none() {
            return Ok(at);
        }
        Err("That answer doesn't name one visible Codex choice. Give its printed number or answer in the terminal.")
    }
}

fn press(sess: &PtySession, input: &InputScreen, name: &str, text: &str) -> Result<(), &'static str> {
    match sess.write_seen_key(&key(name, text), input.stamp) {
        Ok(true) => Ok(()),
        Ok(false) => Err(CHANGED),
        Err(_) => Err("The Codex terminal didn't take the key. Check the current screen."),
    }
}

fn choose(sess: &PtySession, mut input: InputScreen, answer: &str) -> Result<(), &'static str> {
    let list = List::read(&input.text)?;
    let target = list.row(answer)?;
    if !list.confirm && target < 9 {
        let digit = (target + 1).to_string();
        return press(sess, &input, &digit, &digit);
    }
    let mut at = list.marked;
    let body = contents(&input.text);
    let deadline = Instant::now() + CODEX_CHOICE_REDRAW;
    let (tx, events) = std::sync::mpsc::channel();
    sess.subscribe(tx);
    while at != target {
        let down = at < target;
        press(sess, &input, if down { "down" } else { "up" }, "")?;
        let next = if down { at + 1 } else { at - 1 };
        loop {
            let left = deadline.checked_duration_since(Instant::now()).ok_or(CHANGED)?;
            events.recv_timeout(left).map_err(|_| "Codex didn't show the next selection. Check the mark in the terminal.")?;
            let now = sess.input_screen().ok_or(CHANGED)?;
            if now.stamp.human_input != input.stamp.human_input || contents(&now.text) != body {
                return Err(CHANGED);
            }
            let marked = List::read(&now.text)?.marked;
            if marked == next {
                at = next;
                input = now;
                break;
            }
            if marked != at {
                return Err(CHANGED);
            }
        }
    }
    press(sess, &input, "enter", "")
}
