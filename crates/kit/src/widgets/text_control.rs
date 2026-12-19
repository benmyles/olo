//! BTextControl: an optional label and a sunken well holding a
//! [`TextField`], its text on the label's baseline; the well's inner line
//! turns the keyboard's colour while the field has it, and a click
//! anywhere in the well gives it the keyboard.

use std::hash::{Hash as _, Hasher as _};

use olo_interface::{Child, Element, FontWeight, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, SharedString, Styled as _, ViewRef, WindowCx, canvas, control_canvas, div, px};
use olo_kit_base::metrics as m;

use super::text_field::TextField;
use crate::{style, theme};

pub struct TextControl {
    field: ViewRef<TextField>,
    holds: Element,
    /// (As the field stood when its owner's `body` ran: an owner that
    /// turns its field off or on says so, `cx.notify()`.)
    enabled: bool,
    label: Option<SharedString>,
    divider: Option<f32>,
    width: Option<f32>,
    error: bool,
}

impl TextControl {
    pub fn new(cx: &WindowCx, field: &Child<TextField>) -> TextControl {
        TextControl { field: field.downgrade(), holds: field.element(), enabled: field.read(cx).enabled(), label: None, divider: None, width: None, error: false }
    }

    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(crate::words::of(label));
        self
    }

    /// Where the well begins, from the control's left edge.
    pub fn divider(mut self, x: f32) -> Self {
        self.divider = Some(x);
        self
    }

    pub fn width(mut self, w: f32) -> Self {
        self.width = Some(w);
        self
    }

    /// What it holds is wrong (a name taken): the well's inner line in
    /// the error's red, the keyboard's or not, while an
    /// [`inline_error`](super::inline_error) under it says why
    /// ([`TextControl::label_room`] in, so its words start under the
    /// field's). Taken away as the words change, with the error.
    pub fn error(mut self, on: bool) -> Self {
        self.error = on;
        self
    }

    /// Where the well of a control labelled `label` begins (its label and
    /// `LABEL_GAP`): what goes under the field and with it (an inline
    /// error) starts there. The label is said in the person's language as
    /// [`TextControl::label`] says it, so hand both the same one.
    pub fn label_room(label: impl Into<SharedString>) -> f32 {
        f32::from(style::text_width(crate::words::of(label), style::PLAIN_SIZE, style::ui_font(FontWeight::NORMAL))).ceil() + m::LABEL_GAP
    }
}

impl IntoElement for TextControl {
    fn into_element(self) -> Element {
        let font = style::ui_font(FontWeight::NORMAL);
        // (At the least where it was told, as a menu field's: a wider label
        // pushes the field over.)
        let divider = self.label.as_ref().map(|l| {
            let own = f32::from(style::text_width(l.clone(), style::PLAIN_SIZE, font)).ceil() + m::LABEL_GAP;
            self.divider.map_or(own, |d| d.max(own))
        });
        // A field that can't be used (`TextField::set_enabled(false)`):
        // its label and well faded.
        let enabled = self.enabled;
        let mut row = div().relative().h(px(m::CONTROL_HEIGHT)).flex_shrink_0();
        row = match self.width {
            Some(w) => row.w(px(w)),
            None => row.w_full(),
        };
        if let Some(label) = self.label.clone() {
            let mut key = std::collections::hash_map::DefaultHasher::new();
            (&label, enabled).hash(&mut key);
            row = row.child(
                canvas(move |g, b| {
                    let p = theme::palette();
                    let ink = if enabled { style::c(p.panel_text) } else { style::disabled_text(&p) };
                    style::label(g, b.left(), b.center().y, style::Align::Left, label.clone(), style::PLAIN_SIZE, style::ui_font(FontWeight::NORMAL), ink);
                })
                .paint_key(key.finish())
                .absolute()
                .inset_0(),
            );
        }
        let (field, error) = (self.field, self.error);
        // The well: drawn again, alone, when the keyboard comes to its
        // field or leaves it.
        let well = control_canvas(move |g, b, state| {
            let p = theme::palette();
            let fill = if enabled { style::c(p.document_background) } else { style::c(p.panel_background) };
            // (The field is seen by its frame: the review's gaps.)
            crate::review::frame(g, b);
            style::fill_rect(g, style::inset(g, b, 2.0), fill);
            let wrong = style::c(olo_theme::readable(p.failure, p.panel_background, 3.0));
            let ring = if error && enabled { Some(wrong) } else { state.focused.then(|| style::c(p.keyboard_navigation)) };
            g.with_element_opacity((!enabled).then_some(super::control::DISABLED_OPACITY), |g| style::sunken_ringed(g, b, &p, ring));
            // Wrong and with the keyboard: both of the well's lines in the
            // error's red, a ring two lines (points, in whole device pixels)
            // wide from the field's own edge, where the keyboard's ring and
            // the bevel round it stand on a field that's right: so the
            // keyboard is seen on it too (the error's line took the place of
            // the keyboard's, and a focused field looked as one without it),
            // and its edges, its inside and its words stay where they are.
            // (Drawn inside the ring as well, three lines more, it was a
            // heavy red box that ate the words' room: Opus's and Neon's
            // looks, 2026-11-29.)
            if error && enabled && state.focused {
                style::frame_rect(g, b, wrong);
            }
        })
        .paint_key(enabled as u64 | (error as u64) << 1)
        .focus_within()
        .absolute()
        .left(px(divider.unwrap_or(0.0)))
        .right(px(0.0))
        .top(px(0.0))
        .bottom(px(0.0))
        .on_mouse_down(MouseButton::Left, move |_, cx| {
            if enabled {
                field.focus(cx);
            }
        })
        .child(div().absolute().left(px(m::TEXT_INSET)).right(px(m::TEXT_INSET)).top(px(0.0)).bottom(px(0.0)).child(self.holds));
        row.child(well)
    }
}

#[cfg(test)]
mod tests {
    use olo_interface::{Child, Cx, Element, IntoElement as _, ParentElement as _, Styled as _, View, div, px};

    use super::TextControl;
    use crate::widgets::{TextField, inline_error};

    const LABEL: &str = "Save new documents in:";

    struct Form(Child<TextField>);

    impl View for Form {
        type Message = ();

        fn body(&mut self, cx: &mut Cx<Self>) -> Element {
            let error = div().pl(px(TextControl::label_room(LABEL))).child(inline_error("No such folder"));
            div().size_full().flex().flex_col().child(TextControl::new(cx, &self.0).label(LABEL).error(true)).child(error).into_element()
        }
    }

    /// An error set in by `label_room` starts under the field's well in a
    /// language whose label is wider than English's. In a process of its
    /// own: the language is the whole process's.
    #[test]
    fn an_error_starts_under_its_field_in_every_language() {
        const CASE: &str = "OLO_KIT_LABEL_ROOM_TEST";
        if std::env::var_os(CASE).is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "widgets::text_control::tests::an_error_starts_under_its_field_in_every_language", "--nocapture", "--test-threads", "1"])
                .env(CASE, "1")
                .env("OLO_LANGUAGE", "es")
                .output()
                .unwrap();
            assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            return;
        }
        let _lint = crate::lint::Lint::new();
        assert_ne!(crate::words::tr(LABEL), LABEL, "not in Spanish");
        let window = crate::open_window(crate::WindowOptions::new("Form", 500.0, 120.0), |cx| Form(cx.new_view(|_| TextField::new())));
        crate::lint::settle(&window);
        let shown = crate::lint::nodes(&window);
        window.close();
        let left = |role: &str| shown.iter().find(|n| n.role == role).unwrap_or_else(|| panic!("no {role}: {shown:?}")).x;
        // (The field's node is its text's, inside the well's edge.)
        let inset = left("TextInput") - left("Error");
        assert!((0.0..=olo_kit_base::metrics::TEXT_INSET + 1.0).contains(&inset), "the error starts {inset} pt left of the field's words");
    }
}
