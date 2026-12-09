//! The daemon's line of what was selected where a person sent a message from
//! ([`SentAbout`], ARMADA-HOST-3 B2): written once, as it is sent, from the daemon's own
//! records then, and kept with the entry (`InboxItem::about`), so a late road or a restart
//! says what was selected when it was sent. Under the line of who sent it, its own
//! ([`olo_armada_proto::OPENS_ARMADA`]), on every road (`deliver::entry_text`).
//!
//! Each id names only what is in the receiving agent's own project, never looked up in
//! another's; one that isn't there (removed between being selected and the message sent, or
//! another project's) is "an item since removed". A job is said as far as the agent may read
//! it: its id and state always, its command only where it may read the job's log. Five are
//! named, then "and N more", each in at most 300 characters on one line; the line whole in
//! about 2 KiB.

use olo_armada_proto::{ABOUT_ID_MAX, BoardEntry, JobRecord, JobStatus, OPENS_ARMADA, SentAbout, SlotInfo};

use super::ArmadaEngine;
use super::access::Who;
use crate::db::StoredAgent;

/// Items named, before "and N more".
const NAMED: usize = 5;
/// The most characters of one item's words.
const WORDS_MAX: usize = 300;
/// The most bytes of the line whole, its brackets and all.
pub(crate) const LINE_MAX: usize = 2048;
/// What an id names that isn't in the agent's project now.
const REMOVED: &str = "an item since removed";

/// The line for a message `to` an agent, sent with `about`: none where nothing is to be
/// said (the Status Board with nothing selected, a place this daemon doesn't know).
pub(crate) fn said(eng: &ArmadaEngine, about: &SentAbout, to: &StoredAgent) -> Option<String> {
    let tree = to.manifest.tree_id.as_str();
    let (lead, items, total) = match about {
        SentAbout::Pins => {
            let pins = eng.db.list_pins(tree).unwrap_or_default();
            if pins.is_empty() {
                return Some(line("that tab showed no pins as this was sent", &[], 0));
            }
            let items = pins.iter().take(NAMED).map(|p| format!("{} ({}'s)", quoted(&p.title), words(&p.owner, 64))).collect::<Vec<_>>();
            ("that tab showed these pins as this was sent", items, pins.len())
        }
        SentAbout::Board { entries, jobs, slots, .. } => {
            let total = entries.len() + jobs.len() + slots.len();
            if total == 0 {
                return None;
            }
            // (The first five looked up, in the order sent: the rest only counted.)
            let board = if entries.is_empty() { Vec::new() } else { eng.db.list_board(tree).unwrap_or_default() };
            let slots_now = if slots.is_empty() { Vec::new() } else { eng.jobs.list_slots() };
            let who = Who::Agent(Box::new(to.clone()));
            let items = entries
                .iter()
                .map(|id| entry_said(&board, id))
                .chain(jobs.iter().map(|id| job_said(eng, &who, tree, id)))
                .chain(slots.iter().map(|name| slot_said(&slots_now, tree, name)))
                .take(NAMED)
                .collect::<Vec<_>>();
            let lead = if total == 1 { "selected there as this was sent" } else { "these selected there as this was sent" };
            (lead, items, total)
        }
        SentAbout::Unknown => return None,
    };
    Some(line(lead, &items, total))
}

/// `[Olo Agent Armada: LEAD: A; B; and N more]`, cut at a word to [`LINE_MAX`].
fn line(lead: &str, items: &[String], total: usize) -> String {
    let mut said = items.join("; ");
    if total > items.len() {
        said.push_str(&format!("; and {} more", total - items.len()));
    }
    let open = format!("{OPENS_ARMADA}: {lead}");
    if said.is_empty() {
        return format!("{open}]");
    }
    let room = LINE_MAX - open.len() - ": ".len() - "…]".len();
    if said.len() > room {
        let mut cut = room;
        while !said.is_char_boundary(cut) {
            cut -= 1;
        }
        let at = said[..cut].rfind(' ').unwrap_or(cut);
        said.truncate(at);
        said.push('…');
    }
    format!("{open}: {said}]")
}

/// An entry of the agent's project's board: its words, section, whose it is, who changed it
/// last and when.
fn entry_said(board: &[BoardEntry], id: &str) -> String {
    let Some(e) = board.iter().find(|e| e.id == id).filter(|_| id.len() <= ABOUT_ID_MAX) else { return REMOVED.to_owned() };
    let mut of = vec![format!("in {}", e.section.label())];
    if let Some(owner) = e.owner.as_deref().and_then(|o| olo_armada_proto::said_in_line(o, 64)) {
        of.push(format!("{owner}'s"));
    }
    let by = olo_armada_proto::said_in_line(&e.updated_by, 64).unwrap_or_else(|| "?".to_owned());
    of.push(format!("last changed by {by}, {}", when(e.updated_at)));
    format!("{} ({})", quoted(&e.text), of.join("; "))
}

/// A job of the agent's project: its id and state; its command where the agent may read
/// its log.
fn job_said(eng: &ArmadaEngine, who: &Who, tree: &str, id: &str) -> String {
    let job = (id.len() <= ABOUT_ID_MAX).then(|| eng.db.get_job(id).ok().flatten()).flatten().filter(|j: &JobRecord| j.tree_id == tree);
    let Some(job) = job else { return REMOVED.to_owned() };
    let state = match job.status {
        JobStatus::Queued => "queued",
        JobStatus::Running => "running",
        JobStatus::Succeeded => "succeeded",
        JobStatus::Failed => "failed",
        JobStatus::Cancelled => "cancelled",
    };
    let id = olo_armada_proto::said_in_line(&job.job_id, 64).unwrap_or_default();
    if eng.may_read_job(who, &job) {
        let command = job.command.iter().map(|a| olo_armada_proto::files::sh_quote(a)).collect::<Vec<_>>().join(" ");
        format!("the job {id} ({state}: {})", words(&command, WORDS_MAX))
    } else {
        format!("the job {id} ({state})")
    }
}

/// A slot the agent's project may use (the host's, or its own `TREE/NAME`): how full it is.
fn slot_said(slots: &[SlotInfo], tree: &str, name: &str) -> String {
    let ours = name.len() <= ABOUT_ID_MAX && name.split_once('/').is_none_or(|(of, _)| of == tree);
    let Some(s) = slots.iter().find(|s| s.name == name).filter(|_| ours) else { return REMOVED.to_owned() };
    let name = olo_armada_proto::said_in_line(&s.name, 64).unwrap_or_default();
    let waiting = if s.queued.is_empty() { String::new() } else { format!(", {} waiting", s.queued.len()) };
    format!("the slot {name} ({} of {} places held{waiting})", s.held_by.len(), s.capacity)
}

/// `text` in quotation marks, on one line, cut at a word past [`WORDS_MAX`].
fn quoted(text: &str) -> String {
    format!("“{}”", words(text, WORDS_MAX))
}

/// `text` on one line (nothing in it can end the daemon's line or close its bracket), cut
/// at a word with "…" past `most` characters.
fn words(text: &str, most: usize) -> String {
    let Some(said) = olo_armada_proto::said_in_line(text, most + 1) else { return String::new() };
    // (Cut where the text ran past what was read, though its spaces, made one, left fewer.)
    if text.chars().nth(most + 1).is_none() && said.chars().count() <= most {
        return said;
    }
    let end = said.char_indices().nth(most).map_or(said.len(), |(at, _)| at);
    let cut = said[..end].rfind(' ').filter(|at| *at > 0).unwrap_or(end);
    format!("{}…", &said[..cut])
}

/// A time as a person reads it on this host: day, date, hour and its zone ("Tue 9 Dec 14:02
/// CET").
pub(crate) fn when(at_ms: i64) -> String {
    jiff::Timestamp::from_millisecond(at_ms).map(|t| t.to_zoned(jiff::tz::TimeZone::system()).strftime("%a %-d %b %H:%M %Z").to_string()).unwrap_or_else(|_| "?".to_owned())
}
