//! Text copied on either side, pasted on the other: only while the
//! session is open (never while it's locked) and Preferences shares the
//! clipboard. Files and pictures stay where they were copied. The login
//! screen has none: the clipboard followed is the person's session's,
//! from when the device is in it.

use std::sync::{Arc, Mutex};

use ironrdp_cliprdr::{
    backend::{ClipboardMessage, CliprdrBackend, CliprdrBackendFactory},
    pdu::{ClipboardFormat, ClipboardFormatId, ClipboardGeneralCapabilityFlags, FileContentsRequest, FileContentsResponse, FormatDataRequest, FormatDataResponse, LockDataId, OwnedFormatDataResponse},
};
use ironrdp_server::{CliprdrServerFactory, ServerEvent, ServerEventSender};
use olo_kit_base::clipboard;
use tokio::sync::mpsc;

use crate::session::Session;

/// The most text taken from the device at once.
const MOST: usize = 4 << 20;

pub struct Clipboard {
    pub session: Arc<Session>,
}

impl ServerEventSender for Clipboard {
    fn set_sender(&mut self, sender: mpsc::UnboundedSender<ServerEvent>) {
        *self.session.events.lock().unwrap() = Some(sender);
    }
}

impl CliprdrBackendFactory for Clipboard {
    fn build_cliprdr_backend(&self) -> Box<dyn CliprdrBackend> {
        Box::new(Backend { session: Arc::clone(&self.session), shared: Arc::default(), watch: Arc::default(), tasks: Vec::new() })
    }
}

impl CliprdrServerFactory for Clipboard {}

/// What both sides last copied, as text.
#[derive(Default)]
struct Shared {
    /// Copied here.
    here: Option<String>,
    /// Copied on the device and put on this computer's clipboard (not
    /// offered back to it).
    from_device: Option<String>,
}

struct Backend {
    session: Arc<Session>,
    shared: Arc<Mutex<Shared>>,
    watch: Arc<Mutex<Option<clipboard::Watch>>>,
    /// Its tasks, which end with it.
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Drop for Backend {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

impl std::fmt::Debug for Backend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Remote Desktop's clipboard")
    }
}

ironrdp_core::impl_as_any!(Backend);

/// The text in something copied, if it has any.
fn text_of(clip: &clipboard::Clip) -> Option<String> {
    ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"].iter().find_map(|t| clip.iter().find(|(kind, _)| kind == t)).and_then(|(_, data)| std::str::from_utf8(data).ok()).map(str::to_owned)
}

/// Tell the device there is text to paste, if the clipboard is open.
fn offer(session: &Session, shared: &Mutex<Shared>) {
    let has_text = {
        let s = shared.lock().unwrap();
        s.here.is_some() && s.here != s.from_device
    };
    if has_text && session.clipboard_open() {
        session.send(ServerEvent::Clipboard(ClipboardMessage::SendInitiateCopy(vec![ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT)])));
    }
}

impl CliprdrBackend for Backend {
    fn max_message_size(&self) -> Option<usize> {
        Some(MOST)
    }

    fn temporary_directory(&self) -> &str {
        // (No files are ever taken.)
        "/nonexistent"
    }

    fn client_capabilities(&self) -> ClipboardGeneralCapabilityFlags {
        ClipboardGeneralCapabilityFlags::empty()
    }

    fn on_ready(&mut self) {
        if !self.session.clipboard || !self.tasks.is_empty() {
            return;
        }
        // The session's clipboard, followed once the device is in it.
        let (session, shared, watch) = (Arc::clone(&self.session), Arc::clone(&self.shared), Arc::clone(&self.watch));
        self.tasks.push(tokio::spawn(async move {
            let Some(display) = session.in_desktop().await else { return };
            let s = Arc::clone(&session);
            let watching = tokio::task::spawn_blocking(move || {
                clipboard::watch(display.as_deref(), true, move |clip| {
                    shared.lock().unwrap().here = text_of(&clip);
                    offer(&s, &shared);
                })
            })
            .await;
            match watching {
                Ok(Ok(w)) => *watch.lock().unwrap() = Some(w),
                Ok(Err(e)) => eprintln!("olo-remote-desktop: the clipboard can't be followed: {e}"),
                Err(_) => {}
            }
        }));
        // Offered again each time the session opens.
        let (session, shared) = (Arc::clone(&self.session), Arc::clone(&self.shared));
        let mut locked = session.locked.subscribe();
        self.tasks.push(tokio::spawn(async move {
            while locked.changed().await.is_ok() {
                if !*locked.borrow_and_update() {
                    offer(&session, &shared);
                }
            }
        }));
    }

    fn on_request_format_list(&mut self) {
        offer(&self.session, &self.shared);
    }

    fn on_process_negotiated_capabilities(&mut self, _capabilities: ClipboardGeneralCapabilityFlags) {}

    fn on_remote_copy(&mut self, formats: &[ClipboardFormat]) {
        if self.session.clipboard_open() && formats.iter().any(|f| f.id() == ClipboardFormatId::CF_UNICODETEXT) {
            self.session.send(ServerEvent::Clipboard(ClipboardMessage::SendInitiatePaste(ClipboardFormatId::CF_UNICODETEXT)));
        }
    }

    fn on_format_data_request(&mut self, request: FormatDataRequest) {
        let text = self.shared.lock().unwrap().here.clone().filter(|_| self.session.clipboard_open() && request.format == ClipboardFormatId::CF_UNICODETEXT);
        let response = match text {
            Some(text) => OwnedFormatDataResponse::new_unicode_string(&text),
            None => OwnedFormatDataResponse::new_error(),
        };
        self.session.send(ServerEvent::Clipboard(ClipboardMessage::SendFormatData(response)));
    }

    fn on_format_data_response(&mut self, response: FormatDataResponse<'_>) {
        if response.is_error() || !self.session.clipboard_open() {
            return;
        }
        let Ok(text) = response.to_unicode_string() else { return };
        let Some(display) = self.session.desktop() else { return };
        self.shared.lock().unwrap().from_device = Some(text.clone());
        match clipboard::hold_on(display.as_deref(), clipboard::text(&text)) {
            Ok(held) => held.keep(),
            Err(e) => eprintln!("olo-remote-desktop: the device's text can't be put on the clipboard: {e}"),
        }
    }

    fn on_file_contents_request(&mut self, _request: FileContentsRequest) {}

    fn on_file_contents_response(&mut self, _response: FileContentsResponse<'_>) {}

    fn on_lock(&mut self, _data_id: LockDataId) {}

    fn on_unlock(&mut self, _data_id: LockDataId) {}
}
