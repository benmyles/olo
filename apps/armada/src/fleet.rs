//! The Status Board's Fleet view: the tree as an armada at sea (Ben, 2026-12-04: "a super
//! slick visualization of an isometric map … where the isometric icons are beautiful
//! svg's in the olo style that you hand make to represent all the different agents,
//! terminals, screens and it shows in real time what's flowing between them and who is
//! working on what etc and it should be interactive so clicking on something takes you to
//! that agent/terminal etc").
//!
//! - **The lead is the flagship**, its agents the ships astern of it, each behind the one
//!   that started it. A ship is under sail while its agent is live and its sails are
//!   furled when it rests; one that has ended is faded. Under it: its name, and what it
//!   says it is doing.
//! - **Terminals are launches** by the quay; **an agent's screen is a barge** alongside it.
//! - **The harbour** has the quay and its crane (the daemon's jobs), the Token Pool and
//!   the vault.
//! - **What passes** is drawn as it happens, from the daemon's events: a message goes
//!   from its sender's ship to its reader's (from the shore, where a person sent it), a
//!   job from the ship that asked to the quay and its result back, and a ship that waits
//!   for another is tied to it by a dashed line for as long as it waits. The last few are
//!   listed under the chart.
//! - **A click goes there**: to the agent or terminal, the screen, the jobs, the pool,
//!   the vault. Each is a button to agents, named with what the chart shows of it.
//!
//! Nothing moves while nothing passes: a timer runs only while something is in flight.
//! The drawings are the icon set's own (`data/icons/svg/armada-*.svg`, and the flagship,
//! which is the app's icon), on the set's one projection: fronts rise 1 in 4 to the
//! right, sides 1 in 2 to the left. The chart is laid out on those two directions.

use std::{
    cell::RefCell,
    collections::VecDeque,
    rc::Rc,
    time::{Duration, Instant},
};

use olo_armada_proto::EventKind;
use olo_kit::{MouseDownEvent, MouseMoveEvent, PathBuilder, Point, icons};

use super::*;
use crate::board::BoardMsg;

/// Something on the chart that can be gone to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Spot {
    Agent(String),
    Screen(String),
    Quay,
    Pool,
    Vault,
}

/// Where something that passes comes from or goes to.
#[derive(Clone, Debug, PartialEq, Eq)]
enum End {
    Spot(Spot),
    /// The person (a message they sent): from the shore.
    Shore,
}

/// Something passing between two places, drawn while it does.
struct Flow {
    from: End,
    to: End,
    began: Instant,
    /// A warning's (an approval or a question asked): a ring about the ship, not a passage.
    ring: bool,
}

/// How long a passage takes, and how long its trace stays after.
const PASSAGE: Duration = Duration::from_millis(1600);
const TRACE: Duration = Duration::from_millis(700);

/// One thing as the chart has it placed.
#[derive(Clone)]
struct Placed {
    spot: Spot,
    icon: &'static str,
    /// Where it stands: the middle of its foot.
    at: Point<Pixels>,
    size: f32,
    faded: bool,
    name: SharedString,
    under: SharedString,
    mark: Option<StatusMark>,
    /// Whether its name is written under it.
    labelled: bool,
    /// Where its name and what it says were written, once drawn.
    said: Option<Bounds<Pixels>>,
    /// It needs the person (an approval or a question asked, or a decision of its own
    /// on the board): ringed in amber where it lies.
    needs: bool,
    /// Something of its own on the board is a decision for the person or is blocked: an
    /// amber mark after its name.
    flagged: bool,
}

impl Placed {
    fn rect(&self) -> Bounds<Pixels> {
        Bounds { origin: point(self.at.x - px(self.size / 2.0), self.at.y - px(self.size * 0.94)), size: size(px(self.size), px(self.size)) }
    }

    /// All of it: its drawing with its name and what it says under it, which the pointer
    /// presses too (a press on a ship's name went nowhere).
    fn reach(&self) -> Bounds<Pixels> {
        match self.said {
            Some(said) => self.rect().union(&said),
            None => self.rect(),
        }
    }

    fn middle(&self) -> Point<Pixels> {
        point(self.at.x, self.at.y - px(self.size * 0.42))
    }
}

#[derive(Default)]
pub struct Fleet {
    /// The size each drawing was last shown at: what stands in for it, at that size,
    /// while it is made for a new one (a window resized had its ships gone from the
    /// water until each was ready).
    sizes: RefCell<std::collections::HashMap<&'static str, f32>>,
    hover: Option<Spot>,
    flows: Vec<Flow>,
    tick: Option<olo_kit::TimerId>,
    /// The latest of what passed, the newest first: when, and what.
    signals: VecDeque<(String, String)>,
    /// The chart as it was last drawn, for the pointer.
    placed: Rc<RefCell<Vec<Placed>>>,
}

#[derive(Clone)]
pub enum FleetMsg {
    Over(Point<Pixels>),
    Left,
    Pressed(Point<Pixels>),
    Tick,
}

/// The sea's colour and the land's, of the look that is on.
fn sea(p: &olo_theme::Palette) -> (Rgba, Rgba, Rgba) {
    let dark = p.mode == ThemeMode::Dark;
    let water = olo_theme::mix(p.document_background, [0x2f, 0x7f, 0xe6, 0xFF], if dark { 0.22 } else { 0.13 });
    let wave = olo_theme::mix(water, if dark { olo_theme::WHITE } else { [0x1f, 0x58, 0xc8, 0xFF] }, if dark { 0.10 } else { 0.14 });
    let sand = olo_theme::mix(p.document_background, [0xe9, 0xc9, 0x7f, 0xFF], if dark { 0.34 } else { 0.62 });
    (water, wave, sand)
}

/// The neutral ink of what passes (a trace, a tether): slate, never a status colour.
fn slate(p: &olo_theme::Palette) -> Rgba {
    if p.mode == ThemeMode::Dark { [0x8C, 0x9D, 0xB3, 0xFF] } else { [0x5E, 0x6E, 0x84, 0xFF] }
}

impl ArmadaApp {
    /// What passed, from one of the daemon's events: drawn if the chart shows, listed
    /// either way.
    pub(crate) fn fleet_event(&mut self, ev: &olo_armada_proto::ArmadaEvent, cx: &mut Cx<Self>) {
        if self.active_tree.as_deref() != Some(ev.tree_id.as_str()) {
            return;
        }
        let agent = |handle: &Option<String>| handle.clone().map(|h| End::Spot(Spot::Agent(h)));
        let (flow, said) = match ev.kind {
            EventKind::PeerMessage | EventKind::RelayedMessage => {
                let to = ev.handle.clone().unwrap_or_default();
                let sender = ev.payload.get("envelope").and_then(|e| e.get("sender_agent")).and_then(|s| s.as_str()).map(str::to_owned);
                let said = match &sender {
                    Some(from) => format!("{from} → {to}: message"),
                    None => format!("You → {to}: message"),
                };
                let from = sender.map_or(End::Shore, |h| End::Spot(Spot::Agent(h)));
                (Some((from, End::Spot(Spot::Agent(to)), false)), said)
            }
            EventKind::JobStarted | EventKind::JobFinished => {
                // (The jobs and the slots they hold are not told of as they change: asked for.)
                self.reload_jobs(cx);
                let name = ev.payload.get("name").and_then(|n| n.as_str()).unwrap_or("a job");
                let by = ev.handle.as_deref().map(|h| format!(" ({h})")).unwrap_or_default();
                if ev.kind == EventKind::JobStarted {
                    (agent(&ev.handle).map(|from| (from, End::Spot(Spot::Quay), false)), format!("Job {name} started{by}"))
                } else {
                    let how = match ev.payload.get("status").and_then(|s| s.as_str()) {
                        Some("succeeded") => "passed".to_owned(),
                        Some("cancelled") => "was cancelled".to_owned(),
                        _ => match ev.payload.get("exit_code").and_then(|c| c.as_i64()) {
                            Some(code) => format!("failed (exit {code})"),
                            None => "failed".to_owned(),
                        },
                    };
                    (agent(&ev.handle).map(|to| (End::Spot(Spot::Quay), to, false)), format!("Job {name} {how}{by}"))
                }
            }
            EventKind::SlotAcquired | EventKind::SlotReleased => {
                self.reload_jobs(cx);
                return;
            }
            EventKind::ApprovalNeeded | EventKind::QuestionNeeded | EventKind::Escalation => (agent(&ev.handle).map(|at| (at.clone(), at, true)), ev.summary.clone()),
            EventKind::AgentStarted | EventKind::AgentDone | EventKind::AgentExited | EventKind::BoardUpdated | EventKind::ResumeMismatch | EventKind::HeldMessageStale => (None, ev.summary.clone()),
            _ => return,
        };
        let fleet = &mut self.board_pane.fleet;
        fleet.signals.push_front((crate::current_hhmm(), said.replace('`', "")));
        fleet.signals.truncate(40);
        let showing = self.tab == MainTab::Board && self.board_pane.view == crate::board::BoardView::Fleet;
        if showing {
            if let Some((from, to, ring)) = flow {
                fleet.flows.push(Flow { from, to, began: Instant::now(), ring });
                if fleet.tick.is_none() {
                    fleet.tick = Some(cx.every(Duration::from_millis(33), || Msg::Board(BoardMsg::Fleet(FleetMsg::Tick))));
                }
            }
            cx.invalidate();
        }
    }

    /// The tree's jobs and the daemon's slots, asked for again.
    fn reload_jobs(&mut self, cx: &mut Cx<Self>) {
        let (Some(conn), Some(tree_id)) = (self.conn.clone(), self.active_tree.clone()) else { return };
        cx.work(
            move || {
                let jobs = match conn.call(Request::JobList { tree_id: tree_id.clone() }) {
                    Ok(ResponseData::Jobs(jobs)) => Some(jobs),
                    _ => None,
                };
                let slots = match conn.call(Request::SlotList) {
                    Ok(ResponseData::Slots(slots)) => Some(slots),
                    _ => None,
                };
                (tree_id, jobs, slots)
            },
            |(tree_id, jobs, slots)| Msg::JobsLoaded(tree_id, jobs, slots),
        );
    }

    pub(crate) fn fleet_message(&mut self, msg: FleetMsg, cx: &mut Cx<Self>) {
        match msg {
            FleetMsg::Tick => {
                let fleet = &mut self.board_pane.fleet;
                fleet.flows.retain(|f| f.began.elapsed() < PASSAGE + TRACE);
                let showing = self.tab == MainTab::Board && self.board_pane.view == crate::board::BoardView::Fleet;
                if fleet.flows.is_empty() || !showing {
                    fleet.flows.clear();
                    if let Some(tick) = fleet.tick.take() {
                        cx.cancel(tick);
                    }
                }
                cx.invalidate();
            }
            FleetMsg::Over(at) => {
                let over = self.fleet_spot_at(at);
                if over != self.board_pane.fleet.hover {
                    self.board_pane.fleet.hover = over;
                    cx.invalidate();
                }
            }
            FleetMsg::Left => {
                if self.board_pane.fleet.hover.take().is_some() {
                    cx.invalidate();
                }
            }
            FleetMsg::Pressed(at) => {
                let Some(spot) = self.fleet_spot_at(at) else { return };
                self.board_pane.fleet.hover = None;
                match spot {
                    Spot::Agent(handle) => {
                        self.selected_agent = Some(handle);
                        if let Some(row) = self.ordered_agents().iter().position(|(a, _)| Some(&a.handle) == self.selected_agent.as_ref()) {
                            self.agent_list.state_mut().select(row);
                        }
                        self.sync_terminal_for_selected(cx);
                        self.message(Msg::SelectTab(MainTab::Agent.index()), cx);
                    }
                    Spot::Screen(id) => {
                        self.screens_pane.select_named(&id);
                        self.message(Msg::SelectTab(MainTab::Screens.index()), cx);
                    }
                    Spot::Quay => self.message(Msg::Board(BoardMsg::View(0)), cx),
                    Spot::Pool => self.message(Msg::SelectTab(MainTab::TokenPool.index()), cx),
                    Spot::Vault => self.message(Msg::SelectTab(MainTab::Vault.index()), cx),
                }
            }
        }
    }

    /// What of the chart is at `at` (the nearest thing whose drawing it is on).
    fn fleet_spot_at(&self, at: Point<Pixels>) -> Option<Spot> {
        let placed = self.board_pane.fleet.placed.borrow();
        placed.iter().rev().find(|p| p.rect().contains(&at)).or_else(|| placed.iter().rev().find(|p| p.reach().contains(&at))).map(|p| p.spot.clone())
    }

    /// The chart laid out in `b`: everything placed, the farthest first; a ship's size;
    /// how many lines of what each says there is room for; and how many of the fleet
    /// the well had no room for at all.
    fn fleet_places(&self, b: Bounds<Pixels>) -> (Vec<Placed>, f32, usize, usize, bool) {
        // The ships: the agents as a tree, the lead ahead (to the right), each agent's
        // own astern of it; siblings abreast, a lane each.
        let ships: Vec<&AgentView> = self.agents.iter().filter(|a| a.role.as_deref() != Some(TERMINAL_ROLE)).collect();
        let launches: Vec<&AgentView> = self.agents.iter().filter(|a| a.role.as_deref() == Some(TERMINAL_ROLE)).collect();
        let is_root = |a: &AgentView| a.parent_handle.as_ref().is_none_or(|p| !ships.iter().any(|s| &s.handle == p));
        let mut slots: Vec<(usize, f32, &AgentView)> = Vec::new();
        let mut next_lane = 0.0f32;
        fn place<'a>(agent: &'a AgentView, depth: usize, ships: &[&'a AgentView], next_lane: &mut f32, slots: &mut Vec<(usize, f32, &'a AgentView)>) -> f32 {
            let children: Vec<&AgentView> = ships.iter().copied().filter(|s| s.parent_handle.as_deref() == Some(agent.handle.as_str()) && s.handle != agent.handle).collect();
            // (No deeper than the tree could be: a loop of parents ends here.)
            let lane = if children.is_empty() || depth > ships.len() {
                let lane = *next_lane;
                *next_lane += 1.0;
                lane
            } else {
                let lanes: Vec<f32> = children.iter().map(|c| place(c, depth + 1, ships, next_lane, slots)).collect();
                (lanes[0] + lanes[lanes.len() - 1]) / 2.0
            };
            slots.push((depth, lane, agent));
            lane
        }
        let mut roots: Vec<&AgentView> = ships.iter().copied().filter(|a| is_root(a)).collect();
        roots.sort_by_key(|a| (a.role.as_deref() != Some("lead"), a.handle.clone()));
        for root in roots {
            place(root, 0, &ships, &mut next_lane, &mut slots);
        }
        // The formation: a generation a line, each line along the front (a ship and a
        // half apart, rising 1 in 4 to the right, as every front edge of the drawings
        // does), an agent over the middle of those it started, and the lines far enough
        // apart that a ship's name and what it says are clear of the sails under them.
        // (Abreast, the ships take the width there is, up to two and a half ships apart:
        // what each says under its name has that room to be read in.)
        let (bw, bh) = (f32::from(b.size.width), f32::from(b.size.height));
        let lanes = slots.iter().map(|(_, lane, _)| *lane).fold(0.0f32, f32::max);
        let apart = |z: f32| if lanes <= 0.0 { 1.5 * z } else { ((bw - 24.0 - 1.7 * z) / lanes).clamp(1.5 * z, 2.5 * z) };
        let offset = |z: f32, depth: usize, lane: f32| {
            let (s, row) = (apart(z), 1.1 * z + 58.0);
            (lane * s, depth as f32 * row - lane * s / 4.0)
        };
        let extent = |z: f32| {
            let mut ends: Option<(f32, f32, f32, f32)> = None;
            for (depth, lane, _) in &slots {
                let (x, y) = offset(z, *depth, *lane);
                ends = Some(ends.map_or((x, x, y, y), |(x0, x1, y0, y1)| (x0.min(x), x1.max(x), y0.min(y), y1.max(y))));
            }
            ends.unwrap_or_default()
        };
        let berths = launches.len() + self.screens.iter().filter(|s| s.assigned_agent.as_deref().is_none_or(|h| !ships.iter().any(|a| a.handle == h))).count();
        // (Boats lie off the quay three abreast, a row behind a row: as many rows as
        // there are boats for, each a boat's depth further off shore.)
        const ABREAST: usize = 3;
        let berth_rows = berths.div_ceil(ABREAST);
        // Where the lead stands for ships of size `z`, or None where the formation
        // doesn't fit the well: in the middle of it, and moved down by as much as
        // keeps every ship clear of the harbour (top left: the lines rise to the right,
        // so it is the ships at the left that meet it).
        let stands = |z: f32| -> Option<(f32, f32)> {
            let (x0, x1, y0, y1) = extent(z);
            let (wide, tall) = ((x1 - x0) + 1.7 * z, (y1 - y0) + 1.25 * z + 48.0);
            if wide > bw - 12.0 || tall > bh - 12.0 {
                return None;
            }
            let lead_x = (bw - wide) / 2.0 + 0.85 * z - x0;
            let mut lead_y = (bh - tall) / 2.0 + 1.2 * z - y0;
            // (The harbour's near edge: it rises 1 in 4 to the right, as the lines do, and
            // ends where the quay does. Boats lying off it take a ship's depth more.)
            let harbour_right = 56.0 + 4.72 * z;
            let off_shore = if berths > 0 { z + 30.0 + (berth_rows - 1) as f32 * 0.92 * z } else { 0.0 };
            let shore_at = |x: f32| 34.0 + 1.925 * z - 0.25 * (x - (56.0 + 0.4 * z)) + 0.09 * z + 18.0 + off_shore;
            let down = slots
                .iter()
                .map(|(depth, lane, _)| (offset(z, *depth, *lane), if *depth == 0 { 1.3 } else { 1.12 }))
                .filter(|((x, _), _)| lead_x + x - 0.75 * z < harbour_right)
                .map(|((x, y), tall)| shore_at(lead_x + x - 0.6 * z) + tall * z - (lead_y + y))
                .fold(0.0f32, f32::max);
            lead_y += down;
            (lead_y + y1 + 48.0 <= bh - 6.0).then_some((lead_x, lead_y))
        };
        // A ship's size: the largest at which that fits. (No smaller than the harbour
        // can be read at: under 56 points a boat off the quay lay over what the crane
        // says, and under 42 the buildings' names ran into each other.)
        let least = if berths > 0 { 56.0 } else { 42.0 };
        let mut z = 96.0f32;
        while z > least && stands(z).is_none() {
            z -= 2.0;
        }
        // A well the formation doesn't fit under its harbour, at the least size (a tile
        // half the screen high or a third; a narrow one with a large fleet): the fleet
        // in line ahead. The lead is at the right, those it started astern of it, a
        // generation after a generation, the boats last; a second line under the first
        // where there is the height. The harbour gives way: its buildings are the tabs
        // beside this one. (The formation ran out of the well there, only the quay's
        // end left in it.)
        let formation = stands(z);
        let (mut under_lines, mut more) = (3usize, 0usize);
        // (Who waits for whom is drawn between ships of one line or of the formation:
        // between two lines of ships it crossed the names under the first.)
        let mut tied = true;
        let mut line_posts: Option<Vec<Point<Pixels>>> = None;
        if formation.is_none() {
            let n = slots.len() + berths;
            let mut rows = 1usize;
            // (As few lines as hold them all, each no lower than a ship and its name need:
            // a ship as large as its line's height allows, and no nearer the next than
            // its name needs.)
            let (row_h, nearest, across) = loop {
                let row_h = (bh - 8.0) / rows as f32;
                z = ((row_h - 46.0) / 1.09).clamp(30.0, 72.0);
                let nearest = (1.16 * z + 14.0).max(76.0);
                let across = (((bw - 16.0) / nearest).floor() as usize).max(1);
                if across * rows >= n || (bh - 8.0) / (rows as f32 + 1.0) < 84.0 {
                    break (row_h, nearest, across);
                }
                rows += 1;
            };
            let shown = n.min(across * rows);
            more = n - shown;
            tied = rows == 1;
            let spare = row_h - 18.0 - 1.09 * z;
            under_lines = if spare >= 28.0 {
                2
            } else if spare >= 14.0 {
                1
            } else {
                0
            };
            let block = 1.09 * z + 18.0 + 14.0 * under_lines as f32;
            // (Each line's ships share the width there is, to a limit: what each says has
            // that room; a short line stands in the middle.)
            let in_a_row = shown.div_ceil(rows).max(1);
            let pitch = ((bw - 16.0) / in_a_row as f32).clamp(nearest, 190.0);
            line_posts = Some(
                (0..shown)
                    .map(|i| {
                        let (row, k) = (i / in_a_row, i % in_a_row);
                        let here = (shown - row * in_a_row).min(in_a_row);
                        let right = (bw + here as f32 * pitch) / 2.0;
                        point(b.left() + px(right - pitch / 2.0 - k as f32 * pitch), b.top() + px(4.0 + row as f32 * row_h + ((row_h - block) / 2.0).max(0.0) + 1.09 * z))
                    })
                    .collect(),
            );
        }
        let (lead_x, lead_y) = formation.unwrap_or_default();
        // (In line, a ship's place is by its generation and then its lane.)
        let mut in_line: Vec<usize> = (0..slots.len()).collect();
        in_line.sort_by(|x, y| (slots[*x].0, slots[*x].1).partial_cmp(&(slots[*y].0, slots[*y].1)).unwrap_or(std::cmp::Ordering::Equal));

        // The harbour, top left: the vault, the pool and the quay along the shore.
        let shore = point(b.left() + px(12.0 + 0.72 * z), b.top() + px(12.0 + 1.62 * z));
        let along = |k: f32| point(shore.x + px(k * 1.48 * z), shore.y - px(k * 0.37 * z));
        let mut placed: Vec<Placed> = Vec::new();
        let running = self.jobs.iter().filter(|j| j.status == JobStatus::Running).count();
        let waiting = self.jobs.iter().filter(|j| j.status == JobStatus::Queued).count();
        let jobs_said = match (running, waiting) {
            (0, 0) => "idle".to_owned(),
            (r, 0) => olo_kit::words::count(r as u64, "1 job running", "{n} jobs running"),
            (r, w) => format!("{r} running · {w} waiting"),
        };
        let building = 0.86 * z;
        if line_posts.is_none() {
            placed.push(Placed {
                spot: Spot::Vault,
                icon: "vault",
                at: along(0.0),
                size: building,
                faded: false,
                name: "Vault".into(),
                under: olo_kit::words::count(self.vault.items.len() as u64, "1 item", "{n} items").into(),
                mark: None,
                labelled: true,
                said: None,
                needs: false,
                flagged: false,
            });
            let pool_said = if !self.pool.running { "not running".to_owned() } else { olo_kit::words::count(self.pool.accounts.len() as u64, "1 account", "{n} accounts") };
            placed.push(Placed {
                spot: Spot::Pool,
                icon: "token-pool",
                at: along(1.0),
                size: building,
                faded: !self.pool.running,
                name: "Token Pool".into(),
                under: pool_said.into(),
                mark: None,
                labelled: true,
                said: None,
                needs: false,
                flagged: false,
            });
            placed.push(Placed {
                spot: Spot::Quay,
                icon: "armada-crane",
                at: along(2.0),
                size: building * 1.12,
                faded: false,
                name: "Jobs".into(),
                under: jobs_said.into(),
                mark: (running > 0).then_some(StatusMark::Busy),
                labelled: true,
                said: None,
                needs: false,
                flagged: false,
            });
        }

        // The launches (terminals) lie off the shore, before the buildings; screens no
        // agent has lie beyond them.
        let mut berth = 0usize;
        let ships_n = slots.len();
        let moor = |berth: &mut usize| -> Option<Point<Pixels>> {
            let (row, place) = (*berth / ABREAST, *berth % ABREAST);
            *berth += 1;
            // (In line: astern of the last ship, where the well has room for it.)
            if let Some(posts) = &line_posts {
                return posts.get(ships_n + *berth - 1).copied();
            }
            let on_shore = along(2.2 - place as f32 * 0.86);
            // (A row behind lies off the one before and half a berth back along the shore,
            // as boats rafted on a mooring do: away from where the fleet sails.)
            Some(point(on_shore.x + px((0.62 - row as f32 * 0.43) * z), on_shore.y + px((0.98 + row as f32 * 0.92) * z + 8.0)))
        };
        for agent in &launches {
            let Some(at) = moor(&mut berth) else { continue };
            placed.push(Placed {
                spot: Spot::Agent(agent.handle.clone()),
                icon: "armada-launch",
                at,
                size: 0.74 * z,
                faded: !agent.state.is_live(),
                name: agent.handle.clone().into(),
                under: SharedString::default(),
                mark: None,
                labelled: true,
                said: None,
                needs: false,
                flagged: false,
            });
        }

        let lead_at = point(b.left() + px(lead_x), b.top() + px(lead_y));
        let mut ship_at: Vec<(String, Point<Pixels>)> = Vec::new();
        for (i, (depth, lane, agent)) in slots.iter().enumerate() {
            let at = match &line_posts {
                Some(posts) => match in_line.iter().position(|slot| *slot == i).and_then(|rank| posts.get(rank)) {
                    Some(at) => *at,
                    None => continue,
                },
                None => {
                    let (dx, dy) = offset(z, *depth, *lane);
                    point(lead_at.x + px(dx), lead_at.y + px(dy))
                }
            };
            let lead = *depth == 0;
            let live = agent.state.is_live();
            let under_sail = matches!(agent.state, AgentState::Working | AgentState::Starting);
            let icon = match (lead, under_sail) {
                (true, true) => "agent-armada",
                (true, false) => "armada-flagship-moored",
                (false, true) => "armada-ship",
                (false, false) => "armada-ship-moored",
            };
            let own = |section: BoardSection| self.board.iter().find(|e| e.section == section && e.owner.as_deref() == Some(agent.handle.as_str())).map(|e| e.text.clone());
            let (doing, decision, blocked) = (own(BoardSection::Doing), own(BoardSection::DecisionsForOwner), own(BoardSection::BlockedOn).is_some());
            // (What needs the person is said first: its decision for them, before what
            // it is doing meanwhile.)
            let under = match (&agent.status_note, doing, &decision) {
                (_, _, Some(decision)) => decision.clone(),
                (Some(note), _, _) if !note.trim().is_empty() && live => note.trim().to_owned(),
                (_, Some(doing), _) if live => doing,
                _ => agent_subline(agent),
            };
            ship_at.push((agent.handle.clone(), at));
            placed.push(Placed {
                spot: Spot::Agent(agent.handle.clone()),
                icon,
                at,
                size: if lead { 1.16 * z } else { z },
                faded: !live,
                name: agent.handle.clone().into(),
                under: under.into(),
                mark: Some(state_mark(&agent.state)),
                labelled: true,
                said: None,
                needs: agent.state.needs_attention() || decision.is_some(),
                flagged: decision.is_some() || blocked,
            });
        }
        // Screens: alongside the agent that has them, or moored by the quay.
        let mut alongside: std::collections::HashMap<&str, f32> = std::collections::HashMap::new();
        for screen in &self.screens {
            let owner = screen.assigned_agent.as_deref().and_then(|h| ship_at.iter().find(|(handle, _)| handle == h));
            let (at, labelled) = match owner {
                Some((handle, ship)) => {
                    let n = alongside.entry(handle.as_str()).or_insert(0.0);
                    let at = point(ship.x + px((0.58 + *n * 0.42) * z), ship.y + px((0.2 + *n * 0.21) * z));
                    *n += 1.0;
                    (at, false)
                }
                None => match moor(&mut berth) {
                    Some(at) => (at, true),
                    None => continue,
                },
            };
            placed.push(Placed {
                spot: Spot::Screen(screen.screen_id.clone()),
                icon: "armada-barge",
                at,
                size: 0.56 * z,
                faded: !screen.running,
                name: screen.name.clone().into(),
                under: match &screen.assigned_agent {
                    Some(agent) => format!("{agent}’s screen").into(),
                    None => "unassigned".into(),
                },
                mark: None,
                labelled,
                said: None,
                needs: false,
                flagged: false,
            });
        }
        placed.sort_by(|x, y| f32::from(x.at.y).total_cmp(&f32::from(y.at.y)));
        (placed, z, under_lines, more, tied)
    }

    fn paint_fleet(&self, g: &mut Painter, b: Bounds<Pixels>) {
        let p = theme::palette();
        let (water, wave, sand) = sea(&p);
        let inner = style::inset(g, b, 2.0);
        style::fill_rect(g, inner, style::c(water));
        let (mut placed, z, under_lines, more, tied) = self.fleet_places(inner);
        let fleet = &self.board_pane.fleet;
        // (Where each one's name and words were written: its, once the drawing is done.)
        let mut written: Vec<(Spot, Bounds<Pixels>)> = Vec::new();
        g.with_content_mask(Some(olo_kit::ContentMask { bounds: inner }), |g| {
            // The sea: short strokes along the swell, in rows that go back with the sides.
            let stroke = px(style::line_pixels(g.scale_factor()) / g.scale_factor());
            let (w, h) = (f32::from(inner.size.width), f32::from(inner.size.height));
            let mut row = 0;
            let mut y = 18.0;
            while y < h + 40.0 {
                let mut x = -20.0 + (row % 3) as f32 * 31.0;
                while x < w + 40.0 {
                    let at = point(inner.left() + px(x), inner.top() + px(y - x * 0.07));
                    let mut path = PathBuilder::stroke(stroke);
                    path.move_to(at);
                    path.line_to(point(at.x + px(11.0), at.y - px(2.75)));
                    if let Ok(path) = path.build() {
                        g.paint_path(path, style::c(wave));
                    }
                    x += 93.0;
                }
                y += 27.0;
                row += 1;
            }

            // The harbour's ground: a quay of sand along the front, under its buildings.
            if let (Some(first), Some(last)) = (placed.iter().find(|x| x.spot == Spot::Vault), placed.iter().find(|x| x.spot == Spot::Quay)) {
                let back = point(px(-0.52 * z), px(-0.26 * z));
                // (Forward of the buildings by what their names and what they say take.)
                let fore = point(px(0.3 * z + 60.0), px(0.15 * z + 30.0));
                // (From past the well's left edge, as a shore runs on: the first building's
                // name and what it says are over sand, not over the quay's end.)
                let (l, r) = (point(first.at.x - px(1.4 * z), first.at.y + px(0.35 * z)), point(last.at.x + px(0.74 * z), last.at.y - px(0.185 * z)));
                let land = [point(l.x + back.x, l.y + back.y), point(r.x + back.x, r.y + back.y), point(r.x + fore.x, r.y + fore.y), point(l.x + fore.x, l.y + fore.y)];
                let mut face = PathBuilder::fill();
                face.add_polygon(&land, true);
                if let Ok(path) = face.build() {
                    g.paint_path(path, style::c(sand));
                }
                // (Its thickness, down from the near edges.)
                let t = px(0.09 * z);
                let mut edge = PathBuilder::fill();
                edge.add_polygon(&[land[3], land[2], point(land[2].x, land[2].y + t), point(land[3].x, land[3].y + t)], true);
                edge.add_polygon(&[land[0], land[3], point(land[3].x, land[3].y + t), point(land[0].x, land[0].y + t)], true);
                if let Ok(path) = edge.build() {
                    g.paint_path(path, style::c(olo_theme::mix(sand, olo_theme::BLACK, 0.28)));
                }
                let mut line = PathBuilder::stroke(stroke);
                line.add_polygon(&[land[0], land[1], land[2], point(land[2].x, land[2].y + t), point(land[3].x, land[3].y + t), point(land[0].x, land[0].y + t)], true);
                if let Ok(path) = line.build() {
                    g.paint_path(path, style::c(olo_theme::mix(sand, olo_theme::BLACK, 0.55)));
                }
            }

            let find = |end: &End| -> Option<Point<Pixels>> {
                match end {
                    End::Spot(spot) => placed.iter().find(|x| &x.spot == spot).map(Placed::middle),
                    End::Shore => placed.iter().find(|x| x.spot == Spot::Vault).map(|x| point(x.at.x - px(0.2 * z), x.at.y + px(0.5 * z))),
                }
            };
            let dashed = |g: &mut Painter, from: Point<Pixels>, ctrl: Point<Pixels>, to: Point<Pixels>, ink: Hsla, width: f32| {
                let mut path = PathBuilder::stroke(px(width)).dash_array(&[px(5.0), px(4.0)]);
                path.move_to(from);
                path.curve_to(to, ctrl);
                if let Ok(path) = path.build() {
                    g.paint_path(path, ink);
                }
            };

            // Who waits for whom: a ship tied to the one it waits on, by a line over the
            // masts of any between them (through them, it read as a chain of three), with
            // an arrow at the one waited on.
            let ink = style::c(slate(&p));
            let top_of = |spot: &Spot| placed.iter().find(|x| &x.spot == spot).map(|x| point(x.at.x, x.at.y - px(x.size * 0.9)));
            for agent in self.agents.iter().filter(|_| tied) {
                if !agent.state.is_live() {
                    continue;
                }
                let on = match &agent.wait_state {
                    olo_armada_proto::WaitState::WaitingForLane(handle) => Some(handle.clone()),
                    olo_armada_proto::WaitState::WaitingForLead => self.agents.iter().find(|a| a.role.as_deref() == Some("lead")).map(|a| a.handle.clone()),
                    _ => None,
                };
                if let (Some(from), Some(to)) = (top_of(&Spot::Agent(agent.handle.clone())), on.and_then(|h| top_of(&Spot::Agent(h)))) {
                    let reach = f32::from(to.x - from.x).hypot(f32::from(to.y - from.y));
                    if reach < 1.0 {
                        continue;
                    }
                    let ctrl = point((from.x + to.x) / 2.0, from.y.min(to.y) - px((0.16 * reach).max(0.3 * z)));
                    dashed(g, from, ctrl, to, ink.opacity(0.8), 1.25);
                    // (The arrow: along the line's last of its way.)
                    let (dx, dy) = (f32::from(to.x - ctrl.x), f32::from(to.y - ctrl.y));
                    let len = dx.hypot(dy).max(0.001);
                    let (ux, uy) = (dx / len, dy / len);
                    let back = point(to.x - px(ux * 7.0), to.y - px(uy * 7.0));
                    let mut head = PathBuilder::fill();
                    head.add_polygon(&[to, point(back.x - px(uy * 3.5), back.y + px(ux * 3.5)), point(back.x + px(uy * 3.5), back.y - px(ux * 3.5))], true);
                    if let Ok(path) = head.build() {
                        g.paint_path(path, ink.opacity(0.9));
                    }
                }
            }

            // Under what the pointer is over: a ring on the water.
            let ring = |g: &mut Painter, at: Point<Pixels>, across: f32, ink: Hsla, width: f32| {
                // (Open at the front, where the name is written under the ship: closed, it
                // ran through the name. Round the back, from one side of the gap to the
                // other.)
                let mut path = PathBuilder::stroke(px(width));
                let gap = 0.2 * std::f32::consts::PI;
                let (from, to) = (std::f32::consts::FRAC_PI_2 + gap, std::f32::consts::FRAC_PI_2 - gap + std::f32::consts::TAU);
                for k in 0..=48 {
                    let t = from + (to - from) * k as f32 / 48.0;
                    let pt = point(at.x + px(across / 2.0 * t.cos()), at.y + px(across * 0.18 * t.sin()));
                    if k == 0 { path.move_to(pt) } else { path.line_to(pt) }
                }
                if let Ok(path) = path.build() {
                    g.paint_path(path, ink);
                }
            };
            // (A ship that needs the person lies in an amber ring until it is answered; the
            // agent chosen in the tree, in a fine one of the selection's colour.)
            for item in placed.iter().filter(|x| x.needs) {
                ring(g, point(item.at.x, item.at.y - px(item.size * 0.06)), item.size * 1.16, style::c(AMBER_WARN), 2.0);
            }
            if let Some(chosen) = self.selected_agent.as_ref().and_then(|handle| placed.iter().find(|x| x.spot == Spot::Agent(handle.clone()))) {
                ring(g, point(chosen.at.x, chosen.at.y - px(chosen.size * 0.06)), chosen.size * 1.02, style::c(p.keyboard_navigation).opacity(0.55), 1.25);
            }
            if let Some(over) = fleet.hover.as_ref().and_then(|spot| placed.iter().find(|x| &x.spot == spot)) {
                ring(g, point(over.at.x, over.at.y - px(over.size * 0.06)), over.size * 1.08, style::c(p.keyboard_navigation), 2.0);
            }

            // Everything, the farthest first.
            let scale = g.scale_factor();
            for item in &placed {
                let draw = |g: &mut Painter, rect: Bounds<Pixels>| {
                    if item.faded {
                        icons::paint_faded(g, rect, item.icon, 0.45);
                    } else {
                        icons::paint(g, rect, item.icon);
                    }
                };
                // (Asked for at its size, which marks the chart to be drawn again when
                // it is ready; until then the one made for the size it had stands in
                // for it, on the same foot, a pixel of it to a pixel as ever.)
                let ready = icons::bitmap(item.icon, (item.size * scale).round().max(1.0) as u32).is_some();
                draw(g, style::snap(g, item.rect()));
                if ready {
                    fleet.sizes.borrow_mut().insert(item.icon, item.size);
                } else if let Some(had) = fleet.sizes.borrow().get(item.icon).copied() {
                    draw(g, style::snap(g, Placed { size: had, ..item.clone() }.rect()));
                }
            }
            // Their names over the sea, under each: one size and weight for all.
            let text = style::c(p.document_text);
            let quiet = style::secondary_text(&p);
            for item in placed.iter().filter(|x| x.labelled) {
                // (As wide as there is sea for it: a ship with none beside it has more.)
                // (To the nearest thing beside it that has a name of its own.)
                let beside = placed
                    .iter()
                    .filter(|other| other.labelled && other.spot != item.spot && (other.at.y - item.at.y).abs() < px(0.75 * z))
                    .map(|other| f32::from((other.at.x - item.at.x).abs()))
                    .fold(3.2 * z, f32::min);
                let room = px((beside - 12.0).clamp(58.0, 3.0 * z));
                let line = item.at.y + px(9.0);
                let name_w = style::text_width(item.name.clone(), style::SMALL_SIZE, style::ui_font(FontWeight::BOLD)).min(room);
                let mark_room = if item.mark.is_some() { px(12.0) } else { px(0.0) };
                let left = (item.at.x - (name_w + mark_room) / 2.0).clamp(inner.left() + px(4.0), (inner.right() - name_w - mark_room - px(4.0)).max(inner.left() + px(4.0)));
                if let Some(mark) = item.mark {
                    paint_status_mark(g, point(left + px(4.0), line), 7.0, mark, water);
                }
                style::label_fit(g, left + mark_room, line, style::Align::Left, item.name.clone(), style::SMALL_SIZE, style::ui_font(FontWeight::BOLD), if item.faded { quiet } else { text }, room);
                // (Flagged on the board, a decision for the person or blocked: the amber
                // mark after its name, as the board's own sections have it.)
                let flag_room = if item.flagged { px(13.0) } else { px(0.0) };
                if item.flagged {
                    paint_status_mark(g, point(left + mark_room + name_w + px(8.0), line), 7.5, StatusMark::Warning, water);
                }
                let (mut said_left, mut said_right, mut said_bottom) = (left, left + mark_room + name_w + flag_room, line + px(8.0));
                if !item.under.is_empty() && under_lines > 0 {
                    // (What it says, on as many as three lines where one cuts it: each
                    // centred under the name, and kept inside the well.)
                    let font = style::ui_font(FontWeight::NORMAL);
                    let lines = wrapped(&item.under, f32::from(room), under_lines, style::DETAIL_SIZE, &font);
                    // (A line under a line by 14 points: nearer, the review read two lines
                    // of one caption as crowding each other.)
                    for (n, said) in lines.into_iter().enumerate() {
                        let said = SharedString::from(said);
                        let width = style::text_width(said.clone(), style::DETAIL_SIZE, font.clone()).min(room);
                        let left = (item.at.x - width / 2.0).clamp(inner.left() + px(4.0), (inner.right() - width - px(4.0)).max(inner.left() + px(4.0)));
                        let at = line + px(14.0 + n as f32 * 14.0);
                        style::label_fit(g, left, at, style::Align::Left, said, style::DETAIL_SIZE, font.clone(), quiet, room);
                        (said_left, said_right, said_bottom) = (said_left.min(left), said_right.max(left + width), at + px(8.0));
                    }
                }
                written.push((item.spot.clone(), Bounds::from_corners(point(said_left - px(2.0), line - px(8.0)), point(said_right + px(2.0), said_bottom))));
            }
            // (Those the well had no room for: how many, at its foot.)
            if more > 0 {
                let said = olo_kit::words::count(more as u64, "and 1 more", "and {n} more");
                style::label(g, inner.right() - px(8.0), inner.bottom() - px(10.0), style::Align::Right, said, style::SMALL_SIZE, style::ui_font(FontWeight::NORMAL), quiet);
            }

            // What passes just now.
            for flow in &fleet.flows {
                let age = flow.began.elapsed();
                let (Some(from), Some(to)) = (find(&flow.from), find(&flow.to)) else { continue };
                let fade = if age > PASSAGE { 1.0 - ((age - PASSAGE).as_secs_f32() / TRACE.as_secs_f32()).clamp(0.0, 1.0) } else { 1.0 };
                if flow.ring {
                    // (A warning's: amber, as the mark under the ship is.)
                    let t = (age.as_secs_f32() / PASSAGE.as_secs_f32()).fract();
                    let at = placed.iter().find(|x| End::Spot(x.spot.clone()) == flow.to).map(|x| (x.at, x.size));
                    if let Some((at, size)) = at {
                        ring(g, point(at.x, at.y - px(size * 0.06)), size * (0.9 + 0.7 * t), style::c(AMBER_WARN).opacity((1.0 - t) * fade), 2.0);
                    }
                    continue;
                }
                let lift = (f32::from(to.x - from.x).hypot(f32::from(to.y - from.y)) * 0.28).max(18.0);
                let ctrl = point((from.x + to.x) / 2.0, (from.y + to.y) / 2.0 - px(lift));
                dashed(g, from, ctrl, to, ink.opacity(0.9 * fade), 1.5);
                if age <= PASSAGE {
                    // (Eased: away slowly, arriving slowly.)
                    let t = age.as_secs_f32() / PASSAGE.as_secs_f32();
                    let t = t * t * (3.0 - 2.0 * t);
                    let on = |a: Pixels, c: Pixels, e: Pixels| a * ((1.0 - t) * (1.0 - t)) + c * (2.0 * (1.0 - t) * t) + e * (t * t);
                    let at = point(on(from.x, ctrl.x, to.x), on(from.y, ctrl.y, to.y));
                    let lamp = style::snap(g, Bounds { origin: point(at.x - px(5.0), at.y - px(5.0)), size: size(px(10.0), px(10.0)) });
                    g.paint_quad(fill(lamp, style::c(olo_theme::WHITE)).corner_radii(px(5.0)).border_widths(px(1.5)).border_color(ink));
                }
            }

            // What the pointer is over, in words (the chart's foot, left).
            if let Some(over) = fleet.hover.as_ref().and_then(|spot| placed.iter().find(|x| &x.spot == spot)) {
                let said = if over.under.is_empty() { over.name.to_string() } else { format!("{} — {}", over.name, over.under) };
                let width = style::text_width(SharedString::from(said.clone()), style::SMALL_SIZE, style::ui_font(FontWeight::NORMAL)).min(inner.size.width - px(24.0));
                let plate = style::snap(g, Bounds { origin: point(inner.left() + px(8.0), inner.bottom() - px(8.0 + m::LABEL_ROW)), size: size(width + px(12.0), px(m::LABEL_ROW)) });
                g.paint_quad(fill(plate, style::c(p.tooltip_background)).border_widths(stroke).border_color(style::c(olo_theme::mix(p.tooltip_background, p.tooltip_text, 0.5))));
                style::label_fit(g, plate.left() + px(6.0), plate.center().y, style::Align::Left, said, style::SMALL_SIZE, style::ui_font(FontWeight::NORMAL), style::c(p.tooltip_text), width);
            }
        });

        for (spot, said) in written {
            if let Some(item) = placed.iter_mut().find(|x| x.spot == spot) {
                item.said = Some(said);
            }
        }
        // To agents each is a button, named as the chart shows it.
        for item in &placed {
            let name = if item.under.is_empty() { item.name.to_string() } else { format!("{}: {}", item.name, item.under) };
            // (The drawing itself, less the clear margin at its foot: its name under it
            // was read as set right against a button that ended on the name's line.)
            let drawn = item.rect();
            let drawn = Bounds::from_corners(drawn.origin, point(drawn.right(), item.at.y - px(2.0)));
            g.agent(olo_kit::agent::Node::button(name, drawn));
        }
        style::sunken(g, b, &p, false);
        *fleet.placed.borrow_mut() = placed;
    }

    pub(crate) fn build_fleet_view(&mut self, cx: &mut Cx<Self>, avail_w: f32, avail_h: f32) -> Element {
        if self.agents.is_empty() {
            return armada_empty_well(
                "agent-armada",
                "No Ships at Sea",
                "Launch a lead agent or open a terminal, and the tree’s fleet is charted here: who works on what, and what passes between them.",
                avail_h < 330.0,
            );
        }
        let over = self.board_pane.fleet.hover.is_some();
        let mut chart = div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(cx.canvas(|this: &Self, g, b| this.paint_fleet(g, b)).absolute().inset_0())
            .on_mouse_move(cx.listener(|this: &mut Self, e: &MouseMoveEvent, cx| this.message(Msg::Board(BoardMsg::Fleet(FleetMsg::Over(e.position))), cx)))
            .on_hover(cx.listener(|this: &mut Self, over: &bool, cx| {
                if !*over {
                    this.message(Msg::Board(BoardMsg::Fleet(FleetMsg::Left)), cx);
                }
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(|this: &mut Self, e: &MouseDownEvent, cx| this.message(Msg::Board(BoardMsg::Fleet(FleetMsg::Pressed(e.position))), cx)));
        if over {
            chart = chart.cursor_pointer();
        }

        // Under the chart: the last of what passed, the newest first.
        let most = if avail_h >= 420.0 {
            3
        } else if avail_h >= 300.0 {
            1
        } else {
            0
        };
        // (As many lines as there is something to say: three kept for one left a blank
        // strip under the chart.)
        let lines = most.min(self.board_pane.fleet.signals.len().max(1));
        let mut page = div().size_full().flex().flex_col().gap(px(m::TIGHT)).child(chart);
        if lines > 0 {
            let fleet = &self.board_pane.fleet;
            let mut log = div().flex().flex_col().w_full().flex_shrink_0().h(px(lines as f32 * m::LABEL_ROW));
            if fleet.signals.is_empty() {
                log = log.child(
                    StringView::new(if avail_w >= 620.0 { "Nothing has passed since this window opened. Messages, jobs and questions show here as they happen." } else { "Nothing has passed yet." })
                        .small(true)
                        .dim(true)
                        .cut(true)
                        .height(m::LABEL_ROW),
                );
            }
            for (when, said) in fleet.signals.iter().take(lines) {
                log = log.child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(m::TIGHT))
                        .w_full()
                        .child(div().w(px(40.0)).flex_shrink_0().child(StringView::new(when.clone()).small(true).dim(true).height(m::LABEL_ROW)))
                        .child(div().flex_1().min_w_0().child(StringView::new(said.clone()).small(true).cut(true).height(m::LABEL_ROW))),
                );
            }
            page = page.child(log);
        }
        page.into_element()
    }
}

/// `text` on as many as `most` lines of at most `room`, for a caption centred under a
/// drawing: lines of about one length (the narrowest measure that takes no more lines:
/// "…before it is" over a lone "pushed" read as a mistake), and where it is still too
/// long for them, its last line cut at a word, with an ellipsis.
fn wrapped(text: &str, room: f32, most: usize, size: f32, font: &olo_kit::Font) -> Vec<String> {
    let wide = |line: &str| f32::from(style::text_width(SharedString::from(line.to_owned()), size, font.clone()));
    let at = |measure: f32| -> Vec<String> {
        let mut lines: Vec<String> = Vec::new();
        let mut rest = Some(text.trim().to_owned());
        while let Some(left) = rest.take() {
            if lines.len() + 1 >= most {
                lines.push(left);
                break;
            }
            let (first, more) = two_lines(&left, measure, size, font);
            lines.push(first);
            rest = more;
        }
        lines
    };
    if most == 0 {
        return Vec::new();
    }
    let mut lines = at(room);
    if lines.last().is_some_and(|last| wide(last) > room) {
        // (Too long for its lines: the last one's words while they fit with the mark.)
        let last = lines.pop().unwrap_or_default();
        let mut kept: Vec<&str> = last.split(' ').collect();
        while kept.len() > 1 && wide(&format!("{}…", kept.join(" "))) > room {
            kept.pop();
        }
        lines.push(format!("{}…", kept.join(" ").trim_end_matches([',', ':', ';', '.', ' '])));
        return lines;
    }
    if lines.len() > 1 {
        let n = lines.len();
        let mut measure = room;
        while measure > room * 0.5 {
            measure -= room * 0.04;
            let narrower = at(measure);
            if narrower.len() != n || narrower.iter().any(|line| wide(line) > measure) {
                break;
            }
            lines = narrower;
        }
    }
    lines
}

/// `text` on two lines of at most `width`: broken at the last space that fits, the second
/// line whatever is left (drawn cut where it is still too long). One line where it fits.
pub(crate) fn two_lines(text: &str, width: f32, size: f32, font: &olo_kit::Font) -> (String, Option<String>) {
    let fits = |part: &str| f32::from(style::text_width(SharedString::from(part.to_owned()), size, font.clone())) <= width;
    if fits(text) {
        return (text.to_owned(), None);
    }
    let mut at = None;
    for (i, c) in text.char_indices() {
        if c == ' ' {
            if !fits(&text[..i]) {
                break;
            }
            at = Some(i);
        }
    }
    match at {
        Some(i) => (text[..i].to_owned(), Some(text[i + 1..].to_owned())),
        None => (text.to_owned(), None),
    }
}
