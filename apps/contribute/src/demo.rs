//! Made-up work, for pictures and the layout lint: nothing is connected
//! to.

use crate::{
    github::{Item, Status},
    work::{Place, Work},
};

fn item(number: u64, pull_request: bool, title: &str, status: Status, hours: i64) -> Item {
    let kind = if pull_request { "pull" } else { "issues" };
    Item { number, title: title.into(), pull_request, status, url: format!("https://github.com/benmyles/olo/{kind}/{number}"), updated: chrono::Utc::now().timestamp() - hours * 3600 }
}

pub fn mine() -> Vec<Item> {
    vec![
        item(214, true, "Viewer: keep the zoom when the next picture opens", Status::ChangesAsked, 2),
        item(209, false, "Weather shows yesterday’s forecast after the computer wakes", Status::NeedsInfo, 27),
        item(217, true, "Tracker: sort folders before files in a list, with a choice in its preferences to put it back", Status::Reviewing, 1),
        item(212, true, "DeskCalc: copy the result with its thousands separators", Status::Integrating, 20),
        item(205, false, "Idea: a Deskbar widget for the next alarm", Status::Accepted, 70),
        item(198, true, "Calendar: week numbers in the month", Status::OnMain, 96),
        item(171, true, "Log Viewer: wrap long lines", Status::Released, 400),
        item(166, false, "Terminal’s tabs close in the wrong order", Status::Closed, 500),
    ]
}

pub fn issues() -> Vec<Item> {
    vec![
        item(80, false, "Idea: an Overview of one app's windows", Status::Released, 300),
        item(63, false, "Deskbar as a row leaves a wide gap between the date and the time", Status::Released, 200),
        item(89, false, "Deskbar: list running apps that have no windows", Status::Released, 100),
        item(209, false, "Weather shows yesterday’s forecast after the computer wakes", Status::NeedsInfo, 27),
    ]
}

pub fn works() -> Vec<Work> {
    let work = |title: &str, branch: &str, place, hours: i64, running| Work {
        title: title.into(),
        branch: branch.into(),
        folder: format!("/home/zoe/worktrees/olo/{branch}").into(),
        place,
        bin: "claude".into(),
        started: chrono::Utc::now().timestamp() - hours * 3600,
        session: None,
        running,
    };
    vec![work("Deskbar’s clock leaves a wide gap", "deskbar-clock-gap", Place::Rex, 1, true), work("Let Tracker show a folder’s size", "tracker-folder-size", Place::Terminal, 26, false)]
}
