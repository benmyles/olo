//! What one end says to the other over connections that come and go: each
//! message is kept until the other end has it, and a new connection begins
//! with those it hasn't. So a lost line loses nothing that was said, and
//! neither end starts again.

use std::{
    collections::VecDeque,
    sync::{Arc, mpsc},
};

/// A message, whole.
pub(super) type Message = Arc<Vec<u8>>;

/// How many messages come before the other end is told they did.
pub(super) const EVERY: u64 = 16;

#[derive(Default)]
pub(super) struct Sending {
    /// How many the other end has.
    has: u64,
    /// Those after them.
    kept: VecDeque<Message>,
    line: Option<mpsc::Sender<Message>>,
}

impl Sending {
    pub(super) fn send(&mut self, message: Vec<u8>) {
        let message = Arc::new(message);
        self.aside(&message);
        self.kept.push_back(message);
    }

    /// Something of the connection's own, that another has no use for.
    pub(super) fn aside(&self, message: &Message) {
        if let Some(line) = &self.line {
            let _ = line.send(message.clone());
        }
    }

    /// The other end has `count` in all.
    pub(super) fn has(&mut self, count: u64) {
        while self.has < count && self.kept.pop_front().is_some() {
            self.has += 1;
        }
    }

    /// Whether it may not have all of them.
    pub(super) fn waits(&self) -> bool {
        !self.kept.is_empty()
    }

    /// Goes on by `line` after the `count` that the other end has. False: it
    /// can't have that many, or so few.
    pub(super) fn resume(&mut self, count: u64, line: mpsc::Sender<Message>) -> bool {
        if count < self.has || count > self.has + self.kept.len() as u64 {
            return false;
        }
        self.has(count);
        self.line = Some(line);
        self.kept.iter().for_each(|m| self.aside(m));
        true
    }

    pub(super) fn cut(&mut self) {
        self.line = None;
    }

    pub(super) fn has_line(&self) -> bool {
        self.line.is_some()
    }
}
