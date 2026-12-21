//! The alert that gives a workspace's computer this computer's build of
//! Olo's programs: it says what is missing there, asks, and then shows how
//! far the copy has got. It closes when the computer is connected.

use olo_kit::{
    ClickEvent, Cx, Element, FocusHandle, InteractiveElement as _, IntoElement as _, KeyDownEvent, ParentElement as _, Styled as _, View, WindowHandle, WindowOptions, div, metrics as m, px,
    widgets::{self, AlertFrame, Button, StatusBar, button_row, paragraph},
};
use olo_protocol::far::host_name;
use olo_system::far::Line;

use crate::{Model, ModelExt as _, Msg as HubMsg, tell};

const WIDTH: f32 = 460.0;

pub enum Msg {
    /// What the computer's follower says changed.
    Changed,
    Cancel,
    Go,
    Stop,
}

/// Where it is, as its computer's line says.
#[derive(Clone, PartialEq, Debug)]
enum Stage {
    /// Missing (`update`: another build); whether this computer has a
    /// package to give.
    Asking { update: bool, package: bool },
    Copying { sent: u64, of: u64 },
    /// Copied: connecting to it.
    Connecting,
    Failed(String),
    /// Connected: the alert has done its work.
    Done,
}

pub struct SetUp {
    host: String,
    model: Model,
    /// Whether it was asked to update, which the title keeps saying.
    update: bool,
    /// The copy was started from here: what comes after it is its end.
    started: bool,
    focus: FocusHandle,
}

impl SetUp {
    pub fn open(host: String, model: Model) -> WindowHandle<SetUp> {
        let title = host_name(&host).to_owned();
        olo_kit::open_window(WindowOptions::alert(title, WIDTH, 120.0), move |cx| {
            let update = matches!(stage_of(&model, &host, false), Stage::Asking { update: true, .. });
            let view = SetUp { host, model, update, started: false, focus: FocusHandle::new() };
            cx.activate_window();
            view
        })
    }

    fn stage(&self) -> Stage {
        stage_of(&self.model, &self.host, self.started)
    }

    fn go(&mut self, cx: &mut Cx<Self>) {
        if matches!(self.stage(), Stage::Asking { package: true, .. } | Stage::Failed(_)) {
            self.started = true;
            self.model.read().clear_set_up_failure(&self.host);
            tell(HubMsg::SetUpComputer(self.host.clone()));
            cx.invalidate();
        }
    }
}

fn stage_of(model: &Model, host: &str, started: bool) -> Stage {
    let deskbar = model.read();
    let Some(computer) = deskbar.computer(host) else { return Stage::Failed(String::new()) };
    if let Some(why) = computer.set_up_failure() {
        return Stage::Failed(why.to_owned());
    }
    match &computer.line {
        Line::NotSetUp { package } => Stage::Asking { update: false, package: *package },
        Line::OtherBuild { package } => Stage::Asking { update: true, package: *package },
        Line::SettingUp { sent, of } => Stage::Copying { sent: *sent, of: *of },
        Line::Up => Stage::Done,
        Line::Connecting => Stage::Connecting,
        Line::Lost(why) if started => Stage::Failed(why.clone()),
        Line::Lost(_) => Stage::Connecting,
    }
}

impl View for SetUp {
    type Message = Msg;

    fn message(&mut self, msg: Msg, cx: &mut Cx<Self>) {
        match msg {
            Msg::Changed => {
                if self.stage() == Stage::Done {
                    return cx.close_window();
                }
                cx.invalidate();
            }
            // (While it copies, the copy goes on: the workspace's heading
            // still says how far it has got.)
            Msg::Cancel => cx.close_window(),
            Msg::Go => self.go(cx),
            Msg::Stop => {
                tell(HubMsg::StopSetUp(self.host.clone()));
                self.started = false;
                cx.invalidate();
            }
        }
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        self.focus.focus_if_none(cx);
        let name = host_name(&self.host);
        let stage = self.stage();
        let title = match (&stage, self.update) {
            (Stage::Failed(_), _) => olo_kit::tr!("Olo couldn’t be set up on {}", name),
            (_, true) => olo_kit::tr!("Update Olo on {}?", name),
            (_, false) => olo_kit::tr!("Set Up Olo on {}?", name),
        };
        let message = match (&stage, self.update) {
            // (Empty: it ended there without a word on why.)
            (Stage::Failed(why), _) if why.is_empty() => olo_kit::tr!("{} ended the setup without saying why.", name),
            (Stage::Failed(why), _) => why.clone(),
            (_, true) => olo_kit::tr!(
                "{} has a different build of Olo’s programs from this computer. Replace them with this computer’s build?\n\nThey go in ~/olo-host there, over ssh. Programs still running there from the old build keep running, but this computer can’t show them again.",
                name
            ),
            (_, false) => olo_kit::tr!("Olo’s programs aren’t on {} yet. Copy them there?\n\nThey go in ~/olo-host there, over ssh. Nothing else there changes.", name),
        };
        let no_package = matches!(stage, Stage::Asking { package: false, .. });
        let bar = |fraction: f32, label: String, trailing: String| {
            StatusBar::new(fraction).label(label).trailing(trailing).color(olo_kit::style::neutral_bar(&olo_kit::theme::palette())).into_element()
        };
        let progress = match &stage {
            Stage::Copying { sent, of } => {
                let percent = sent * 100 / (*of).max(1);
                Some(bar(percent as f32 / 100.0, olo_kit::tr!("Copying Olo’s programs…").to_owned(), format!("{percent}%")))
            }
            Stage::Connecting | Stage::Done if self.started => Some(bar(1.0, olo_kit::words::tr("Connecting…").to_owned(), String::new())),
            _ => None,
        };
        let can = matches!(stage, Stage::Asking { package: true, .. } | Stage::Failed(_));
        let go = match (&stage, self.update) {
            (Stage::Failed(_), _) => "Try Again",
            (_, true) => "Update",
            (_, false) => "Set Up",
        };
        let buttons = if matches!(stage, Stage::Copying { .. }) {
            button_row().child(Button::new("Stop Setting Up").on_click(cx.msg_with(|_: &ClickEvent| Msg::Stop)))
        } else {
            button_row()
                .child(Button::new("Cancel").on_click(cx.msg_with(|_: &ClickEvent| Msg::Cancel)))
                .child(Button::new(go).default(true).enabled(can).on_click(cx.msg_with(|_: &ClickEvent| Msg::Go)))
        };
        let mut frame = AlertFrame::new("system").child(widgets::alert_title(title)).child(div().h(px(m::TIGHT))).child(paragraph(message));
        if no_package {
            frame = frame.child(div().h(px(m::TIGHT))).child(paragraph(olo_kit::words::tr("This computer has no package of them to give it.")));
        }
        if let Some(progress) = progress {
            frame = frame.child(div().h(px(m::SPACING))).child(progress);
        }
        div()
            .w_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|view: &mut Self, e: &KeyDownEvent, cx| {
                if e.keystroke.modifiers.modified() {
                    return;
                }
                match e.keystroke.key.as_str() {
                    "escape" => view.message(Msg::Cancel, cx),
                    "enter" => view.go(cx),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .child(frame.child(div().h(px(m::SPACING)).flex_shrink_0()).child(buttons))
            .into_any_element()
    }
}
