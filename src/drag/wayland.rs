//! Drags on Wayland: a data device of our own on GPUI's connection, with a queue of its own.

use std::io::{Read, Write};
use std::os::fd::{AsFd, AsRawFd, FromRawFd};
use std::sync::{Mutex, mpsc};

use async_channel::{Receiver, Sender};
use gpui::{Pixels, Point, Window, point, px};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use wayland_client::backend::{Backend, ObjectId};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_data_device::{self, WlDataDevice};
use wayland_client::protocol::wl_data_device_manager::{DndAction, WlDataDeviceManager};
use wayland_client::protocol::wl_data_offer::{self, WlDataOffer};
use wayland_client::protocol::wl_data_source::{self, WlDataSource};
use wayland_client::protocol::wl_keyboard::{self, WlKeyboard};
use wayland_client::protocol::wl_pointer::{self, ButtonState, WlPointer};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, Capability, WlSeat};
use wayland_client::protocol::wl_shm::{self, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop, event_created_child,
};

use super::{Contents, Event, Payload, TEXT, URI_LIST, contents, text_in};
use crate::ui::picture::Picture;

/// How long to wait for what is pasted.
const PASTE: std::time::Duration = std::time::Duration::from_secs(4);

/// What there is to look at.
pub enum Wake {
    /// Something from the compositor.
    Readable,
    /// What an offer has in it.
    Read(u32, &'static str, Vec<u8>),
}

struct Incoming {
    offer: WlDataOffer,
    number: u32,
    serial: u32,
    at: Point<Pixels>,
    /// Told to the window.
    known: bool,
    dropped: bool,
    action: DndAction,
}

/// The picture under the pointer, outside of the window.
struct Icon {
    surface: WlSurface,
    buffer: WlBuffer,
}

impl Drop for Icon {
    fn drop(&mut self) {
        self.surface.destroy();
        self.buffer.destroy();
    }
}

struct State {
    surface: WlSurface,
    pointer: Option<WlPointer>,
    keyboard: Option<WlKeyboard>,
    /// Of the last press or key, which a copy has to name.
    input: u32,
    icon: Option<Icon>,
    /// What is on the clipboard, if that was put there here.
    copied: Option<(WlDataSource, String)>,
    /// What is on the clipboard, from here or elsewhere.
    selection: Option<WlDataOffer>,
    /// Of the last press, which a drag has to name.
    press: u32,
    own: bool,
    dragged: Option<WlDataSource>,
    incoming: Option<Incoming>,
    count: u32,
    wakes: Sender<Wake>,
    events: Vec<Event>,
}

pub struct Drags {
    connection: Connection,
    queue: EventQueue<State>,
    manager: WlDataDeviceManager,
    compositor: WlCompositor,
    shm: WlShm,
    device: WlDataDevice,
    state: State,
    looked: mpsc::Sender<()>,
}

impl Drags {
    pub fn new(window: &Window) -> Option<(Self, Receiver<Wake>)> {
        let display = HasDisplayHandle::display_handle(window).ok()?;
        let handle = HasWindowHandle::window_handle(window).ok()?;
        let (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(handle)) =
            (display.as_raw(), handle.as_raw())
        else {
            return None;
        };
        // SAFETY: both are the main window's, and the app ends with it.
        let (connection, surface) = unsafe {
            let backend = Backend::from_foreign_display(display.display.as_ptr().cast());
            let surface = handle.surface.as_ptr().cast();
            let id = ObjectId::from_ptr(WlSurface::interface(), surface).ok()?;
            (Connection::from_backend(backend), id)
        };
        let surface = WlSurface::from_id(&connection, surface).ok()?;
        let (globals, queue) = registry_queue_init::<State>(&connection).ok()?;
        let handle = queue.handle();
        let seat: WlSeat = globals.bind(&handle, 1..=5, ()).ok()?;
        let manager: WlDataDeviceManager = globals.bind(&handle, 3..=3, ()).ok()?;
        let compositor: WlCompositor = globals.bind(&handle, 4..=4, ()).ok()?;
        let shm: WlShm = globals.bind(&handle, 1..=1, ()).ok()?;
        let device = manager.get_data_device(&seat, &handle, ());
        connection.flush().ok()?;

        let (wakes, woken) = async_channel::unbounded();
        let (looked, look) = mpsc::channel();
        // Only waits: reading here would hold up GPUI's own.
        let socket = connection.as_fd().try_clone_to_owned().ok()?;
        let waker = wakes.clone();
        std::thread::spawn(move || {
            loop {
                let mut wait = libc::pollfd {
                    fd: socket.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: one descriptor, open for as long as this runs.
                let found = unsafe { libc::poll(&raw mut wait, 1, -1) };
                let interrupted = found < 0
                    && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted;
                if interrupted {
                    continue;
                }
                if found < 0
                    || wait.revents & libc::POLLIN == 0
                    || waker.send_blocking(Wake::Readable).is_err()
                    || look.recv().is_err()
                {
                    return;
                }
            }
        });
        let state = State {
            surface,
            pointer: None,
            keyboard: None,
            input: 0,
            icon: None,
            copied: None,
            selection: None,
            press: 0,
            own: false,
            dragged: None,
            incoming: None,
            count: 0,
            wakes,
            events: Vec::new(),
        };
        let drags = Drags {
            connection,
            queue,
            manager,
            compositor,
            shm,
            device,
            state,
            looked,
        };
        Some((drags, woken))
    }

    /// Looks for more in a while.
    pub fn wake(&self) {
        let _ = self.state.wakes.try_send(Wake::Read(0, "", Vec::new()));
    }

    fn read(&mut self) {
        // GPUI is on this thread too, so it isn't reading now.
        if let Some(guard) = self.queue.prepare_read() {
            let _ = guard.read();
        }
        if let Err(error) = self.queue.dispatch_pending(&mut self.state) {
            eprintln!("Could not follow what is dragged: {error}");
        }
        let _ = self.connection.flush();
    }

    /// What happened since the last time, and whether to look again soon.
    pub fn turn(&mut self, wake: Option<Wake>) -> (Vec<Event>, bool) {
        self.read();
        match wake {
            Some(Wake::Readable) => _ = self.looked.send(()),
            Some(Wake::Read(number, name, bytes)) => {
                self.state.found(number, name, &bytes);
            }
            None => {}
        }
        let _ = self.connection.flush();
        let busy = self.state.own || self.state.incoming.is_some();
        (std::mem::take(&mut self.state.events), busy)
    }

    /// Hands the drag to the compositor, as the pointer leaves the window.
    pub fn start(&mut self, payload: Payload, picture: Option<&Picture>) {
        self.read();
        if self.state.press == 0 {
            return;
        }
        let source = self.source(payload);
        source.set_actions(DndAction::Copy | DndAction::Move);
        self.state.icon = picture.and_then(|picture| {
            self.icon(picture)
                .inspect_err(|error| eprintln!("Could not show what is dragged: {error}"))
                .ok()
        });
        let icon = self.state.icon.as_ref().map(|icon| &icon.surface);
        self.device
            .start_drag(Some(&source), &self.state.surface, icon, self.state.press);
        if let (Some(icon), Some(picture)) = (&self.state.icon, picture) {
            let scale = picture.scale as i32;
            // From the pointer to its top left corner.
            let (x, y) = (picture.pointer.x, picture.pointer.y);
            let (x, y) = (-f32::from(x).round() as i32, -f32::from(y).round() as i32);
            icon.surface.set_buffer_scale(scale);
            icon.surface.attach(Some(&icon.buffer), x, y);
            icon.surface
                .damage_buffer(0, 0, picture.width as i32, picture.height as i32);
            icon.surface.commit();
        }
        self.state.own = true;
        self.state.dragged = Some(source);
        self.wake();
        let _ = self.connection.flush();
    }

    fn source(&self, payload: Payload) -> WlDataSource {
        let names: Vec<_> = payload.iter().map(|form| form.0).collect();
        let handle = self.queue.handle();
        let source = self.manager.create_data_source(&handle, payload);
        for name in names {
            source.offer(name.to_owned());
        }
        source
    }

    fn icon(&self, picture: &Picture) -> std::io::Result<Icon> {
        // SAFETY: a new descriptor, owned by the file from here on.
        let mut file = unsafe {
            let file = libc::memfd_create(c"dragged".as_ptr(), libc::MFD_CLOEXEC);
            if file < 0 {
                return Err(std::io::Error::last_os_error());
            }
            std::fs::File::from_raw_fd(file)
        };
        // The buffer's size is a whole number of the surface's pixels.
        let scale = (picture.scale as u32).max(1);
        let width = picture.width.next_multiple_of(scale);
        let height = picture.height.next_multiple_of(scale);
        let mut bytes = vec![0; (width * height * 4) as usize];
        let rows = picture.pixels.chunks_exact(picture.width as usize * 4);
        for (to, from) in bytes.chunks_exact_mut(width as usize * 4).zip(rows) {
            to[..from.len()].copy_from_slice(from);
        }
        file.write_all(&bytes)?;
        let handle = self.queue.handle();
        let (width, height, length) = (width as i32, height as i32, bytes.len() as i32);
        let pool = self.shm.create_pool(file.as_fd(), length, &handle, ());
        let format = wl_shm::Format::Argb8888;
        let buffer = pool.create_buffer(0, width, height, width * 4, format, &handle, ());
        pool.destroy();
        let surface = self.compositor.create_surface(&handle, ());
        Ok(Icon { surface, buffer })
    }

    /// True once the compositor has it, until it is let go.
    pub fn is_dragging(&self) -> bool {
        self.state.own
    }

    /// Puts something on the clipboard.
    pub fn copy(&mut self, text: &str, payload: Payload) -> bool {
        self.read();
        if self.state.input == 0 {
            return false;
        }
        let source = self.source(payload);
        self.device.set_selection(Some(&source), self.state.input);
        // The last one is destroyed once the compositor says it is no longer there.
        self.state.copied = Some((source, text.to_owned()));
        let _ = self.connection.flush();
        true
    }

    /// The text of it, if nothing else was copied since.
    pub fn copied(&mut self) -> Option<String> {
        self.read();
        self.state.copied.as_ref().map(|copied| copied.1.clone())
    }

    /// The text another application has put there.
    pub fn copied_elsewhere(&mut self) -> Option<String> {
        self.read();
        let offer = self.state.selection.as_ref()?;
        let names = names_of(offer);
        let name = TEXT
            .into_iter()
            .find(|name| names.iter().any(|known| known == name))?;
        let (reader, writer) = std::io::pipe().ok()?;
        offer.receive(name.to_owned(), writer.as_fd());
        self.connection.flush().ok()?;
        drop(writer);
        // Not for longer than anyone would wait for a paste.
        let (sender, received) = mpsc::channel();
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let read = { reader }.read_to_end(&mut bytes);
            let _ = sender.send(read.map(|_| bytes));
        });
        let bytes = received.recv_timeout(PASTE).ok()?.ok()?;
        Some(text_in(&bytes))
    }
}

fn names_of(offer: &WlDataOffer) -> Vec<String> {
    let names = offer.data::<Mutex<Vec<String>>>();
    let names = names.and_then(|names| names.lock().ok().map(|names| names.clone()));
    names.unwrap_or_default()
}

impl State {
    fn entered(&mut self, offer: WlDataOffer, serial: u32, at: Point<Pixels>) {
        self.leave();
        self.count += 1;
        let names = names_of(&offer);
        let has = |name: &str| names.iter().any(|known| known == name);
        let text = TEXT.into_iter().find(|name| has(name));
        self.incoming = Some(Incoming {
            offer,
            number: self.count,
            serial,
            at,
            known: self.own,
            dropped: false,
            action: DndAction::empty(),
        });
        let Some(incoming) = &self.incoming else {
            return;
        };
        if self.own {
            if let Some(text) = text {
                incoming.offer.accept(serial, Some(text.to_owned()));
                let both = DndAction::Copy | DndAction::Move;
                incoming.offer.set_actions(both, DndAction::Move);
            }
            let what = Contents::Own;
            self.events.push(Event::Entered { at, what });
        } else if has(URI_LIST) {
            // Files, or a link.
            self.ask(URI_LIST);
        } else if let Some(text) = text {
            self.ask(text);
        }
    }

    /// Has the other application write what it drags.
    fn ask(&self, name: &'static str) {
        let Some(incoming) = &self.incoming else {
            return;
        };
        let Ok((mut reader, writer)) = std::io::pipe() else {
            return;
        };
        incoming
            .offer
            .accept(incoming.serial, Some(name.to_owned()));
        incoming.offer.set_actions(DndAction::Copy, DndAction::Copy);
        incoming.offer.receive(name.to_owned(), writer.as_fd());
        let (number, wakes) = (incoming.number, self.wakes.clone());
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = reader.read_to_end(&mut bytes);
            let _ = wakes.send_blocking(Wake::Read(number, name, bytes));
        });
        // The writing end is only sent once the request is.
        if let Some(backend) = incoming.offer.backend().upgrade() {
            let _ = backend.flush();
        }
    }

    /// What was asked for has come.
    fn found(&mut self, number: u32, name: &'static str, bytes: &[u8]) {
        let Some(incoming) = self
            .incoming
            .as_mut()
            .filter(|incoming| incoming.number == number)
        else {
            return;
        };
        let what = contents(name, bytes);
        incoming.known = true;
        let at = incoming.at;
        self.events.push(Event::Entered { at, what });
        if incoming.dropped {
            self.finish();
        }
    }

    fn dropped(&mut self) {
        if let Some(incoming) = &mut self.incoming {
            incoming.dropped = true;
            if incoming.known {
                self.finish();
            }
        }
    }

    fn finish(&mut self) {
        if let Some(incoming) = self.incoming.take() {
            let copies = incoming.action == DndAction::Copy;
            self.events.push(Event::Dropped { copies });
            // Not allowed when nothing was agreed on.
            if !incoming.action.is_empty() {
                incoming.offer.finish();
            }
            incoming.offer.destroy();
        }
    }

    fn leave(&mut self) {
        if let Some(incoming) = self.incoming.take_if(|incoming| !incoming.dropped) {
            incoming.offer.destroy();
            if incoming.known {
                self.events.push(Event::Left);
            }
        }
    }
}

impl Dispatch<WlDataDevice, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::Enter {
                serial,
                surface,
                x,
                y,
                id: Some(offer),
            } => {
                if surface.id() == state.surface.id() {
                    state.entered(offer, serial, point(px(x as f32), px(y as f32)));
                } else {
                    offer.destroy();
                }
            }
            wl_data_device::Event::Motion { x, y, .. } => {
                if let Some(incoming) = &mut state.incoming {
                    incoming.at = point(px(x as f32), px(y as f32));
                    if incoming.known {
                        state.events.push(Event::Moved(incoming.at));
                    }
                }
            }
            wl_data_device::Event::Leave => state.leave(),
            wl_data_device::Event::Drop => state.dropped(),
            wl_data_device::Event::Selection { id } => {
                if let Some(last) = std::mem::replace(&mut state.selection, id) {
                    last.destroy();
                }
            }
            _ => {}
        }
    }

    event_created_child!(State, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, Mutex::new(Vec::new())),
    ]);
}

impl Dispatch<WlDataOffer, Mutex<Vec<String>>> for State {
    fn event(
        state: &mut Self,
        offer: &WlDataOffer,
        event: wl_data_offer::Event,
        names: &Mutex<Vec<String>>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_offer::Event::Offer { mime_type } => {
                if let Ok(mut names) = names.lock() {
                    names.push(mime_type);
                }
            }
            wl_data_offer::Event::Action {
                dnd_action: WEnum::Value(action),
            } => {
                if let Some(incoming) = &mut state.incoming
                    && incoming.offer == *offer
                {
                    incoming.action = action;
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlDataSource, Payload> for State {
    fn event(
        state: &mut Self,
        source: &WlDataSource,
        event: wl_data_source::Event,
        payload: &Payload,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_source::Event::Send { mime_type, fd } => {
                let payload = payload.clone();
                std::thread::spawn(move || {
                    if let Some((_, bytes)) = payload.iter().find(|form| form.0 == mime_type) {
                        // Or it would end where the pipe is full.
                        // SAFETY: the descriptor is ours, and open.
                        unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, 0) };
                        let _ = std::fs::File::from(fd).write_all(bytes);
                    }
                });
            }
            wl_data_source::Event::Cancelled | wl_data_source::Event::DndFinished => {
                source.destroy();
                if state.copied.take_if(|copied| copied.0 == *source).is_none()
                    && state.dragged.take_if(|dragged| dragged == source).is_some()
                {
                    state.own = false;
                    state.icon = None;
                    state.events.push(Event::Ended);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlPointer, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_pointer::Event::Button {
            serial,
            state: WEnum::Value(ButtonState::Pressed),
            ..
        } = event
        {
            state.press = serial;
            state.input = serial;
        }
    }
}

impl Dispatch<WlSeat, ()> for State {
    fn event(
        state: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        handle: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(has),
        } = event
        {
            if !has.contains(Capability::Keyboard) {
                if let Some(keyboard) = state.keyboard.take()
                    && keyboard.version() >= 3
                {
                    keyboard.release();
                }
            } else if state.keyboard.is_none() {
                state.keyboard = Some(seat.get_keyboard(handle, ()));
            }
            if !has.contains(Capability::Pointer) {
                if let Some(pointer) = state.pointer.take()
                    && pointer.version() >= 3
                {
                    pointer.release();
                }
            } else if state.pointer.is_none() {
                state.pointer = Some(seat.get_pointer(handle, ()));
            }
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlKeyboard, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Key { serial, .. } = event {
            state.input = serial;
        }
    }
}

delegate_noop!(State: ignore WlDataDeviceManager);
delegate_noop!(State: ignore WlCompositor);
delegate_noop!(State: ignore WlShm);
delegate_noop!(State: ignore WlShmPool);
delegate_noop!(State: ignore WlBuffer);
delegate_noop!(State: ignore WlSurface);
