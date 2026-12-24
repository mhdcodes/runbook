//! The app's icon set, drawn on a 16 × 16 grid in the text's colour.

use std::borrow::Cow;

use gpui::{AssetSource, Hsla, SharedString, Styled, Svg, svg};

use super::theme::z;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Search,
    Plus,
    X,
    Run,
    Stop,
    More,
    Ok,
    Bad,
    Wait,
    Halt,
    Copy,
    Clear,
    Trash,
    Pen,
    Folder,
    Alert,
    Check,
    Power,
    Gear,
    Spinner,
    Minimise,
    Maximise,
    Restore,
}

const ICONS: &[(Icon, &str, &str)] = &[
    (
        Icon::Search,
        "search",
        r#"<circle cx="7" cy="7" r="4.6" stroke-width="1.6"/><path d="m10.4 10.4 3.1 3.1" stroke-width="1.6"/>"#,
    ),
    (
        Icon::Plus,
        "plus",
        r#"<path d="M8 3.2v9.6M3.2 8h9.6" stroke-width="1.6"/>"#,
    ),
    (
        Icon::X,
        "x",
        r#"<path d="m4.5 4.5 7 7m0-7-7 7" stroke-width="1.6"/>"#,
    ),
    (
        Icon::Run,
        "run",
        r##"<path d="M5 3.4v9.2a.6.6 0 0 0 .9.5l7.3-4.6a.6.6 0 0 0 0-1L5.9 2.9a.6.6 0 0 0-.9.5z" fill="#000" stroke="none"/>"##,
    ),
    (
        Icon::Stop,
        "stop",
        r##"<rect x="4" y="4" width="8" height="8" rx="1.5" fill="#000" stroke="none"/>"##,
    ),
    (
        Icon::More,
        "more",
        r##"<g fill="#000" stroke="none"><circle cx="8" cy="3.5" r="1.3"/><circle cx="8" cy="8" r="1.3"/><circle cx="8" cy="12.5" r="1.3"/></g>"##,
    ),
    (
        Icon::Ok,
        "ok",
        r##"<circle cx="8" cy="8" r="7" fill="#000" stroke="none" opacity=".2"/><path d="m5 8.2 2 2 4-4.2" stroke-width="1.7"/>"##,
    ),
    (
        Icon::Bad,
        "bad",
        r##"<circle cx="8" cy="8" r="7" fill="#000" stroke="none" opacity=".2"/><path d="m5.7 5.7 4.6 4.6m0-4.6-4.6 4.6" stroke-width="1.7"/>"##,
    ),
    (
        Icon::Wait,
        "wait",
        r#"<circle cx="8" cy="8" r="6.2"/><path d="M8 4.9V8l2.1 1.4"/>"#,
    ),
    (
        Icon::Halt,
        "halt",
        r##"<circle cx="8" cy="8" r="7" fill="#000" stroke="none" opacity=".2"/><rect x="5.6" y="5.6" width="4.8" height="4.8" rx="1" fill="#000" stroke="none"/>"##,
    ),
    (
        Icon::Copy,
        "copy",
        r#"<rect x="5.5" y="5.5" width="8" height="8" rx="1.6"/><path d="M10.5 3.6V3A1.5 1.5 0 0 0 9 1.5H4A1.5 1.5 0 0 0 2.5 3v5A1.5 1.5 0 0 0 4 9.5h.6"/>"#,
    ),
    (
        Icon::Clear,
        "clear",
        r#"<path d="M2.5 4h11M2.5 8h11M2.5 12h5.5M10.5 10.5l3 3m0-3-3 3"/>"#,
    ),
    (
        Icon::Trash,
        "trash",
        r#"<path d="M2.8 4.5h10.4M6.4 4.5V3.1h3.2v1.4M4.4 4.5l.7 8.6h5.8l.7-8.6"/>"#,
    ),
    (
        Icon::Pen,
        "pen",
        r#"<path d="m10.3 2.9 2.8 2.8M3 13l.6-3L11 2.6a1 1 0 0 1 1.4 0l1.4 1.4a1 1 0 0 1 0 1.4L6.4 12.8 3 13z"/>"#,
    ),
    (
        Icon::Folder,
        "folder",
        r#"<path d="M2 4.5A1.5 1.5 0 0 1 3.5 3h2.8l1.4 1.5h4.8A1.5 1.5 0 0 1 14 6v5.5a1.5 1.5 0 0 1-1.5 1.5h-9A1.5 1.5 0 0 1 2 11.5z"/>"#,
    ),
    (
        Icon::Alert,
        "alert",
        r##"<circle cx="8" cy="8" r="6.4" stroke-width="1.5"/><path d="M8 4.8v3.6" stroke-width="1.6"/><circle cx="8" cy="10.9" r=".95" fill="#000" stroke="none"/>"##,
    ),
    (
        Icon::Check,
        "check",
        r#"<path d="m3.5 8.4 3 3 6-6.6" stroke-width="1.6"/>"#,
    ),
    (
        Icon::Power,
        "power",
        r#"<path d="M8 2.2v5.3M4.7 4.3a5 5 0 1 0 6.6 0"/>"#,
    ),
    (
        Icon::Gear,
        "gear",
        r#"<circle cx="8" cy="8" r="4.6"/><circle cx="8" cy="8" r="1.8"/><path d="M8 1.6v1.8M8 12.6v1.8M1.6 8h1.8M12.6 8h1.8M3.5 3.5l1.25 1.25M11.25 11.25l1.25 1.25M3.5 12.5l1.25-1.25M11.25 4.75l1.25-1.25" stroke-width="1.6"/>"#,
    ),
    // Three quarters of a ring, turned by the running cell's status row.
    (
        Icon::Spinner,
        "spinner",
        r#"<path d="M4.1 4.1A5.5 5.5 0 1 0 11.9 4.1" stroke-width="1.7" stroke-linecap="butt"/>"#,
    ),
    (Icon::Minimise, "minimise", r#"<path d="M4 8h8"/>"#),
    (
        Icon::Maximise,
        "maximise",
        r#"<rect x="4" y="4" width="8" height="8" rx="1"/>"#,
    ),
    (
        Icon::Restore,
        "restore",
        r#"<rect x="3.5" y="5.5" width="7" height="7" rx="1"/><path d="M6 3.5h5.5a1 1 0 0 1 1 1V10"/>"#,
    ),
];

/// The icon at `size` px, in `colour`.
pub fn icon(icon: Icon, size: f32, colour: Hsla) -> Svg {
    let name = ICONS
        .iter()
        .find(|(known, ..)| *known == icon)
        .map_or("", |(_, name, _)| name);
    svg()
        .path(SharedString::from(format!("icons/{name}.svg")))
        .flex_none()
        .size(z(size))
        .text_color(colour)
}

/// Serves the icons to GPUI, which draws them as masks.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        let name = path
            .strip_prefix("icons/")
            .and_then(|rest| rest.strip_suffix(".svg"));
        Ok(ICONS.iter().find(|(_, known, _)| Some(*known) == name).map(|(_, _, shapes)| {
            format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="#000" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round">{shapes}</svg>"##
            )
            .into_bytes()
            .into()
        }))
    }

    fn list(&self, _path: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(ICONS
            .iter()
            .map(|(_, name, _)| format!("icons/{name}.svg").into())
            .collect())
    }
}
