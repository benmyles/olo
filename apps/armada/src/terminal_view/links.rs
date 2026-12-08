//! Links in a terminal on the host (ARMADA-HOST-1 B): Super+click opens one on the person's
//! own computer, by the kit's opener, as Olo Rex Client's panes do (the link under the
//! pointer is found by the same code, `olo_rex_term::links`).
//!
//! While the key that opens links is held (`olo_kit::keys::opens_links`: Super, or the
//! command key), the link under the pointer is underlined and the pointer is a hand; an
//! address a program named for some words (OSC 8, which any program on any host may
//! name for any words) has its real address in a tip under it first. A click then opens
//! it, and the program never has the click; without the key, a click is the terminal's
//! as ever. Nothing is looked for while the key is up: a pointer moving over a terminal
//! costs nothing.
//!
//! What opens is the web's and mail's (`http`, `https`, `mailto`), nothing else: never
//! `file:`, a program's own scheme or `olo:`, which a host's text could aim at the
//! person's own computer. An address of the host's own (`localhost`, a loopback or any
//! address, however it is written: the `url` crate reads it as a browser would) is the
//! host's, and opens only where the host is this computer; a far host's is said and not
//! opened (a forward of its port is on the TODO), and so is a path in the text, which is
//! the host's file.

use olo_kit::{Bounds, Cx, CursorStyle, ModifiersChangedEvent, MouseMoveEvent, Pixels, Point, agent, style};
use olo_rex_term::{
    links::{self, Hover, LinkTarget},
    settings::PADDING,
};

use super::{TermMsg, TerminalView};

/// The key of a link's tip in the window.
const TIP: &str = "armada-link-goes";

/// What a link does when it is clicked with the key that opens links.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Verdict {
    /// Opened, at this address (as a browser reads what was written).
    Open(String),
    /// An address of the host's own, on a host that isn't this computer.
    HostsOwn(String),
    /// Not the web's or mail's: its scheme.
    Refused(String),
    /// A path in the text: the host's file.
    Path(String),
}

/// Whether `url` names the machine it is read on: `localhost` and a name under it, a
/// loopback address (127.0.0.0/8, ::1) or the any-address a server listens on (0.0.0.0,
/// ::), however it is written (`http://2130706433/`, `http://[::ffff:127.0.0.1]/`,
/// `http://LOCALHOST.:3000/`).
fn hosts_own(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(name)) => {
            let name = name.trim_end_matches('.');
            name == "localhost" || name.ends_with(".localhost")
        }
        Some(url::Host::Ipv4(ip)) => ip.is_loopback() || ip.is_unspecified(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback() || ip.is_unspecified() || ip.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback() || v4.is_unspecified()),
        None => false,
    }
}

/// What a click on `target` does, the host being this computer (`here`) or not.
fn verdict(target: &LinkTarget, here: bool) -> Verdict {
    let address = match target {
        LinkTarget::FilePath { path, .. } => return Verdict::Path(path.clone()),
        LinkTarget::Url(address) => address,
    };
    let scheme = || address.split_once(':').map_or_else(|| address.clone(), |(scheme, _)| format!("{}:", scheme.to_ascii_lowercase()));
    let Ok(url) = url::Url::parse(address) else { return Verdict::Refused(scheme()) };
    match url.scheme() {
        "http" | "https" if hosts_own(&url) && !here => Verdict::HostsOwn(url.to_string()),
        "http" | "https" | "mailto" => Verdict::Open(url.to_string()),
        other => Verdict::Refused(format!("{other}:")),
    }
}

/// What the tip under a link says: a named link's address (the words don't say it), or
/// that an address is the host's own; none for anything else.
fn tip_of(hover: &Hover, here: bool) -> Option<String> {
    match verdict(&hover.target, here) {
        Verdict::HostsOwn(address) => Some(hosts_own_said(&links::tip_address(&address))),
        Verdict::Open(address) if hover.named => Some(links::tip_address(&address)),
        Verdict::Refused(_) if hover.named => match &hover.target {
            LinkTarget::Url(address) => Some(links::tip_address(address)),
            LinkTarget::FilePath { .. } => None,
        },
        _ => None,
    }
}

fn hosts_own_said(address: &str) -> String {
    olo_kit::tr!("{} is the host’s own address: it isn’t opened here.", address)
}

impl TerminalView {
    /// The link under `at` (none: none is looked for), kept for the pane to underline and
    /// its tip shown or put away. Whether it changed.
    fn find_link(&mut self, at: Option<Point<Pixels>>, cx: &mut Cx<Self>) -> bool {
        let Some(metrics) = self.metrics.clone() else { return false };
        let changed = {
            let drawn = self.drawn.borrow();
            links::hover_at(&self.visual, &metrics, PADDING, at, |col, row| links::link_at(&drawn.term, col, row))
        };
        if changed {
            let tip = self.visual.hover.borrow().as_ref().and_then(|hover| Some((tip_of(hover, self.host_here)?, links::tip_anchor(hover, &self.visual, &metrics, PADDING))));
            match tip {
                Some((said, anchor)) => olo_kit::tip::hover(cx, TIP, said, anchor, true),
                None => olo_kit::tip::hover(cx, TIP, "", Bounds::default(), false),
            }
            cx.invalidate();
        }
        changed
    }

    /// The pointer moved over the terminal: the link under it is looked for while the key
    /// that opens links is held, and let go otherwise.
    pub(super) fn pointer_moved(&mut self, e: &MouseMoveEvent, cx: &mut Cx<Self>) {
        self.visual.pointer.set(Some(e.position));
        let at = olo_kit::keys::opens_links(&e.modifiers).then_some(e.position);
        if at.is_some() || self.visual.hover.borrow().is_some() {
            self.find_link(at, cx);
        }
    }

    /// The key that opens links went down or up with the pointer over the terminal.
    pub(super) fn link_key(&mut self, e: &ModifiersChangedEvent, cx: &mut Cx<Self>) {
        let at = self.visual.pointer.get().filter(|_| olo_kit::keys::opens_links(&e.modifiers));
        if at.is_some() || self.visual.hover.borrow().is_some() {
            self.find_link(at, cx);
        }
    }

    /// The pointer left the terminal: no link under it.
    pub(super) fn pointer_left(&mut self, over: &bool, cx: &mut Cx<Self>) {
        if !*over {
            self.visual.pointer.set(None);
            if self.visual.hover.borrow().is_some() {
                self.find_link(None, cx);
            }
        }
    }

    /// A click with the key that opens links at `at`: the link there opened, or said why
    /// not. Whether there was one (the click is then nobody else's).
    pub(super) fn click_link(&mut self, at: Point<Pixels>, cx: &mut Cx<Self>) -> bool {
        self.find_link(Some(at), cx);
        let Some(target) = self.visual.hover.borrow().as_ref().map(|h| h.target.clone()) else { return false };
        match verdict(&target, self.host_here) {
            Verdict::Open(address) => match self.opener.clone() {
                Some(open) => open(&address, cx),
                None => cx.work(
                    move || olo_xdg::open::open(&olo_xdg::open::Target::Url(address)).err().map(|e| e.to_string()),
                    TermMsg::Opened,
                ),
            },
            Verdict::HostsOwn(address) => self.show_notice(hosts_own_said(&links::tip_address(&address)), cx),
            Verdict::Refused(scheme) => self.show_notice(olo_kit::tr!("Not opened: from a terminal, only web and mail links open (this one is {}).", scheme), cx),
            Verdict::Path(path) => self.show_notice(olo_kit::tr!("{} is a path on the host: it isn’t opened here.", path), cx),
        }
        true
    }

    /// A link the person's computer couldn't open (no program opens it): said.
    pub(super) fn link_not_opened(&mut self, why: String, cx: &mut Cx<Self>) {
        self.show_notice(olo_kit::tr!("Couldn’t open the link: {}", why), cx);
    }

    /// The link under the pointer as it is drawn: the hand over it, and for agents what it
    /// is, where it goes (its name) and what its tip says to the person (its value).
    pub(super) fn paint_link(&self, g: &mut olo_kit::Painter, inner: Bounds<Pixels>) {
        let hover = self.visual.hover.borrow();
        let Some((hover, metrics)) = hover.as_ref().zip(self.metrics.as_ref()) else {
            g.set_cursor_style(CursorStyle::IBeam, inner);
            return;
        };
        g.set_cursor_style(CursorStyle::PointingHand, inner);
        let goes = match verdict(&hover.target, self.host_here) {
            Verdict::Open(address) | Verdict::HostsOwn(address) => address,
            Verdict::Refused(_) | Verdict::Path(_) => match &hover.target {
                LinkTarget::Url(address) => address.clone(),
                LinkTarget::FilePath { path, .. } => path.clone(),
            },
        };
        let at = style::snap(g, links::tip_anchor(hover, &self.visual, metrics, PADDING));
        let tip = tip_of(hover, self.host_here).map(Into::into);
        g.agent(agent::Node { role: "Link", name: Some(goes.into()), value: tip, bounds: at, enabled: true, clickable: true, ..Default::default() });
    }
}
