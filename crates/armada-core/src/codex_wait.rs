use olo_armada_proto::{CliKind, KeptBecause, PtyKey};
use olo_armada_pty::{InputScreenStamp, PtySession};

use super::{ArmadaEngine, StoredAgent};
use olo_agent_screen::{Agent, CodexFasterModelPicker, at_prompt, codex_faster_model_picker, field_empty, field_span, field_text};

#[derive(Clone, Debug, Default)]
pub(super) struct WaitPicker {
    blank_input: Option<u64>,
    sent: Option<Sent>,
    default_keys: Option<bool>,
}

#[derive(Clone, Copy, Debug)]
struct Sent {
    stamp: InputScreenStamp,
    may_erase: bool,
    written: bool,
    erasing: bool,
}

impl WaitPicker {
    pub(super) fn with_default_keys(default_keys: Option<bool>) -> Self {
        Self { default_keys, ..Self::default() }
    }

    pub(super) fn holds_input(&self) -> bool {
        self.sent.is_some()
    }
}

pub(super) fn key(name: &str, text: &str) -> PtyKey {
    PtyKey { at: 0, len: 1, key: name.into(), text: text.into(), shift: false, ctrl: false, alt: false, repeat: false }
}

pub(super) fn may_submit(screen: &str, _unfaint: &str) -> bool {
    let agent = Agent::Codex;
    codex_faster_model_picker(screen).is_none() && at_prompt(agent, screen) && olo_agent_screen::parse_question(agent, screen).is_none() && olo_agent_screen::parse_approval(agent, screen).is_none()
}

pub(super) fn may_paste(screen: &str, unfaint: &str) -> bool {
    may_submit(screen, unfaint) && olo_agent_screen::field_empty_drawn(Agent::Codex, screen, unfaint)
}

/// Match the prompt's actual row and cursor, in terminal cells.
fn cursor_after_digit(screen: &str, cursor: Option<(u16, u16)>) -> bool {
    let Some((x, y)) = cursor else { return false };
    let Some((top, bottom)) = field_span(Agent::Codex, screen) else { return false };
    let row = usize::from(y);
    if !(top..=bottom).contains(&row) {
        return false;
    }
    screen.lines().nth(row).is_some_and(|line| line.trim() == "› 2" && line.chars().position(|c| c == '2').is_some_and(|col| col + 1 == usize::from(x)))
}

impl ArmadaEngine {
    pub(super) fn keep_for_codex_picker(&self, stored: &StoredAgent) {
        if let Err(error) = self.db.note_inbox_deferral(&stored.manifest.tree_id, &stored.manifest.handle, KeptBecause::CodexWaitMenu) {
            tracing::warn!(agent = %stored.manifest.handle, %error, "could not record why the inbox was kept");
        }
    }

    pub(super) fn codex_wait_holds(&self, stored: &StoredAgent, screen: &str) -> bool {
        stored.manifest.cli == CliKind::Codex
            && (codex_faster_model_picker(screen).is_some() || self.with_run(&(stored.manifest.tree_id.clone(), stored.manifest.handle.clone()), |run| run.codex_wait.holds_input()))
    }

    pub(super) fn watch_codex_wait_picker(&self, stored: &mut StoredAgent, sess: &PtySession, screen: &str, cursor: Option<(u16, u16)>, stamp: InputScreenStamp) -> bool {
        let id = (stored.manifest.tree_id.clone(), stored.manifest.handle.clone());
        let pending = self.with_run(&id, |run| run.codex_wait.sent);
        if let Some(drawn) = codex_faster_model_picker(screen) {
            if drawn == CodexFasterModelPicker::Complete && pending.is_none() && self.with_run(&id, |run| run.codex_wait.default_keys != Some(false)) {
                // Codex applies /keymap edits in the running TUI after writing them.
                let home = self.store_of(&stored.manifest).codex;
                let default_keys = crate::harness::codex_has_default_picker_keys(&stored.manifest, &home, None);
                self.with_run(&id, |run| run.codex_wait.default_keys = Some(default_keys));
                if !default_keys {
                    return true;
                }
                let blank = self.with_run(&id, |run| run.typed.is_none() && run.codex_wait.blank_input == Some(stamp.human_input));
                // A numbered shortcut accepts its own row. Escape can interrupt a
                // turn if Codex closes the picker before reading the key.
                let result = sess.write_seen_key(&key("2", "2"), stamp);
                if !matches!(result, Ok(false)) {
                    self.with_run(&id, |run| {
                        run.codex_wait.sent = Some(Sent { stamp, may_erase: blank, written: matches!(result, Ok(true)), erasing: false });
                    });
                }
            }
            return true;
        }

        let at_field = at_prompt(Agent::Codex, screen) && olo_agent_screen::parse_question(Agent::Codex, screen).is_none();
        let blank = at_field && field_empty(Agent::Codex, screen);
        let Some(sent) = pending else {
            if at_field {
                self.with_run(&id, |run| run.codex_wait.blank_input = blank.then_some(stamp.human_input));
            }
            return false;
        };
        let person_typed = sent.stamp.human_input != stamp.human_input;
        if person_typed {
            self.with_run(&id, |run| {
                run.codex_wait.blank_input = None;
                run.codex_wait.sent = None;
            });
            return false;
        }
        if !at_field {
            // A different, visible chooser belongs to its own handler. A partial
            // redraw leaves the existing hold in place.
            if olo_agent_screen::parse_question(Agent::Codex, screen).is_some() || olo_agent_screen::codex_rate_limit_switch(screen).is_some() {
                self.with_run(&id, |run| {
                    run.codex_wait.blank_input = None;
                    run.codex_wait.sent = None;
                });
                return false;
            }
            return true;
        }
        let digit = field_text(Agent::Codex, screen).as_deref() == Some("2");
        if digit && sent.written && sent.may_erase && !sent.erasing && cursor_after_digit(screen, cursor) {
            let result = sess.write_seen_key(&key("backspace", ""), stamp);
            if !matches!(result, Ok(false)) {
                self.with_run(&id, |run| {
                    run.codex_wait.sent = Some(Sent { stamp, erasing: true, ..sent });
                });
            }
            return true;
        }
        if sent.erasing && stamp == sent.stamp {
            return true;
        }
        self.with_run(&id, |run| {
            run.codex_wait.blank_input = blank.then_some(stamp.human_input);
            run.codex_wait.sent = None;
        });
        if sent.written && !sent.erasing && !digit {
            match self.db.record_codex_wait_dismissal(&stored.agent_id) {
                Ok((count, updated_at)) => {
                    stored.codex_wait_menu_dismissals = count;
                    stored.updated_at = updated_at;
                }
                Err(err) => tracing::warn!(agent = %stored.manifest.handle, error = %err, "could not record Codex picker dismissal"),
            }
        }
        false
    }
}
