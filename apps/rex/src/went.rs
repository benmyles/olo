//! Where a workspace window has been: Back and Forward
//! (`olo_kit::history`) through the tabs, child tabs and agents' screens
//! it has shown, and the tab last shown under each top-level tab, which
//! choosing that tab shows again.
//!
//! Ben, 2026-12-01: "in rex using the forward/back mouse buttons and kb
//! shortcuts should work and take me forward/back from whatever activity
//! item or tab etc i was last on. also when clicking on a tab it should
//! remember the last activity item i was on for that tab it shouldn't
//! always just take me back to the parent agent (if the activity item is
//! no longer there then it should go to the parent agent instead)"; and
//! the next day, of ⌘[, which was Previous Tab: "if i click on a few
//! different subagents then hit back it only takes me back to the
//! parent".
//!
//! The window says what it shows each time it draws (`shows`): going
//! somewhere is a visit however it was done (a tab's click, a row of
//! Activity, a key, a tab closed under it), and showing where Back or
//! Forward just went is none. A place that is gone (its tab closed, its
//! host away) is passed over.

use olo_kit::history::History;
use olo_screen_pane::ScreenId;
use serde::{Deserialize, Serialize};

/// What a workspace window shows.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Place {
    /// A tab of a session: a top-level one, or a child tab (a subagent's).
    Tab { host: String, session: String, window: String },
    /// An agent's screen.
    Screen(ScreenId),
}

/// The most top-level tabs whose last shown tab is kept.
const MOST_TABS: usize = 100;

/// A window's places.
#[derive(Default)]
pub struct Went {
    places: Option<History<Place>>,
    /// The tab last shown under each top-level tab (its host, session and
    /// id): itself, or a child tab of it. The latest last.
    last_under: Vec<((String, String, String), String)>,
}

/// A window's places as they are kept across a reload.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Saved {
    #[serde(default)]
    places: Vec<Place>,
    #[serde(default)]
    at: usize,
    #[serde(default)]
    last_under: Vec<((String, String, String), String)>,
}

impl Went {
    /// The window shows `place` now: a visit, unless it is where it was
    /// (or where Back or Forward just went). `top` is the top-level tab a
    /// tab is under (itself, for one).
    pub fn shows(&mut self, place: Place, top: Option<&str>) {
        if let (Place::Tab { host, session, window }, Some(top)) = (&place, top) {
            let key = (host.clone(), session.clone(), top.to_owned());
            if self.last_under.last().is_none_or(|(k, w)| *k != key || w != window) {
                self.last_under.retain(|(k, _)| *k != key);
                self.last_under.push((key, window.clone()));
                if self.last_under.len() > MOST_TABS {
                    self.last_under.remove(0);
                }
            }
        }
        match &mut self.places {
            Some(h) => h.visit(place),
            None => self.places = Some(History::new(place)),
        }
    }

    /// The nearest place back (`by` negative) or forward that `still` is
    /// there, for the window to show; none where there is none.
    pub fn step(&mut self, by: isize, still: impl Fn(&Place) -> bool) -> Option<Place> {
        self.places.as_mut()?.step(by, still)
    }

    pub fn can_step(&self, by: isize, still: impl Fn(&Place) -> bool) -> bool {
        self.places.as_ref().is_some_and(|h| h.can_step(by, still))
    }

    /// The tab to show when the top-level tab `top` is chosen: the one
    /// last shown under it, where `under` says it is still one of its; and
    /// `top` itself where that is gone, or where `top` is the tab in
    /// front already (choosing it again is going to the parent).
    pub fn chosen(&self, host: &str, session: &str, top: &str, in_front: bool, under: impl Fn(&str) -> bool) -> String {
        let last = self.last_under.iter().find(|((h, s, t), _)| h == host && s == session && t == top).map(|(_, w)| w.as_str());
        match last {
            Some(w) if !in_front && w != top && under(w) => w.to_owned(),
            _ => top.to_owned(),
        }
    }

    pub fn saved(&self) -> Saved {
        let (places, at) = self.places.as_ref().map(|h| h.places()).map_or((Vec::new(), 0), |(p, at)| (p.to_vec(), at));
        Saved { places, at, last_under: self.last_under.clone() }
    }

    pub fn restored(saved: Saved) -> Went {
        Went { places: History::with_places(saved.places, saved.at), last_under: saved.last_under }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(window: &str) -> Place {
        Place::Tab { host: "local".into(), session: "s".into(), window: window.into() }
    }

    /// Ben's case: a lead's tab, then three of its subagents chosen one
    /// after another. Back goes to the subagent before, not to the lead;
    /// showing where Back went is no visit, so Forward still leads on; a
    /// subagent whose tab closed meanwhile is passed over; and a screen
    /// is a place like any other.
    #[test]
    fn back_goes_through_the_subagents_chosen() {
        let mut w = Went::default();
        assert!(!w.can_step(-1, |_| true));
        for child in ["lead", "a", "b", "c"] {
            w.shows(tab(child), Some("lead"));
            // (The window draws many times where it is.)
            w.shows(tab(child), Some("lead"));
        }
        assert_eq!(w.step(-1, |_| true), Some(tab("b")));
        w.shows(tab("b"), Some("lead"));
        assert_eq!(w.step(1, |_| true), Some(tab("c")));
        w.shows(tab("c"), Some("lead"));
        // b's tab is closed: Back from c is a.
        let still = |p: &Place| *p != tab("b");
        assert_eq!(w.step(-1, still), Some(tab("a")));
        w.shows(tab("a"), Some("lead"));
        let screen = Place::Screen(ScreenId::local("check"));
        w.shows(screen.clone(), None);
        assert!(!w.can_step(1, |_| true), "a visit lets go of what was ahead");
        assert_eq!(w.step(-1, |_| true), Some(tab("a")));
        assert_eq!(w.step(1, |_| true), Some(screen));
    }

    /// Choosing a top-level tab shows the tab last shown under it; the
    /// tab itself where that one is gone, where nothing was shown under
    /// it, and where it is the tab in front already. It is kept across a
    /// reload, with the places.
    #[test]
    fn a_tab_chosen_shows_what_was_last_shown_under_it() {
        let mut w = Went::default();
        w.shows(tab("lead"), Some("lead"));
        w.shows(tab("child"), Some("lead"));
        w.shows(tab("other"), Some("other"));
        let chosen = |w: &Went, top: &str, in_front: bool, there: bool| w.chosen("local", "s", top, in_front, |_| there);
        assert_eq!(chosen(&w, "lead", false, true), "child");
        assert_eq!(chosen(&w, "lead", false, false), "lead", "the child's tab is closed");
        assert_eq!(chosen(&w, "lead", true, true), "lead", "the tab in front, chosen again");
        assert_eq!(chosen(&w, "other", false, true), "other");
        assert_eq!(chosen(&w, "never", false, true), "never");
        assert_eq!(w.chosen("away", "s", "lead", false, |_| true), "lead", "another host's tab of the same id");

        let json = serde_json::to_string(&w.saved()).unwrap();
        let mut again = Went::restored(serde_json::from_str(&json).unwrap());
        assert_eq!(chosen(&again, "lead", false, true), "child");
        assert_eq!(again.step(-1, |_| true), Some(tab("child")));
        // (A state saved before there was any: nothing, and no Back.)
        let none = Went::restored(serde_json::from_str("{}").unwrap());
        assert!(!none.can_step(-1, |_| true));
    }
}
