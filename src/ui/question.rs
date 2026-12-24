//! A question in a window of its own, in front of the app's, which can't be used until it is
//! answered.

use gpui::accesskit::Role;
use gpui::prelude::*;
use gpui::{
    App, Bounds, Context, Decorations, FocusHandle, KeyDownEvent, Pixels, Task, TitlebarOptions,
    Window, WindowBounds, WindowDecorations, WindowHandle, WindowKind, WindowOptions, div, point,
    px, size,
};

use super::text::{Span, Style, TextLayout, words};
use super::theme::{BLOCK, INK, PAGE, T_UI, hex, sans, sans_font, white, z};
use super::titlebar::{CORNER, SHADOW};
use super::widgets::{Kind, text_button};
use super::workspace::Workspace;
use crate::app::APP_ID;

const WIDTH: f32 = 440.;
const SIDE: f32 = 28.;
const LINE: f32 = 22.;

pub struct Question {
    message: String,
    /// "Cancel" and "OK".
    buttons: [FocusHandle; 2],
    asker: WindowHandle<Workspace>,
    answered: bool,
}

/// Opens the question in front of `window`.
pub fn ask(
    message: String,
    window: &Window,
    cx: &mut App,
) -> Option<Task<gpui::Result<WindowHandle<Question>>>> {
    let asker = window.window_handle().downcast::<Workspace>()?;
    let style = Style::new(sans_font(400.), z(14.), hex(INK));
    let text: Pixels = message
        .split('\n')
        .map(|line| {
            let spans = [Span {
                len: line.len(),
                style: style.clone(),
            }];
            let wrap = Some(z(WIDTH - SIDE * 2.));
            TextLayout::new(line, &spans, &style, z(LINE), wrap, window).height()
        })
        .fold(px(0.), |all, height| all + height);
    let mut room = size(z(WIDTH), text + z(24. + 20. + 30. + 20.));
    if matches!(window.window_decorations(), Decorations::Client { .. }) {
        room = room + size(SHADOW * 2., SHADOW * 2.);
    }
    let behind = window.bounds();
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            behind.center() - point(room.width / 2., room.height / 2.),
            room,
        ))),
        titlebar: Some(TitlebarOptions {
            title: Some("Runbook".into()),
            ..Default::default()
        }),
        kind: WindowKind::Dialog,
        is_resizable: false,
        is_minimizable: false,
        app_id: Some(APP_ID.into()),
        window_decorations: Some(WindowDecorations::Server),
        ..Default::default()
    };
    Some(cx.open_window(options, move |window, cx| {
        window.set_window_title("Runbook");
        let question = cx.new(|cx| {
            let buttons = [0, 1].map(|_| cx.focus_handle().tab_index(0).tab_stop(true));
            window.focus(&buttons[1], cx);
            Question {
                message,
                buttons,
                asker,
                answered: false,
            }
        });
        let closing = question.downgrade();
        window.on_window_should_close(cx, move |_, cx| {
            let _ = closing.update(cx, |question, cx| question.tell(false, cx));
            true
        });
        question
    }))
}

impl Question {
    fn answer(&mut self, yes: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.tell(yes, cx);
        window.remove_window();
    }

    /// Once this window is gone, as the app's can't be used before.
    fn tell(&mut self, yes: bool, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.answered, true) {
            return;
        }
        let window = self.asker;
        cx.spawn(async move |_, cx| {
            let _ = window.update(cx, |asker, window, cx| {
                window.activate_window();
                asker.answer(yes, window, cx);
            });
        })
        .detach();
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => self.answer(false, window, cx),
            "tab" | "left" | "right" => {
                let other = usize::from(!self.buttons[1].is_focused(window));
                window.focus(&self.buttons[other].clone(), cx);
            }
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
    }
}

impl Render for Question {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let framed = matches!(window.window_decorations(), Decorations::Client { .. });
        let corner = if framed { CORNER } else { px(0.) };
        window.set_client_inset(if framed { SHADOW } else { px(0.) });
        window.set_client_corner_radii(gpui::Corners::all(corner));
        let [no, yes] = &self.buttons;
        let lines = self.message.split('\n').enumerate().map(|(at, line)| {
            div().min_h(z(LINE)).child(words(
                ("line", at),
                line.to_owned(),
                sans_font(400.),
                (14., LINE),
                hex(INK),
            ))
        });
        let buttons = div()
            .flex()
            .justify_end()
            .gap(z(8.))
            .child(
                text_button("no", "Cancel", Kind::Plain, Some(no), BLOCK, window, cx)
                    .on_click(cx.listener(|this, _, window, cx| this.answer(false, window, cx))),
            )
            .child(
                text_button("yes", "OK", Kind::Primary, Some(yes), BLOCK, window, cx)
                    .on_click(cx.listener(|this, _, window, cx| this.answer(true, window, cx))),
            );
        div()
            .id("question")
            .role(Role::AlertDialog)
            .aria_label(self.message.clone())
            .size_full()
            .when(framed, |frame| frame.p(SHADOW))
            .on_key_down(cx.listener(Self::on_key))
            .child(
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .justify_between()
                    .px(z(SIDE))
                    .pt(z(24.))
                    .pb(z(20.))
                    .rounded(corner)
                    .bg(hex(if framed { BLOCK } else { PAGE }))
                    .when(framed, |card| {
                        card.shadow(vec![
                            gpui::BoxShadow::new(px(0.), px(2.), gpui::black().opacity(0.45))
                                .blur_radius(px(10.)),
                            gpui::BoxShadow::new(px(0.), px(0.), white(0.12)).spread_radius(px(1.)),
                        ])
                    })
                    .font_family(sans())
                    .text_size(z(T_UI))
                    .line_height(z(20.))
                    .text_color(hex(INK))
                    .child(div().children(lines))
                    .child(buttons),
            )
    }
}
