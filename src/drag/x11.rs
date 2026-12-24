//! Drags on X11, by the XDND protocol, and the clipboard. GPUI does the talking when something is
//! dragged here, but what it is is asked for here.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use x11rb::connection::{Connection, RequestConnection as _};
use x11rb::errors::ReplyError;
use x11rb::protocol::Event;
use x11rb::protocol::record::{self, ConnectionExt as _};
use x11rb::protocol::shape::{ConnectionExt as _, SK, SO};
use x11rb::protocol::xproto::ClipOrdering;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, CLIENT_MESSAGE_EVENT, ChangeWindowAttributesAux, ClientMessageEvent,
    ColormapAlloc, ConfigureWindowAux, ConnectionExt as _, CreateGCAux, CreateWindowAux, EventMask,
    ImageFormat, KeyButMask, PropMode, Property, Rectangle, SELECTION_NOTIFY_EVENT,
    SelectionNotifyEvent, SelectionRequestEvent, StackMode, VisualClass, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::x11_utils::TryParse as _;
use x11rb::{COPY_DEPTH_FROM_PARENT, CURRENT_TIME, NONE};

use super::{Contents, Payload, TEXT, URI_LIST, contents};
use crate::ui::picture::Picture;

type Failure = Box<dyn std::error::Error>;

const VERSION: u32 = 5;
/// How long to wait for the other application's answer to a move.
const ANSWER: Duration = Duration::from_millis(500);
/// And for it to take the text.
const TAKE: Duration = Duration::from_secs(10);
/// How long to wait for each part of something large.
const PART: Duration = Duration::from_secs(2);
/// How long a drag that is called off still belongs to us. Under Wayland the desktop has a hold
/// of the keyboard until then; ended with Escape still down, it would lose the key's release,
/// and Escape would repeat.
const KEPT: Duration = Duration::from_millis(500);

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        XdndAware,
        XdndProxy,
        XdndSelection,
        XdndTypeList,
        XdndEnter,
        XdndPosition,
        XdndStatus,
        XdndLeave,
        XdndDrop,
        XdndFinished,
        XdndActionCopy,
        XDND_DATA,
        TARGETS,
        INCR,
        CLIPBOARD,
        _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_DND,
    }
}

/// A drag under way. Dropping this calls it off.
pub struct Going(Arc<AtomicBool>);

impl Drop for Going {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Follows the pointer from now until the button is let go, and offers `payload` to the windows
/// it comes over, except this one.
pub fn start(window: u32, payload: Payload, picture: Option<Arc<Picture>>) -> Going {
    let off = Arc::new(AtomicBool::new(false));
    let called_off = off.clone();
    std::thread::spawn(move || {
        let dragged = Source::new(window, payload, picture.as_deref())
            .and_then(|source| source.run(&called_off));
        if let Err(error) = dragged {
            eprintln!("Could not drag the text: {error}");
        }
    });
    Going(off)
}

/// Where the pointer is while another application drags something over the window, in its pixels.
///
/// GPUI asks the server, which only knows if the pointer is over an X11 window as it is dragged
/// from one: from a Wayland one it says where it last was. The messages about the drag have it
/// right, but only GPUI gets those. The server lets them be watched.
pub struct Watched {
    at: Arc<Mutex<Option<(i16, i16)>>>,
}

impl Watched {
    pub fn at(&self) -> Option<(i16, i16)> {
        *self.at.lock().ok()?
    }
}

/// Watches from now on, and says so at each move.
pub fn watch(window: u32) -> (Watched, async_channel::Receiver<()>) {
    let at = Arc::default();
    let (moves, moved) = async_channel::unbounded();
    let seen = Arc::clone(&at);
    std::thread::spawn(move || {
        if let Err(error) = follow(window, &seen, &moves) {
            eprintln!("Could not watch for what is dragged here: {error}");
        }
    });
    (Watched { at }, moved)
}

fn follow(
    window: u32,
    at: &Mutex<Option<(i16, i16)>>,
    moves: &async_channel::Sender<()>,
) -> Result<(), Failure> {
    // The one that is told can't be used for anything else.
    let (told, _) = x11rb::connect(None)?;
    let (asks, root, _) = connect()?;
    let atoms = Atoms::new(&asks)?.reply()?;
    told.record_query_version(1, 13)?.reply()?;
    let context = told.generate_id()?;
    let messages = record::Range {
        delivered_events: record::Range8 {
            first: CLIENT_MESSAGE_EVENT,
            last: CLIENT_MESSAGE_EVENT,
        },
        ..Default::default()
    };
    // Those to whoever made the window.
    told.record_create_context(context, 0, &[window], &[messages])?
        .check()?;
    for part in told.record_enable_context(context)? {
        for event in part?.data.as_chunks::<32>().0 {
            // The first bit says it was sent by another application.
            if event[0] & 0x7f != CLIENT_MESSAGE_EVENT {
                continue;
            }
            let (message, _) = ClientMessageEvent::try_parse(event)?;
            if message.window != window {
                continue;
            }
            if message.type_ == atoms.XdndEnter {
                *at.lock().map_err(|_| "it is locked")? = None;
            } else if message.type_ == atoms.XdndPosition {
                let place = message.data.as_data32()[2];
                let (x, y) = ((place >> 16) as i16, place as i16);
                let place = asks.translate_coordinates(root, window, x, y)?.reply()?;
                *at.lock().map_err(|_| "it is locked")? = Some((place.dst_x, place.dst_y));
                moves.send_blocking(())?;
            }
        }
    }
    Ok(())
}

/// Asks for what another application drags over the window, and gives it once it is all there.
/// GPUI asks too, but again at every move, looks at the first 4 KB only, and keeps only files.
pub fn fetch() -> Receiver<Contents> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || match dragged_here() {
        Ok(contents) => _ = sender.send(contents),
        Err(error) => eprintln!("Could not read what is dragged here: {error}"),
    });
    receiver
}

fn dragged_here() -> Result<Contents, Failure> {
    let (connection, _, window) = connect()?;
    let atoms = Atoms::new(&connection)?.reply()?;
    // For the parts of something large.
    let hears = ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE);
    connection.change_window_attributes(window, &hears)?;
    let place = atoms.XDND_DATA;
    let take = || -> Result<_, Failure> {
        let part = connection.get_property(true, window, place, AtomEnum::ANY, 0, u32::MAX / 4)?;
        Ok(part.reply()?)
    };
    for name in [URI_LIST].into_iter().chain(TEXT) {
        let form = connection
            .intern_atom(false, name.as_bytes())?
            .reply()?
            .atom;
        connection.convert_selection(window, atoms.XdndSelection, form, place, CURRENT_TIME)?;
        connection.flush()?;
        let answer = wait_for(&connection, |event| match event {
            Event::SelectionNotify(answer) if answer.target == form => Some(answer.property),
            _ => None,
        })?;
        if answer == NONE {
            continue;
        }
        let whole = take()?;
        if whole.type_ != atoms.INCR {
            return Ok(contents(name, &whole.value));
        }
        // Each part comes once the last is taken away, and an empty one ends it.
        let mut value = Vec::new();
        loop {
            wait_for(&connection, |event| match event {
                Event::PropertyNotify(changed) => {
                    let new = changed.atom == place && changed.state == Property::NEW_VALUE;
                    new.then_some(())
                }
                _ => None,
            })?;
            let mut part = take()?;
            // Told of what was there before the first part.
            if part.type_ == NONE {
                continue;
            }
            if part.value.is_empty() {
                return Ok(contents(name, &value));
            }
            value.append(&mut part.value);
        }
    }
    Err("it is neither text nor files".into())
}

fn wait_for<T>(
    connection: &RustConnection,
    mut wanted: impl FnMut(Event) -> Option<T>,
) -> Result<T, Failure> {
    let asked = Instant::now();
    while asked.elapsed() < PART {
        match connection.poll_for_event()? {
            Some(event) => {
                if let Some(found) = wanted(event) {
                    return Ok(found);
                }
            }
            None => std::thread::sleep(Duration::from_millis(1)),
        }
    }
    Err("the other application did not answer".into())
}

/// A connection, its root window and a window of our own that is never shown.
fn connect() -> Result<(RustConnection, u32, u32), Failure> {
    let (connection, screen) = x11rb::connect(None)?;
    let root = connection.setup().roots[screen].root;
    let window = connection.generate_id()?;
    connection.create_window(
        COPY_DEPTH_FROM_PARENT,
        window,
        root,
        -10,
        -10,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        0,
        &CreateWindowAux::new(),
    )?;
    Ok((connection, root, window))
}

/// The picture under the pointer: a window of its own that nothing can be dropped on.
struct Icon {
    window: u32,
    pointer: (i16, i16),
}

impl Icon {
    fn new(offer: &Offer, picture: &Picture) -> Result<Self, Failure> {
        let connection = &offer.connection;
        let screen = connection
            .setup()
            .roots
            .iter()
            .find(|screen| screen.root == offer.root)
            .ok_or("no screen")?;
        let visual = screen
            .allowed_depths
            .iter()
            .filter(|depth| depth.depth == 32)
            .flat_map(|depth| &depth.visuals)
            .find(|visual| visual.class == VisualClass::TRUE_COLOR)
            .ok_or("no colours with transparency")?
            .visual_id;
        let (width, height) = (picture.width as u16, picture.height as u16);
        let colours = connection.generate_id()?;
        connection.create_colormap(ColormapAlloc::NONE, colours, offer.root, visual)?;
        let window = connection.generate_id()?;
        let looks = CreateWindowAux::new()
            .background_pixel(0)
            .border_pixel(0)
            .colormap(colours)
            .override_redirect(1);
        let class = WindowClass::INPUT_OUTPUT;
        connection.create_window(
            32, window, offer.root, 0, 0, width, height, 0, class, visual, &looks,
        )?;
        connection.change_property32(
            PropMode::REPLACE,
            window,
            offer.atoms._NET_WM_WINDOW_TYPE,
            AtomEnum::ATOM,
            &[offer.atoms._NET_WM_WINDOW_TYPE_DND],
        )?;
        let (set, unsorted) = (SO::SET, ClipOrdering::UNSORTED);
        // The pointer goes through it.
        connection.shape_rectangles(set, SK::INPUT, unsorted, window, 0, 0, &[])?;
        // With nothing to blend windows, only what is mostly there is shown.
        let blends = format!("_NET_WM_CM_S{}", x11rb::connect(None)?.1);
        let blends = connection.intern_atom(false, blends.as_bytes())?.reply()?;
        let blender = connection.get_selection_owner(blends.atom)?.reply()?.owner;
        if blender == NONE {
            let covered = covered(picture);
            connection.shape_rectangles(set, SK::BOUNDING, unsorted, window, 0, 0, &covered)?;
        }
        // Drawn before it is seen, and kept by the server.
        let pixmap = connection.generate_id()?;
        connection.create_pixmap(32, pixmap, window, width, height)?;
        let pen = connection.generate_id()?;
        connection.create_gc(pen, pixmap, &CreateGCAux::new())?;
        let stride = picture.width as usize * 4;
        let rows = (connection.maximum_request_bytes().min(1 << 18) - 64) / stride;
        for (at, part) in picture.pixels.chunks(stride * rows.max(1)).enumerate() {
            let top = (at * rows.max(1)) as i16;
            let height = (part.len() / stride) as u16;
            let format = ImageFormat::Z_PIXMAP;
            connection.put_image(format, pixmap, pen, width, height, 0, top, 0, 32, part)?;
        }
        let looks = ChangeWindowAttributesAux::new().background_pixmap(pixmap);
        connection.change_window_attributes(window, &looks)?;
        connection.free_pixmap(pixmap)?;
        let on = |length: gpui::Pixels| (f32::from(length) * picture.scale).round() as i16;
        let pointer = (on(picture.pointer.x), on(picture.pointer.y));
        Ok(Icon { window, pointer })
    }

    fn move_to(&self, offer: &Offer, (x, y): (i16, i16)) -> Result<(), Failure> {
        let place = ConfigureWindowAux::new()
            .x(i32::from(x - self.pointer.0))
            .y(i32::from(y - self.pointer.1))
            .stack_mode(StackMode::ABOVE);
        offer.connection.configure_window(self.window, &place)?;
        offer.connection.map_window(self.window)?;
        offer.connection.flush()?;
        Ok(())
    }
}

/// The parts of a picture that aren't mostly transparent.
fn covered(picture: &Picture) -> Vec<Rectangle> {
    let mut parts = Vec::new();
    let rows = picture.pixels.chunks_exact(picture.width as usize * 4);
    for (y, row) in rows.enumerate() {
        let mut x = 0;
        for run in row
            .as_chunks::<4>()
            .0
            .chunk_by(|a, b| (a[3] > 95) == (b[3] > 95))
        {
            if run[0][3] > 95 {
                parts.push(Rectangle {
                    x,
                    y: y as i16,
                    width: run.len() as u16,
                    height: 1,
                });
            }
            x += run.len() as i16;
        }
    }
    parts
}

/// A window something can be dropped on, and the one to tell.
#[derive(Clone, Copy, PartialEq)]
struct Target {
    window: u32,
    told: u32,
    version: u32,
}

/// What a selection of ours holds, for whoever asks for it.
struct Offer {
    connection: RustConnection,
    atoms: Atoms,
    root: u32,
    /// Never seen: it owns the selection.
    window: u32,
    forms: Vec<(Atom, usize)>,
    payload: Payload,
}

impl Offer {
    fn new(payload: Payload, selection: impl Fn(&Atoms) -> Atom) -> Result<Self, Failure> {
        let (connection, root, window) = connect()?;
        let atoms = Atoms::new(&connection)?.reply()?;
        let mut forms = Vec::new();
        for (at, (name, _)) in payload.iter().enumerate() {
            let atom = connection.intern_atom(false, name.as_bytes())?;
            forms.push((atom.reply()?.atom, at));
        }
        connection.set_selection_owner(window, selection(&atoms), CURRENT_TIME)?;
        connection.flush()?;
        Ok(Offer {
            connection,
            atoms,
            root,
            window,
            forms,
            payload,
        })
    }

    fn hand_over(&self, request: &SelectionRequestEvent) -> Result<(), ReplyError> {
        // Older ones leave the property out.
        let property = match request.property {
            NONE => request.target,
            property => property,
        };
        let form = self.forms.iter().find(|form| form.0 == request.target);
        let property = if request.target == self.atoms.TARGETS {
            let mut names = vec![self.atoms.TARGETS];
            names.extend(self.forms.iter().map(|form| form.0));
            self.connection.change_property32(
                PropMode::REPLACE,
                request.requestor,
                property,
                AtomEnum::ATOM,
                &names,
            )?;
            property
        } else if let Some((name, at)) = form {
            self.connection.change_property8(
                PropMode::REPLACE,
                request.requestor,
                property,
                *name,
                &self.payload[*at].1,
            )?;
            property
        } else {
            NONE
        };
        let done = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: request.time,
            requestor: request.requestor,
            selection: request.selection,
            target: request.target,
            property,
        };
        self.connection
            .send_event(false, request.requestor, EventMask::NO_EVENT, done)?;
        self.connection.flush()?;
        Ok(())
    }
}

/// Text put on the clipboard here.
pub struct Copied {
    text: String,
    /// Something else was copied since.
    gone: Arc<AtomicBool>,
}

impl Copied {
    pub fn text(&self) -> Option<String> {
        (!self.gone.load(Ordering::Relaxed)).then(|| self.text.clone())
    }
}

/// Puts something on the clipboard, and hands it out until something else is there.
pub fn copy(text: &str, payload: Payload) -> Result<Copied, Failure> {
    let offer = Offer::new(payload, |atoms| atoms.CLIPBOARD)?;
    let gone = Arc::new(AtomicBool::new(false));
    let over = gone.clone();
    std::thread::spawn(move || {
        while let Ok(event) = offer.connection.wait_for_event() {
            match event {
                Event::SelectionRequest(request) => _ = offer.hand_over(&request),
                Event::SelectionClear(_) => break,
                _ => {}
            }
        }
        over.store(true, Ordering::Relaxed);
    });
    let text = text.to_owned();
    Ok(Copied { text, gone })
}

struct Source {
    offer: Offer,
    icon: Option<Icon>,
    own: u32,
    over: Option<Target>,
    accepted: bool,
    asked: Option<Instant>,
    finished: bool,
}

impl Source {
    fn new(own: u32, payload: Payload, picture: Option<&Picture>) -> Result<Self, Failure> {
        let offer = Offer::new(payload, |atoms| atoms.XdndSelection)?;
        let names: Vec<_> = offer.forms.iter().map(|form| form.0).collect();
        offer.connection.change_property32(
            PropMode::REPLACE,
            offer.window,
            offer.atoms.XdndTypeList,
            AtomEnum::ATOM,
            &names,
        )?;
        offer.connection.flush()?;
        let icon = picture.and_then(|picture| {
            Icon::new(&offer, picture)
                .inspect_err(|error| eprintln!("Could not show what is dragged: {error}"))
                .ok()
        });
        Ok(Source {
            offer,
            icon,
            own,
            over: None,
            accepted: false,
            asked: None,
            finished: false,
        })
    }

    fn run(mut self, called_off: &AtomicBool) -> Result<(), Failure> {
        let (mut last, mut shown) = (None, None);
        loop {
            self.answer()?;
            let pointer = self
                .offer
                .connection
                .query_pointer(self.offer.root)?
                .reply()?;
            let off = called_off.load(Ordering::Relaxed);
            if off || !pointer.mask.contains(KeyButMask::BUTTON1) {
                return self.let_go(off);
            }
            let at = (pointer.root_x, pointer.root_y);
            if shown.replace(at) != Some(at)
                && let Some(icon) = &self.icon
            {
                icon.move_to(&self.offer, at)?;
            }
            let waits = self.asked.is_some_and(|asked| asked.elapsed() < ANSWER);
            if last != Some(at) && !waits {
                last = Some(at);
                self.move_to(at)?;
            }
            std::thread::sleep(Duration::from_millis(8));
        }
    }

    fn move_to(&mut self, (x, y): (i16, i16)) -> Result<(), Failure> {
        let target = self.target()?;
        if target != self.over {
            self.leave()?;
            self.over = target;
            if let Some(target) = target {
                let more = u32::from(self.offer.forms.len() > 3);
                let name = |at: usize| self.offer.forms.get(at).map_or(NONE, |form| form.0);
                let data = [target.version << 24 | more, name(0), name(1), name(2)];
                self.tell(target, self.offer.atoms.XdndEnter, data)?;
            }
        }
        if let Some(target) = self.over {
            let place = u32::from(x as u16) << 16 | u32::from(y as u16);
            let data = [0, place, CURRENT_TIME, self.offer.atoms.XdndActionCopy];
            self.tell(target, self.offer.atoms.XdndPosition, data)?;
            self.asked = Some(Instant::now());
        }
        Ok(())
    }

    fn leave(&mut self) -> Result<(), Failure> {
        self.accepted = false;
        self.asked = None;
        if let Some(target) = self.over.take() {
            self.tell(target, self.offer.atoms.XdndLeave, [0; 4])?;
        }
        Ok(())
    }

    fn let_go(&mut self, off: bool) -> Result<(), Failure> {
        if let Some(icon) = self.icon.take() {
            self.offer.connection.destroy_window(icon.window)?;
            self.offer.connection.flush()?;
        }
        while !off && self.asked.is_some_and(|asked| asked.elapsed() < ANSWER) {
            std::thread::sleep(Duration::from_millis(5));
            self.answer()?;
        }
        let Some(target) = self.over.filter(|_| self.accepted && !off) else {
            self.leave()?;
            if off {
                std::thread::sleep(KEPT);
            }
            return Ok(());
        };
        self.tell(target, self.offer.atoms.XdndDrop, [0, CURRENT_TIME, 0, 0])?;
        let dropped = Instant::now();
        while !self.finished && dropped.elapsed() < TAKE {
            std::thread::sleep(Duration::from_millis(5));
            self.answer()?;
        }
        Ok(())
    }

    fn tell(&self, target: Target, what: Atom, data: [u32; 4]) -> Result<(), ReplyError> {
        let [a, b, c, d] = data;
        let message =
            ClientMessageEvent::new(32, target.window, what, [self.offer.window, a, b, c, d]);
        self.offer
            .connection
            .send_event(false, target.told, EventMask::NO_EVENT, message)?;
        self.offer.connection.flush()?;
        Ok(())
    }

    /// What is under the pointer: the outermost window there that takes drops.
    fn target(&self) -> Result<Option<Target>, ReplyError> {
        let mut window = self.offer.root;
        let mut found = None;
        loop {
            // It may be gone by now.
            let Ok(pointer) = self.offer.connection.query_pointer(window)?.reply() else {
                return Ok(None);
            };
            window = pointer.child;
            if window == NONE {
                return Ok(found);
            }
            if window == self.own {
                return Ok(None);
            }
            if found.is_none() {
                found = self.takes_drops(window)?;
            }
        }
    }

    fn takes_drops(&self, window: u32) -> Result<Option<Target>, ReplyError> {
        let read = |window: u32, name: Atom| -> Result<Option<u32>, ReplyError> {
            let reply = self
                .offer
                .connection
                .get_property(false, window, name, AtomEnum::ANY, 0, 1)?
                .reply();
            Ok(reply.ok().and_then(|property| property.value32()?.next()))
        };
        // One that has another be told is named by it as well.
        let told = match read(window, self.offer.atoms.XdndProxy)? {
            Some(proxy) if read(proxy, self.offer.atoms.XdndProxy)? == Some(proxy) => proxy,
            _ => window,
        };
        let version = read(told, self.offer.atoms.XdndAware)?;
        Ok(version.map(|version| Target {
            window,
            told,
            version: version.min(VERSION),
        }))
    }

    /// Hears out the other application.
    fn answer(&mut self) -> Result<(), Failure> {
        while let Some(event) = self.offer.connection.poll_for_event()? {
            match event {
                Event::ClientMessage(message) => {
                    let [from, flags, ..] = message.data.as_data32();
                    if self
                        .over
                        .is_none_or(|over| ![over.window, over.told].contains(&from))
                    {
                        continue;
                    }
                    if message.type_ == self.offer.atoms.XdndStatus {
                        self.accepted = flags & 1 == 1;
                        self.asked = None;
                    } else if message.type_ == self.offer.atoms.XdndFinished {
                        self.finished = true;
                    }
                }
                Event::SelectionRequest(request) => self.offer.hand_over(&request)?,
                _ => {}
            }
        }
        Ok(())
    }
}
