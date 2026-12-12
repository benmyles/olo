//! A strip a point deep along the Shelf's edge of a display the Shelf isn't
//! on: the pointer pushed against that edge for a moment (macOS's way of
//! moving its Dock) brings the Shelf there. Clear and drawn once; it only
//! takes the pointer.

use std::time::Duration;

use olo_kit::{Cx, Element, InteractiveElement as _, LayerShellLayer, Styled as _, View, WindowHandle, div};

use crate::{AppMsg, file::Edge};

/// How long the pointer stays against the edge before the Shelf comes.
const DWELL: Duration = Duration::from_millis(300);

pub enum Msg {
    /// The pointer has been on the strip since its `n`-th coming.
    Due(u64),
}

pub struct Catcher {
    output: String,
    on: bool,
    came: u64,
}

impl View for Catcher {
    type Message = Msg;

    fn message(&mut self, Msg::Due(n): Msg, _: &mut Cx<Self>) {
        if self.on && n == self.came {
            olo_kit::proxy().send(AppMsg::Catch(self.output.clone()));
        }
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        div().id("shelf-catcher").size_full().on_hover(cx.listener(|v: &mut Catcher, on: &bool, cx| {
            v.on = *on;
            v.came += 1;
            if *on {
                cx.after(DWELL, Msg::Due(v.came));
            }
        }))
    }
}

/// The strip along `edge` of `output`.
pub fn open(edge: Edge, output: String) -> WindowHandle<Catcher> {
    let (w, h) = if edge.side() { (1.0, 800.0) } else { (800.0, 1.0) };
    let anchor = edge.anchor();
    let on = output.clone();
    let options = olo_kit::WindowOptions::new("Shelf", w, h).layer("shelf-catcher", LayerShellLayer::Top, anchor).no_panel().layer_options(move |l| {
        // (On the very edge, whatever keeps room along it: Deskbar's row.)
        l.exclusive_zone = -1;
        l.keyboard = olo_kit::LayerKeyboard::None;
        l.output = Some(on);
    });
    olo_kit::open_window(options, move |_| Catcher { output, on: false, came: 0 })
}
