//! Bringing the window forward on Wayland, where that takes a token from the launcher: a later
//! launch is given one, and hands it to the app that is already running.

use gpui::Window;
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use wayland_client::backend::{Backend, ObjectId};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, delegate_noop};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;

struct Listener;

impl Dispatch<WlRegistry, GlobalListContents> for Listener {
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
delegate_noop!(Listener: ignore XdgActivationV1);

/// The token this process was started with, if any.
pub fn startup_token() -> String {
    std::env::var("XDG_ACTIVATION_TOKEN").unwrap_or_default()
}

/// Brings the window forward: with the token where there is one that can be used.
pub fn activate(window: &Window, token: &str) {
    if token.is_empty() || activate_with(window, token).is_none() {
        window.activate_window();
    }
}

fn activate_with(window: &Window, token: &str) -> Option<()> {
    let display = HasDisplayHandle::display_handle(window).ok()?;
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(handle)) =
        (display.as_raw(), handle.as_raw())
    else {
        return None;
    };
    // SAFETY: both are the open window's, which outlives this call. The connection is GPUI's: a
    // queue of its own keeps the events here apart from GPUI's.
    let (connection, surface) = unsafe {
        let backend = Backend::from_foreign_display(display.display.as_ptr().cast());
        let id = ObjectId::from_ptr(WlSurface::interface(), handle.surface.as_ptr().cast()).ok()?;
        (Connection::from_backend(backend), id)
    };
    let surface = WlSurface::from_id(&connection, surface).ok()?;
    let (globals, queue) = registry_queue_init::<Listener>(&connection).ok()?;
    let activation: XdgActivationV1 = globals.bind(&queue.handle(), 1..=1, ()).ok()?;
    activation.activate(token.to_owned(), &surface);
    activation.destroy();
    connection.flush().ok()
}
