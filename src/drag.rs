//! Dragging text to other applications, and theirs to here. GPUI only does so with files, so
//! the desktop's own protocols are spoken here, beside it.

mod wayland;
mod x11;

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Receiver;

use gpui::{
    AppContext as _, AsyncApp, Bounds, FileDropEvent, MouseButton, MouseMoveEvent, MouseUpEvent,
    Pixels, PlatformInput, Point, RenderImage, Window, WindowHandle, point, px,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::ui::editor;
use crate::ui::html;
use crate::ui::picture::{self, Picture};
use crate::ui::selection::{self, Grab};
use crate::ui::workspace::Workspace;

/// What is dragged, in each of the forms it can be had in.
pub type Payload = Arc<Vec<(&'static str, Vec<u8>)>>;

/// The names plain text goes by, the best first.
const TEXT: [&str; 5] = [
    "text/plain;charset=utf-8",
    "UTF8_STRING",
    "text/plain",
    "TEXT",
    "STRING",
];
const URI_LIST: &str = "text/uri-list";
const HTML: &str = "text/html";

/// What another application, or the desktop, does.
#[derive(Debug, PartialEq)]
pub enum Event {
    Entered {
        at: Point<Pixels>,
        what: Contents,
    },
    Moved(Point<Pixels>),
    Left,
    Dropped {
        copies: bool,
    },
    /// What was dragged from here was let go somewhere, or not.
    Ended,
}

#[derive(Debug, PartialEq)]
pub enum Contents {
    /// Dragged from this window, out of it, and in again.
    Own,
    Text(String),
    Files(Vec<PathBuf>),
}

enum Desktop {
    Wayland(Box<wayland::Drags>),
    X11 {
        window: u32,
        going: Option<x11::Going>,
        copied: Option<x11::Copied>,
        watched: x11::Watched,
    },
}

/// What says that there is something to look at.
enum Wakes {
    Wayland(async_channel::Receiver<wayland::Wake>),
    X11(async_channel::Receiver<()>),
}

#[derive(Default)]
struct State {
    desktop: Option<Desktop>,
    /// What the pointer drags out of the window, once it leaves it.
    payload: Option<Payload>,
    /// How it looks, until it is let go.
    picture: Option<Arc<Picture>>,
    /// The same, for GPUI.
    image: Option<Arc<RenderImage>>,
    /// Images no longer shown.
    old: Vec<Arc<RenderImage>>,
    /// What another application drags over the window.
    text: Option<String>,
    /// The same on X11, once it has come.
    fetched: Option<Receiver<Contents>>,
    /// GPUI is told of these files too.
    ignores: bool,
    at: Point<Pixels>,
    /// The button went down in the window, and is held.
    pressed: bool,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

/// Text, and with its formatting; or where a link goes.
pub fn payload(text: &str, html: Option<String>) -> Payload {
    let mut forms: Vec<_> = TEXT
        .iter()
        // The last is Latin-1.
        .filter(|name| **name != "STRING" || text.is_ascii())
        .map(|name| (*name, text.as_bytes().to_vec()))
        .collect();
    if crate::links::external_url(text).is_some_and(|url| url == text) {
        forms.insert(0, (URI_LIST, format!("{text}\r\n").into_bytes()));
    }
    forms.extend(html.map(|html| (HTML, html.into_bytes())));
    Arc::new(forms)
}

/// What is grabbed on the page: its text, if it has any, all its forms, and how it looks.
pub fn grabbed(
    grab: Grab,
    pointer: Point<Pixels>,
    window: &Window,
) -> Option<(Option<String>, Payload, Option<Picture>)> {
    Some(match grab {
        Grab::Selected => {
            let text = selection::text()?;
            let payload = payload(&text, selection::html());
            (Some(text), payload, selection::picture(pointer, window))
        }
        Grab::Link { url, label } => {
            let payload = payload(&url, Some(html::link(&url, &label)));
            let picture = picture::link(&label, &url, scale(window));
            (Some(url), payload, Some(picture))
        }
        Grab::Image {
            image,
            url,
            alt,
            area,
        } => {
            let markup = format!("<meta charset='utf-8'>{}", html::image(&url, &alt));
            let forms = vec![
                (image.format().mime_type(), image.bytes().to_vec()),
                (HTML, markup.into_bytes()),
                (URI_LIST, format!("{url}\r\n").into_bytes()),
            ];
            let picture = picture::image(image.bytes(), area, pointer, scale(window));
            (None, Arc::new(forms), picture)
        }
    })
}

/// The pixels a picture has to one of the window's: Wayland takes whole numbers only.
pub fn scale(window: &Window) -> f32 {
    let on_x11 = STATE.with_borrow(|state| matches!(state.desktop, Some(Desktop::X11 { .. })));
    if on_x11 {
        window.scale_factor()
    } else {
        window.scale_factor().ceil()
    }
}

/// Listens for drags over the window from now on.
pub fn listen(window: WindowHandle<Workspace>, cx: &mut AsyncApp) {
    picture::prepare();
    let opened = window.update(cx, |_, window, _| {
        match HasWindowHandle::window_handle(window).ok()?.as_raw() {
            RawWindowHandle::Wayland(_) => {
                let (drags, wakes) = wayland::Drags::new(window)?;
                Some((Desktop::Wayland(Box::new(drags)), Wakes::Wayland(wakes)))
            }
            RawWindowHandle::Xcb(handle) => {
                let window = handle.window.get();
                let (watched, moved) = x11::watch(window);
                let x11 = Desktop::X11 {
                    window,
                    going: None,
                    copied: None,
                    watched,
                };
                Some((x11, Wakes::X11(moved)))
            }
            _ => None,
        }
    });
    let Ok(Some((desktop, wakes))) = opened else {
        return;
    };
    STATE.with_borrow_mut(|state| state.desktop = Some(desktop));
    let wakes = match wakes {
        Wakes::Wayland(wakes) => wakes,
        Wakes::X11(moved) => return follow(moved, window, cx),
    };
    cx.spawn(async move |cx| {
        while let Ok(wake) = wakes.recv().await {
            let (events, busy) = STATE.with_borrow_mut(|state| match &mut state.desktop {
                Some(Desktop::Wayland(drags)) => drags.turn(Some(wake)),
                _ => (Vec::new(), false),
            });
            for event in events {
                let handled = cx.update_window(window.into(), |_, window, cx| {
                    handle(event, window, cx);
                });
                if handled.is_err() {
                    return;
                }
            }
            // GPUI may read what is meant for here first, and then nothing wakes this.
            if busy {
                let again = wakes.clone();
                if again.is_empty() {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(15))
                        .await;
                    STATE.with_borrow_mut(|state| {
                        if let Some(Desktop::Wayland(drags)) = &state.desktop {
                            drags.wake();
                        }
                    });
                }
            }
        }
    })
    .detach();
}

/// Moves what another application drags along, on X11, once it is known where to.
fn follow(moved: async_channel::Receiver<()>, window: WindowHandle<Workspace>, cx: &mut AsyncApp) {
    cx.spawn(async move |cx| {
        while moved.recv().await.is_ok() {
            let handled = cx.update_window(window.into(), |_, window, cx| {
                if cx.has_active_drag()
                    && !editor::is_dragging_text()
                    && let Some(at) = corrected(window.mouse_position(), window)
                {
                    window.dispatch_event(pressed_move(at), cx);
                }
            });
            if handled.is_err() {
                return;
            }
        }
    })
    .detach();
}

/// Where what another application drags really is, if not at `known`.
pub fn corrected(known: Point<Pixels>, window: &Window) -> Option<Point<Pixels>> {
    let (x, y) = STATE.with_borrow(|state| match &state.desktop {
        Some(Desktop::X11 { watched, .. }) => watched.at(),
        _ => None,
    })?;
    let on = |at: i16| px(f32::from(at) / window.scale_factor());
    let at = point(on(x), on(y));
    ((at - known).magnitude() > 0.5).then_some(at)
}

pub fn pressed_move(position: Point<Pixels>) -> PlatformInput {
    PlatformInput::MouseMove(MouseMoveEvent {
        position,
        pressed_button: Some(MouseButton::Left),
        ..Default::default()
    })
}

/// Something starts being dragged in the window.
pub fn start(payload: Payload, picture: Option<Picture>) {
    STATE.with_borrow_mut(|state| {
        state.forget_picture();
        state.picture = picture.map(Arc::new);
        if let Some(Desktop::X11 { window, going, .. }) = &mut state.desktop {
            *going = Some(x11::start(*window, payload, state.picture.clone()));
        } else {
            state.payload = Some(payload);
        }
    });
}

/// The pointer left the window with what it drags.
pub fn leave_window() {
    STATE.with_borrow_mut(|state| {
        if let (Some(Desktop::Wayland(drags)), Some(payload)) =
            (&mut state.desktop, state.payload.take())
        {
            drags.start(payload, state.picture.as_deref());
        }
    });
}

/// What the window itself has to show under the pointer, and where the pointer is on it. The
/// desktop shows it on X11, and on Wayland once it has left the window.
pub fn picture() -> Option<(Arc<RenderImage>, Bounds<Pixels>)> {
    STATE.with_borrow_mut(|state| {
        let shown = match &state.desktop {
            Some(Desktop::Wayland(drags)) => drags.is_dragging(),
            Some(Desktop::X11 { .. }) => true,
            None => false,
        };
        let picture = state.picture.as_ref().filter(|_| !shown)?;
        if state.image.is_none() {
            state.image = picture.image();
        }
        let area = Bounds::new(-picture.pointer, picture.size());
        Some((state.image.clone()?, area))
    })
}

/// Puts text on the clipboard in all its forms. False if that is left to GPUI.
pub fn copy(text: &str, html: Option<String>) -> bool {
    let is_plain = html.is_none();
    let payload = payload(text, html);
    STATE.with_borrow_mut(|state| match &mut state.desktop {
        Some(Desktop::Wayland(drags)) => drags.copy(text, payload),
        Some(Desktop::X11 { copied, .. }) if is_plain => {
            *copied = None;
            false
        }
        Some(Desktop::X11 { copied, .. }) => {
            *copied = x11::copy(text, payload)
                .inspect_err(|error| eprintln!("Could not copy with formatting: {error}"))
                .ok();
            copied.is_some()
        }
        None => false,
    })
}

/// The text last copied that way, while it is still on the clipboard.
pub fn copied() -> Option<String> {
    STATE.with_borrow_mut(|state| match &mut state.desktop {
        Some(Desktop::Wayland(drags)) => drags.copied(),
        Some(Desktop::X11 { copied, .. }) => copied.as_ref()?.text(),
        None => None,
    })
}

/// The text another application has put on the clipboard, where GPUI isn't told.
pub fn copied_elsewhere() -> Option<String> {
    STATE.with_borrow_mut(|state| match &mut state.desktop {
        Some(Desktop::Wayland(drags)) => drags.copied_elsewhere(),
        _ => None,
    })
}

/// Images that GPUI needn't keep any more.
pub fn old_images() -> Vec<Arc<RenderImage>> {
    STATE.with_borrow_mut(|state| std::mem::take(&mut state.old))
}

impl State {
    fn forget_picture(&mut self) {
        self.picture = None;
        self.old.extend(self.image.take());
    }
}

/// The button was let go in here.
pub fn stop() {
    STATE.with_borrow_mut(|state| {
        state.payload = None;
        state.forget_picture();
    });
}

/// Nothing is let go anywhere.
pub fn cancel() {
    STATE.with_borrow_mut(|state| {
        state.payload = None;
        state.forget_picture();
        if let Some(Desktop::X11 { going, .. }) = &mut state.desktop {
            *going = None;
        }
    });
}

/// What was just let go over the window by another application; `files` is what GPUI knows of it.
pub fn dropped(files: &[PathBuf]) -> Contents {
    STATE.with_borrow_mut(|state| {
        if let Some(text) = state.text.take() {
            return Contents::Text(text);
        }
        // It may still be on its way, if it is large.
        let fetched = state.fetched.take();
        if let Some(contents) = fetched.and_then(|coming| coming.recv().ok()) {
            return contents;
        }
        Contents::Files(files.to_vec())
    })
}

/// True if the pointer comes over the window with something from another application that GPUI
/// says nothing about: it can't read text on X11 that it cuts within a character.
pub fn comes_unannounced() -> bool {
    STATE.with_borrow(|state| !state.pressed && matches!(state.desktop, Some(Desktop::X11 { .. })))
}

/// Another application's drag is over the window. Asks what it is, the first time.
pub fn comes() {
    STATE.with_borrow_mut(|state| {
        if state.fetched.is_none() && matches!(state.desktop, Some(Desktop::X11 { .. })) {
            state.fetched = Some(x11::fetch());
        }
    });
}

/// None is, any more.
pub fn is_gone() {
    STATE.with_borrow_mut(|state| state.fetched = None);
}

/// The button is held on something in the window, or no longer.
pub fn press(held: bool) {
    STATE.with_borrow_mut(|state| state.pressed = held);
}

/// Passes an event on as one GPUI would send.
pub fn handle(event: Event, window: &mut Window, cx: &mut gpui::App) {
    let own = editor::is_dragging_text();
    let ignores = STATE.with_borrow_mut(|state| {
        match &event {
            Event::Entered { at, what } => {
                state.at = *at;
                state.ignores = matches!(what, Contents::Files(_)) && cx.has_active_drag();
            }
            Event::Moved(at) => state.at = *at,
            _ => {}
        }
        state.ignores
    });
    if ignores && event != Event::Ended {
        return;
    }
    // Not known yet, so only where it is counts.
    let entered = own || cx.has_active_drag();
    if !entered && !matches!(event, Event::Entered { .. } | Event::Ended) {
        return;
    }
    let position = STATE.with_borrow(|state| state.at);
    let input = match event {
        Event::Entered {
            what: Contents::Own,
            ..
        } => pressed_move(position),
        Event::Entered { what, .. } => {
            let files = match what {
                Contents::Files(files) => files,
                Contents::Text(text) => {
                    STATE.with_borrow_mut(|state| state.text = Some(text));
                    Vec::new()
                }
                Contents::Own => Vec::new(),
            };
            window.refresh();
            PlatformInput::FileDrop(FileDropEvent::Entered {
                position,
                paths: gpui::ExternalPaths(files.into()),
            })
        }
        Event::Moved(_) if own => pressed_move(position),
        Event::Moved(_) => PlatformInput::FileDrop(FileDropEvent::Pending { position }),
        Event::Left if own => pressed_move(point(px(-1.), px(-1.))),
        Event::Left => {
            // Away from the editor it was over.
            let position = point(px(-1.), px(-1.));
            window.dispatch_event(
                PlatformInput::FileDrop(FileDropEvent::Pending { position }),
                cx,
            );
            STATE.with_borrow_mut(|state| state.text = None);
            PlatformInput::FileDrop(FileDropEvent::Exited)
        }
        Event::Dropped { copies } if own => PlatformInput::MouseUp(MouseUpEvent {
            button: MouseButton::Left,
            position,
            modifiers: gpui::Modifiers {
                control: copies,
                ..Default::default()
            },
            click_count: 1,
        }),
        Event::Dropped { .. } => PlatformInput::FileDrop(FileDropEvent::Submit { position }),
        Event::Ended => {
            editor::cancel_drag();
            stop();
            window.refresh();
            return;
        }
    };
    window.dispatch_event(input, cx);
    if !own {
        cx.refresh_windows();
    }
}

fn contents(name: &str, bytes: &[u8]) -> Contents {
    let text = text_in(bytes);
    match files_in(&text) {
        files if name == URI_LIST && !files.is_empty() => Contents::Files(files),
        _ if name == URI_LIST => Contents::Text(text.trim_end().to_owned()),
        _ => Contents::Text(text),
    }
}

/// The files in a list of addresses; nothing if it has others.
fn files_in(list: &str) -> Vec<PathBuf> {
    let files: Option<Vec<_>> = list
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| url::Url::parse(line).ok()?.to_file_path().ok())
        .collect();
    files.unwrap_or_default()
}

fn text_in(bytes: &[u8]) -> String {
    let bytes = bytes.strip_suffix(b"\0").unwrap_or(bytes);
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => bytes.iter().map(|byte| char::from(*byte)).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offers_text_and_links() {
        let names =
            |text: &str| -> Vec<_> { payload(text, None).iter().map(|form| form.0).collect() };
        assert_eq!(names("héllo"), TEXT[..4]);
        assert_eq!(names("hello"), TEXT);
        assert_eq!(names("https://e.x/a")[0], URI_LIST);
    }

    #[test]
    fn tells_files_from_links() {
        let list = "# from\r\nfile:///a/b%20c\r\nfile:///d\r\n";
        assert_eq!(files_in(list), [PathBuf::from("/a/b c"), "/d".into()]);
        assert!(files_in("https://e.x\r\n").is_empty());
    }

    #[test]
    fn reads_latin_1() {
        assert_eq!(text_in("né\0".as_bytes()), "né");
        assert_eq!(text_in(b"n\xe9"), "né");
    }
}
