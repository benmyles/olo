//! A menu holds one offer on its connection. Only counts and excluded
//! apps go to the palette. Closing the connection discards the offer.

use super::*;
use olo_protocol::{TabChoice, TabMenu};

pub(crate) struct Offer {
    window: u64,
    generation: u64,
    snapshot: Snapshot,
}

#[derive(PartialEq, Eq)]
struct Snapshot {
    place: Place,
    frame: Frame,
    bundle: Option<(u64, Target)>,
    members: Vec<u64>,
    checked: Vec<u64>,
    show: bool,
}

impl<B: Backend + 'static> AnvilState<B> {
    fn tab_snapshot(&self, window: &WindowElement, show: bool, purpose: TabRead) -> Result<Snapshot, Block> {
        let frame = self.frame_for_tabs(window, purpose).ok_or(Block::Changed)?;
        frame.can_open()?;
        let place = self.bundle_place(window).ok_or(Block::Changed)?;
        let record = self.bundles.record(window.id());
        if record.is_some_and(|r| r.place != place || !frame.same_group(&r.bundle)) {
            return Err(Block::Changed);
        }
        let bundle = record.map(|r| &r.bundle);
        let members = if show {
            let b = bundle.filter(|b| b.target() == Target::Bundle && frame.front == window.id()).ok_or(Block::Changed)?;
            b.members(&frame).collect()
        } else {
            if bundle.is_some_and(|b| b.contains(window.id())) {
                return Err(Block::Changed);
            }
            frame.candidates(bundle)?
        };
        let checked = if show { record.and_then(|r| r.view.shown.as_ref()).ok_or(Block::Changed)?.panel.checked.clone() } else { Vec::new() };
        Ok(Snapshot { place, frame, bundle: bundle.map(|b| (b.id(), b.target())), members, checked, show })
    }

    pub(crate) fn offer_tabs(&self, window: &WindowElement, show: bool) -> Result<(Offer, TabMenu), Block> {
        let snapshot = self.tab_snapshot(window, show, TabRead::Menu)?;
        let count = snapshot.members.len() as u64;
        let menu = if show {
            TabMenu::Show { count, selected: !snapshot.checked.is_empty() }
        } else {
            let outside = snapshot.frame.tabs.iter().filter(|t| t.keep_out.is_some()).map(|t| t.app.clone()).collect();
            TabMenu::Bundle { count, outside }
        };
        Ok((Offer { window: window.id(), generation: self.menus.generation(), snapshot }, menu))
    }

    pub(crate) fn choose_tabs(&mut self, offer: Offer, choice: TabChoice, pid: Option<i32>) -> Result<(), Block> {
        if self.lock.locked() || self.menus.generation() != offer.generation.wrapping_add(1) {
            return Err(Block::Changed);
        }
        let window = self.window_by_id(offer.window).ok_or(Block::Changed)?;
        self.finish_tab_menu(pid.ok_or(Block::Changed)?)?;
        self.take_tabs(&window, offer, choice)
    }

    fn take_tabs(&mut self, w: &WindowElement, offer: Offer, choice: TabChoice) -> Result<(), Block> {
        let before = offer.snapshot;
        if self.tab_snapshot(w, before.show, TabRead::Command)? != before {
            return Err(Block::Changed);
        }
        if !before.show {
            if choice != TabChoice::Bundle {
                return Err(Block::Changed);
            }
            return self.bundle_tabs(w, &before.members);
        }
        let record = self.bundles.record_mut(w.id()).ok_or(Block::Changed)?;
        let target = match choice {
            TabChoice::ShowSelected => record.bundle.show(&before.checked).ok_or(Block::Changed)?,
            TabChoice::ShowAll => record.bundle.show_all(&self.recent),
            TabChoice::Bundle => return Err(Block::Changed),
        };
        if let Target::Window(id) = target {
            let window = self.window_by_id(id).ok_or(Block::Changed)?;
            self.restore(&window);
        }
        Ok(())
    }

    pub(super) fn show_tabs_menu(&self, w: &WindowElement) {
        let Some(scene) = self.bundles.record(w.id()).and_then(|r| r.view.shown.as_ref()) else { return };
        let Some((_, button, _)) = scene.layout.buttons.iter().find(|b| b.0 == panel::Hit::Show) else { return };
        let Some(loc) = self.space.element_location(w) else { return };
        let Some(output) = self.window_output(w) else { return };
        let Some(geo) = self.space.output_geometry(&output) else { return };
        let at = loc + w.content_offset() - geo.loc;
        let scale = output.current_scale().fractional_scale();
        let x = at.x + (button.x as f64 / scale).round() as i32;
        let y = at.y + (button.y as f64 / scale).round() as i32;
        self.spawn_program("olo-palette", &["--bundle-show", &w.id().to_string(), &x.to_string(), &y.to_string(), &output.name()]);
    }
}
