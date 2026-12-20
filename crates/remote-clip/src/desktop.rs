//! The desktop's clipboard, by `ext_data_control_v1`: it can be set whatever
//! window has the keyboard, for a copy made there arrives a trip after the
//! key, when the person may be in another window already.

use std::{
    io::Read,
    os::fd::AsFd as _,
    sync::{Arc, Mutex, PoisonError},
};

use wayland_client::{
    Connection, Dispatch, Proxy as _, QueueHandle, delegate_noop, event_created_child,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_registry::{self, WlRegistry},
        wl_seat::WlSeat,
    },
};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
    ext_data_control_manager_v1::ExtDataControlManagerV1,
    ext_data_control_offer_v1::{self, ExtDataControlOfferV1},
    ext_data_control_source_v1::{self, ExtDataControlSourceV1},
};

use crate::{Clipboard, Event};

type Offered = Arc<Mutex<Vec<String>>>;

pub struct Desktop {
    connection: Connection,
    manager: ExtDataControlManagerV1,
    device: ExtDataControlDeviceV1,
    qh: QueueHandle<Heard>,
    /// The type this viewer's own copies have beside the rest, to know them.
    mark: String,
    ours: Option<ExtDataControlSourceV1>,
    /// Another program's copy, while one is on it.
    now: Arc<Mutex<Option<ExtDataControlOfferV1>>>,
}

struct Heard {
    tell: Box<dyn Fn(Event) + Send>,
    mark: String,
    now: Arc<Mutex<Option<ExtDataControlOfferV1>>>,
}

impl Desktop {
    /// None where the desktop doesn't let a program at it. `tell` is called
    /// from a thread of this one's.
    pub fn open(tell: impl Fn(Event) + Send + 'static) -> Option<Desktop> {
        let connection = Connection::connect_to_env().ok()?;
        let (registry, mut queue) = registry_queue_init::<Heard>(&connection).ok()?;
        let qh = queue.handle();
        let manager: ExtDataControlManagerV1 = registry.bind(&qh, 1..=1, ()).ok()?;
        let seat: WlSeat = registry.bind(&qh, 1..=1, ()).ok()?;
        let device = manager.get_data_device(&seat, &qh, ());
        let mark = format!("application/x-olo-remote-{}", std::process::id());
        let now = Arc::<Mutex<Option<ExtDataControlOfferV1>>>::default();
        let mut heard = Heard { tell: Box::new(tell), mark: mark.clone(), now: now.clone() };
        connection.flush().ok()?;
        std::thread::Builder::new().name("remote-clip".into()).spawn(move || while queue.blocking_dispatch(&mut heard).is_ok() {}).ok()?;
        Some(Desktop { connection, manager, device, qh, mark, ours: None, now })
    }
}

impl Clipboard for Desktop {
    fn offer(&mut self, types: &[String]) {
        let before = self.ours.take();
        if !types.is_empty() {
            let source = self.manager.create_data_source(&self.qh, ());
            types.iter().for_each(|t| source.offer(t.clone()));
            source.offer(self.mark.clone());
            self.device.set_selection(Some(&source));
            self.ours = Some(source);
        }
        // (After the next is there: its going would take that off.)
        if let Some(before) = before {
            before.destroy();
        }
        let _ = self.connection.flush();
    }

    fn read(&mut self, mime: &str) -> Option<Box<dyn Read + Send>> {
        let now = self.now.lock().unwrap_or_else(PoisonError::into_inner);
        let (read, write) = crate::pipe().ok()?;
        now.as_ref()?.receive(mime.to_owned(), write.as_fd());
        self.connection.flush().ok()?;
        Some(Box::new(read))
    }
}

impl Dispatch<ExtDataControlDeviceV1, ()> for Heard {
    fn event(heard: &mut Heard, _: &ExtDataControlDeviceV1, event: ext_data_control_device_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Heard>) {
        use ext_data_control_device_v1::Event as On;
        match event {
            On::Selection { id } => {
                let types = id.as_ref().and_then(|o| o.data::<Offered>()).map(|t| t.lock().unwrap_or_else(PoisonError::into_inner).clone()).unwrap_or_default();
                // (This one's own: the program there has it itself.)
                let ours = types.contains(&heard.mark);
                let (theirs, own) = if ours { (None, id) } else { (id, None) };
                let before = std::mem::replace(&mut *heard.now.lock().unwrap_or_else(PoisonError::into_inner), theirs);
                before.into_iter().chain(own).for_each(|o| o.destroy());
                if !ours {
                    (heard.tell)(Event::Holds(types));
                }
            }
            // (What's selected, for the middle button, isn't shared.)
            On::PrimarySelection { id: Some(id) } => id.destroy(),
            _ => {}
        }
    }

    event_created_child!(Heard, ExtDataControlDeviceV1, [
        ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ExtDataControlOfferV1, Offered::default()),
    ]);
}

impl Dispatch<ExtDataControlOfferV1, Offered> for Heard {
    fn event(_: &mut Heard, _: &ExtDataControlOfferV1, event: ext_data_control_offer_v1::Event, types: &Offered, _: &Connection, _: &QueueHandle<Heard>) {
        if let ext_data_control_offer_v1::Event::Offer { mime_type } = event {
            types.lock().unwrap_or_else(PoisonError::into_inner).push(mime_type);
        }
    }
}

impl Dispatch<ExtDataControlSourceV1, ()> for Heard {
    fn event(heard: &mut Heard, _: &ExtDataControlSourceV1, event: ext_data_control_source_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Heard>) {
        if let ext_data_control_source_v1::Event::Send { mime_type, fd } = event
            && mime_type != heard.mark
        {
            (heard.tell)(Event::Wants(mime_type, fd));
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for Heard {
    fn event(_: &mut Heard, _: &WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Heard>) {}
}
delegate_noop!(Heard: ignore WlSeat);
delegate_noop!(Heard: ExtDataControlManagerV1);
