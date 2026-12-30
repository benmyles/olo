//! `olo task`: the session's task board from a shell in one of its
//! panes. The arguments are read here, so a mistake in them costs the
//! service nothing; the service (`tasks`) decides and keeps; what it
//! answers is printed here.

use std::time::{Duration, Instant};

use olo_rex_link::agents::board::{Board, Change, Claim, Item, ItemId, ItemState, Mark, NewStep, Next, Review};
use olo_rex_link::agents::wire::Response;
use serde_json::{Value, json};

use super::tasks::WAIT_MOST;

/// (Its first words are how the `olo` script knows a helper that has tasks.)
pub const USAGE: &str = "usage: olo task <list|next|add|start|done|reopen|edit|mark|remove|ask|wait> [ARGS…]

The task board of this Rex session, shared by its agents and the person, who sees it beside the terminal.

  olo task list [--json]            the board
  olo task next [--json]            the first open step nobody has claimed
  olo task add TITLE [--under ID] [--after ID] [--sign-off | --supervise] [--take]
               [--step TITLE | --sign-off-step TITLE | --supervise-step TITLE]…
  olo task start ID [--take]        claim it for this tab, in progress
  olo task done ID [--take]
  olo task reopen ID [--take]
  olo task edit ID TITLE [--take]
  olo task mark ID sign-off|supervise [--take]
  olo task remove ID [--take]
  olo task ask ID [--note TEXT]     a sign-off is ready for the person
  olo task wait ID [--timeout SECS] until the person approves it or sends it back

An ID is a task's (3) or a step's (3.2). Only the person ticks a sign-off, and renames or removes what they wrote.
A step claimed by another tab is refused, but for the agents you started. `--take` changes it all the same.
Status: 0 done, or approved; 1 refused; 2 a mistake in the command; 4 sent back, with the person's note printed; 5 the step or its sign-off mark was removed; 69 this host has no service that knows tasks; 124 --timeout passed.";

#[derive(Debug)]
enum Asked {
    List { json: bool },
    Next { json: bool },
    Change { change: Change, take: bool },
    Wait { id: ItemId, timeout: Option<u64> },
}

/// Arguments, taken one at a time.
struct Args(std::vec::IntoIter<String>);

impl Args {
    /// The value of option `name`: what was after its `=`, or the next argument.
    fn value(&mut self, name: &str, given: Option<String>) -> Result<String, String> {
        given.or_else(|| self.0.next()).ok_or_else(|| format!("{name} needs a value"))
    }
}

/// An option and its value (empty for a switch).
type Given = (String, String);

/// Asks the service: `(OP, ARGS, OBJ, AGAIN)`, where `AGAIN` is to ask
/// the next one too where this one ends before it has answered.
pub type Ask<'a> = &'a dyn Fn(&str, Vec<String>, Option<Value>, bool) -> Response;

/// The words of a command: those in place, and each option with its
/// value where `takes` says it has one.
fn words(args: Vec<String>, switches: &[&str], takes: &[&str]) -> Result<(Vec<String>, Vec<Given>), String> {
    let (mut plain, mut options) = (Vec::new(), Vec::new());
    let mut args = Args(args.into_iter());
    while let Some(arg) = args.0.next() {
        if arg == "--" {
            plain.extend(args.0.by_ref());
            break;
        }
        if !arg.starts_with("--") {
            plain.push(arg);
            continue;
        }
        let (name, given) = match arg.split_once('=') {
            Some((name, value)) => (name.to_owned(), Some(value.to_owned())),
            None => (arg, None),
        };
        if switches.contains(&name.as_str()) && given.is_none() {
            options.push((name, String::new()));
        } else if takes.contains(&name.as_str()) {
            let value = args.value(&name, given)?;
            options.push((name, value));
        } else {
            return Err(format!("unknown option `{name}`"));
        }
    }
    Ok((plain, options))
}

fn parse(mut args: Vec<String>) -> Result<Asked, String> {
    if args.is_empty() {
        return Err("say what to do".into());
    }
    let what = args.remove(0);
    let (switches, takes): (&[&str], &[&str]) = match what.as_str() {
        "list" | "next" => (&["--json"], &[]),
        "add" => (&["--sign-off", "--supervise", "--take"], &["--under", "--after", "--step", "--sign-off-step", "--supervise-step"]),
        "start" | "done" | "reopen" | "edit" | "mark" | "remove" => (&["--take"], &[]),
        "ask" => (&[], &["--note"]),
        "wait" => (&[], &["--timeout"]),
        other => return Err(format!("unknown command `{other}`")),
    };
    let (plain, options) = words(args, switches, takes)?;
    let has = |name: &str| options.iter().any(|(n, _)| n == name);
    let last = |name: &str| options.iter().rev().find(|(n, _)| n == name).map(|(_, v)| v.clone());
    let exactly = |n: usize, what: &str| if plain.len() == n { Ok(()) } else { Err(format!("give {what}")) };
    let id = || plain[0].parse::<ItemId>();
    let asked = |change| Asked::Change { change, take: has("--take") };
    Ok(match what.as_str() {
        "list" => {
            exactly(0, "no more than --json")?;
            Asked::List { json: has("--json") }
        }
        "next" => {
            exactly(0, "no more than --json")?;
            Asked::Next { json: has("--json") }
        }
        "add" => {
            exactly(1, "one title, in quotes where it has spaces")?;
            let mark = match (has("--sign-off"), has("--supervise")) {
                (true, true) => return Err("a step is a sign-off or supervised, not both".into()),
                (true, false) => Mark::SignOff,
                (false, true) => Mark::Supervise,
                (false, false) => Mark::None,
            };
            let step = |(name, title): &Given| {
                let mark = match name.as_str() {
                    "--step" => Mark::None,
                    "--sign-off-step" => Mark::SignOff,
                    "--supervise-step" => Mark::Supervise,
                    _ => return None,
                };
                Some(NewStep { title: title.clone(), mark })
            };
            let item = |name: &str| last(name).map(|v| v.parse::<ItemId>()).transpose();
            asked(Change::Add { title: plain[0].clone(), mark, under: item("--under")?, after: item("--after")?, steps: options.iter().filter_map(step).collect() })
        }
        "edit" => {
            exactly(2, "an ID and the new title, in quotes where it has spaces")?;
            asked(Change::Edit { id: id()?, title: plain[1].clone() })
        }
        "mark" => {
            exactly(2, "an ID, and sign-off or supervise")?;
            let mark = match plain[1].as_str() {
                "sign-off" => Mark::SignOff,
                "supervise" => Mark::Supervise,
                other => return Err(format!("a mark is sign-off or supervise, not `{other}`")),
            };
            asked(Change::Mark { id: id()?, mark })
        }
        one => {
            exactly(1, "one ID")?;
            let id = id()?;
            match one {
                // (The service fills in whose claim it is.)
                "start" => asked(Change::Start { id, take: has("--take"), claim: Claim::default() }),
                "done" => asked(Change::Done { id }),
                "reopen" => asked(Change::Reopen { id }),
                "remove" => asked(Change::Remove { id }),
                "ask" => asked(Change::Ask { id, note: last("--note") }),
                _ => {
                    let timeout = last("--timeout").map(|v| v.trim_end_matches('s').parse::<u64>().map_err(|_| format!("--timeout takes seconds, not `{v}`"))).transpose()?;
                    Asked::Wait { id, timeout }
                }
            }
        }
    })
}

fn state_word(item: &Item) -> &'static str {
    match (item.review, item.state_now()) {
        (Review::Asked, _) => "needs person",
        (Review::SentBack, ItemState::Todo | ItemState::Doing) => "sent back",
        (_, ItemState::Todo) => "to do",
        (_, ItemState::Doing) => "in progress",
        (_, ItemState::Done) => "done",
    }
}

/// An item's line, and under it what the person said where they sent it back.
fn line_of(item: &Item, wide: usize) -> String {
    let mut line = format!("{:wide$}  {:12}  {}", item.id.to_string(), state_word(item), item.title);
    match item.mark {
        Mark::None => {}
        Mark::SignOff => line.push_str("  [sign-off]"),
        Mark::Supervise => line.push_str("  [supervise]"),
    }
    if !item.steps.is_empty() {
        let done = item.steps.iter().filter(|s| s.state == ItemState::Done).count();
        line.push_str(&format!("  ({done}/{})", item.steps.len()));
    }
    if let Some(claim) = &item.claim {
        line.push_str(&format!("  {}", claim.label));
    }
    line.push('\n');
    if item.review == Review::SentBack {
        for said in item.answer.iter().flat_map(|a| a.lines()) {
            line.push_str(&format!("{:wide$}  {said}\n", ""));
        }
    }
    line
}

fn listing(board: &Board) -> String {
    let items: Vec<&Item> = board.tasks.iter().flat_map(|t| std::iter::once(t).chain(&t.steps)).collect();
    let wide = items.iter().map(|i| i.id.to_string().len()).max().unwrap_or(0);
    if items.is_empty() { "No tasks in this session.\n".into() } else { items.iter().map(|i| line_of(i, wide)).collect() }
}

fn one_line(board: &Board, id: ItemId) -> String {
    board.item(id).map(|i| line_of(i, id.to_string().len())).unwrap_or_default()
}

/// What was asked, by the service's answer; `Err` the status to end with,
/// its reason said.
fn answer(answer: Response) -> Result<Value, i32> {
    if answer.ok {
        return Ok(answer.data);
    }
    // (A service held at a build older than tasks.)
    if answer.stderr.contains("unknown command `task") {
        eprintln!("olo task: this host's agents service has no tasks yet: it is held at an earlier build");
        return Err(69);
    }
    if answer.code == super::client::AGAIN {
        eprintln!("olo task: the agents service ended while it did this, or didn't answer. Look (`olo task list`) before asking again");
        return Err(1);
    }
    eprint!("{}", answer.stderr.replace("olo agent task:", "olo task:"));
    Err(if answer.code == 0 { 1 } else { answer.code })
}

pub fn run(args: Vec<String>, ask: Ask) -> i32 {
    let asked = match parse(args) {
        Ok(asked) => asked,
        Err(why) => {
            eprintln!("olo task: {why}\n\n{USAGE}");
            return 2;
        }
    };
    match told(asked, ask) {
        Ok(code) | Err(code) => code,
    }
}

fn told(asked: Asked, ask: Ask) -> Result<i32, i32> {
    let unread = |e: serde_json::Error| {
        eprintln!("olo task: the agents service's answer couldn't be read: {e}");
        1
    };
    let board_in = |data: &Value| serde_json::from_value::<Board>(data["board"].clone()).map_err(unread);
    let board = || board_in(&answer(ask("task", vec!["list".into()], None, true))?);
    match asked {
        Asked::List { json } => {
            let board = board()?;
            if json {
                println!("{}", json!(board));
            } else {
                print!("{}", listing(&board));
            }
        }
        Asked::Next { json } => {
            let board = board()?;
            let next = board.next();
            if json {
                let (step, waits) = match next {
                    Next::Step(id) => (board.item(id), None),
                    Next::WaitsForPerson(id) => (None, Some(id)),
                    Next::Nothing => (None, None),
                };
                println!("{}", json!({ "next": step, "waits_for_person": waits }));
                return Ok(0);
            }
            let (done, all) = board.progress();
            match next {
                Next::Step(id) => print!("{}", one_line(&board, id)),
                Next::WaitsForPerson(id) => println!("Step {id} waits for the person."),
                Next::Nothing if done < all => println!("Every open step is claimed."),
                Next::Nothing => println!("Nothing left to do."),
            }
        }
        Asked::Change { change, take } => {
            // (Beside the change: how it is asked for, not a part of it.)
            let mut asked = json!(change);
            if take {
                asked["take"] = json!(true);
            }
            let data = answer(ask("task", vec!["change".into()], Some(asked), false))?;
            let board = board_in(&data)?;
            match change {
                Change::Add { .. } => {
                    for id in data["made"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                        println!("{id}");
                    }
                }
                Change::Remove { id } => println!("Removed {id}."),
                Change::Start { id, .. } | Change::Done { id } | Change::Reopen { id } | Change::Edit { id, .. } | Change::Mark { id, .. } | Change::Ask { id, .. } => {
                    print!("{}", one_line(&board, id))
                }
                _ => {}
            }
        }
        Asked::Wait { id, timeout } => {
            let until = timeout.map(|secs| Instant::now() + Duration::from_secs(secs));
            loop {
                let left = until.map_or(WAIT_MOST, |until| until.saturating_duration_since(Instant::now()).as_secs_f64().ceil() as u64);
                let data = answer(ask("task-wait", vec![id.to_string(), left.min(WAIT_MOST).to_string()], None, true))?;
                match data["outcome"].as_str().unwrap_or_default() {
                    "approved" => {
                        println!("Approved.");
                        return Ok(0);
                    }
                    "sent_back" => {
                        println!("{}", data["answer"].as_str().unwrap_or("Sent back, with no note."));
                        return Ok(4);
                    }
                    "removed" => {
                        eprintln!("olo task: There is no step {id} on this board; it may have been removed.");
                        return Ok(5);
                    }
                    "unmarked" => {
                        eprintln!("olo task: Step {id} is no sign-off: nobody is asked to approve it.");
                        return Ok(5);
                    }
                    _ if until.is_some_and(|until| Instant::now() >= until) => {
                        eprintln!("olo task: Step {id} still waits for the person.");
                        return Ok(124);
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(0)
}
