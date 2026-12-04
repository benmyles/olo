//! Native BeOS dialog for signing in to or switching a remote host's direct
//! provider account (`agy` / Antigravity, `claude` / Claude Code, or `codex` / Codex).
//!
//! Flow:
//! 1. Starts an isolated sign-in session on the host via `olo-factoryd` (never touches
//!    the existing working account unless sign-in completes).
//! 2. Displays the generated OAuth / device verification URL with **Open in Browser**
//!    and **Copy URL**, plus the one-time verification code when using device-auth (Codex).
//! 3. Accepts the pasted authorization code (Antigravity / Claude Code) or polls
//!    automatically until device approval completes (Codex).
//! 4. On completion, `olo-factoryd` atomically installs the new credential (`0600`) and
//!    automatically restarts live agents for that provider with seamless verified resume!

use std::sync::Arc;
use std::time::Duration;

use olo_factory_proto::{AgyAuthStatus, AgyLoginSession, AgyLoginState, CliKind, Request, ResponseData};
use olo_kit::{
    Child, ClipboardItem, Cx, Element, IntoElement as _, ParentElement as _, Styled as _, View, WindowOptions, clipboard, div, metrics as m, open_window, px, style,
    widgets::{BBox, Button, Light, StringView, TextControl, TextField, TextFieldEvent, button_row, divider_for, inline_error, light},
};

use crate::transport::FactoryConn;

pub type OnAgySignedIn = Arc<dyn Fn(CliKind, AgyAuthStatus) + Send + Sync>;

pub struct AgyLoginDialog {
    cli: CliKind,
    host_label: String,
    is_local: bool,
    conn: Option<Arc<FactoryConn>>,
    current_status: AgyAuthStatus,
    session: Option<AgyLoginSession>,
    url_field: Child<TextField>,
    code_field: Child<TextField>,
    busy: bool,
    copied_hint: bool,
    copied_device_code: bool,
    error: Option<String>,
    on_complete: OnAgySignedIn,
}

#[derive(Clone)]
pub enum AgyDialogMsg {
    SessionUpdated(Result<AgyLoginSession, String>),
    OpenUrl,
    CopyUrl,
    CopyDeviceCode,
    SubmitCode,
    Restart,
    Cancel,
    CodeChanged,
}

fn provider_name(cli: CliKind) -> &'static str {
    match cli {
        CliKind::Claude => "Claude Code",
        CliKind::Codex => "Codex",
        CliKind::Antigravity => "Antigravity",
        CliKind::Pi => "Pi",
        CliKind::Command => "Command",
    }
}

impl AgyLoginDialog {
    pub fn open_for_provider(cli: CliKind, host_label: String, is_local: bool, conn: Option<Arc<FactoryConn>>, current_status: AgyAuthStatus, on_complete: OnAgySignedIn) {
        let name = provider_name(cli);
        let title = if current_status.signed_in { format!("Switch {name} Account") } else { format!("Sign In to {name}") };
        let opts = WindowOptions::new(title, 550.0, 320.0).dialog().child().fits_content();
        open_window(opts, move |cx| Self::new(cli, host_label, is_local, conn, current_status, on_complete, cx));
    }

    fn new(cli: CliKind, host_label: String, is_local: bool, conn: Option<Arc<FactoryConn>>, current_status: AgyAuthStatus, on_complete: OnAgySignedIn, cx: &mut Cx<Self>) -> Self {
        let name = provider_name(cli);
        let url_field = cx.new_view(|_| TextField::new().name("Sign-In URL").hint(format!("Waiting for {name} sign-in URL from host…")));
        let code_field = cx.new_view(|_| TextField::new().name("Authorization Code").hint("Paste the authorization code returned by the browser…"));

        cx.subscribe(&code_field, |this, ev: &TextFieldEvent, cx| match ev {
            TextFieldEvent::Changed | TextFieldEvent::Typed(_) => this.message(AgyDialogMsg::CodeChanged, cx),
            TextFieldEvent::Entered => this.message(AgyDialogMsg::SubmitCode, cx),
        });

        let mut dlg =
            Self { cli, host_label, is_local, conn, current_status, session: None, url_field, code_field, busy: true, copied_hint: false, copied_device_code: false, error: None, on_complete };
        dlg.start_session(cx);
        dlg
    }

    fn start_session(&mut self, cx: &mut Cx<Self>) {
        self.busy = true;
        self.error = None;
        self.copied_hint = false;
        self.copied_device_code = false;
        let cli = self.cli;

        if let Some(conn) = self.conn.clone() {
            let messenger = cx.messenger();
            olo_kit::app_kit::pool::run(move || {
                let res = (|| -> Result<AgyLoginSession, String> {
                    let mut sess = match conn.call(Request::ProviderLoginStart { cli })? {
                        ResponseData::AgyLoginSession(s) => s,
                        _ => return Err(format!("Unexpected reply starting {} sign-in.", provider_name(cli))),
                    };
                    for _ in 0..45 {
                        if sess.auth_url.is_some() || matches!(sess.state, AgyLoginState::Completed | AgyLoginState::Failed | AgyLoginState::Cancelled) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(250));
                        if let Ok(ResponseData::AgyLoginSession(next)) = conn.call(Request::AgyLoginPoll { login_id: sess.login_id.clone() }) {
                            sess = next;
                        }
                    }
                    Ok(sess)
                })();
                messenger.send(AgyDialogMsg::SessionUpdated(res));
            })
            .detach();
        } else {
            let (demo_url, device_code, detail) = match cli {
                CliKind::Antigravity => (
                    "https://accounts.google.com/o/oauth2/auth?access_type=offline&client_id=antigravity-cli&redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback&response_type=code",
                    None,
                    "Open the link in your browser, sign in with Google, and paste the authorization code below.",
                ),
                CliKind::Claude => (
                    "https://claude.ai/oauth/authorize?code=true&client_id=claude-code&scope=user%3Ainference",
                    None,
                    "Open the link in your browser, authorize Claude Code, and paste the returned code below.",
                ),
                CliKind::Codex => {
                    ("https://auth.openai.com/codex/device", Some("WXYZ-94821".to_owned()), "Open the link in your browser and enter the one-time code above. Sign-in finishes automatically.")
                }
                _ => ("https://example.com/auth", None, "Complete sign-in in your browser."),
            };
            let sess = AgyLoginSession {
                login_id: format!("demo-login-{}", cli.as_str()),
                cli: Some(cli),
                state: AgyLoginState::AwaitingCode,
                auth_url: Some(demo_url.into()),
                device_code,
                email: None,
                detail: Some(detail.into()),
                error: None,
            };
            self.apply_session(sess, cx);
        }
    }

    fn start_device_completion_poll(&self, login_id: String, cx: &mut Cx<Self>) {
        let Some(conn) = self.conn.clone() else { return };
        let messenger = cx.messenger();
        olo_kit::app_kit::pool::run(move || {
            for _ in 0..240 {
                std::thread::sleep(Duration::from_secs(1));
                if let Ok(ResponseData::AgyLoginSession(next)) = conn.call(Request::AgyLoginPoll { login_id: login_id.clone() }) {
                    let done = matches!(next.state, AgyLoginState::Completed | AgyLoginState::Failed | AgyLoginState::Cancelled);
                    messenger.send(AgyDialogMsg::SessionUpdated(Ok(next)));
                    if done {
                        break;
                    }
                } else {
                    break;
                }
            }
        })
        .detach();
    }

    fn apply_session(&mut self, sess: AgyLoginSession, cx: &mut Cx<Self>) {
        self.busy = matches!(sess.state, AgyLoginState::Starting | AgyLoginState::Exchanging);
        if let Some(ref url) = sess.auth_url {
            let shown = middle_ellipsize(url, 60);
            if self.url_field.read(cx).text() != shown {
                self.url_field.update(cx, |f, cx| f.set_text(shown, cx));
            }
        }
        let had_device_code = self.session.as_ref().and_then(|s| s.device_code.as_ref()).is_some();
        if let Some(ref err) = sess.error {
            self.error = Some(err.clone());
        } else if sess.state == AgyLoginState::AwaitingCode && sess.auth_url.is_some() {
            self.error = None;
            if sess.device_code.is_some() && !had_device_code {
                self.start_device_completion_poll(sess.login_id.clone(), cx);
            } else if sess.device_code.is_none() {
                self.code_field.focus(cx);
            }
        }

        if sess.state == AgyLoginState::Completed {
            let status = AgyAuthStatus {
                cli_available: true,
                signed_in: true,
                email: sess.email.clone(),
                auth_method: Some("oauth".into()),
                expires_at: None,
                detail: Some(format!("Direct host sign-in ({})", provider_name(self.cli))),
            };
            let cli = self.cli;
            self.session = Some(sess);
            (self.on_complete)(cli, status);
            cx.close_window();
            return;
        }

        self.session = Some(sess);
        cx.invalidate();
    }

    fn submit_code(&mut self, cx: &mut Cx<Self>) {
        let is_device = self.session.as_ref().and_then(|s| s.device_code.as_ref()).is_some();
        let code = self.code_field.read(cx).text().trim().to_owned();
        if !is_device && code.is_empty() {
            self.error = Some("Paste the authorization code from your browser before continuing.".into());
            cx.invalidate();
            return;
        }
        let Some(login_id) = self.session.as_ref().map(|s| s.login_id.clone()) else {
            self.error = Some("Sign-in session is not ready yet.".into());
            cx.invalidate();
            return;
        };

        self.busy = true;
        self.error = None;
        cx.invalidate();

        if let Some(conn) = self.conn.clone() {
            let messenger = cx.messenger();
            olo_kit::app_kit::pool::run(move || {
                let res = (|| -> Result<AgyLoginSession, String> {
                    let mut sess = match conn.call(Request::AgyLoginSubmitCode { login_id: login_id.clone(), code })? {
                        ResponseData::AgyLoginSession(s) => s,
                        _ => return Err("Unexpected reply submitting authorization code.".into()),
                    };
                    for _ in 0..60 {
                        if matches!(sess.state, AgyLoginState::Completed | AgyLoginState::Failed | AgyLoginState::Cancelled) || sess.error.is_some() {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(250));
                        if let Ok(ResponseData::AgyLoginSession(next)) = conn.call(Request::AgyLoginPoll { login_id: login_id.clone() }) {
                            sess = next;
                        }
                    }
                    Ok(sess)
                })();
                messenger.send(AgyDialogMsg::SessionUpdated(res));
            })
            .detach();
        } else {
            let next_email = if self.current_status.email.as_deref() == Some("ben@shiftup.ai") { "ben+work@shiftup.ai" } else { "ben@shiftup.ai" };
            self.apply_session(
                AgyLoginSession {
                    login_id,
                    cli: Some(self.cli),
                    state: AgyLoginState::Completed,
                    auth_url: self.session.as_ref().and_then(|s| s.auth_url.clone()),
                    device_code: None,
                    email: Some(next_email.into()),
                    detail: Some(format!("Signed in to {} as {next_email}", provider_name(self.cli))),
                    error: None,
                },
                cx,
            );
        }
    }

    fn cancel_and_close(&mut self, cx: &mut Cx<Self>) {
        if let Some(conn) = self.conn.clone()
            && let Some(sess) = &self.session
            && !matches!(sess.state, AgyLoginState::Completed | AgyLoginState::Cancelled)
        {
            let id = sess.login_id.clone();
            olo_kit::app_kit::pool::run(move || {
                let _ = conn.call(Request::AgyLoginCancel { login_id: id });
            })
            .detach();
        }
        cx.close_window();
    }
}

impl View for AgyLoginDialog {
    type Message = AgyDialogMsg;

    fn message(&mut self, message: AgyDialogMsg, cx: &mut Cx<Self>) {
        match message {
            AgyDialogMsg::SessionUpdated(Ok(sess)) => self.apply_session(sess, cx),
            AgyDialogMsg::SessionUpdated(Err(e)) => {
                self.busy = false;
                self.error = Some(e);
                cx.invalidate();
            }
            AgyDialogMsg::OpenUrl => {
                if let Some(url) = self.session.as_ref().and_then(|s| s.auth_url.clone()) {
                    open_url_in_browser(url);
                }
            }
            AgyDialogMsg::CopyUrl => {
                if let Some(url) = self.session.as_ref().and_then(|s| s.auth_url.clone()) {
                    clipboard::write(ClipboardItem::new_string(url));
                    self.copied_hint = true;
                    cx.invalidate();
                }
            }
            AgyDialogMsg::CopyDeviceCode => {
                if let Some(code) = self.session.as_ref().and_then(|s| s.device_code.clone()) {
                    clipboard::write(ClipboardItem::new_string(code));
                    self.copied_device_code = true;
                    cx.invalidate();
                }
            }
            AgyDialogMsg::SubmitCode => self.submit_code(cx),
            AgyDialogMsg::Restart => self.start_session(cx),
            AgyDialogMsg::Cancel => self.cancel_and_close(cx),
            AgyDialogMsg::CodeChanged => {
                if self.error.is_some() {
                    self.error = None;
                }
                cx.invalidate();
            }
        }
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let name = provider_name(self.cli);
        let div_x = divider_for(&["Sign-In URL:", "Auth Code:"]);
        let has_url = self.session.as_ref().and_then(|s| s.auth_url.as_ref()).is_some();
        let device_code = self.session.as_ref().and_then(|s| s.device_code.clone());
        let code_ready = has_url && !self.busy && (device_code.is_some() || !self.code_field.read(cx).text().trim().is_empty());

        let current_line =
            if self.current_status.signed_in { format!("Current host account: {}", self.current_status.email.as_deref().unwrap_or("Signed in")) } else { "Current host account: Not signed in".into() };

        let host_phrase = if self.is_local { "this host".to_owned() } else { format!("host {}", self.host_label) };

        let status_header = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(m::TIGHT))
            .w_full()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(m::TIGHT))
                    .child(light(if self.current_status.signed_in { Light::On } else { Light::Off }))
                    .child(StringView::new(current_line).bold(true).height(m::LABEL_ROW)),
            )
            .child(StringView::new("Direct · auto-resumes agents").small(true).dim(true).height(m::LABEL_ROW));

        let account_box = BBox::new(format!("Host {name} Account")).child(status_header).child(
            StringView::new(format!("Signs in directly on {host_phrase} without touching your active account until complete. Running {name} agents restart when idle and resume their conversations."))
                .size(style::SMALL_SIZE)
                .dim(true)
                .wrap(true),
        );

        let url_actions = div()
            .pl(px(div_x))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(m::TIGHT))
            .child(Button::new("Open in Browser").enabled(has_url).on_click(cx.msg(AgyDialogMsg::OpenUrl)))
            .child(Button::new(if self.copied_hint { "Copied!" } else { "Copy URL" }).enabled(has_url).on_click(cx.msg(AgyDialogMsg::CopyUrl)))
            .child(Button::new("New Sign-In Link").enabled(!self.busy).on_click(cx.msg(AgyDialogMsg::Restart)));

        let step1_box = BBox::new(format!("1. Authenticate with {name}")).child(TextControl::new(cx, &self.url_field).label("Sign-In URL:").divider(div_x)).child(url_actions);

        let step2_status = self.session.as_ref().and_then(|s| s.detail.clone()).unwrap_or_else(|| format!("Requesting {name} sign-in URL from {host_phrase}…"));

        let step2_box = if let Some(dc) = device_code {
            BBox::new("2. Enter Device Code in Browser")
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(m::SPACING))
                        .w_full()
                        .child(StringView::new(dc).mono(true).bold(true).size(16.0).height(24.0))
                        .child(Button::new(if self.copied_device_code { "Copied!" } else { "Copy Code" }).on_click(cx.msg(AgyDialogMsg::CopyDeviceCode))),
                )
                .child(StringView::new(step2_status).size(style::SMALL_SIZE).dim(true).wrap(true))
        } else {
            BBox::new("2. Paste Authorization Code")
                .child(StringView::new(step2_status).size(style::SMALL_SIZE).dim(true).wrap(true))
                .child(TextControl::new(cx, &self.code_field).label("Auth Code:").divider(div_x))
        };

        let mut col = div().w_full().flex().flex_col().gap(px(m::SECTION)).p(px(m::WINDOW_INSET)).child(account_box).child(step1_box).child(step2_box);

        if let Some(err) = &self.error {
            col = col.child(inline_error(err.clone()));
        }

        let submit_label = if self.busy && has_url { "Completing…" } else { "Complete Sign-In" };
        let buttons = button_row()
            .child(Button::new("Cancel").on_click(cx.msg(AgyDialogMsg::Cancel)))
            .child(Button::new(submit_label).default(true).enabled(code_ready).on_click(cx.msg(AgyDialogMsg::SubmitCode)));

        let title = if self.current_status.signed_in { format!("Switch {} Account", provider_name(self.cli)) } else { format!("Sign In to {}", provider_name(self.cli)) };
        crate::dialog_csd_wrap(&title, "agy-login-border", col.child(buttons).into_element(), cx)
    }
}

fn middle_ellipsize(s: &str, max_chars: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_chars || max_chars < 16 {
        return s.to_owned();
    }
    let head = (max_chars * 3) / 5;
    let tail = max_chars.saturating_sub(head + 1);
    let prefix: String = chars[..head].iter().collect();
    let suffix: String = chars[chars.len() - tail..].iter().collect();
    format!("{prefix}…{suffix}")
}

fn open_url_in_browser(url: String) {
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return;
    }
    std::thread::spawn(move || {
        #[cfg(target_os = "macos")]
        {
            let _ = std::process::Command::new("/usr/bin/open").arg(&url).spawn();
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = olo_xdg::open::open(&olo_xdg::open::Target::Url(url));
        }
    });
}
