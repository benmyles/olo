//! What a program copies in a terminal on the host (OSC 52), from the host's offer to the
//! clipboard of the person at that terminal (ARMADA-HOST-1 B; the view's part is
//! `terminal_view::copied`).
//!
//! The host offers each copy (`ServerPush::PtyCopied`: its terminal, number, size and who
//! last typed there, never its text) to every app connected. This app considers it only
//! for the terminal it shows, on the Agent tab; the view says whether its person asked for
//! it; and only then is its text taken from the host (`Request::PtyCopyTake`, a person's
//! alone), on a worker, and given to the view if that terminal is still the one shown.

use olo_armada_proto::{Request, ResponseData};

use crate::{ArmadaApp, MainTab, Msg};

impl ArmadaApp {
    /// Whether terminal `pty_id` (`handle`'s in `tree_id`) is the one shown, on the Agent tab.
    pub(crate) fn shows_terminal(&self, tree_id: &str, handle: &str, pty_id: &str) -> bool {
        self.tab == MainTab::Agent
            && self.active_tree.as_deref() == Some(tree_id)
            && self.current_agent().is_some_and(|agent| agent.handle == handle && agent.pty_id.as_deref() == Some(pty_id))
    }

    /// A program copied something in terminal `pty_id`: taken for the person at it, if they
    /// asked for it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn copy_offered(&mut self, tree_id: String, handle: String, pty_id: String, id: u64, bytes: u64, too_long: bool, typist: Option<String>, cx: &mut olo_kit::Cx<Self>) {
        if !self.shows_terminal(&tree_id, &handle, &pty_id) {
            return;
        }
        let typed_last = typist.as_deref() == Some(crate::keys_channel::writer_id());
        if !self.terminal.update(cx, |t, cx| t.copy_offered(bytes, too_long, typed_last, &handle, cx)) {
            return;
        }
        let Some(conn) = self.conn.clone() else { return };
        let to = self.messenger.clone();
        olo_kit::app_kit::pool::run(move || {
            // (Gone meanwhile, another copy in its place: that one's offer comes, and
            // nothing is said of this.)
            let taken = conn.call(Request::PtyCopyTake { tree_id: tree_id.clone(), handle: handle.clone(), pty_id: pty_id.clone(), id });
            let text = match taken {
                Ok(ResponseData::PtyCopy { text }) => base64::Engine::decode(&base64::engine::general_purpose::STANDARD, text).ok(),
                _ => None,
            };
            if let Some(text) = text {
                to.send(Msg::PtyCopied { tree_id, handle, pty_id, text: String::from_utf8_lossy(&text).into_owned() });
            }
        })
        .detach();
    }
}
