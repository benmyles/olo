//! The computers that workspaces belong to (docs/designs/remote-workspaces.md).
//! Each has one `olo-remote --follow`, for as long as a workspace is its: it
//! says what applications are there, what runs there unseen, and what the
//! widgets measure there. Nothing of a computer that can't be reached is
//! ever taken from this one instead.

use std::{
    collections::HashMap,
    io::{BufRead as _, BufReader, Write as _},
    process::{ChildStdin, Command, Stdio},
    sync::mpsc,
};

use olo_kit::Proxy;
use olo_protocol::{
    WindowInfo,
    deskbar::{Measure, Widget},
    far::{HERE, host_name},
};
use olo_system::{
    far::{App, Ask, Line, Running, Say},
    meters::{Reading, Sources},
};
use olo_xdg::{
    apps::{OUR_APPS, app_name},
    desktop_entry::{DesktopEntry, find_among},
};

use crate::{Installed, Msg, widgets};

/// What a computer's follower said, or that it ended.
pub enum Heard {
    Say(Say),
    Ended,
}

pub struct Computer {
    /// Which follower: what an earlier one still says is nobody's.
    follower: u64,
    ask: Option<mpsc::Sender<Ask>>,
    pub line: Line,
    /// It has been connected, so that it's connected "again".
    was_up: bool,
    /// Why giving it Olo's programs failed, until it is tried again.
    failure: Option<String>,
    /// Its set-up alert has been offered since it was last found missing
    /// them ([`Computers::take_offers`]).
    offered: bool,
    pub installed: Installed,
    apps: Vec<App>,
    pub running: Vec<Running>,
    pub sources: Sources,
    pub live: widgets::Live,
}

/// What can be done of Olo's programs on a computer that a workspace
/// belongs to ([`Computer::set_up`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SetUp {
    /// It has none; whether this computer has them to give.
    First(bool),
    /// It has another build.
    Update(bool),
    Doing,
}

#[derive(Default)]
pub struct Computers {
    all: HashMap<String, Computer>,
    followers: u64,
}

/// Whether a widget shows the computer of the workspace showing, and not
/// always this one.
pub fn follows(measure: &Measure) -> bool {
    matches!(measure, Measure::Cpu { .. } | Measure::Memory { .. } | Measure::Gpu { .. } | Measure::Disk { .. } | Measure::Space { .. } | Measure::Network { .. } | Measure::Temperature { .. })
}

/// `widget` as another computer has it, whose devices are `sources`: the
/// devices it names are this one's, and a volume it has not is its root's.
pub fn there(widget: &Widget, sources: &Sources) -> Widget {
    let mut widget = widget.clone();
    match &mut widget.measure {
        Measure::Gpu { pci: device } | Measure::Disk { device, .. } | Measure::Network { interface: device, .. } | Measure::Temperature { sensor: device } => *device = None,
        Measure::Space { mount } if !sources.volumes.iter().any(|(at, _)| at == mount) => *mount = "/".into(),
        _ => {}
    }
    widget
}

impl Computer {
    fn new(follower: u64) -> Computer {
        Computer {
            follower,
            ask: None,
            line: Line::Connecting,
            was_up: false,
            failure: None,
            offered: false,
            installed: Installed::default(),
            apps: Vec::new(),
            running: Vec::new(),
            sources: Sources::default(),
            live: widgets::Live::new(),
        }
    }

    pub fn up(&self) -> bool {
        self.line == Line::Up
    }

    /// How the connection is, in a word or two; None while it's as it
    /// should be.
    pub fn state(&self) -> Option<String> {
        Some(match &self.line {
            Line::Up => return None,
            Line::NotSetUp { .. } => olo_kit::words::tr("Not set up").to_owned(),
            Line::OtherBuild { .. } => olo_kit::words::tr("Needs updating").to_owned(),
            Line::SettingUp { sent, of } => olo_kit::tr!("{}% set up", sent * 100 / (*of).max(1)),
            _ if self.was_up => olo_kit::words::tr("Reconnecting…").to_owned(),
            Line::Connecting => olo_kit::words::tr("Connecting…").to_owned(),
            Line::Lost(_) => olo_kit::words::tr("Not connected").to_owned(),
        })
    }

    /// Why there's no connection.
    pub fn why(&self, host: &str) -> Option<String> {
        let name = host_name(host);
        let none = |package: bool| if package { String::new() } else { format!(" {}", olo_kit::words::tr("This computer has no package of them to give it.")) };
        match &self.line {
            Line::Lost(why) => Some(why.clone()),
            Line::NotSetUp { package } => Some(olo_kit::tr!("Olo’s programs aren’t on {} yet.", name) + &none(*package)),
            Line::OtherBuild { package } => Some(olo_kit::tr!("{} has a different build of Olo’s programs from this computer.", name) + &none(*package)),
            _ => None,
        }
    }

    /// What Deskbar offers to put right: Set Up or Update, and whether
    /// this computer can; or Stop, while it does.
    pub fn set_up(&self) -> Option<SetUp> {
        match self.line {
            Line::NotSetUp { package } => Some(SetUp::First(package)),
            Line::OtherBuild { package } => Some(SetUp::Update(package)),
            Line::SettingUp { .. } => Some(SetUp::Doing),
            _ => None,
        }
    }

    /// Why giving it Olo's programs failed last.
    pub fn set_up_failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }

    fn ask(&self, what: Ask) {
        if let Some(to) = &self.ask {
            let _ = to.send(what);
        }
    }

    /// The application there that windows of `app_id` are of.
    fn app(&self, app_id: &str) -> Option<&App> {
        let ours = app_id.strip_prefix("olo.").map(|rest| format!("olo-{rest}"));
        let id = match ours {
            Some(ours) => ours,
            None => find_among(&self.installed.entries, app_id)?.id.clone(),
        };
        self.apps.iter().find(|a| a.id == id)
    }

    /// The application there whose program's file is `program`.
    fn of_program(&self, program: &str) -> Option<&App> {
        self.apps.iter().find(|a| a.command.first().and_then(|c| c.rsplit('/').next()) == Some(program))
    }

    pub fn name_of(&self, app_id: &str) -> (String, Option<String>) {
        app_name(app_id, find_among(&self.installed.entries, app_id))
    }

    /// What to call a program running there, and its icon.
    pub fn name_of_program(&self, program: &str) -> (String, Option<String>) {
        match self.of_program(program) {
            Some(app) => (app.name.clone(), Some(app.icon.clone()).filter(|i| !i.is_empty())),
            None => (program.to_owned(), None),
        }
    }

    pub fn has(&self, id: &str) -> bool {
        self.apps.iter().any(|a| a.id == id)
    }

    /// What starts the application `id`, or the one windows of `id` are of.
    pub fn command(&self, id: &str) -> Option<Vec<String>> {
        self.apps.iter().find(|a| a.id == id).or_else(|| self.app(id)).map(|a| a.command.clone())
    }

    /// The programs that run there with nobody to see them, each with its
    /// sessions, the one left last first.
    pub fn unseen(&self) -> Vec<(String, Vec<Running>)> {
        let mut all: Vec<(String, Vec<Running>)> = Vec::new();
        for r in self.running.iter().filter(|r| !r.shown) {
            match all.iter_mut().find(|(program, _)| *program == r.program) {
                Some((_, its)) => its.push(r.clone()),
                None => all.push((r.program.clone(), vec![r.clone()])),
            }
        }
        all.sort_by(|a, b| a.0.cmp(&b.0));
        all
    }

    /// Takes what its follower said: whether only its readings changed.
    fn take(&mut self, heard: Heard) -> bool {
        match heard {
            Heard::Say(Say::Line(line)) => {
                self.was_up |= line == Line::Up;
                // (Half a second of trying again isn't told: the reason it
                // was lost stays until it's back or lost anew.)
                if !(line == Line::Connecting && matches!(self.line, Line::Lost(_) | Line::NotSetUp { .. } | Line::OtherBuild { .. })) {
                    let missing = |l: &Line| matches!(l, Line::NotSetUp { .. } | Line::OtherBuild { .. });
                    if missing(&line) && !missing(&self.line) {
                        self.offered = false;
                    }
                    if matches!(line, Line::SettingUp { .. } | Line::Up) {
                        self.failure = None;
                    }
                    self.line = line;
                }
                if !self.up() {
                    self.live.forget();
                }
            }
            Heard::Say(Say::Apps(apps)) => {
                let entry = |a: &App| DesktopEntry { id: a.id.clone(), name: a.name.clone(), icon: Some(a.icon.clone()), categories: a.categories.clone(), exec: a.command.first().cloned(), ..Default::default() };
                let (ours, others): (Vec<&App>, Vec<&App>) = apps.iter().partition(|a| a.id.starts_with("olo-"));
                let ours = OUR_APPS.iter().map(|(bin, ..)| *bin).filter(|bin| ours.iter().any(|a| a.id == *bin)).collect();
                self.installed = Installed { entries: others.into_iter().map(entry).collect(), ours, preferences: false };
                self.apps = apps;
            }
            Heard::Say(Say::Running(running)) => self.running = running,
            Heard::Say(Say::Sources(sources)) => self.sources = sources,
            Heard::Say(Say::Readings(readings)) => {
                let now = widgets::clock();
                self.live.add(readings.into_iter().map(|(id, r): (u32, Reading)| (id, now, r)).collect());
                return true;
            }
            Heard::Say(Say::SetUpFailed(why)) => self.failure = Some(why),
            Heard::Say(Say::Note(_) | Say::NoteGone(_) | Say::Hello { .. } | Say::Desktop { .. }) => {}
            Heard::Ended => {
                self.ask = None;
                self.live.forget();
                if !matches!(self.line, Line::Lost(_)) {
                    self.line = Line::Lost(olo_kit::words::tr("Olo Remote ended.").to_owned());
                }
            }
        }
        false
    }
}

impl Computers {
    pub fn get(&self, host: &str) -> Option<&Computer> {
        self.all.get(host)
    }

    pub fn lives(&mut self) -> impl Iterator<Item = (&String, &Sources, &mut widgets::Live)> {
        self.all.iter_mut().map(|(host, c)| (host, &c.sources, &mut c.live))
    }

    /// Follows `hosts`, and no other.
    pub fn set(&mut self, hosts: &[String], proxy: &Proxy) {
        // (The end of what it's asked ends its follower.)
        self.all.retain(|host, _| hosts.contains(host));
        for host in hosts {
            if !self.all.contains_key(host) {
                self.followers += 1;
                self.all.insert(host.clone(), Computer::new(self.followers));
                self.start(host, proxy);
            }
        }
    }

    /// Starts again the followers that ended.
    pub fn mend(&mut self, proxy: &Proxy) {
        let ended: Vec<String> = self.all.iter().filter(|(_, c)| c.ask.is_none()).map(|(host, _)| host.clone()).collect();
        for host in ended {
            self.start(&host, proxy);
        }
    }

    fn start(&mut self, host: &str, proxy: &Proxy) {
        let Some(computer) = self.all.get_mut(host) else { return };
        self.followers += 1;
        computer.follower = self.followers;
        let (to, asked) = mpsc::channel();
        computer.live.read_there(Some(to.clone()), proxy);
        computer.ask = Some(to);
        let (host, number, proxy) = (host.to_owned(), self.followers, proxy.clone());
        // (Starting a program takes longer than a frame.)
        let _ = std::thread::Builder::new().name("deskbar-far".into()).spawn(move || {
            if let Err(e) = listen(&host, number, asked, &proxy) {
                tracing::warn!("can't follow a workspace's computer: {e}");
            }
            proxy.send(Msg::Far(host, number, Heard::Ended));
        });
    }

    /// Takes what a follower said: None if it's nobody's, else whether only
    /// readings changed.
    pub fn take(&mut self, host: &str, follower: u64, heard: Heard) -> Option<bool> {
        self.all.get_mut(host).filter(|c| c.follower == follower).map(|c| c.take(heard))
    }

    /// The windows of some computer's programs came or went: what runs there
    /// unseen may have changed.
    pub fn windows_changed(&self, before: &[WindowInfo], now: &[WindowInfo]) {
        for (host, computer) in &self.all {
            let its = |all: &[WindowInfo]| -> Vec<u64> { all.iter().filter(|w| w.host.as_ref() == Some(host)).map(|w| w.id).collect() };
            if its(before) != its(now) {
                computer.ask(Ask::Look);
            }
        }
    }

    /// Forgets why setting `host` up failed, as it is tried again.
    pub fn clear_failure(&mut self, host: &str) {
        if let Some(c) = self.all.get_mut(host) {
            c.failure = None;
        }
    }

    /// Of `showing`, the computers missing Olo's programs whose alert
    /// hasn't been offered since they were found so: each offered once.
    pub fn take_offers(&mut self, showing: &[String]) -> Vec<String> {
        let mut offer = Vec::new();
        for (host, c) in &mut self.all {
            if !c.offered && showing.contains(host) && matches!(c.line, Line::NotSetUp { .. } | Line::OtherBuild { .. }) {
                c.offered = true;
                offer.push(host.clone());
            }
        }
        offer
    }

    /// Gives `host` this computer's build of Olo's programs (`start`), or
    /// stops doing so.
    pub fn set_up(&self, host: &str, start: bool) {
        if let Some(c) = self.all.get(host) {
            c.ask(if start { Ask::SetUp } else { Ask::StopSetUp });
        }
    }

    /// The person is at `host`, or asks for it: what runs there is looked at
    /// again, and a lost connection tried again now.
    pub fn look(&mut self, host: &str, proxy: &Proxy) {
        match self.all.get(host) {
            Some(c) if c.ask.is_some() => c.ask(Ask::Look),
            Some(_) => self.start(host, proxy),
            None => {}
        }
    }
}

/// Runs a follower of `host` until it ends, or until nothing asks it any
/// more.
fn listen(host: &str, number: u64, asked: mpsc::Receiver<Ask>, proxy: &Proxy) -> std::io::Result<()> {
    let program = olo_xdg::find_program("olo-remote").ok_or_else(|| std::io::Error::other("olo-remote isn't installed"))?;
    let mut child = Command::new(program).args([host, "--follow"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
    let (Some(to), Some(from)) = (child.stdin.take(), child.stdout.take()) else { return Ok(()) };
    std::thread::Builder::new().name("deskbar-far-asks".into()).spawn(move || pass_on(&asked, to))?;
    for line in BufReader::new(from).lines() {
        match serde_json::from_str(&line?) {
            Ok(said) => proxy.send(Msg::Far(host.to_owned(), number, Heard::Say(said))),
            Err(e) => tracing::warn!("olo-remote said something not understood: {e}"),
        }
    }
    child.wait().map(drop)
}

fn pass_on(asked: &mpsc::Receiver<Ask>, mut to: ChildStdin) {
    for ask in asked {
        let Ok(line) = serde_json::to_string(&ask) else { continue };
        if writeln!(to, "{line}").and_then(|()| to.flush()).is_err() {
            return;
        }
    }
}

/// Runs `olo-remote` for `words` of `host`. If that fails, a notification
/// says why.
pub fn run(host: &str, words: &[String]) {
    let quoted = |word: &str| format!("'{}'", word.replace('\'', r"'\''"));
    let words: Vec<String> = [host].into_iter().chain(words.iter().map(String::as_str)).map(quoted).collect();
    crate::spawn(&format!("olo-remote --tell {}", words.join(" ")));
}

/// The computers the person can choose from: those their ssh has a name
/// for, and those workspaces have already.
pub fn known(used: impl Iterator<Item = String>) -> Vec<String> {
    let config = std::env::home_dir().and_then(|home| std::fs::read_to_string(home.join(".ssh/config")).ok()).unwrap_or_default();
    let mut all: Vec<String> = used.chain(named_in(&config)).filter(|h| h != HERE).collect();
    all.sort_by_key(|h| host_name(h).to_lowercase());
    all.dedup();
    all
}

/// The names an ssh configuration has for single computers.
fn named_in(config: &str) -> Vec<String> {
    let hosts = config.lines().filter_map(|line| {
        let (word, rest) = line.trim().split_once(|c: char| c.is_whitespace() || c == '=')?;
        word.eq_ignore_ascii_case("host").then_some(rest)
    });
    hosts
        .flat_map(|names| names.split_whitespace().map(|n| n.trim_matches('"').to_owned()).collect::<Vec<_>>())
        .filter(|name| !name.contains(['*', '?', '!', '=']) && olo_protocol::far::valid_host(name))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Patterns and exclusions are no computer to connect to.
    #[test]
    fn only_single_computers_of_an_ssh_configuration_are_offered() {
        let config = "Host *\n  User me\nhost build nas\n Host=web\nHost *.example.com !bad\n  HostName x\nMatch host y\n";
        assert_eq!(named_in(config), ["build", "nas", "web"]);
    }

    /// A lost connection must not leave the last readings or an old
    /// follower's word standing as if they were true now.
    #[test]
    fn what_an_earlier_follower_says_is_not_taken() {
        let mut all = Computers::default();
        all.all.insert("build".into(), Computer::new(7));
        assert!(all.take("build", 6, Heard::Say(Say::Line(Line::Up))).is_none());
        assert!(!all.get("build").unwrap().up());
        assert_eq!(all.take("build", 7, Heard::Say(Say::Line(Line::Up))), Some(false));
        assert!(all.get("build").unwrap().state().is_none());
        all.take("build", 7, Heard::Say(Say::Line(Line::Lost("gone".into()))));
        all.take("build", 7, Heard::Say(Say::Line(Line::Connecting)));
        assert_eq!(all.get("build").unwrap().why("build").as_deref(), Some("gone"));
    }
}
