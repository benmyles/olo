//! A view drawn where nothing shows it, read back as a PNG, with what the
//! layout review finds in it said in words: what an agent sees of what it
//! made (Agent Armada's pins: `oa pin set` answers the picture of the pin
//! as the person's app draws it). The view is laid out and drawn by the
//! kit as any window's is (its text, controls and pictures; the app's
//! look and language), in a window nothing shows
//! (`WindowCx::draw_offscreen`), as wide as asked and as tall as what it
//! shows, on the window's panel. See "Offscreen drawing" in
//! docs/HACKING.md and the Olo Book.

use olo_interface::{Bounds, Cx, Element, InteractiveElement as _, OffscreenPicture, ParentElement as _, Pixels, Styled as _, View, WindowCx, div, px, size};

use crate::{style, theme};

/// What the layout review finds that a view's maker can mend (text cut,
/// what runs out of its box or past the window, what lies over what);
/// the rest (a seam, an icon's sharpness) is the kit's.
const MENDABLE: &[&str] = &["text-cut", "overflow", "overlap", "text-over-text", "text-over-control", "text-outside", "crowded", "crowded-lines", "window-edge"];

/// How many findings are said, at most (the rest are like them).
const MOST_FINDINGS: usize = 24;

/// What [`draw`] made.
pub struct Drawn {
    /// The PNG, or why there's none (it was laid out all the same, and
    /// what was found in that is below).
    pub picture: Result<OffscreenPicture, String>,
    /// What was drawn, in points, and its scale.
    pub width: f32,
    pub height: f32,
    pub scale: f32,
    /// What it shows is this tall, more than could be drawn
    /// ([`most_height`]): the picture is its top.
    pub taller: Option<f32>,
    /// What the layout review found that its maker can mend, each in
    /// words (where it is, in points from its top left).
    pub findings: Vec<String>,
}

/// The tallest a view is drawn at `scale`, in points.
pub fn most_height(scale: f32) -> f32 {
    (olo_interface::OFFSCREEN_MOST as f32 / scale).floor()
}

/// Draws the view `build` makes, `width` points wide at `scale`, as tall
/// as it lays out (at most [`most_height`]), and hands `done` what was
/// drawn: on this looper, once, within about three seconds (a frame not
/// read back by then is said so). Whether it could start (a window
/// couldn't be made: `done` is never called).
pub fn draw<V: View>(cx: &mut WindowCx, width: f32, scale: f32, build: impl FnOnce(&mut Cx<V>) -> V, done: impl FnOnce(Drawn) + 'static) -> bool {
    let width = width.max(1.0);
    let dark = theme::palette().mode != olo_theme::ThemeMode::Light;
    cx.draw_offscreen(
        size(px(width), px(1.0)),
        scale,
        |cx| {
            let content = cx.new_view(build);
            Offscreen { content: content.into(), width, scale, need: None }
        },
        move |picture, cx| {
            let need = cx.root_view::<Offscreen>().and_then(|o| o.need);
            let (review, _) = crate::review::review_window(cx, dark);
            let mut findings: Vec<String> = review.findings.iter().filter(|f| MENDABLE.contains(&f.kind.as_str())).map(|f| format!("{} at {:.0},{:.0}: {}", f.kind, f.x, f.y, f.text)).collect();
            if findings.len() > MOST_FINDINGS {
                let more = findings.len() - MOST_FINDINGS;
                findings.truncate(MOST_FINDINGS);
                findings.push(format!("and {more} more like them"));
            }
            let drawn = cx.viewport_size();
            let most = most_height(scale);
            done(Drawn { picture, width: f32::from(drawn.width), height: f32::from(drawn.height), scale, taller: need.filter(|need| *need > most), findings });
        },
    )
    .is_some()
}

/// An offscreen window's first view: the panel, the kit's text, and
/// what it shows, as tall as that lays out.
struct Offscreen {
    content: olo_interface::AnyChild,
    width: f32,
    scale: f32,
    /// The height what it shows was laid out at.
    need: Option<f32>,
}

impl View for Offscreen {
    /// What it shows was laid out this tall.
    type Message = f32;

    fn message(&mut self, need: f32, cx: &mut Cx<Self>) {
        self.need = Some(need);
        let tall = need.ceil().clamp(1.0, most_height(self.scale));
        if (f32::from(cx.viewport_size().height) - tall).abs() >= 0.5 {
            cx.resize_window(size(px(self.width), px(tall)));
        }
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let p = theme::palette();
        div()
            .size_full()
            .font_family(style::UI_FONT)
            .text_size(px(style::PLAIN_SIZE))
            .line_height(olo_interface::relative(style::LINE_HEIGHT))
            .text_color(style::c(p.panel_text))
            .bg(style::c(p.panel_background))
            .child(div().w_full().flex_shrink_0().flex().flex_col().on_bounds_changed(cx.msg_with(|b: &Bounds<Pixels>| f32::from(b.size.height))).child(self.content.element()))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use olo_interface::{Cx, Element, IntoElement as _, ParentElement as _, Styled as _, View, div, px};

    use crate::widgets::StringView;

    /// What is drawn: 300 points of nothing, then a word too long for its 60-point row, cut
    /// by it.
    struct Tall;

    impl View for Tall {
        type Message = ();

        fn body(&mut self, _: &mut Cx<Self>) -> Element {
            div().flex().flex_col().child(div().h(px(300.0)).flex_shrink_0()).child(div().w(px(60.0)).overflow_hidden().child(StringView::new("a-word-far-too-long-for-its-row"))).into_element()
        }
    }

    struct Host;

    impl View for Host {
        type Message = ();

        fn body(&mut self, _: &mut Cx<Self>) -> Element {
            div().into_element()
        }
    }

    /// A view drawn where nothing shows it is laid out as wide as asked and as tall as it
    /// lays out, what it cuts is said in words where it is, and where there is no display to
    /// draw on that is said: never a hang, never nothing. (Faults: a picture of the wrong
    /// height, a cut word the agent isn't told of, a draw that never answers.)
    #[test]
    fn a_view_drawn_offscreen_fits_it_and_says_what_it_cuts() {
        let window = crate::open_window(crate::WindowOptions::new("Host", 200.0, 100.0), |_| Host);
        type Got = (Result<(), String>, f32, f32, Vec<String>);
        let got: Arc<Mutex<Option<Got>>> = Arc::default();
        let into = got.clone();
        let started = crate::lint::on(&window, move |cx| {
            super::draw(
                cx,
                240.0,
                1.0,
                |_| Tall,
                move |d| {
                    *into.lock().unwrap() = Some((d.picture.map(|_| ()), d.width, d.height, d.findings));
                },
            )
        });
        assert_eq!(started, Some(true), "it couldn't start");
        let began = Instant::now();
        let (picture, width, height, findings) = loop {
            if let Some(drawn) = got.lock().unwrap().take() {
                break drawn;
            }
            assert!(began.elapsed() < Duration::from_secs(10), "never answered");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(picture.as_ref().is_err_and(|why| why.contains("laid out, not drawn")), "{picture:?}");
        assert_eq!(width, 240.0);
        assert!((300.0..340.0).contains(&height), "as tall as it lays out: {height}");
        assert!(findings.iter().any(|f| f.contains("a-word-far")), "the word cut wasn't said: {findings:?}");
        window.close();
    }
}
