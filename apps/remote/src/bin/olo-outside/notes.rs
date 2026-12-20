//! The notifications of programs here, for the computer that shows them.
//! Only where nothing else on this computer takes them: a desktop's own
//! notifications stay its.

use std::{
    collections::HashMap,
    os::unix::fs::MetadataExt as _,
    path::PathBuf,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU32, Ordering},
    },
};

use olo_system::far::{Note, Say};
use zbus::{blocking::Connection, fdo::RequestNameFlags, message::Header, zvariant::OwnedValue};

use crate::follow::say;

const NAME: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
/// The programs' notifications remembered, so that each hears only of its
/// own.
const MOST: usize = 500;

type Senders = Arc<Mutex<HashMap<u32, String>>>;

pub struct Notes {
    bus: Connection,
    senders: Senders,
}

impl Notes {
    /// None where there's no session bus, or someone takes them already.
    pub fn take() -> Option<Notes> {
        let bus = zbus::blocking::connection::Builder::address(session_bus()?.as_str()).ok()?.build().ok()?;
        let senders = Senders::default();
        bus.object_server().at(PATH, Service { senders: senders.clone(), next: AtomicU32::new(1) }).ok()?;
        bus.request_name_with_flags(NAME, RequestNameFlags::DoNotQueue.into()).ok()?;
        Some(Notes { bus, senders })
    }

    pub fn chose(&self, id: u32, action: &str) {
        self.tell(id, "ActionInvoked", &(id, action));
    }

    pub fn gone(&self, id: u32) {
        // (2: the person put it away.)
        self.tell(id, "NotificationClosed", &(id, 2u32));
        self.senders.lock().unwrap_or_else(PoisonError::into_inner).remove(&id);
    }

    fn tell<B: serde::Serialize + zbus::zvariant::DynamicType>(&self, id: u32, signal: &str, what: &B) {
        let to = self.senders.lock().unwrap_or_else(PoisonError::into_inner).get(&id).cloned();
        if let Some(to) = to {
            let _ = self.bus.emit_signal(Some(to.as_str()), PATH, NAME, signal, what);
        }
    }
}

/// The address of this account's session bus: what ssh's shell was told, or
/// where systemd has it.
pub fn session_bus() -> Option<String> {
    if let Ok(told) = std::env::var("DBUS_SESSION_BUS_ADDRESS")
        && !told.is_empty()
    {
        return Some(told);
    }
    let me = rustix::process::getuid().as_raw();
    let at = std::env::var_os("XDG_RUNTIME_DIR").map_or_else(|| PathBuf::from(format!("/run/user/{me}")), PathBuf::from).join("bus");
    let its = std::fs::metadata(&at).ok()?;
    (its.uid() == me).then(|| format!("unix:path={}", at.display()))
}

struct Service {
    senders: Senders,
    next: AtomicU32,
}

#[zbus::interface(name = "org.freedesktop.Notifications")]
impl Service {
    fn get_capabilities(&self) -> Vec<&'static str> {
        vec!["actions", "body", "body-markup"]
    }

    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        #[zbus(header)] header: Header<'_>,
        app: String,
        replaces: u32,
        icon: String,
        title: String,
        body: String,
        actions: Vec<String>,
        hints: HashMap<String, OwnedValue>,
        _expires: i32,
    ) -> u32 {
        let sender = header.sender().map(ToString::to_string).unwrap_or_default();
        let mut senders = self.senders.lock().unwrap_or_else(PoisonError::into_inner);
        let its = replaces != 0 && senders.get(&replaces) == Some(&sender);
        let id = if its { replaces } else { self.next.fetch_add(1, Ordering::Relaxed).max(1) };
        if senders.len() >= MOST
            && let Some(oldest) = senders.keys().min().copied()
        {
            senders.remove(&oldest);
        }
        senders.insert(id, sender);
        drop(senders);
        let urgent = hints.get("urgency").is_some_and(|u| u8::try_from(u).is_ok_and(|u| u >= 2));
        // (A picture's path is this computer's, and nothing there.)
        let icon = if icon.contains('/') { String::new() } else { icon };
        let actions = actions.as_chunks::<2>().0.iter().take(8).map(|[key, label]| (key.clone(), label.clone())).collect();
        let cut = |s: String, most| s.chars().take(most).collect();
        say(&Say::Note(Note { id, app: cut(app, 100), icon: cut(icon, 100), title: cut(title, 500), body: cut(body, 4000), actions, urgent }));
        id
    }

    fn close_notification(&self, #[zbus(header)] header: Header<'_>, id: u32) {
        let mut senders = self.senders.lock().unwrap_or_else(PoisonError::into_inner);
        if senders.get(&id).map(String::as_str) == header.sender().map(|s| s.as_str()) && senders.remove(&id).is_some() {
            say(&Say::NoteGone(id));
        }
    }

    fn get_server_information(&self) -> (&'static str, &'static str, &'static str, &'static str) {
        ("Olo Remote", "Olo", env!("CARGO_PKG_VERSION"), "1.2")
    }
}
