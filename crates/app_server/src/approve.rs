//! Deskbar's Approve Without Asking lasts until the user turns it off,
//! the screen locks, time runs out or the password fails. Terminal can request
//! the password for sudo. Passwords checks whether approval is on.
//! For the session agent's unlock request, app_server answers polkit's
//! helper itself. A reload carries the approval to the next app_server
//! and cancels any pending requests.

use std::{
    rc::Rc,
    time::{Duration, SystemTime},
};

use olo_protocol::Reply;
use olo_system::polkit::HelperEvent;
use smithay::reexports::calloop::channel::{self, Event as ChannelEvent};
use tracing::{info, warn};
use zeroize::Zeroizing;

use crate::{
    ipc::Conn,
    state::{AnvilState, Backend},
};

/// The shortest and longest it can be on for, in minutes.
pub const SHORTEST: u32 = 5;
pub const LONGEST: u32 = 24 * 60;

pub struct AutoApprove {
    pub until: SystemTime,
    secret: Zeroizing<String>,
    unlocks: Vec<Unlock>,
}

impl std::fmt::Debug for AutoApprove {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never the password.
        f.debug_struct("AutoApprove").field("until", &self.until).finish_non_exhaustive()
    }
}

type Answer = Box<dyn Fn(Zeroizing<String>)>;

/// Every attempt owns one connection. Closing it cancels the helper.
/// Dropping the approval cancels all attempts, including on Ask Again.
struct Unlock {
    agent: Rc<Conn>,
    answer: Answer,
    answered: bool,
    finished: bool,
}

fn ask() -> Reply {
    Reply::Error { message: "Not approving without asking.".into() }
}

impl Drop for Unlock {
    fn drop(&mut self) {
        if !self.agent.is_dead() && !self.finished {
            self.agent.send(&ask());
        }
    }
}

fn session_agent(conn: &Conn) -> bool {
    let Some(pid) = conn.peer_pid() else { return false };
    if !conn.peer_is_ours("olo-polkit-agent") || !olo_xdg::session::real() {
        return false;
    }
    // The session launches both programs itself. A second invocation
    // of the same executable, including a self-test, is not its agent.
    let Some(session) = olo_xdg::session::display_session_pid() else { return false };
    // SAFETY: getppid and getuid have no preconditions.
    if unsafe { libc::getppid() != session || libc::getuid() == 0 } {
        return false;
    }
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else { return false };
    stat.rsplit_once(')').and_then(|(_, fields)| fields.split_whitespace().nth(1)?.parse::<i32>().ok()) == Some(session)
}

impl AutoApprove {
    pub(crate) fn cancel_unlock(&mut self, conn: &Rc<Conn>) {
        self.unlocks.retain(|u| !Rc::ptr_eq(&u.agent, conn));
    }

    fn unlock_event(&mut self, conn: &Rc<Conn>, now: SystemTime, locked: bool, event: HelperEvent) {
        let Some(index) = self.unlocks.iter().position(|u| Rc::ptr_eq(&u.agent, conn)) else { return };
        let pending = &mut self.unlocks[index];
        if !locked && now < self.until && conn.still_waiting() {
            match event {
                // A hidden field can also ask for a PIN or a one-time code.
                HelperEvent::Prompt { text, echo: false } if !pending.answered && text.trim() == "Password:" => {
                    pending.answered = true;
                    (pending.answer)(self.secret.clone());
                    return;
                }
                HelperEvent::Info(_) | HelperEvent::Error(_) => return,
                // A face or finger may already have satisfied PAM.
                // The helper has spent the cookie even without a prompt.
                HelperEvent::Done(true) => {
                    pending.finished = true;
                    conn.send(&Reply::Ok);
                }
                _ => {}
            }
        }
        self.unlocks.swap_remove(index);
    }
}

impl<B: Backend + 'static> AnvilState<B> {
    /// `Request::SetAutoApprove`: the reply, or None when it comes later
    /// (once the password is checked).
    pub fn set_auto_approve(&mut self, minutes: Option<u32>, password: Option<String>, conn: Rc<Conn>) -> Option<Reply> {
        let password = password.map(Zeroizing::new);
        let Some(minutes) = minutes else {
            self.end_auto_approve("turned off");
            return Some(Reply::Ok);
        };
        let minutes = minutes.clamp(SHORTEST, LONGEST);
        let until = SystemTime::now() + Duration::from_secs(minutes as u64 * 60);
        if self.lock.locked() {
            return Some(Reply::Error { message: "The screen is locked.".into() });
        }
        if let Some(a) = self.auto_approve.as_mut() {
            // On already: only the length changes.
            a.until = until;
            info!(minutes, by = %conn.peer(), "approving without asking: for another while");
            self.power_changed();
            return Some(Reply::Ok);
        }
        let Some(password) = password.filter(|p| !p.is_empty()) else {
            return Some(Reply::Error { message: "Turning it on takes your password.".into() });
        };
        let Some(user) = olo_system::auth::current_user() else {
            return Some(Reply::Error { message: "Can't tell who you are.".into() });
        };
        let (tx, rx) = channel::channel::<Result<Zeroizing<String>, String>>();
        std::thread::Builder::new()
            .name("approve check".into())
            .spawn(move || {
                let checked = olo_system::auth::check_password(&user, &password).map(|()| password).map_err(|e| match e {
                    olo_system::auth::AuthError::Denied(_) => "That password isn’t right.".to_owned(),
                    e => e.to_string(),
                });
                let _ = tx.send(checked);
            })
            .ok()?;
        let by = conn.peer();
        let _ = self.handle.insert_source(rx, move |event, _, state| {
            let ChannelEvent::Msg(checked) = event else { return };
            conn.send(&match checked {
                // Locked meanwhile: not now.
                Ok(_) if state.lock.locked() => Reply::Error { message: "The screen is locked.".into() },
                Ok(secret) => {
                    info!(minutes, by = %by, "approving without asking");
                    state.auto_approve = Some(AutoApprove { until, secret, unlocks: Vec::new() });
                    state.power_changed();
                    Reply::Ok
                }
                Err(message) => {
                    warn!(by = %by, "approving without asking: not turned on: {message}");
                    Reply::Error { message }
                }
            });
        });
        None
    }

    /// As the app_server before left it (`handover`): approving without
    /// asking until `until`, with the password it had checked.
    pub fn restore_auto_approve(&mut self, until: SystemTime, secret: String) {
        if SystemTime::now() >= until || self.lock.locked() {
            return;
        }
        info!("approving without asking, as before the restart");
        self.auto_approve = Some(AutoApprove { until, secret: Zeroizing::new(secret), unlocks: Vec::new() });
        self.power_changed();
    }

    /// The password it approves with, for the app_server after this one
    /// (`handover`); None when not approving.
    pub fn auto_approve_handover(&self) -> Option<(SystemTime, String)> {
        self.auto_approve.as_ref().map(|a| (a.until, a.secret.to_string()))
    }

    /// Drop the password and stop any helpers still waiting.
    pub fn end_auto_approve(&mut self, why: &str) {
        if let Some(status) = self.stop_approval(why) {
            self.send_power_change(status);
        }
    }

    fn stop_approval(&mut self, why: &str) -> Option<olo_protocol::PowerStatus> {
        drop(self.auto_approve.take()?);
        info!(why, "approving without asking: ended");
        Some(self.power_status())
    }

    /// Every power tick: its time is up.
    pub fn auto_approve_tick(&mut self) {
        if self.auto_approve.as_ref().is_some_and(|a| SystemTime::now() >= a.until) {
            self.end_auto_approve("time's up");
        }
    }

    pub fn auto_approve_until(&self) -> Option<u64> {
        self.auto_approve.as_ref().and_then(|a| a.until.duration_since(SystemTime::UNIX_EPOCH).ok()).map(|d| d.as_secs())
    }

    /// Only the session agent knows the action behind the cookie.
    /// Neither the account nor the helper can be chosen over IPC.
    pub(crate) fn approve_unlock(&mut self, conn: &Rc<Conn>, cookie: &str) -> Option<Reply> {
        let handle = self.handle.clone();
        self.start_unlock(conn, || {
            if !B::IS_SESSION || !session_agent(conn) || cookie.is_empty() || cookie.contains(['\n', '\r', '\0']) {
                return None;
            }
            let (send, receive) = channel::channel();
            let helper = olo_system::polkit::Helper::start_for_session(cookie, move |event| {
                let _ = send.send(event);
            })
            .ok()?;
            let agent = conn.clone();
            handle
                .insert_source(receive, move |event, _, state| {
                    let event = match event {
                        ChannelEvent::Msg(event) => event,
                        ChannelEvent::Closed => HelperEvent::Unavailable,
                    };
                    if let Some(status) = state.unlock_reply(&agent, event) {
                        state.send_power_change(status);
                    }
                })
                .ok()?;
            Some(Box::new(move |answer| helper.respond(answer)))
        })
    }

    fn start_unlock(&mut self, conn: &Rc<Conn>, start: impl FnOnce() -> Option<Answer>) -> Option<Reply> {
        let Some(a) = self.auto_approve.as_mut() else { return Some(ask()) };
        if self.lock.locked() || SystemTime::now() >= a.until || a.unlocks.iter().any(|u| Rc::ptr_eq(&u.agent, conn)) {
            return Some(ask());
        }
        let Some(answer) = start() else { return Some(ask()) };
        a.unlocks.push(Unlock { agent: conn.clone(), answer, answered: false, finished: false });
        None
    }

    /// Only the first refusal can end approval. Dropping it also returns
    /// all the pending requests to their dialogs.
    fn unlock_reply(&mut self, agent: &Rc<Conn>, event: HelperEvent) -> Option<olo_protocol::PowerStatus> {
        let a = self.auto_approve.as_mut()?;
        if event == HelperEvent::Done(false) && a.unlocks.iter().any(|u| u.answered && Rc::ptr_eq(&u.agent, agent)) {
            // Retrying a stale password can lock the account.
            let mut status = self.stop_approval("polkit rejected the stored password")?;
            status.auto_approve_rejected = true;
            return Some(status);
        }
        a.unlock_event(agent, SystemTime::now(), self.lock.locked(), event);
        None
    }

    /// `Request::AutoApproveSecret`: the password, for Olo's Terminal only.
    pub fn auto_approve_secret(&self, conn: &Conn) -> Reply {
        let Some(a) = self.auto_approve.as_ref().filter(|a| SystemTime::now() < a.until) else {
            return Reply::Error { message: "Not approving without asking.".into() };
        };
        if !conn.peer_is_ours("olo-terminal") {
            warn!(by = %conn.peer(), "asked for the approval password: refused");
            return Reply::Error { message: "Only Terminal can have that.".into() };
        }
        Reply::Secret { password: a.secret.to_string() }
    }
}

#[test]
fn an_unlock_needs_the_live_approval_and_the_helpers_verdict() {
    use std::{cell::Cell, io::Read, os::unix::net::UnixStream};

    let now = SystemTime::UNIX_EPOCH;
    let until = now + Duration::from_secs(1);
    let prompts = Rc::new(Cell::new(0));
    let mut approval = AutoApprove { until, secret: Zeroizing::new(String::new()), unlocks: Vec::new() };
    let start = |a: &mut AutoApprove| {
        let (agent, peer) = Conn::test_pair();
        assert!(!session_agent(&agent), "an unrelated process could request approval");
        let count = prompts.clone();
        let answer = Box::new(move |_: Zeroizing<String>| count.set(count.get() + 1));
        a.unlocks.push(Unlock { agent: agent.clone(), answer, answered: false, finished: false });
        (agent, peer)
    };
    let granted = |mut peer: UnixStream| {
        peer.set_nonblocking(true).unwrap();
        let mut reply = [0; 256];
        let n = peer.read(&mut reply).unwrap();
        matches!(serde_json::from_slice::<Reply>(&reply[..n]).unwrap(), Reply::Ok)
    };
    let password = || HelperEvent::Prompt { echo: false, text: "Password: ".into() };
    let (one, first) = start(&mut approval);
    let (two, second) = start(&mut approval);
    approval.cancel_unlock(&one);
    approval.unlock_event(&one, now, false, password());
    approval.unlock_event(&two, now, false, password());
    approval.unlock_event(&two, now, false, HelperEvent::Done(true));
    assert!(!granted(first) && granted(second));
    assert_eq!(prompts.get(), 1);

    let (closed, peer) = start(&mut approval);
    drop(peer);
    approval.unlock_event(&closed, now, false, password());
    assert_eq!(prompts.get(), 1, "answered after the agent closed the connection");

    for (time, locked, event) in [
        (until, false, password()),
        (now, true, password()),
        (until, false, HelperEvent::Done(true)),
        (now, false, HelperEvent::Prompt { echo: true, text: "Password: ".into() }),
        (now, false, HelperEvent::Prompt { echo: false, text: "PIN: ".into() }),
        (now, false, HelperEvent::Unavailable),
    ] {
        let (agent, peer) = start(&mut approval);
        approval.unlock_event(&agent, time, locked, event);
        assert!(!granted(peer));
    }
    assert_eq!(prompts.get(), 1, "answered after expiry, on lock or at an unrelated prompt");
    for event in [password(), HelperEvent::Done(false)] {
        let (agent, peer) = start(&mut approval);
        approval.unlock_event(&agent, now, false, password());
        approval.unlock_event(&agent, now, false, event);
        assert!(!granted(peer));
    }
    assert_eq!(prompts.get(), 3, "sent a second answer");
    let (_, peer) = start(&mut approval);
    drop(approval);
    assert!(!granted(peer), "Ask Again left the agent waiting");
}

#[cfg(all(test, feature = "udev"))]
mod tests {
    use super::*;
    use crate::test_panels::{Rig, isolated};
    use olo_system::polkit::parse_helper_line;
    use std::{cell::Cell, io::Read};

    /// Drive the session's approval and its socket reply with helper lines.
    /// The stand-in counts answers without keeping any of them.
    fn conversation(case: &str, lines: &[&str], answers: usize, success: bool) {
        isolated(case, || {
            let mut rig = Rig::start();
            let state = &mut rig.state;
            state.restore_auto_approve(SystemTime::UNIX_EPOCH + Duration::from_secs(i64::MAX as u64), String::new());
            let (agent, mut peer) = Conn::test_pair();
            let count = Rc::new(Cell::new(0));
            let sent = count.clone();
            assert!(state.start_unlock(&agent, || Some(Box::new(move |_| sent.set(sent.get() + 1)))).is_none());
            let (other, _waiting) = Conn::test_pair();
            if !success {
                assert!(state.start_unlock(&other, || Some(Box::new(|_| {}))).is_none());
                assert!(state.unlock_reply(&other, parse_helper_line("PAM_PROMPT_ECHO_OFF Password: ").unwrap()).is_none());
            }
            let mut changes: Vec<_> = lines.iter().filter_map(|line| state.unlock_reply(&agent, parse_helper_line(line).unwrap())).collect();
            if !success {
                changes.extend(state.unlock_reply(&other, HelperEvent::Done(false)));
                assert_eq!(changes.len(), 1);
                assert!(changes[0].auto_approve_rejected && changes[0].auto_approve_until.is_none());
            } else {
                assert!(changes.is_empty());
            }
            assert!(!state.power_status().auto_approve_rejected, "a status query replayed the notice");
            peer.set_nonblocking(true).unwrap();
            let mut buf = [0; 256];
            let n = peer.read(&mut buf).unwrap();
            assert_eq!(matches!(serde_json::from_slice::<Reply>(&buf[..n]).unwrap(), Reply::Ok), success);
            assert_eq!(count.get(), answers);
            assert_eq!(state.power_status().auto_approve_until.is_some(), success);
            if !success {
                let (next, _peer) = Conn::test_pair();
                assert!(matches!(state.start_unlock(&next, || panic!("started another helper with a rejected password")), Some(Reply::Error { .. })));
            }
        });
    }

    #[test]
    fn a_success_without_a_prompt_finishes_the_unlock() {
        conversation("approve::tests::a_success_without_a_prompt_finishes_the_unlock", &["SUCCESS"], 0, true);
    }

    #[test]
    fn only_the_password_prompt_gets_an_answer() {
        conversation(
            "approve::tests::only_the_password_prompt_gets_an_answer",
            &["PAM_TEXT_INFO Place your finger on the reader", "PAM_ERROR_MSG Failed to match fingerprint", "PAM_PROMPT_ECHO_OFF Password: ", "SUCCESS"],
            1,
            true,
        );
    }

    #[test]
    fn a_rejected_password_ends_approval_before_the_next_unlock() {
        conversation("approve::tests::a_rejected_password_ends_approval_before_the_next_unlock", &["PAM_PROMPT_ECHO_OFF Password: ", "FAILURE"], 1, false);
    }
}
