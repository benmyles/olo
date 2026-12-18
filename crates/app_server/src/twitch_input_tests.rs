//! Exercise Twitcher through the same key dispatch as a physical keyboard.
use super::touch_input_tests::Window;
use crate::{
    shell::WindowElement,
    test_panels::{Rig, isolated},
};
use olo_protocol::SyntheticEvent as Input;
use std::time::{Duration, Instant};

const COMMAND: u32 = 125;
const TAB: u32 = 15;
const DOWN: u32 = 108;
const ESC: u32 = 1;
const LEFT: u32 = 105;
const HOME: u32 = 102;
const BLUE: &str = "olo.test.touch-2";

fn key(rig: &mut Rig, key: u32, pressed: bool) {
    assert!(rig.state.synthetic_input(Input::Key { key, pressed }));
}

fn tap(rig: &mut Rig, code: u32) {
    key(rig, code, true);
    key(rig, code, false);
}

fn pair(rig: &mut Rig) -> ([Window; 2], WindowElement, WindowElement) {
    let mut first = Window::framed(rig, 0);
    // A non-kit client receives Home for Command + Left.
    first.app_id(rig, "org.example.amber");
    let second = Window::framed(rig, 2);
    let windows = rig.state.all_windows();
    let find = |app: &str| windows.iter().find(|w| w.app_id() == app).unwrap().clone();
    let (amber, blue) = (find("org.example.amber"), find(BLUE));
    rig.state.restore(&amber);
    ([first, second], amber, blue)
}

fn switch(rig: &mut Rig) {
    key(rig, COMMAND, true);
    tap(rig, TAB);
    assert!(rig.state.twitch.is_some());
    tap(rig, DOWN);
}

#[test]
fn escape_after_down_returns_keys_to_the_original_window() {
    isolated("input_handler::twitch_input_tests::escape_after_down_returns_keys_to_the_original_window", || {
        let mut rig = Rig::start();
        let ([mut first, _second], amber, blue) = pair(&mut rig);
        switch(&mut rig);
        assert_eq!(rig.state.overview_info().app.as_deref(), Some(BLUE));
        tap(&mut rig, ESC);
        assert_eq!(rig.state.focused_window().as_ref(), Some(&amber));
        first.take_keys(&mut rig);
        tap(&mut rig, LEFT);
        let keys = first.take_keys(&mut rig);
        assert_eq!(keys.iter().filter(|&&k| k == HOME).count(), 2, "missing Home press and release after Escape: {keys:?}");

        tap(&mut rig, TAB);
        assert!(rig.state.twitch.is_some());
        key(&mut rig, COMMAND, false);
        assert!(rig.state.twitch.is_none());
        assert_eq!(rig.state.focused_window().as_ref(), Some(&blue));
    });
}

#[test]
fn down_keeps_a_minimized_preview_until_there_is_another_window() {
    isolated("input_handler::twitch_input_tests::down_keeps_a_minimized_preview_until_there_is_another_window", || {
        let mut rig = Rig::start();
        let (_clients, amber, blue) = pair(&mut rig);
        rig.state.minimize_window(&blue);
        switch(&mut rig);
        assert!(rig.state.twitch.is_some(), "Down dismissed a minimized-only app");
        assert!(!rig.state.overview_info().shown);
        key(&mut rig, COMMAND, false);
        assert_eq!(rig.state.focused_window().as_ref(), Some(&blue));

        // Make the same minimized window the most recent of two siblings.
        let mut sibling = Window::framed(&mut rig, 4);
        for w in rig.state.all_windows() {
            *w.meta().grouping.borrow_mut() = crate::shell::groups::Grouping::Alone;
        }
        sibling.app_id(&mut rig, BLUE);
        rig.state.restore(&blue);
        rig.state.tick();
        rig.state.minimize_window(&blue);
        rig.state.restore(&amber);
        key(&mut rig, COMMAND, true);
        tap(&mut rig, TAB);
        assert!(!blue.meta().minimized.get(), "the minimized sibling must be the preview");
        tap(&mut rig, DOWN);
        key(&mut rig, COMMAND, false);
        let info = rig.state.overview_info();
        assert_eq!(info.app.as_deref(), Some(BLUE));
        assert!(blue.meta().minimized.get());
        assert_eq!(info.windows.len(), 1);
        assert_ne!(info.windows[0].id, blue.id());
    });
}

#[test]
fn lifting_a_paused_swipe_after_down_keeps_the_chosen_app() {
    isolated("input_handler::twitch_input_tests::lifting_a_paused_swipe_after_down_keeps_the_chosen_app", || {
        let mut rig = Rig::start();
        let (_clients, _, _) = pair(&mut rig);
        let panel = rig.panels[0].clone();
        rig.state.synthetic_input(Input::Move { x: 120.0, y: 120.0 });
        rig.state.synthetic_input(Input::SwipeBegin { fingers: 4 });
        rig.state.synthetic_input(Input::SwipeMove { dx: -0.75 * crate::swipe::WORKSPACE_TRAVEL, dy: 0.0, ms: None });
        switch(&mut rig);
        assert_eq!(rig.state.overview_info().app.as_deref(), Some(BLUE));
        rig.state.synthetic_input(Input::SwipeEnd { cancelled: false, ms: None });
        assert_eq!(rig.state.showing(&panel), 0, "lifting after Down switched workspace");
        key(&mut rig, COMMAND, false);
        assert_eq!(rig.state.overview_info().app.as_deref(), Some(BLUE));
    });
}

/// A tick that isn't put off for coming soon after the last, so every
/// window used is noted.
fn settle(rig: &mut Rig) {
    rig.state.last_tick = None;
    rig.state.tick();
}

#[test]
fn switching_an_apps_windows_follows_its_tabs() {
    isolated("input_handler::twitch_input_tests::switching_an_apps_windows_follows_its_tabs", || {
        const GRAVE: u32 = 41;
        const SHIFT: u32 = 42;
        let mut rig = Rig::start();
        let mut clients = Vec::new();
        let mut windows = Vec::new();
        // All on the first panel: three tabs and a window on its own.
        for n in [0, 2, 4, 6] {
            let mut client = Window::framed(&mut rig, n);
            let w = rig.state.all_windows().into_iter().find(|w| w.app_id() == format!("olo.test.touch-{n}")).unwrap();
            client.app_id(&mut rig, "org.example.tabs");
            clients.push(client);
            windows.push(w);
        }
        let [a, b, c, alone] = <[WindowElement; 4]>::try_from(windows).unwrap();
        *alone.meta().grouping.borrow_mut() = crate::shell::groups::Grouping::Alone;
        settle(&mut rig);
        assert!(rig.state.move_tab(&c, 0), "the windows didn't group");
        // The tabs read c, a, b. They were used in another order.
        for w in [&alone, &a, &b, &c] {
            rig.state.restore(w);
            settle(&mut rig);
        }
        let press = |rig: &mut Rig, n: usize, back: bool| {
            key(rig, COMMAND, true);
            if back {
                key(rig, SHIFT, true);
            }
            for _ in 0..n {
                tap(rig, GRAVE);
            }
            if back {
                key(rig, SHIFT, false);
            }
            key(rig, COMMAND, false);
            settle(rig);
            rig.state.focused_window().unwrap().id()
        };
        // Nothing turns the event loop between a quick press and its
        // release, so the wait for a held key can't end.
        assert_eq!(press(&mut rig, 1, false), b.id(), "a quick press goes to the tab used last");
        assert_eq!(press(&mut rig, 1, false), c.id(), "another goes back");

        key(&mut rig, COMMAND, true);
        tap(&mut rig, GRAVE);
        let deadline = Instant::now() + Duration::from_secs(75);
        while rig.state.focused_window().as_ref() == Some(&c) {
            rig.step();
            assert!(Instant::now() < deadline, "hit the hang guard waiting for the held key to choose a tab");
        }
        key(&mut rig, COMMAND, false);
        settle(&mut rig);
        assert_eq!(rig.state.focused_window().as_ref(), Some(&a), "held, it goes to the tab on the right");

        assert_eq!(press(&mut rig, 2, false), alone.id(), "the window on its own comes after the last tab");
        assert_eq!(press(&mut rig, 1, false), a.id(), "a quick press goes back to the tab that was showing");
        assert_eq!(press(&mut rig, 1, false), alone.id());
        assert_eq!(press(&mut rig, 3, false), b.id(), "the group comes in the order of its tabs");
        assert_eq!(press(&mut rig, 1, true), a.id(), "Shift goes to the tab on the left");
    });
}
