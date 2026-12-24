//! The parts the interface is made of: buttons, tooltips, the scrollbar.

use std::cell::Cell;
use std::time::Duration;

use gpui::accesskit::Role;
use gpui::prelude::*;
use gpui::{
    Along, Animation, AnimationExt, AnyElement, App, Axis, Bounds, Context, Div, ElementId,
    FocusHandle, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point,
    ScrollHandle, SharedString, Stateful, Transformation, Window, canvas, div, fill, percentage,
    point, px, size,
};

use super::icons::{Icon, icon};
use super::reveal::reveal_on_focus;
use super::selection;
use super::theme::{
    ACC, BODY, INK, MUTED, R_CTL, R_INSET, R_MENU, RAISE, RULE, SCROLL_THUMB, T_UI, focus_ring,
    hex, mix, mono, sans, white, z,
};
use crate::types::SessionState;

/// A focus handle that lives as long as the element with this id is drawn.
pub fn handle_for(id: impl Into<ElementId>, window: &mut Window, cx: &mut App) -> FocusHandle {
    window
        .use_keyed_state(id, cx, |_, cx: &mut Context<FocusHandle>| {
            cx.focus_handle().tab_index(0).tab_stop(true)
        })
        .read(cx)
        .clone()
}

/// A bare button: focusable, activated by a click, Enter or Space. `behind` is the colour it is
/// on, for the ring around it.
pub fn button_with(id: impl Into<ElementId>, handle: &FocusHandle, behind: u32) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Button)
        .track_focus(handle)
        .cursor_default()
        .focus_visible(move |style| style.shadow(focus_ring(2., behind)))
        .on_mouse_down(MouseButton::Left, |_, _, _| selection::pressed_button())
        .child(reveal_on_focus(handle))
}

pub fn button(
    id: impl Into<ElementId>,
    behind: u32,
    window: &mut Window,
    cx: &mut App,
) -> Stateful<Div> {
    let id = id.into();
    let handle = handle_for(
        ElementId::NamedChild(id.clone().into(), "focus".into()),
        window,
        cx,
    );
    button_with(id, &handle, behind)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Plain,
    /// The one a dialog is for.
    Primary,
    /// Faded, and the same under the pointer.
    Disabled,
    PrimaryDisabled,
}

/// A labelled button of a banner or a dialog.
pub fn text_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    kind: Kind,
    handle: Option<&FocusHandle>,
    behind: u32,
    window: &mut Window,
    cx: &mut App,
) -> Stateful<Div> {
    let id = id.into();
    let base = match handle {
        Some(handle) => button_with(id, handle, behind),
        None => button(id, behind, window, cx),
    };
    let (rest, lit) = match kind {
        Kind::Plain => (white(0.08), white(0.13)),
        Kind::Disabled => (white(0.08), white(0.08)),
        Kind::Primary => (mix(ACC, 26., behind), mix(ACC, 34., behind)),
        Kind::PrimaryDisabled => (mix(ACC, 26., behind), mix(ACC, 26., behind)),
    };
    base.flex()
        .flex_none()
        .items_center()
        .h(z(30.))
        .px(z(12.))
        .rounded(z(R_CTL))
        .bg(rest)
        .hover(move |style| style.bg(lit))
        .when(
            matches!(kind, Kind::Disabled | Kind::PrimaryDisabled),
            |button| button.opacity(0.5),
        )
        .when(
            matches!(kind, Kind::Primary | Kind::PrimaryDisabled),
            |button| button.font_weight(gpui::FontWeight::MEDIUM),
        )
        .text_size(z(T_UI))
        .text_color(hex(INK))
        .child(label.into())
}

/// A button that is an icon in a square of `side` px. The icon brightens with the pointer on it.
pub fn icon_button(
    id: impl Into<ElementId>,
    shown: Icon,
    (side, glyph): (f32, f32),
    label: &'static str,
    behind: u32,
    window: &mut Window,
    cx: &mut App,
) -> Stateful<Div> {
    let id = id.into();
    let group = SharedString::from(format!("icon-{id:?}"));
    button(id, behind, window, cx)
        .group(group.clone())
        .aria_label(label)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(z(side))
        .rounded(z(if side < 28. { R_INSET } else { R_CTL }))
        .hover(|style| style.bg(white(0.07)))
        .child(
            icon(shown, glyph, hex(MUTED)).group_hover(group, |style| style.text_color(hex(INK))),
        )
}

/// What keeps tooltips away: something was pressed since the pointer last moved, or a menu is open,
/// which one would cover.
#[derive(Clone, Copy, Default)]
struct Quiet {
    pressed: bool,
    menu: bool,
}

thread_local! {
    static QUIET: Cell<Quiet> = Cell::default();
}

pub fn pointer_pressed(pressed: bool) {
    let quiet = QUIET.get();
    QUIET.set(Quiet { pressed, ..quiet });
}

pub fn menu_open(menu: bool) {
    let quiet = QUIET.get();
    QUIET.set(Quiet { menu, ..quiet });
}

struct Tooltip {
    text: SharedString,
    /// The one asked for before a press comes after it.
    too_late: bool,
}

impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        if self.too_late || QUIET.get().menu {
            return div();
        }
        // Clear of the pointer it opens at.
        div().pt(z(14.)).pl(z(4.)).child(
            div()
                .max_w(z(420.))
                .px(z(8.))
                .py(z(3.))
                .rounded(z(R_INSET))
                .border(z(1.))
                .border_color(hex(RULE))
                .bg(hex(RAISE))
                .font_family(sans())
                .text_size(z(12.))
                .line_height(z(18.))
                .text_color(hex(BODY))
                .child(self.text.clone()),
        )
    }
}

pub trait WithTooltip: StatefulInteractiveElement + Sized {
    fn title(self, text: impl Into<SharedString>) -> Self {
        let text = text.into();
        self.tooltip(move |_, cx| {
            let tooltip = Tooltip {
                text: text.clone(),
                too_late: QUIET.get().pressed,
            };
            cx.new(|_| tooltip).into()
        })
    }
}

impl WithTooltip for Stateful<Div> {}

/// The keys of a shortcut, as in a menu or the search field.
pub fn keycap(text: impl Into<SharedString>) -> Div {
    div()
        .flex_none()
        .font_family(mono())
        .text_size(z(11.))
        .text_color(hex(MUTED))
        .child(text.into())
}

/// Grey for no session yet, green for ready, amber for busy, red for ended. A session that is
/// still starting can't run anything yet, so it shows as busy.
pub fn session_look(state: Option<SessionState>) -> (u32, &'static str) {
    use super::theme::{BUSY, DEAD, IDLE, OK};
    match state {
        None => (IDLE, "No session yet"),
        Some(SessionState::Starting) => (BUSY, "Shell starting"),
        Some(SessionState::Ready) => (OK, "Shell ready"),
        Some(SessionState::Busy) => (BUSY, "Shell busy"),
        Some(SessionState::Dead) => (DEAD, "Shell ended"),
    }
}

pub fn session_dot(id: impl Into<ElementId>, state: Option<SessionState>) -> Stateful<Div> {
    let (colour, label) = session_look(state);
    div()
        .id(id)
        .role(Role::Image)
        .aria_label(label)
        .flex_none()
        .size(z(7.))
        .rounded_full()
        .bg(hex(colour))
        .title(label)
}

/// The spinner of a running cell. Still when the desktop asks for less motion.
pub fn spinner(id: impl Into<ElementId>, colour: u32, cx: &App) -> AnyElement {
    let shown = icon(Icon::Spinner, 14., hex(colour));
    if cx.reduce_motion() {
        return shown.into_any_element();
    }
    shown
        .with_animation(
            id,
            Animation::new(Duration::from_millis(900)).repeat(),
            |shown, turn| shown.with_transformation(Transformation::rotate(percentage(turn))),
        )
        .into_any_element()
}

/// How wide a scrollbar is. It takes that much from what it scrolls.
const SCROLLBAR: f32 = 11.;

/// The room for a scroll area's scrollbar: none until it has something to scroll.
pub fn scrollbar_room(scroll: &ScrollHandle) -> Pixels {
    if scroll.max_offset().y > px(0.5) {
        z(SCROLLBAR)
    } else {
        px(0.)
    }
}

/// The scrollbar at the right of a scroll area. Put after it, in the same `relative` box; `room`
/// is what `scrollbar_room` gave for this frame.
pub fn scrollbar(
    id: &'static str,
    scroll: &ScrollHandle,
    room: Pixels,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let known = scroll.clone();
    let bar = bar(id.into(), scroll, Axis::Vertical, window, cx)
        .absolute()
        .top_0()
        .bottom_0()
        .right_0()
        .w(z(SCROLLBAR));
    div().absolute().inset_0().child(bar).child(
        canvas(
            |_, _, _| {},
            move |_, (), window, _| {
                if scrollbar_room(&known) != room {
                    window.refresh();
                }
            },
        )
        .absolute()
        .size_0(),
    )
}

/// Lines that may be wider than their box, which then has a scrollbar under them.
#[derive(IntoElement)]
pub struct ScrollX {
    id: ElementId,
    content: Div,
}

impl ScrollX {
    pub fn new(id: impl Into<ElementId>, content: Div) -> Self {
        let id = id.into();
        Self { id, content }
    }
}

impl RenderOnce for ScrollX {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let scroll = window
            .use_keyed_state(self.id.clone(), cx, |_, _| ScrollHandle::new())
            .read(cx)
            .clone();
        let bar_id = ElementId::NamedChild(self.id.clone().into(), "bar".into());
        let overflows = scroll.max_offset().x > px(0.5);
        let known = scroll.clone();
        div()
            .flex()
            .flex_col()
            .child(
                self.content
                    .id(self.id)
                    .overflow_x_scroll()
                    .track_scroll(&scroll),
            )
            .children(overflows.then(|| {
                bar(bar_id, &scroll, Axis::Horizontal, window, cx)
                    .w_full()
                    .h(z(SCROLLBAR))
            }))
            .child(
                canvas(
                    |_, _, _| {},
                    move |_, (), window, _| {
                        if (known.max_offset().x > px(0.5)) != overflows {
                            window.refresh();
                        }
                    },
                )
                .absolute()
                .size_0(),
            )
    }
}

fn bar(
    id: ElementId,
    scroll: &ScrollHandle,
    axis: Axis,
    window: &mut Window,
    cx: &mut App,
) -> gpui::Canvas<()> {
    let grabbed = window.use_keyed_state(id, cx, |_, _| None::<Pixels>);
    let scroll = scroll.clone();
    let thumb_of = move |area: Bounds<Pixels>, scroll: &ScrollHandle| {
        let hidden = scroll.max_offset().along(axis);
        if hidden <= px(0.5) {
            return None;
        }
        let track = area.size.along(axis);
        let seen = scroll.bounds().size.along(axis);
        let length = (track * (seen / (hidden + seen))).max(z(28.));
        let part = (-scroll.offset().along(axis) / hidden).clamp(0., 1.);
        let start = area.origin.along(axis) + (track - length) * part;
        Some(Bounds::new(
            area.origin.apply_along(axis, |_| start),
            area.size.apply_along(axis, |_| length),
        ))
    };
    canvas(
        |_, _, _| {},
        move |area, (), window, cx| {
            let Some(thumb) = thumb_of(area, &scroll) else {
                return;
            };
            let shown = Bounds::new(
                thumb.origin + point(z(2.), z(2.)),
                size(thumb.size.width - z(4.), thumb.size.height - z(4.)),
            );
            window.paint_quad(fill(shown, hex(SCROLL_THUMB)).corner_radii(z(4.)));
            let drag_to = {
                let scroll = scroll.clone();
                move |at: Point<Pixels>, grabbed: Pixels, window: &mut Window| {
                    let room = (area.size.along(axis) - thumb.size.along(axis)).max(px(1.));
                    let start = at.along(axis) - grabbed - area.origin.along(axis);
                    let part = (start / room).clamp(0., 1.);
                    let offset = -scroll.max_offset().along(axis) * part;
                    scroll.set_offset(scroll.offset().apply_along(axis, |_| offset));
                    window.refresh();
                }
            };
            let (state, start) = (grabbed.clone(), drag_to.clone());
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if phase.capture()
                    && event.button == MouseButton::Left
                    && area.contains(&event.position)
                {
                    let grab = if thumb.contains(&event.position) {
                        (event.position - thumb.origin).along(axis)
                    } else {
                        thumb.size.along(axis) / 2.
                    };
                    state.update(cx, |state, _| *state = Some(grab));
                    start(event.position, grab, window);
                    cx.stop_propagation();
                }
            });
            if let Some(grab) = *grabbed.read(cx) {
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, _| {
                    if phase.capture() {
                        drag_to(event.position, grab, window);
                    }
                });
                let state = grabbed.clone();
                window.on_mouse_event(move |_: &MouseUpEvent, phase, window, cx| {
                    if phase.capture() {
                        state.update(cx, |state, _| *state = None);
                        window.refresh();
                    }
                });
            }
        },
    )
}

/// A box about something that happened, tinted with its colour.
pub fn banner(colour: u32, edge: f32, tint: f32, behind: u32) -> Div {
    div()
        .rounded(z(R_MENU))
        .border(z(1.))
        .border_color(mix(colour, edge, behind))
        .bg(mix(colour, tint, behind))
        .text_size(z(14.))
        .line_height(z(22.))
        .text_color(hex(BODY))
}
