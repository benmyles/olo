//! The window that takes another computer's name for a workspace ("Other
//! Computer…" of a workspace's menu).

use olo_kit::{
    Child, ClickEvent, Cx, Element, FocusHandle, InteractiveElement as _, IntoElement as _, KeyDownEvent, ParentElement as _, Styled as _, View, WindowHandle, WindowOptions, div, metrics as m, px,
    widgets::{self, AlertFrame, Button, TextControl, TextField, TextFieldEvent, button_row, paragraph, text_field},
};

const WIDTH: f32 = 460.0;
const TITLE: &str = "Other Computer";
const MESSAGE: &str = "Programs started on this workspace run on that computer. Write its name as you would for ssh, such as “me@build.example.com”. You must be able to sign in to it without a password, and it must have Olo’s programs in “~/olo-host”.";
const COLUMN: f32 = WIDTH - widgets::ALERT_TEXT_X - m::WINDOW_INSET;

pub enum Msg {
    Cancel,
    Choose,
}

pub struct Ask {
    /// The workspace it's for, and its display.
    display: Option<String>,
    workspace: u32,
    field: Child<TextField>,
    focus: FocusHandle,
}

fn window() -> WindowOptions {
    WindowOptions::alert(TITLE, WIDTH, 120.0)
}

impl Ask {
    pub fn open(display: Option<String>, workspace: u32) -> WindowHandle<Ask> {
        olo_kit::open_window(window(), move |cx| {
            let ask = Ask::new(display, workspace, cx);
            cx.activate_window();
            ask.field.focus(cx);
            ask
        })
    }

    fn new(display: Option<String>, workspace: u32, cx: &mut Cx<Self>) -> Ask {
        let field = text_field(cx, |f| f.name("Computer"));
        cx.subscribe(&field, |ask: &mut Ask, e: &TextFieldEvent, cx| match e {
            TextFieldEvent::Entered => ask.choose(cx),
            _ => cx.invalidate(),
        });
        Ask { display, workspace, field, focus: FocusHandle::new() }
    }

    fn host(&self, cx: &Cx<Self>) -> Option<String> {
        let host = self.field.read(cx).text().trim().to_owned();
        olo_protocol::far::valid_host(&host).then_some(host)
    }

    fn choose(&mut self, cx: &mut Cx<Self>) {
        if let Some(host) = self.host(cx) {
            crate::set_host(self.display.clone(), self.workspace, Some(host));
            cx.close_window();
        }
    }
}

impl View for Ask {
    type Message = Msg;

    fn message(&mut self, msg: Msg, cx: &mut Cx<Self>) {
        match msg {
            Msg::Cancel => cx.close_window(),
            Msg::Choose => self.choose(cx),
        }
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let can = self.host(cx).is_some();
        self.focus.focus_if_none(cx);
        div()
            .w_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|ask: &mut Self, e: &KeyDownEvent, cx| {
                if e.keystroke.modifiers.modified() {
                    return;
                }
                match e.keystroke.key.as_str() {
                    "escape" => cx.close_window(),
                    "enter" => ask.choose(cx),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .child(
                AlertFrame::new("workspaces")
                    .child(widgets::alert_title(TITLE))
                    .child(div().h(px(m::TIGHT)))
                    .child(paragraph(MESSAGE))
                    .child(div().h(px(m::SPACING)))
                    .child(TextControl::new(cx, &self.field).label("Computer:").width(COLUMN))
                    .child(div().h(px(m::SPACING)).flex_shrink_0())
                    .child(
                        button_row()
                            .child(Button::new("Cancel").on_click(cx.msg_with(|_: &ClickEvent| Msg::Cancel)))
                            .child(Button::new("Use").default(true).enabled(can).on_click(cx.msg_with(|_: &ClickEvent| Msg::Choose))),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use olo_kit::lint::{Lint, assert_clean};

    #[test]
    fn ui_lint_other_computer() {
        let mut lint = Lint::new();
        let findings = lint.window(&window(), |cx| {
            let ask = Ask::new(None, 2, cx);
            ask.field.update(cx, |f, cx| f.set_text("someone@a-long-name.build.internal.example.com", cx));
            ask
        });
        assert_clean("a long name", &findings);
    }
}
