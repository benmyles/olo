//! The Add Account dialog: chooses a provider and then the sign-in method
//! that provider supports (OAuth sign-in for subscription clients, an API
//! key for aggregators like OpenRouter). It replaces the flat menu that
//! repeated every provider three times and grows with the registry instead
//! of the window's code.

use std::sync::Arc;

use olo_kit::{
    Child, ClickEvent, Cx, Element, FocusHandle, InteractiveElement as _, IntoElement as _, KeyDownEvent, ParentElement as _, Styled as _, View, WindowHandle, WindowOptions, div, metrics as m, px,
    style, theme,
    widgets::{AlertFrame, Button, StringView, TextControl, TextField, TextFieldEvent, alert_title, button_row, text_field},
};
use olo_token_pool::model::Provider;

const WIDTH: f32 = 560.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AddAction {
    Computer(Provider),
    Separate(Provider),
    Link(Provider),
    ApiKey { provider: Provider, key: String, label: String },
}

#[derive(Clone)]
pub enum AddMsg {
    Choose(Provider),
    Method(AddAction),
    Submit,
    KeyChanged,
    Cancel,
}

pub struct AddAccountDialog {
    provider: Provider,
    demo: bool,
    key_field: Child<TextField>,
    label_field: Child<TextField>,
    failed: Option<String>,
    on_action: Arc<dyn Fn(AddAction) + Send + Sync>,
    focus: FocusHandle,
}

impl AddAccountDialog {
    pub fn open(provider: Provider, host: Option<String>, demo: bool, on_action: Arc<dyn Fn(AddAction) + Send + Sync>) -> WindowHandle<AddAccountDialog> {
        let title = olo_kit::tr!("Add Account").to_string();
        let _ = host;
        olo_kit::open_window(WindowOptions::new(title, WIDTH, 360.0).dialog().fits_content().child(), move |cx| {
            let key_field = text_field(cx, |f| f.name("API key").password(true).hint("sk-or-v1-…").max_len(512));
            let label_field = text_field(cx, |f| f.name("Name").hint(olo_kit::tr!("Optional")).max_len(80));
            for field in [&key_field, &label_field] {
                cx.subscribe(field, |_, e: &TextFieldEvent, cx| match e {
                    TextFieldEvent::Entered => cx.send(AddMsg::Submit),
                    TextFieldEvent::Changed | TextFieldEvent::Typed(_) => cx.send(AddMsg::KeyChanged),
                });
            }
            let focus = FocusHandle::new();
            focus.focus(cx);
            AddAccountDialog { provider, demo, key_field, label_field, failed: None, on_action, focus }
        })
    }

    fn choose(&mut self, provider: Provider, cx: &mut Cx<Self>) {
        if self.provider != provider {
            self.provider = provider;
            self.failed = None;
            if provider.is_api_key() {
                self.key_field.focus(cx);
            }
        }
    }

    fn act(&mut self, action: AddAction, cx: &mut Cx<Self>) {
        if self.demo {
            self.failed = Some(olo_kit::words::tr("This is a preview with sample accounts: adding is disabled in demo mode.").to_string());
            cx.invalidate();
            return;
        }
        (self.on_action)(action);
        cx.close_window();
    }

    fn submit(&mut self, cx: &mut Cx<Self>) {
        let key = self.key_field.read(cx).text().trim().to_owned();
        if key.is_empty() {
            self.failed = Some(olo_kit::words::tr("Paste the API key first.").to_string());
            cx.invalidate();
            return;
        }
        let label = self.label_field.read(cx).text().trim().to_owned();
        let provider = self.provider;
        self.act(AddAction::ApiKey { provider, key, label }, cx);
    }
}

impl View for AddAccountDialog {
    type Message = AddMsg;

    fn message(&mut self, message: AddMsg, cx: &mut Cx<Self>) {
        match message {
            AddMsg::Choose(p) => self.choose(p, cx),
            AddMsg::Method(action) => self.act(action, cx),
            AddMsg::Submit => self.submit(cx),
            AddMsg::KeyChanged => {
                if self.failed.is_some() {
                    self.failed = None;
                }
            }
            AddMsg::Cancel => return cx.close_window(),
        }
        cx.invalidate();
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let p = theme::palette();
        let sec = style::secondary_text(&p);
        let provider = self.provider;
        let small = |text: String| StringView::new(text).size(style::SMALL_SIZE).wrap(true);
        let gap = |h: f32| div().h(px(h)).flex_shrink_0();

        let mut frame = AlertFrame::new("token-pool").child(alert_title(olo_kit::tr!("Add Account"))).child(gap(m::SPACING));

        // Provider picker first: choosing a provider separates choosing it
        // from the method (OAuth vs API key), driven by the registry.
        let mut picker = div().w_full().flex().flex_row().flex_wrap().gap(px(m::TIGHT));
        for prov in Provider::SERVED {
            let kind = if prov.is_api_key() { olo_kit::tr!("API key") } else { olo_kit::tr!("Sign In") };
            let label = format!("{} · {}", prov.client(), kind);
            picker = picker.child(Button::new(label).id(format!("add-provider-{}", prov.key())).small().pushed(prov == provider).on_click(cx.msg_with(move |_: &ClickEvent| AddMsg::Choose(prov))));
        }
        frame = frame.child(picker).child(gap(m::SPACING));

        if provider.has_client() {
            let note = olo_kit::tr!("Use this computer’s sign-in, sign in separately in a browser, or paste a sign-in link’s code for {}.", provider.client());
            frame = frame.child(small(note).color(sec)).child(gap(m::TIGHT));
            let computer = olo_kit::tr!("Use This Computer’s {} Sign-In", provider.client());
            let separate = olo_kit::tr!("Sign In to {} Separately…", provider.client());
            let link = olo_kit::tr!("Sign In to {} with Link…", provider.client());
            frame = frame
                .child(gap(m::TIGHT))
                .child(
                    div().w_full().child(
                        Button::new(computer)
                            .id(format!("add-method-computer-{}", provider.key()))
                            .default(true)
                            .on_click(cx.msg_with(move |_: &ClickEvent| AddMsg::Method(AddAction::Computer(provider)))),
                    ),
                )
                .child(gap(m::TIGHT))
                .child(
                    div()
                        .w_full()
                        .child(Button::new(separate).id(format!("add-method-separate-{}", provider.key())).on_click(cx.msg_with(move |_: &ClickEvent| AddMsg::Method(AddAction::Separate(provider))))),
                )
                .child(gap(m::TIGHT))
                .child(
                    div().w_full().child(Button::new(link).id(format!("add-method-link-{}", provider.key())).on_click(cx.msg_with(move |_: &ClickEvent| AddMsg::Method(AddAction::Link(provider))))),
                );
        } else if provider.is_api_key() {
            let note = olo_kit::tr!("{} uses an API key. Token Pool checks the key with the provider and stores it sealed in the vault.", provider.client());
            frame = frame.child(small(note).color(sec)).child(gap(m::SPACING));
            frame = frame
                .child(div().w_full().flex().flex_col().gap(px(2.0)).child(small(olo_kit::tr!("API key").to_string()).bold(true)).child(TextControl::new(cx, &self.key_field)))
                .child(gap(m::TIGHT))
                .child(div().w_full().flex().flex_col().gap(px(2.0)).child(small(olo_kit::tr!("Name").to_string())).child(TextControl::new(cx, &self.label_field)));
        }

        if let Some(why) = &self.failed {
            frame = frame.child(gap(m::SPACING)).child(small(why.clone()).color(style::c(p.failure)));
        }

        let mut buttons = button_row().child(Button::new("Cancel").id("add-cancel").on_click(cx.msg::<ClickEvent>(AddMsg::Cancel)));
        if provider.is_api_key() {
            let has_key = !self.key_field.read(cx).text().trim().is_empty();
            buttons = buttons.child(Button::new(olo_kit::tr!("Add Key")).id("add-key-submit").default(true).enabled(has_key).on_click(cx.msg::<ClickEvent>(AddMsg::Submit)));
        }

        frame.child(gap(m::WINDOW_INSET)).child(buttons).into_element().track_focus(&self.focus).on_key_down(cx.listener(|_, e: &KeyDownEvent, cx| {
            if e.keystroke.key == "escape" {
                cx.stop_propagation();
                cx.close_window();
            }
        }))
    }
}

/// Open the dialog in demo mode (`OLO_POOL_DEMO_ADD=openrouter|claude|codex`)
/// for pictures and layout linting.
pub fn demo(mode: &str) -> Option<WindowHandle<AddAccountDialog>> {
    let provider = Provider::parse(mode)?;
    if !provider.is_served() {
        return None;
    }
    let host = crate::aggregate::demo_host();
    Some(AddAccountDialog::open(provider, host, true, Arc::new(|_| {})))
}
