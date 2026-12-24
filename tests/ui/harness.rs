//! Runs the whole window without a display: real files, real shells, drawn off screen.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AppContext, FileDropEvent, HeadlessAppContext, KeyUpEvent, Keystroke, Modifiers, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput, WindowHandle, point, px, size,
};
use runbook::drag::{Contents, Event};
use runbook::shell::manager::ManagerOptions;
use runbook::types::{Settings, UpdateState};
use runbook::ui::icons::Assets;
use runbook::ui::theme::{load_fonts, set_zoom};
use runbook::ui::workspace::{Workspace, WorkspaceOptions};
use runbook::updater::Updater;

pub struct Ui {
    pub cx: HeadlessAppContext,
    pub window: WindowHandle<Workspace>,
    pub root: PathBuf,
}

impl Ui {
    /// A window on a folder with these runbooks, by file name.
    pub fn new(files: &[(&str, &str)]) -> Self {
        Self::sized(files, 1200., 800.)
    }

    pub fn sized(files: &[(&str, &str)], width: f32, height: f32) -> Self {
        Self::with_updates(files, (width, height), None)
    }

    pub fn with_updates(
        files: &[(&str, &str)],
        (width, height): (f32, f32),
        updates: Option<(Arc<Updater>, async_channel::Receiver<UpdateState>)>,
    ) -> Self {
        let root = std::env::temp_dir().join(format!("runbook-ui-{}", runbook::types::new_id()));
        let dir = root.join("Runbooks");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(root.join("trash")).unwrap();
        std::fs::write(root.join(".bashrc"), "PS1='$ '\n").unwrap();
        for (name, text) in files {
            std::fs::write(dir.join(name), text).unwrap();
        }
        let mut manager = ManagerOptions::new(root.join("rcfile.bash"));
        manager
            .env
            .insert("HOME".into(), root.to_string_lossy().into_owned());
        manager.cwd = root.clone();
        manager.shell = "/bin/bash".into();
        let trash = root.join("trash");
        let options = WorkspaceOptions {
            settings: Settings {
                runbooks_dir: dir,
                check_for_updates: true,
            },
            settings_file: root.join("settings.json"),
            window_state_file: root.join("window-state.json"),
            has_shadow_room: false,
            asks_in_window: true,
            manager,
            trash: Rc::new(move |path: &Path| {
                std::fs::rename(path, trash.join(path.file_name().unwrap()))
                    .map_err(|error| error.to_string())
            }),
            updater: updates,
        };
        let text = Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("IBM Plex Sans"));
        let mut cx = HeadlessAppContext::with_platform(text, Arc::new(Assets), || {
            gpui_platform::current_headless_renderer()
        });
        cx.allow_parking();
        cx.update(|cx| load_fonts(cx));
        set_zoom(1.);
        let window = cx
            .open_window(size(px(width), px(height)), |window, cx| {
                cx.new(|cx| Workspace::new(options, window, cx))
            })
            .unwrap();
        let mut ui = Self { cx, window, root };
        ui.settle();
        ui
    }

    pub fn dir(&self) -> PathBuf {
        self.root.join("Runbooks")
    }

    pub fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir().join(name)).unwrap()
    }

    /// The text of a cell's output.
    pub fn output(&mut self, cell_id: &str) -> String {
        let view = self.view();
        self.cx.update(|cx| view.read(cx).output_text(cell_id, cx))
    }

    pub fn is_running(&mut self, cell_id: &str) -> bool {
        let view = self.view();
        self.cx.update(|cx| view.read(cx).is_running(cell_id))
    }

    pub fn with<R>(
        &mut self,
        act: impl FnOnce(&mut Workspace, &mut gpui::Context<Workspace>) -> R,
    ) -> R {
        let view = self.view();
        let result = self.cx.update(|cx| view.update(cx, act));
        self.settle();
        result
    }

    pub fn question(&mut self) -> String {
        self.with(|workspace, _| workspace.question().unwrap_or_default().to_owned())
    }

    pub fn shows_session_end(&mut self) -> bool {
        let view = self.view();
        self.cx.update(|cx| view.read(cx).session_end().is_some())
    }

    /// What closing the window does.
    pub fn close(&mut self) {
        let view = self.view();
        self.cx
            .update_window(self.window.into(), |_, window, cx| {
                view.update(cx, |workspace, _| workspace.shut_down(window));
            })
            .unwrap();
    }

    fn view(&mut self) -> gpui::Entity<Workspace> {
        self.cx
            .update_window(self.window.into(), |view, _, _| {
                view.downcast::<Workspace>().unwrap()
            })
            .unwrap()
    }

    /// Lets what is due happen, and draws.
    pub fn settle(&mut self) {
        for _ in 0..3 {
            self.cx.run_until_parked();
            self.cx
                .update_window(self.window.into(), |_, window, cx| {
                    window.draw(cx).clear(cx)
                })
                .unwrap();
        }
    }

    /// Lets time pass for the app's timers.
    pub fn wait(&mut self, time: Duration) {
        self.cx.advance_clock(time);
        self.settle();
    }

    /// Waits for a shell, which runs in real time.
    pub fn until(&mut self, what: &str, mut done: impl FnMut(&mut Self) -> bool) {
        let start = Instant::now();
        while !done(self) {
            assert!(
                start.elapsed() < Duration::from_secs(15),
                "gave up waiting for {what}"
            );
            std::thread::sleep(Duration::from_millis(10));
            self.wait(Duration::from_millis(20));
        }
    }

    pub fn press(&mut self, keys: &'static str) {
        for key in keys.split(' ') {
            let stroke = Keystroke::parse(key).unwrap();
            self.cx
                .update_window(self.window.into(), |_, window, cx| {
                    window.dispatch_keystroke(stroke.clone(), cx);
                })
                .unwrap();
            self.settle();
            self.send(PlatformInput::KeyUp(KeyUpEvent { keystroke: stroke }));
        }
    }

    pub fn type_text(&mut self, text: &str) {
        for typed in text.chars() {
            let key = if typed == ' ' {
                "space".to_owned()
            } else {
                typed.to_lowercase().to_string()
            };
            let stroke = Keystroke {
                modifiers: Modifiers {
                    shift: typed.is_uppercase(),
                    ..Default::default()
                },
                key,
                key_char: Some(typed.to_string()),
            };
            self.cx
                .update_window(self.window.into(), |_, window, cx| {
                    window.dispatch_keystroke(stroke, cx)
                })
                .unwrap();
        }
        self.settle();
    }

    pub fn point_at(&mut self, x: f32, y: f32) {
        self.send(PlatformInput::MouseMove(MouseMoveEvent {
            position: point(px(x), px(y)),
            ..Default::default()
        }));
    }

    pub fn click(&mut self, x: f32, y: f32) {
        self.click_with(MouseButton::Left, x, y);
    }

    pub fn click_with(&mut self, button: MouseButton, x: f32, y: f32) {
        self.point_at(x, y);
        let position = point(px(x), px(y));
        self.send(PlatformInput::MouseDown(MouseDownEvent {
            button,
            position,
            click_count: 1,
            ..Default::default()
        }));
        self.send(PlatformInput::MouseUp(MouseUpEvent {
            button,
            position,
            click_count: 1,
            ..Default::default()
        }));
    }

    /// Presses at one place, moves to another with the button held, and lets go there.
    pub fn drag(&mut self, from: (f32, f32), to: (f32, f32), modifiers: Modifiers) {
        self.hold(from, to, modifiers);
        self.send(PlatformInput::MouseUp(MouseUpEvent {
            button: MouseButton::Left,
            position: point(px(to.0), px(to.1)),
            click_count: 1,
            modifiers,
        }));
    }

    /// The same, without letting go.
    pub fn hold(&mut self, from: (f32, f32), to: (f32, f32), modifiers: Modifiers) {
        self.point_at(from.0, from.1);
        self.send(PlatformInput::MouseDown(MouseDownEvent {
            button: MouseButton::Left,
            position: point(px(from.0), px(from.1)),
            click_count: 1,
            ..Default::default()
        }));
        for part in [0.3, 0.6, 1.] {
            let at = |from: f32, to: f32| px(from + (to - from) * part);
            self.send(PlatformInput::MouseMove(MouseMoveEvent {
                position: point(at(from.0, to.0), at(from.1, to.1)),
                pressed_button: Some(MouseButton::Left),
                modifiers,
            }));
        }
    }

    pub fn drop_files(&mut self, files: Vec<PathBuf>, (x, y): (f32, f32)) {
        let position = point(px(x), px(y));
        let paths = gpui::ExternalPaths(files.into());
        for event in [
            FileDropEvent::Entered { position, paths },
            FileDropEvent::Pending { position },
            FileDropEvent::Submit { position },
        ] {
            self.send(PlatformInput::FileDrop(event));
        }
    }

    /// Text from another application, let go here.
    pub fn drop_text(&mut self, text: &str, (x, y): (f32, f32)) {
        let at = point(px(x), px(y));
        let what = Contents::Text(text.to_owned());
        for event in [
            Event::Entered { at, what },
            Event::Moved(at),
            Event::Dropped { copies: true },
        ] {
            self.cx
                .update_window(self.window.into(), |_, window, cx| {
                    runbook::drag::handle(event, window, cx);
                })
                .unwrap();
            self.settle();
        }
    }

    pub fn clipboard(&mut self) -> String {
        let item = self.cx.update(|cx| cx.read_from_clipboard());
        item.and_then(|item| item.text()).unwrap_or_default()
    }

    fn send(&mut self, event: PlatformInput) {
        self.cx
            .update_window(self.window.into(), |_, window, cx| {
                window.dispatch_event(event, cx)
            })
            .unwrap();
        self.settle();
    }

    /// Saves what the window shows to `$RUNBOOK_SHOTS`, when that is set.
    pub fn shot(&mut self, name: &str) {
        let Some(dir) = std::env::var_os("RUNBOOK_SHOTS") else {
            return;
        };
        self.settle();
        let image = self.cx.capture_screenshot(self.window.into()).unwrap();
        image
            .save(PathBuf::from(dir).join(format!("{name}.png")))
            .unwrap();
    }
}

impl Drop for Ui {
    fn drop(&mut self) {
        self.close();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
