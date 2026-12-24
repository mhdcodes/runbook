//! Starting and ending the app.

use std::io;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::Duration;

use gpui::{
    App, AppContext, AsyncApp, Bounds, Pixels, TitlebarOptions, WindowBounds, WindowDecorations,
    WindowHandle, WindowOptions, point, px, size,
};

use crate::activation::{activate, startup_token};
use crate::instance::{Instance, Lock, claim};
use crate::shell::manager::{ManagerOptions, home_dir};
use crate::storage::runbooks::ensure_runbooks_dir;
use crate::storage::settings::{default_settings, load_settings};
use crate::storage::window_state::{MIN_SIZE, Rect, load_window_state, restore_window_state};
use crate::ui::icons::Assets;
use crate::ui::theme::load_fonts;
use crate::ui::titlebar::SHADOW;
use crate::ui::workspace::{Workspace, WorkspaceOptions};
use crate::updater::{GithubSource, Updater, running_app_image};

/// Names the config folder, the desktop file and the windows' application.
pub const APP_ID: &str = "codes.mhd.runbook";

/// So that the check for updates never holds up the start.
const UPDATE_CHECK_DELAY: Duration = Duration::from_secs(5);

/// Longer than the shells are given to end.
const QUIT_AT_THE_LATEST: Duration = Duration::from_secs(15);

/// What reaches the window from outside it.
enum Signal {
    /// The app was started again.
    Activate { token: String },
    /// SIGTERM and the like.
    Quit,
}

pub fn run() {
    let config_dir = config_dir();
    let lock = match claim(&config_dir, &startup_token()) {
        Ok(Instance::First(lock)) => Some(lock),
        Ok(Instance::Second) => return,
        // Better two windows than none.
        Err(error) => {
            eprintln!("Could not check for a running Runbook: {error}");
            None
        }
    };
    let (sender, signals) = async_channel::unbounded();
    watch(lock.as_ref(), sender);

    gpui_platform::application()
        .with_assets(Assets)
        .run(move |cx: &mut App| {
            load_fonts(cx);
            let opening = open_window(config_dir, cx);
            cx.spawn(async move |cx| {
                let window = match opening.await {
                    Ok(window) => window,
                    // With no window the app would run on unseen, and hold the lock.
                    Err(error) => {
                        eprintln!("Could not open the window: {error}");
                        cx.update(|cx| cx.quit());
                        return;
                    }
                };
                let main = window.window_id();
                // Not when only a question over it is.
                cx.update(|cx| {
                    cx.on_window_closed(move |cx, closed| {
                        if closed == main {
                            cx.quit();
                        }
                    })
                    .detach();
                });
                crate::drag::listen(window, cx);
                cx.update(|cx| {
                    cx.on_app_quit(|cx| {
                        crate::clipboard::leave(cx);
                        async {}
                    })
                    .detach();
                });
                while let Ok(signal) = signals.recv().await {
                    handle(&signal, window, cx);
                }
            })
            .detach();
        });
    drop(lock);
}

fn handle(signal: &Signal, window: WindowHandle<Workspace>, cx: &mut AsyncApp) {
    let handled = window.update(cx, |workspace, window, cx| match signal {
        Signal::Activate { token } => activate(window, token),
        Signal::Quit => {
            workspace.shut_down(window);
            cx.quit();
        }
    });
    if handled.is_err() {
        cx.update(|cx| cx.quit());
    }
}

fn config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .unwrap_or_else(|| home_dir().join(".config"))
        .join(APP_ID)
}

fn open_window(
    config_dir: PathBuf,
    cx: &mut App,
) -> gpui::Task<gpui::Result<WindowHandle<Workspace>>> {
    let settings_file = config_dir.join("settings.json");
    let settings = load_settings(&settings_file).unwrap_or_else(|error| {
        eprintln!("Could not load settings, using defaults: {error}");
        default_settings()
    });
    if let Err(error) = ensure_runbooks_dir(&settings.runbooks_dir) {
        eprintln!("Could not prepare the runbooks folder: {error}");
    }

    let app_image = running_app_image().filter(|_| settings.check_for_updates);
    let updater = app_image.map(|app_image| {
        let (sender, news) = async_channel::unbounded();
        let listener = Box::new(move |state| _ = sender.try_send(state));
        (
            Updater::new(Box::new(GithubSource::default()), app_image, listener),
            news,
        )
    });
    if let Some((updater, _)) = &updater {
        let updater = updater.clone();
        std::thread::spawn(move || {
            std::thread::sleep(UPDATE_CHECK_DELAY);
            updater.check();
        });
    }

    let window_state_file = config_dir.join("window-state.json");
    let mut options = window_options(&window_state_file, cx);
    // GNOME on Wayland leaves the frame to the app. Elsewhere that shows only once the window is
    // open, and it grows then.
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let has_shadow_room =
        cx.compositor_name() == "Wayland" && desktop.split(':').any(|name| name == "GNOME");
    if has_shadow_room && let Some(WindowBounds::Windowed(bounds)) = &mut options.window_bounds {
        bounds.size = bounds.size + size(SHADOW * 2., SHADOW * 2.);
    }
    let workspace = WorkspaceOptions {
        settings,
        settings_file,
        window_state_file,
        has_shadow_room,
        asks_in_window: false,
        manager: ManagerOptions::new(config_dir.join("rcfile.bash")),
        trash: Rc::new(|path| trash::delete(path).map_err(|error| error.to_string())),
        updater,
    };
    cx.open_window(options, |window, cx| {
        window.set_window_title("Runbook");
        let workspace = cx.new(|cx| Workspace::new(workspace, window, cx));
        let closing = workspace.downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            let _ = closing.update(cx, |workspace, _| workspace.shut_down(window));
            true
        });
        workspace
    })
}

fn window_options(state_file: &std::path::Path, cx: &App) -> WindowOptions {
    let saved = load_window_state(state_file).unwrap_or_else(|error| {
        eprintln!("Could not load the window state: {error}");
        None
    });
    let rect = |bounds: Bounds<Pixels>| {
        let round = |length: Pixels| f32::from(length).round() as i32;
        Rect {
            x: round(bounds.origin.x),
            y: round(bounds.origin.y),
            width: round(bounds.size.width),
            height: round(bounds.size.height),
        }
    };
    let displays: Vec<Rect> = cx
        .displays()
        .iter()
        .map(|display| rect(display.visible_bounds()))
        .collect();
    let primary = cx
        .primary_display()
        .map(|display| rect(display.visible_bounds()));
    let bounds = match primary.or(displays.first().copied()) {
        Some(primary) => {
            let state = restore_window_state(saved, &displays, primary);
            let size = size(px(state.width as f32), px(state.height as f32));
            match state.position {
                Some((x, y)) => Bounds::new(point(px(x as f32), px(y as f32)), size),
                None => Bounds::centered(None, size, cx),
            }
        }
        // Not known yet.
        None => {
            let whole = Rect {
                x: 0,
                y: 0,
                width: i32::MAX,
                height: i32::MAX,
            };
            let state = restore_window_state(saved, &[], whole);
            Bounds::centered(
                None,
                size(px(state.width as f32), px(state.height as f32)),
                cx,
            )
        }
    };
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some("Runbook".into()),
            ..Default::default()
        }),
        app_id: Some(APP_ID.into()),
        window_min_size: Some(size(px(MIN_SIZE.0 as f32), px(MIN_SIZE.1 as f32))),
        window_decorations: Some(WindowDecorations::Server),
        ..Default::default()
    }
}

static SIGNAL_PIPE: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_signal(_: libc::c_int) {
    // Only what is safe in a signal handler.
    // SAFETY: writes one byte that is there to a descriptor that stays open.
    unsafe { libc::write(SIGNAL_PIPE.load(Ordering::Relaxed), b"q".as_ptr().cast(), 1) };
}

/// Ends the app properly on SIGTERM, SIGINT and SIGHUP, so that edits are saved and shells ended,
/// and passes on later launches.
fn watch(lock: Option<&Lock>, sender: async_channel::Sender<Signal>) {
    if let Some(lock) = lock {
        let sender = sender.clone();
        if let Err(error) =
            lock.on_launch(move |token| _ = sender.try_send(Signal::Activate { token }))
        {
            eprintln!("Could not listen for later launches: {error}");
        }
    }
    let (mut reader, writer) = match io::pipe() {
        Ok(pipe) => pipe,
        Err(error) => return eprintln!("Could not watch for signals: {error}"),
    };
    SIGNAL_PIPE.store(
        std::os::fd::IntoRawFd::into_raw_fd(writer),
        Ordering::Relaxed,
    );
    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        // SAFETY: the handler does nothing but write to the pipe.
        unsafe {
            libc::signal(
                signal,
                on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t,
            )
        };
    }
    std::thread::spawn(move || {
        while io::Read::read_exact(&mut reader, &mut [0]).is_ok() {
            let _ = sender.try_send(Signal::Quit);
            // Without a display to end properly on, it would run on unseen, and hold the lock.
            std::thread::spawn(|| {
                std::thread::sleep(QUIT_AT_THE_LATEST);
                // SAFETY: nothing runs any more after this.
                unsafe { libc::_exit(1) }
            });
        }
    });
}
