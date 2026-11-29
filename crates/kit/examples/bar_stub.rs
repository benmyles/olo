//! A stand-in for Deskbar in a test session (`tsession run NAME
//! bar_stub [SECONDS]`): a layer surface called "deskbar" in the top
//! right corner, as wide as Deskbar, that folds away to its button
//! after SECONDS (3 by default), as Deskbar's own fold does. Windows
//! stop beside it, and folded, have its room (app_server's usable area,
//! told as `UsableAreasChanged`): for looking at how windows that fit
//! what they show follow it, without the whole desktop.

use std::time::Duration;

use olo_kit::{Cx, Element, IntoElement as _, LayerShellLayer, ParentElement as _, Styled as _, View, WindowOptions, div, metrics, px, size, widgets::StringView};

/// Deskbar folded: its button alone.
const FOLDED: (f32, f32) = (40.0, 21.0);

struct Bar {
    folded: bool,
}

impl View for Bar {
    type Message = ();

    fn message(&mut self, _: (), cx: &mut Cx<Self>) {
        self.folded = true;
        cx.resize_window(size(px(FOLDED.0), px(FOLDED.1)));
        cx.invalidate();
    }

    fn body(&mut self, _: &mut Cx<Self>) -> Element {
        let p = olo_kit::theme::palette();
        let bar = div().size_full().bg(olo_kit::style::c(p.panel_background)).p(px(metrics::TIGHT));
        if self.folded { bar.into_element() } else { bar.child(StringView::new("Deskbar")).into_element() }
    }
}

fn main() {
    let wait: f64 = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(3.0);
    olo_kit::run("olo.bar-stub-example", move |_| {
        let options = WindowOptions::new("Deskbar", metrics::DESKBAR_WIDTH, 240.0).layer("deskbar", LayerShellLayer::Top, (true, false, false, true));
        olo_kit::open_window(options, move |cx| {
            cx.after(Duration::from_secs_f64(wait), ());
            Bar { folded: false }
        });
    });
}
