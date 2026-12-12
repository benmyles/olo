//! A Codex list can take its shortcut immediately. Return after that
//! shortcut would accept whatever Codex draws next.

use super::{ArmadaEngine, PersonsDialog, StoredAgent, codex_wait::key};
use olo_armada_proto::{AgentState, CliKind, new_id};
use olo_armada_pty::{InputScreen, PtySession};
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// One budget for all the moves of an answer. A lost redraw leaves the
/// dialog open for the person at the terminal.
const CODEX_CHOICE_REDRAW: Duration = Duration::from_secs(2);
const CHANGED: &str = "The Codex screen or its input changed. Check the choices in the agent's terminal.";
const UNCLEAR: &str = "Armada can't read a complete Codex list with one marked choice. Answer in the agent's terminal.";

/// The printed numbers matter. Disabled entries can have no shortcut,
/// and a scrolled list can start at a number other than one.
#[derive(Clone, Debug)]
pub(super) struct Standing {
    terminal: String,
    id: String,
    contents: String,
    taken: bool,
}

/// Look up from the foot to the first numbered choice and its own
/// title. Stop at the preceding block. An earlier turn can quote a
/// complete list, and its running time can change on every draw.
fn block(screen: &str) -> Option<&str> {
    let mut above = screen.trim_end();
    let mut found_first = false;
    let mut gap = 0;
    while !above.is_empty() {
        let (before, line) = above.rsplit_once('\n').unwrap_or(("", above));
        let text = line.trim();
        if !found_first {
            found_first = text.strip_prefix("› ").unwrap_or(text).starts_with("1. ");
        } else if text.is_empty() {
            gap += 1;
            if gap > 2 {
                return None;
            }
        } else {
            if title(text) {
                return Some(&screen[above.len() - line.len()..]);
            }
            if text.starts_with(['›', '•', '─']) || text.split_once(". ").is_some_and(|(n, _)| n.parse::<usize>().is_ok()) {
                return None;
            }
            gap = 0;
        }
        above = before;
    }
    None
}

fn title(text: &str) -> bool {
    matches!(text,
        "Skills" | "Select Model and Effort" | "TUI mode for next launch" | "Chat paused as a precaution"
        | "This conversation is archived" | "Choose an import source" | "Working directory · resume"
        | "Working directory · fork" | "Action required" | "Finish in Browser" | "Could not archive task"
        | "Implement this plan?" | "How was this?" | "Update Model Permissions" | "Usage limit resets"
        | "Usage" | "Plugins" | "Model providers" | "Voice settings" | "Notify when" | "Export conversation"
        | "Edit Shortcut" | "Turn on Daybreak for your next request?" | "Right-click paste" | "Effects"
        | "Select a status line provider" | "Select voice" | "Start preset from current settings" | "Subagents"
        | "Worktrees" | "Where should the forked conversation run?" | "Unable to complete action" | "Copy to clipboard"
    ) || text.starts_with("Field ") || text.starts_with("Worktree: ") || text.starts_with("Codex just got an upgrade.")
        || text.ends_with("needs your approval.")
        || ["Replace preset ", "Delete preset ", "Save preset "].iter().any(|s| text.starts_with(s) && text.ends_with('?'))
}

fn contents(screen: &str) -> String {
    screen.lines().map(|line| {
        let line = line.trim();
        line.strip_prefix("› ").unwrap_or(line)
    }).collect::<Vec<_>>().join("\n").trim().to_owned()
}

impl ArmadaEngine {
    pub(super) fn observe_codex_question(&self, sess: &PtySession, screen: &str, state: &mut AgentState, previous: &AgentState) {
        let (AgentState::WaitingQuestion(q) | AgentState::QueuedQuestion(q)) = state else { return };
        if q.dialog.is_some() {
            return;
        }
        let body = if q.queued {
            if let Some(open) = editor(screen).filter(|s| !s.trim_start().starts_with("? ")) {
                q.options = crate::harness::extract_numbered_options(open);
            }
            queued_contents(screen).unwrap_or_default()
        } else {
            let list = block(screen);
            q.options = list.map(crate::harness::extract_numbered_options).unwrap_or_default();
            list.map(contents).unwrap_or_default()
        };
        self.with_run(&(sess.tree_id.clone(), sess.handle.clone()), |run| {
            if let Some(old) = &run.codex_question
                && matches!(previous, AgentState::WaitingQuestion(prev) | AgentState::QueuedQuestion(prev) if prev.question_id == old.id)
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
        // Earlier daemons kept no verdict. Check those runs against
        // today's settings too. A keymap removed since such a run
        // started goes unseen until its next start records the keys.
        if ag.lineage.started_with.as_ref().is_some_and(|start| start.codex_default_keys == Some(false) || start.entry_changed) {
            return Err("Armada couldn't verify the default Codex keys at startup or the entry changed. Answer in the agent's terminal.");
        }
        let home = self.store_of(&ag.manifest).codex;
        let account = crate::harness::CodexAccount::of(&home);
        if matches!(account, crate::harness::CodexAccount::Unreadable(_)) {
            return Err("Armada can't read Codex's settings. Answer in the agent's terminal, or fix the settings and restart the agent.");
        }
        if !crate::harness::codex_has_default_picker_keys(&ag.manifest, &home, Some(&account)) {
            return Err("Armada can't verify the default Codex keys for this run. Answer in the agent's terminal.");
        }
        Ok(())
    }

    pub(super) fn answer_codex(&self, ag: &StoredAgent, id: &str, answer: &str) -> Result<(), &'static str> {
        let m = &ag.manifest;
        let sess = self.ptys.get(&m.tree_id, &m.handle).ok_or("The Codex terminal closed. Check the current run.")?;
        self.check_codex_keys(ag)?;
        let input = sess.input_screen().ok_or(UNCLEAR)?;
        if PersonsDialog::on_screen(CliKind::Codex, &input.text).is_some() {
            return Err("Codex needs a person at the terminal. Answer there.");
        }
        let queued = matches!(ag.state, AgentState::QueuedQuestion(_));
        let body = if queued {
            queued_contents(&input.text).ok_or(CHANGED)?
        } else {
            contents(block(&input.text).ok_or(UNCLEAR)?)
        };
        let run_key = (m.tree_id.clone(), m.handle.clone());
        self.with_run(&run_key, |run| {
            let Some(q) = &mut run.codex_question else {
                return Err("This run has no recorded question. Check the agent's terminal.");
            };
            if q.terminal != sess.pty_id {
                return Err("The agent has a new terminal. Check its current question there.");
            }
            if q.id != id {
                return Err("This question has ended. Read the current question in the agent's terminal.");
            }
            if q.contents != body {
                return Err("The Codex list changed. Check the choices in the agent's terminal.");
            }
            if q.taken || run.codex_answering {
                return Err("Armada already took an answer to this question. Check the agent's terminal.");
            }
            q.taken = true;
            run.codex_answering = true;
            Ok(())
        })?;
        let result = if queued { answer_queue(&sess, input, answer.trim()) } else { choose(&sess, input, answer.trim()) };
        self.with_run(&run_key, |run| {
            run.codex_answering = false;
            if result.is_err() && let Some(q) = &mut run.codex_question && q.id == id {
                q.taken = false;
            }
        });
        result
    }
}

/// Start below messages listed above the question. The shared reader
/// checks the queue heading and the editor's own footer before this.
fn editor(screen: &str) -> Option<&str> {
    // The heading can itself occur in a queued message. Only a line
    // of its own at the left margin begins a queue.
    const HEAD: &str = "\n• Queued follow-up inputs\n";
    let mut below = screen.rsplit_once(HEAD).map(|(_, rest)| rest).or_else(|| screen.strip_prefix(&HEAD[1..]))?;
    while let Some((row, rest)) = below.split_once('\n') {
        if !row.trim().is_empty() && !row.starts_with("  ↳") && !row.starts_with("    ") {
            return Some(below.trim_end());
        }
        below = rest;
    }
    None
}

fn queued_contents(screen: &str) -> Option<String> {
    let asked = olo_agent_screen::codex_questions(screen)?;
    if asked.open.is_some() {
        Some(contents(editor(screen)?))
    } else {
        // The countdown beside the question count changes each second.
        Some(asked.describe())
    }
}

fn answer_queue(sess: &PtySession, mut input: InputScreen, answer: &str) -> Result<(), &'static str> {
    let asked = olo_agent_screen::codex_questions(&input.text).ok_or(CHANGED)?;
    let deadline = Instant::now() + CODEX_CHOICE_REDRAW;
    let (tx, events) = std::sync::mpsc::channel();
    sess.subscribe(tx);
    let redraw = |before: &InputScreen| {
        let left = deadline.checked_duration_since(Instant::now()).ok_or(CHANGED)?;
        events.recv_timeout(left).map_err(|_| "Codex didn't redraw its question. Check the agent's terminal.")?;
        let now = sess.input_screen().ok_or(CHANGED)?;
        if now.stamp.human_input != before.stamp.human_input {
            return Err(CHANGED);
        }
        Ok(now)
    };
    if asked.open.is_none() {
        if !matches!(asked.key.as_deref(), Some("shift+←" | "⇧←")) {
            return Err("Codex shows another key for its queue. Answer in the agent's terminal.");
        }
        let mut open = key("left", "");
        open.shift = true;
        if !sess.write_seen_key(&open, input.stamp).unwrap_or(false) {
            return Err(CHANGED);
        }
        loop {
            let now = redraw(&input)?;
            let next = olo_agent_screen::codex_questions(&now.text).ok_or(CHANGED)?;
            if next.waiting != asked.waiting {
                return Err(CHANGED);
            }
            if next.open.is_some() {
                input = now;
                break;
            }
        }
    }
    let open = olo_agent_screen::codex_questions(&input.text).ok_or(CHANGED)?;
    let body = editor(&input.text).ok_or(CHANGED)?;
    if !body.lines().rev().take(2).any(|line| line.trim_start().starts_with("enter submit")) {
        return Err(UNCLEAR);
    }
    if body.lines().any(|line| line.starts_with("  › ")) {
        let list = List::rows(body, true)?;
        let target = list.row(answer)?;
        // The last shortcut opens Other. While editing it, a digit
        // goes into that field instead of choosing a numbered answer.
        let other = list.labels.len() - 1;
        if !matches!(list.labels[other], "Other" | "Other (write an answer)") || target == other || list.marked == other || target >= 9 {
            return Err("Codex needs a written answer or shows only part of the choices. Answer in the agent's terminal.");
        }
        let digit = (target + 1).to_string();
        return press(sess, &input, &digit, &digit);
    }

    // The composer must own the keyboard both before the paste and
    // after it. Never submit a replaced question or a person's draft.
    const FIELD: &str = "  Type your answer";
    let Some((2, row)) = input.cursor else { return Err(UNCLEAR) };
    if input.text.lines().nth(usize::from(row)) != Some(FIELD)
        || !body.contains("\n\n  Type your answer\n\n  enter submit")
        || !sess.input_modes().2 || answer.is_empty() || answer.chars().any(char::is_control)
    {
        return Err("Codex doesn't show an empty text field for this answer. Answer in the agent's terminal.");
    }
    // Codex 0.177.1 leaves two cells on each side. A full line puts
    // the cursor on another row. Its editor measures each grapheme
    // and counts the two halfwidth kana marks as a cell each.
    let cells = answer.graphemes(true).map(UnicodeWidthStr::width).sum::<usize>()
        + answer.matches(['\u{ff9e}', '\u{ff9f}']).count();
    if cells >= usize::from(input.cols.saturating_sub(4)) || answer.contains(['\u{2028}', '\u{2029}']) {
        return Err("This answer won't fit on one line in Codex. Ask a person to answer in the agent's terminal.");
    }
    const DRAFT: &str = "Armada couldn't verify the answer. Check the agent's terminal for an unsent draft before trying again.";
    let expected = body.replace(FIELD, &format!("  {answer}"));
    if !sess.paste_seen(answer, input.stamp).map_err(|_| DRAFT)? {
        return Err(CHANGED);
    }
    loop {
        let now = redraw(&input).map_err(|_| DRAFT)?;
        let current = editor(&now.text).ok_or(DRAFT)?;
        if current == body {
            continue;
        }
        if current != expected || !matches!(now.cursor, Some((x, y)) if y == row && x > 2)
            || olo_agent_screen::codex_questions(&now.text).as_ref() != Some(&open)
        {
            return Err(DRAFT);
        }
        return press(sess, &now, "enter", "").map_err(|_| DRAFT);
    }
}

struct List<'a> {
    labels: Vec<&'a str>,
    marked: usize,
    confirm: bool,
}

impl<'a> List<'a> {
    fn read(screen: &'a str) -> Result<Self, &'static str> {
        Self::rows(block(screen).ok_or(UNCLEAR)?, false)
    }

    fn rows(screen: &'a str, queued: bool) -> Result<Self, &'static str> {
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
        // Codex 0.177.1. A new footer leaves the list for a person.
        // Search and text editors can take the same digits as input.
        let standard = queued || matches!(footer,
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

fn choose(sess: &PtySession, input: InputScreen, answer: &str) -> Result<(), &'static str> {
    let list = List::read(&input.text)?;
    let target = list.row(answer)?;
    if !list.confirm && target < 9 {
        let digit = (target + 1).to_string();
        return press(sess, &input, &digit, &digit);
    }
    confirm(sess, input, target, block, |text| Ok(List::read(text)?.marked))
}

fn confirm(sess: &PtySession, mut input: InputScreen, target: usize, area: fn(&str) -> Option<&str>, mark: impl Fn(&str) -> Result<usize, &'static str>) -> Result<(), &'static str> {
    let mut at = mark(&input.text)?;
    let body = contents(area(&input.text).ok_or(UNCLEAR)?);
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
            if now.stamp.human_input != input.stamp.human_input || contents(area(&now.text).ok_or(CHANGED)?) != body {
                return Err(CHANGED);
            }
            let marked = mark(&now.text)?;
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

impl ArmadaEngine {
    /// Manual approval, Auto Approve and a matching allow rule all press
    /// the same key. A hook can supply a command, never a shortcut.
    pub(super) fn press_approval(&self, ag: &StoredAgent, sess: &PtySession, asked: &olo_armada_proto::ApprovalBox, choice: usize) -> Result<(), &'static str> {
        if ag.manifest.cli != CliKind::Codex {
            return sess.write_input(format!("{choice}\r").into_bytes()).map_err(|_| "The terminal didn't take the answer.");
        }
        self.check_codex_keys(ag)?;
        let input = sess.input_screen().ok_or(UNCLEAR)?;
        if PersonsDialog::on_screen(CliKind::Codex, &input.text).is_some() {
            return Err("Codex needs a person at the terminal. Answer there.");
        }
        let prompt = olo_agent_screen::parse_approval(olo_agent_screen::Agent::Codex, &input.text).ok_or(CHANGED)?;
        if asked.screen_key != format!("{:016x}", prompt.key) {
            return Err(CHANGED);
        }
        if prompt.choices.len() != asked.choices.len()
            || prompt.choices.iter().zip(&asked.choices).any(|(live, saved)| live.number.map(|n| n as usize) != Some(saved.index) || live.label != saved.label)
            || prompt.choices.iter().filter(|c| c.selected).count() != 1
            || !(1..=9).contains(&choice)
            || prompt.choices.iter().filter(|c| c.number.map(|n| n as usize) == Some(choice)).count() != 1
        {
            return Err("Codex doesn't show an unambiguous shortcut for this approval. Answer in the terminal.");
        }
        let run_key = (sess.tree_id.clone(), sess.handle.clone());
        if !self.with_run(&run_key, |run| {
            if run.codex_approval.as_ref() == Some(&asked.approval_id) {
                return false;
            }
            run.codex_approval = Some(asked.approval_id.clone());
            true
        }) {
            return Err("Armada already sent an answer to this Codex box. Check the terminal.");
        }
        let digit = choice.to_string();
        let result = press(sess, &input, &digit, &digit);
        if result.is_err() {
            self.with_run(&run_key, |run| {
                if run.codex_approval.as_ref() == Some(&asked.approval_id) {
                    run.codex_approval = None;
                }
            });
        }
        result
    }
}

// Codex binds Up, Down and Return itself on the trust screen. Its 1
// only highlights Trust and its 2 quits without waiting for Return.
pub(super) fn confirm_trust(sess: &PtySession, asked: &olo_armada_proto::ApprovalBox, at: usize) -> Result<(), &'static str> {
    let input = sess.input_screen().ok_or(UNCLEAR)?;
    confirm(sess, input, at, |text| Some(text), |text| {
        let trust = olo_agent_screen::parse_folder_trust_for(olo_agent_screen::Agent::Codex, text).ok_or(CHANGED)?;
        if crate::harness::trust_box(&trust, text).command != asked.command {
            return Err(CHANGED);
        }
        crate::harness::choices_shown(asked, text).ok_or(UNCLEAR)
    })
}
