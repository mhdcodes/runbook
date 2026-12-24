//! The window around the page. Where the desktop draws no frame of its own (GNOME on Wayland),
//! the app draws one: a title bar, rounded corners, a shadow, and edges to resize by.

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, ClipboardItem, Context, CursorStyle, Decorations, Div, ExternalPaths,
    FileDropEvent, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    PlatformInput, Point, ResizeEdge, ScrollHandle, Size, Window, WindowControlArea, canvas, div,
    point, px,
};

use super::editor;
use super::icons::{Icon, icon};
use super::selection;
use super::text::{Style, plain};
use super::theme::{
    BODY, FAINT, INK, MUTED, PAGE, RULE_SOFT, SIDE, T_UI, hex, sans, sans_font, white, z, zoom,
};
use super::widgets;
use super::workspace::Workspace;
use crate::drag;

/// Around the window, for its shadow; the edges are dragged from here.
pub const SHADOW: Pixels = px(12.);
pub const CORNER: Pixels = px(12.);
const TITLE_BAR: Pixels = px(36.);

/// Below this width the layout is tighter.
const NARROW: f32 = 1000.;

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        widgets::menu_open(self.sidebar.menu.is_some() || self.page.menu.is_some());
        let decorations = window.window_decorations();
        let framed = matches!(decorations, Decorations::Client { .. }) && !window.is_fullscreen();
        let tiling = match decorations {
            Decorations::Client { tiling } if framed => tiling,
            _ => gpui::Tiling::tiled(),
        };
        let corner = |square: bool| if square { px(0.) } else { CORNER };
        self.corners = gpui::Corners {
            top_left: corner(tiling.top || tiling.left),
            top_right: corner(tiling.top || tiling.right),
            bottom_left: corner(tiling.bottom || tiling.left),
            bottom_right: corner(tiling.bottom || tiling.right),
        };
        window.set_client_inset(if framed { SHADOW } else { px(0.) });
        window.set_client_corner_radii(self.corners);

        // The size asked for when the window opened is the app's, and the shadow is around it.
        if framed && !std::mem::replace(&mut self.has_grown, true) && !tiling.is_tiled() {
            let grown = window.viewport_size() + gpui::size(SHADOW * 2., SHADOW * 2.);
            window.on_next_frame(move |window, _| window.resize(grown));
        }

        let mut width = window.viewport_size().width;
        for tiled in [tiling.left, tiling.right] {
            if !tiled {
                width -= SHADOW;
            }
        }
        let narrow = f32::from(width) / zoom() < NARROW;
        let dialogs = self.dialogs(window, cx);
        let content = div()
            .relative()
            .flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(self.sidebar(narrow, window, cx))
            .child(self.main_area(narrow, window, cx))
            .children(dialogs);
        let corners = self.corners;
        let title_bar = framed.then(|| self.title_bar(window, cx));

        let app = div()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(hex(PAGE))
            .font_family(sans())
            .text_size(z(T_UI))
            .line_height(z(20.))
            .text_color(hex(INK))
            .map(|app| rounded(app, corners))
            .children(title_bar)
            .child(content);

        div()
            .id("window")
            .size_full()
            .track_focus(&self.root_focus)
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.on_key_first(event, window, cx);
            }))
            .on_key_down(
                cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    this.on_key(event, window, cx)
                }),
            )
            .capture_any_mouse_down(cx.listener(|this, _, _, _| this.on_any_press()))
            .child(selecting(&self.page_scroll))
            .when(framed, |frame| {
                frame
                    .when(!tiling.top, |frame| frame.pt(SHADOW))
                    .when(!tiling.bottom, |frame| frame.pb(SHADOW))
                    .when(!tiling.left, |frame| frame.pl(SHADOW))
                    .when(!tiling.right, |frame| frame.pr(SHADOW))
                    .children(edges(tiling, window.viewport_size()))
            })
            .child(
                rounded(div().size_full(), corners)
                    .when(framed && !tiling.is_tiled(), |frame| {
                        frame.shadow(vec![
                            gpui::BoxShadow::new(px(0.), px(2.), gpui::black().opacity(0.45))
                                .blur_radius(px(10.)),
                            gpui::BoxShadow::new(px(0.), px(0.), white(0.12)).spread_radius(px(1.)),
                        ])
                    })
                    .child(app),
            )
            .children(self.row_menu(cx))
            .child(dragged())
    }
}

/// What is dragged, over everything else.
fn dragged() -> impl IntoElement {
    canvas(
        |_, _, _| {},
        |_, (), window, _| {
            for image in drag::old_images() {
                let _ = window.drop_image(image);
            }
            let Some((image, area)) = drag::picture() else {
                return;
            };
            let area = area + window.mouse_position();
            let _ = window.paint_image(area, area, gpui::Corners::default(), image, 0, false);
        },
    )
    .absolute()
    .size_0()
}

/// Selecting the text on the page: put before all of it.
fn selecting(page: &ScrollHandle) -> impl IntoElement {
    let page = page.clone();
    canvas(
        |_, _, _| {},
        move |_, (), window, cx| {
            selection::begin_frame();
            if !cx.has_active_drag() {
                drag::is_gone();
            }
            if editor::is_dragging_text() {
                window.set_window_cursor_style(CursorStyle::ClosedHand);
            }
            window.on_mouse_event(|event: &MouseDownEvent, phase, window, cx| {
                widgets::pointer_pressed(true);
                if event.button != MouseButton::Left {
                    return;
                }
                let extend = event.modifiers.shift;
                if phase.capture() {
                    drag::press(true);
                    // One that ended before GPUI knew what it was.
                    if cx.has_active_drag() {
                        cx.stop_active_drag(window);
                    }
                    selection::release();
                    let stays =
                        extend || selection::press_selected(event.position, event.click_count);
                    if !stays && selection::clear() {
                        window.refresh();
                    }
                } else {
                    selection::press(event.position, event.click_count, extend);
                    window.refresh();
                }
            });
            // Another application's drag, that GPUI has in the wrong place.
            let misplaced = |at: Point<Pixels>, window: &Window, cx: &App| {
                let comes = cx.has_active_drag() && !editor::is_dragging_text();
                comes.then(|| drag::corrected(at, window)).flatten()
            };
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                widgets::pointer_pressed(false);
                if phase.capture()
                    && let Some(at) = misplaced(event.position, window, cx)
                {
                    cx.stop_propagation();
                    window.defer(cx, move |window, cx| {
                        window.dispatch_event(drag::pressed_move(at), cx);
                    });
                    return;
                }
                if phase.capture() {
                    if event.pressed_button == Some(MouseButton::Left)
                        && !cx.has_active_drag()
                        && !editor::is_dragging_text()
                        && drag::comes_unannounced()
                    {
                        drag::comes();
                        let paths = ExternalPaths::default();
                        let position = event.position;
                        let entered = FileDropEvent::Entered { position, paths };
                        window.defer(cx, move |window, cx| {
                            window.dispatch_event(PlatformInput::FileDrop(entered), cx);
                        });
                    }
                    if cx.has_active_drag() && !editor::is_dragging_text() {
                        drag::comes();
                    }
                    // After typing, GPUI takes nothing for hovered until the pointer moves, and
                    // doesn't count what is dragged in: it would drop on nothing.
                    if cx.has_active_drag() && window.last_input_was_keyboard() {
                        let moved = PlatformInput::MouseMove(event.clone());
                        window.defer(cx, move |window, cx| {
                            window.dispatch_event(moved, cx);
                        });
                    }
                    if let Some((from, grab)) = selection::dragged_out(event.position)
                        && let Some((text, payload, picture)) = drag::grabbed(grab, from, window)
                    {
                        editor::drag_from_page(text, payload, picture);
                        window.refresh();
                    }
                    let inside = Bounds::new(Point::default(), window.viewport_size());
                    if editor::is_dragging_text() {
                        window.refresh();
                    }
                    if editor::is_dragging_text() && !inside.contains(&event.position) {
                        drag::leave_window();
                    }
                }
                if phase.capture() && selection::drag(event.position) {
                    window.refresh();
                }
            });
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                if phase.capture()
                    && let Some(position) = misplaced(event.position, window, cx)
                {
                    // This ends GPUI's drag, so there it starts again.
                    cx.stop_propagation();
                    window.defer(cx, move |window, cx| {
                        let paths = ExternalPaths::default();
                        for event in [
                            FileDropEvent::Entered { position, paths },
                            FileDropEvent::Submit { position },
                        ] {
                            window.dispatch_event(PlatformInput::FileDrop(event), cx);
                        }
                    });
                    return;
                }
                if phase.capture() {
                    drag::press(false);
                }
                // Not let go over an editor.
                if phase.bubble() {
                    drag::stop();
                }
                if phase.bubble() && editor::cancel_drag() {
                    window.refresh();
                }
                if phase.capture() && event.button == MouseButton::Left {
                    if selection::release() {
                        window.refresh();
                    }
                    if let Some(text) = selection::text() {
                        cx.write_to_primary(ClipboardItem::new_string(text));
                    }
                }
            });
            // Selecting past the top or bottom scrolls the page.
            let Some(pointer) = selection::dragged_to().filter(|_| !selection::in_dialog()) else {
                return;
            };
            let area = page.bounds();
            let past =
                (pointer.y - area.bottom()).max(px(0.)) + (pointer.y - area.top()).min(px(0.));
            let offset = page.offset();
            let y = (offset.y - past / 4.).clamp(-page.max_offset().y, px(0.));
            if y != offset.y {
                page.set_offset(point(offset.x, y));
                window.on_next_frame(move |window, _| {
                    selection::drag(pointer);
                    window.refresh();
                });
            }
        },
    )
    .absolute()
    .size_0()
}

fn rounded(frame: Div, corners: gpui::Corners<Pixels>) -> Div {
    frame
        .rounded_tl(corners.top_left)
        .rounded_tr(corners.top_right)
        .rounded_bl(corners.bottom_left)
        .rounded_br(corners.bottom_right)
}

/// The strips along the window's edges that resize it.
fn edges(tiling: gpui::Tiling, size: Size<Pixels>) -> Vec<AnyElement> {
    let edge_at = move |at: Point<Pixels>| {
        // A corner is easier to hit than it is wide.
        let near = SHADOW * 2.;
        let (left, right) = (at.x < near, at.x > size.width - near);
        let (top, bottom) = (at.y < near, at.y > size.height - near);
        match (top, bottom, left, right) {
            (true, _, true, _) => ResizeEdge::TopLeft,
            (true, _, _, true) => ResizeEdge::TopRight,
            (_, true, true, _) => ResizeEdge::BottomLeft,
            (_, true, _, true) => ResizeEdge::BottomRight,
            (true, ..) => ResizeEdge::Top,
            (_, true, ..) => ResizeEdge::Bottom,
            (_, _, true, _) => ResizeEdge::Left,
            _ => ResizeEdge::Right,
        }
    };
    let corner = SHADOW * 2.;
    let strip = |id: &'static str, cursor: CursorStyle| {
        div().id(id).absolute().cursor(cursor).on_mouse_down(
            MouseButton::Left,
            move |event: &MouseDownEvent, window, cx| {
                window.start_window_resize(edge_at(event.position));
                cx.stop_propagation();
            },
        )
    };
    let (vertical, horizontal) = (CursorStyle::ResizeUpDown, CursorStyle::ResizeLeftRight);
    let (falling, rising) = (
        CursorStyle::ResizeUpLeftDownRight,
        CursorStyle::ResizeUpRightDownLeft,
    );
    let mut strips = Vec::new();
    if !tiling.top {
        strips.push(
            strip("top", vertical)
                .top_0()
                .left(corner)
                .right(corner)
                .h(SHADOW),
        );
    }
    if !tiling.bottom {
        strips.push(
            strip("bottom", vertical)
                .bottom_0()
                .left(corner)
                .right(corner)
                .h(SHADOW),
        );
    }
    if !tiling.left {
        strips.push(
            strip("left", horizontal)
                .left_0()
                .top(corner)
                .bottom(corner)
                .w(SHADOW),
        );
    }
    if !tiling.right {
        strips.push(
            strip("right", horizontal)
                .right_0()
                .top(corner)
                .bottom(corner)
                .w(SHADOW),
        );
    }
    if !(tiling.top || tiling.left) {
        strips.push(strip("top-left", falling).top_0().left_0().size(corner));
    }
    if !(tiling.bottom || tiling.right) {
        strips.push(
            strip("bottom-right", falling)
                .bottom_0()
                .right_0()
                .size(corner),
        );
    }
    if !(tiling.top || tiling.right) {
        strips.push(strip("top-right", rising).top_0().right_0().size(corner));
    }
    if !(tiling.bottom || tiling.left) {
        strips.push(
            strip("bottom-left", rising)
                .bottom_0()
                .left_0()
                .size(corner),
        );
    }
    strips
        .into_iter()
        .map(IntoElement::into_any_element)
        .collect()
}

impl Workspace {
    fn title_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let controls = window.window_controls();
        let active = window.is_window_active();
        let control = |id: &'static str, shown: Icon, area: WindowControlArea| {
            div()
                .id(id)
                .group(id)
                .window_control_area(area)
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .size(px(24.))
                .rounded_full()
                .bg(white(0.08))
                .hover(|style| style.bg(white(0.15)))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    icon(shown, 16. / zoom(), hex(if active { BODY } else { FAINT }))
                        .group_hover(id, |style| style.text_color(hex(INK))),
                )
        };
        div()
            .id("title-bar")
            .window_control_area(WindowControlArea::Drag)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .w_full()
            .h(TITLE_BAR)
            .rounded_tl(self.corners.top_left)
            .rounded_tr(self.corners.top_right)
            .bg(hex(SIDE))
            .border_b(px(1.))
            .border_color(hex(RULE_SOFT))
            .child(plain(
                "name",
                "Runbook",
                Style::new(
                    sans_font(600.),
                    px(13.),
                    hex(if active { BODY } else { MUTED }),
                ),
                20. / zoom(),
            ))
            .on_mouse_down(MouseButton::Left, |event: &MouseDownEvent, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
                if event.click_count == 2 {
                    window.zoom_window()
                } else {
                    window.start_window_move()
                }
            })
            .on_mouse_down(
                MouseButton::Right,
                move |event: &MouseDownEvent, window, _| {
                    if controls.window_menu {
                        window.show_window_menu(point(event.position.x, event.position.y));
                    }
                },
            )
            .child(
                div()
                    .absolute()
                    .right(px(8.))
                    .flex()
                    .gap(px(8.))
                    .when(controls.minimize, |row| {
                        row.child(
                            control("minimise", Icon::Minimise, WindowControlArea::Min)
                                .on_click(|_, window, _| window.minimize_window()),
                        )
                    })
                    .when(controls.maximize, |row| {
                        let shown = if window.is_maximized() {
                            Icon::Restore
                        } else {
                            Icon::Maximise
                        };
                        row.child(
                            control("maximise", shown, WindowControlArea::Max)
                                .on_click(|_, window, _| window.zoom_window()),
                        )
                    })
                    .child(
                        control("close", Icon::X, WindowControlArea::Close).on_click(cx.listener(
                            |this, _, window, _| {
                                this.shut_down(window);
                                window.remove_window();
                            },
                        )),
                    ),
            )
    }
}
