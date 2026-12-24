//! The clipboard. GPUI only writes plain text to it, and on Wayland isn't told what is on it: the
//! compositor may tell just one data device of an app, and that is the one for drags. So that code,
//! which speaks to the desktop itself, does this too.

use gpui::{App, ClipboardItem};

use crate::drag;

pub fn write(text: String, cx: &App) {
    put(text, None, cx);
}

/// Text, and the same with its formatting.
pub fn write_formatted(text: String, html: String, cx: &App) {
    put(text, Some(html), cx);
}

fn put(text: String, html: Option<String>, cx: &App) {
    if !drag::copy(&text, html) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }
}

pub fn read(cx: &App) -> Option<String> {
    // Asking for what is ours would wait for this very thread.
    drag::copied()
        .or_else(drag::copied_elsewhere)
        .or_else(|| cx.read_from_clipboard()?.text())
}

/// What the code for drags has put there goes with the app. GPUI leaves its own behind.
pub fn leave(cx: &App) {
    if let Some(text) = drag::copied() {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }
}
