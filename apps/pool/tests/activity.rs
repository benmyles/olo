//! Activity as the kit lays it out. A scroll view can hide a clipped
//! cell from the layout review. Check what is left in the agent tree.
use olo_kit::{FontWeight, WindowOptions, commands::UiNode, lint::Lint, style, words};
use olo_pool_ui::{
    aggregate::{Tab, demo_data},
    ui::{Of, PoolWindow},
};
use olo_token_pool::{
    activity::{Direct, DirectUse},
    gateway::{Pool, Shared},
    model::Provider,
    upstream::Upstreams,
};
use std::rc::Rc;

fn activity_tree(lint: &mut Lint, language: &str, width: f32, height: f32, prepare: fn(&mut Pool)) -> Vec<UiNode> {
    words::set(language);
    lint.tree_after(
        &WindowOptions::new("Token Pool", width, height),
        move |cx| {
            let shared = Shared::new(Default::default(), None, Upstreams::fake("http://127.0.0.1:9"), || {});
            let mut demo = demo_data();
            demo.pool.activity = demo.activity;
            prepare(&mut demo.pool);
            *shared.pool.lock().unwrap() = demo.pool;
            PoolWindow::new(shared, Of { host: None, act: Rc::new(|_| {}) }, Default::default(), Tab::Activity, cx)
        },
        |_, _| {},
    )
}

fn name(n: &UiNode) -> &str {
    n.name.as_deref().unwrap_or_default()
}

#[test]
fn the_time_column_fits_a_sign_in_notice_wider_than_the_requests() {
    use chrono::{Local, TimeZone};

    let mut lint = Lint::new();
    let nodes = activity_tree(&mut lint, "en", 992., 777., |pool| {
        // Future dates keep both rows above the Last Hour cutoff. Only the
        // notice has a long weekday and a two-digit hour.
        pool.open.clear();
        pool.served.truncate(1);
        pool.served[0].request.at = Local.with_ymd_and_hms(2099, 12, 25, 13, 0, 0).unwrap().timestamp();
        let at = Local.with_ymd_and_hms(2099, 12, 30, 23, 58, 0).unwrap().timestamp();
        pool.activity.direct = vec![DirectUse { at, provider: Provider::Codex, reason: Direct::Off, keepers: vec![] }];
    });
    assert!(nodes.iter().any(|n| name(n) == "Fri 1:00 PM"));
    let time = nodes.iter().find(|n| name(n) == "Wed 11:58 PM").expect("weekday and clock on the notice");
    let notice = nodes.iter().find(|n| name(n).starts_with("Codex (OpenAI)")).expect("sign-in notice");
    let needed = f32::from(style::text_width(name(time).to_owned(), style::SMALL_SIZE, style::ui_font(FontWeight::NORMAL)));
    // The tree can report the full label even when it overlaps the notice.
    let room = notice.x - time.x;
    assert!(time.width + 0.1 >= needed && room > needed, "{} needs {needed}, shows {} with {room} before the notice", name(time), time.width);
}
