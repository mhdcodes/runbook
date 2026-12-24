//! Keeps what has the keyboard in view. What is painted says where it is when it just got the
//! focus or its caret just moved; the scroll area around it then scrolls to it.

use std::cell::Cell;

use gpui::prelude::*;
use gpui::{App, Bounds, Canvas, FocusHandle, Pixels, ScrollHandle, Window, canvas, point, px};

use super::theme::z;

thread_local! {
    static WANTED: Cell<Option<Bounds<Pixels>>> = const { Cell::new(None) };
}

/// Asks for a place to be scrolled into view after this frame.
pub fn reveal(bounds: Bounds<Pixels>) {
    WANTED.set(Some(bounds));
}

/// Put inside a focusable element: reveals it when the keyboard moves the focus to it.
pub fn reveal_on_focus(handle: &FocusHandle) -> impl IntoElement + use<> {
    let handle = handle.clone();
    canvas(
        move |bounds, window, cx| {
            let had =
                window.use_keyed_state(("had-focus", handle.tab_index as usize), cx, |_, _| false);
            let has = handle.is_focused(window);
            if has && !*had.read(cx) && window.last_input_was_keyboard() {
                reveal(bounds);
            }
            had.update(cx, |had, _| *had = has);
        },
        |_, (), _, _| {},
    )
    .absolute()
    .inset_0()
}

/// Put last inside a scroll area's container: scrolls it to what asked for it, if it is in there.
pub fn scroller(scroll: &ScrollHandle) -> Canvas<()> {
    let scroll = scroll.clone();
    canvas(
        |_, _, _| {},
        move |_, (), window: &mut Window, _: &mut App| {
            let area = scroll.bounds();
            let Some(wanted) = WANTED.get() else { return };
            if wanted.left() < area.left() || wanted.right() > area.right() + px(1.) {
                return;
            }
            WANTED.set(None);
            let margin = z(12.).min(area.size.height / 4.);
            let offset = scroll.offset();
            let shift = if wanted.top() < area.top() + margin {
                area.top() + margin - wanted.top()
            } else if wanted.bottom() > area.bottom() - margin {
                (area.bottom() - margin - wanted.bottom()).max(area.top() + margin - wanted.top())
            } else {
                return;
            };
            let y = (offset.y + shift).clamp(-scroll.max_offset().y, px(0.));
            if (y - offset.y).abs() > px(0.5) {
                scroll.set_offset(point(offset.x, y));
                window.refresh();
            }
        },
    )
    .absolute()
    .size_0()
}
