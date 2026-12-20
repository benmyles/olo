//! Asks the host about the programs running there, by one connection that is
//! kept for as long as there may be more to ask.

use std::{
    io::{BufRead as _, BufReader, Write as _},
    process::ChildStdout,
    sync::atomic::AtomicBool,
};

use anyhow::{Context as _, bail};
use olo_interface::remote::Connection;
use olo_remote::sessions::{Answer, Ask, Running};

pub struct Host {
    host: String,
    line: Option<Line>,
}

struct Line {
    child: std::process::Child,
    to: std::process::ChildStdin,
    from: BufReader<ChildStdout>,
}

impl Drop for Line {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Host {
    pub fn new(host: &str) -> Host {
        Host { host: host.to_owned(), line: None }
    }

    pub fn list(&mut self) -> anyhow::Result<Vec<Running>> {
        match self.ask(&Ask::List)? {
            Answer::List(all) => Ok(all),
            Answer::Closed(_) => bail!("it answered something else"),
        }
    }

    /// Whether it has ended.
    pub fn close(&mut self, session: &str) -> anyhow::Result<bool> {
        match self.ask(&Ask::Close(session.to_owned()))? {
            Answer::Closed(ended) => Ok(ended),
            Answer::List(_) => bail!("it answered something else"),
        }
    }

    fn ask(&mut self, what: &Ask) -> anyhow::Result<Answer> {
        // (A connection kept may have gone since: then another, once.
        // Either question may be asked twice.)
        if self.line.is_some()
            && let Ok(answer) = self.ask_once(what)
        {
            return Ok(answer);
        }
        self.line = None;
        let Connection { child, to, from } = crate::connect(&self.host, &["--sessions".to_owned()], &AtomicBool::new(false))?;
        self.line = Some(Line { child, to, from: BufReader::new(from) });
        self.ask_once(what)
    }

    fn ask_once(&mut self, what: &Ask) -> anyhow::Result<Answer> {
        let line = self.line.as_mut().context("no connection")?;
        let asked = writeln!(line.to, "{}", serde_json::to_string(what)?).and_then(|()| line.to.flush());
        let mut answer = String::new();
        if asked.is_err() || line.from.read_line(&mut answer)? == 0 {
            let ended = line.child.wait()?;
            self.line = None;
            // (255 is ssh's own: no connection. Any other is of what it ran.)
            match ended.code() {
                Some(255) | None => bail!("no connection to {}", olo_protocol::far::host_name(&self.host)),
                _ => bail!("olo-outside on {} can't say. Give both computers the same build.", olo_protocol::far::host_name(&self.host)),
            }
        }
        serde_json::from_str(&answer).context("what it answered wasn't understood")
    }
}
