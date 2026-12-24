//! The Graphite design: a calm page, few borders, areas told apart by tone. Dark only.

use std::cell::{Cell, OnceCell};
use std::process::Command;

use gpui::{
    App, BoxShadow, Font, FontStyle, FontWeight, Hsla, Pixels, Rgba, SharedString, font, px,
};

// Surfaces, darkest to lightest.
pub const OUT: u32 = 0x111113;
pub const SIDE: u32 = 0x17171a;
pub const TERM: u32 = 0x19191c;
pub const PAGE: u32 = 0x1c1c1f;
pub const BLOCK: u32 = 0x222226;
pub const RAISE: u32 = 0x26262b;
pub const SEL: u32 = 0x2b2b31;
// Lines.
pub const RULE_SOFT: u32 = 0x27272c;
pub const RULE: u32 = 0x303036;
// Text.
pub const INK: u32 = 0xececef;
pub const BODY: u32 = 0xd2d2d7;
pub const MUTED: u32 = 0xa6a6ae;
pub const FAINT: u32 = 0x96969f;
/// Links, focus, the shell tile.
pub const ACC: u32 = 0x8ab4f8;
// State.
pub const IDLE: u32 = 0x7a7a83;
pub const OK: u32 = 0x7fd69b;
pub const BUSY: u32 = 0xe9c46a;
pub const DEAD: u32 = 0xf08a80;

pub const SCROLL_THUMB: u32 = 0x3a3a41;

// Radii: card 14 with 8 padding around 6 px insets, so the corners are concentric.
pub const R_CARD: f32 = 14.;
pub const R_INSET: f32 = 6.;
pub const R_CTL: f32 = 7.;
pub const R_ROW: f32 = 8.;
pub const R_MENU: f32 = 10.;

// Type sizes for secondary text and controls.
pub const T_META: f32 = 12.5;
pub const T_UI: f32 = 13.5;

thread_local! {
    static ZOOM: Cell<f32> = const { Cell::new(1.) };
    static FAMILIES: OnceCell<Families> = const { OnceCell::new() };
}

struct Families {
    sans: SharedString,
    mono: SharedString,
}

/// The page zoom (Ctrl+= and Ctrl+-): every length in the interface is multiplied by it.
pub fn zoom() -> f32 {
    ZOOM.get()
}

pub fn set_zoom(zoom: f32) {
    ZOOM.set(zoom);
}

/// A design length in pixels, zoomed.
pub fn z(value: f32) -> Pixels {
    px(value * ZOOM.get())
}

pub fn hex(colour: u32) -> Hsla {
    gpui::rgb(colour).into()
}

pub fn white(alpha: f32) -> Hsla {
    Rgba {
        r: 1.,
        g: 1.,
        b: 1.,
        a: alpha,
    }
    .into()
}

pub fn alpha(colour: u32, alpha: f32) -> Hsla {
    Rgba {
        a: alpha,
        ..gpui::rgb(colour)
    }
    .into()
}

/// `percent` of `a` over `b`, mixed in sRGB as CSS's `color-mix(in srgb, …)` does.
pub fn mix(a: u32, percent: f32, b: u32) -> Hsla {
    let (a, b, t) = (gpui::rgb(a), gpui::rgb(b), percent / 100.);
    let channel = |a: f32, b: f32| a * t + b * (1. - t);
    Rgba {
        r: channel(a.r, b.r),
        g: channel(a.g, b.g),
        b: channel(a.b, b.b),
        a: 1.,
    }
    .into()
}

pub fn selection() -> Hsla {
    alpha(ACC, 0.32)
}

/// A 1 px line inside an element's edge.
pub fn inset_edge(colour: Hsla) -> Vec<BoxShadow> {
    vec![
        BoxShadow::new(px(0.), px(0.), colour)
            .spread_radius(z(1.))
            .inset(),
    ]
}

/// The keyboard focus ring: 2 px of accent, `offset` px outside the element.
pub fn focus_ring(offset: f32, behind: u32) -> Vec<BoxShadow> {
    vec![
        BoxShadow::new(px(0.), px(0.), hex(ACC)).spread_radius(z(offset + 2.)),
        BoxShadow::new(px(0.), px(0.), hex(behind)).spread_radius(z(offset)),
    ]
}

/// The shadow under menus and dialogs.
pub fn popup_shadow() -> Vec<BoxShadow> {
    vec![BoxShadow::new(px(0.), z(12.), gpui::black().opacity(0.5)).blur_radius(z(32.))]
}

/// Picks the fonts: the desktop's interface font, and Ubuntu Mono where there is one. Called
/// once at startup; without it the first use looks among no installed fonts.
pub fn load_fonts(cx: &App) {
    let installed = cx.text_system().all_font_names();
    let has = |name: &str| {
        installed
            .iter()
            .any(|known| known.eq_ignore_ascii_case(name))
    };
    let families = Families {
        sans: desktop_font()
            .filter(|name| has(name))
            .or_else(|| matched_font("system-ui"))
            .unwrap_or_else(|| ".SystemUIFont".into())
            .into(),
        mono: ["Ubuntu Mono", "DejaVu Sans Mono"]
            .into_iter()
            .find(|name| has(name))
            .map(str::to_owned)
            .or_else(|| matched_font("monospace"))
            .unwrap_or_else(|| "monospace".into())
            .into(),
    };
    FAMILIES.with(|cell| _ = cell.set(families));
}

/// GNOME's interface font, e.g. `Cantarell` from `'Cantarell 11'`.
fn desktop_font() -> Option<String> {
    let shown = output(
        "gsettings",
        &["get", "org.gnome.desktop.interface", "font-name"],
    )?;
    let name = shown
        .trim_matches('\'')
        .trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    let name = name.trim().trim_end_matches(',').trim();
    (!name.is_empty()).then(|| name.to_owned())
}

fn matched_font(family: &str) -> Option<String> {
    let found = output("fc-match", &["-f", "%{family}", family])?;
    let name = found.split(',').next()?.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

fn output(program: &str, arguments: &[&str]) -> Option<String> {
    let output = Command::new(program).args(arguments).output().ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    let text = text.trim();
    (output.status.success() && !text.is_empty()).then(|| text.to_owned())
}

pub fn sans() -> SharedString {
    FAMILIES.with(|f| {
        f.get()
            .map_or_else(|| ".SystemUIFont".into(), |f| f.sans.clone())
    })
}

pub fn mono() -> SharedString {
    FAMILIES.with(|f| {
        f.get()
            .map_or_else(|| "DejaVu Sans Mono".into(), |f| f.mono.clone())
    })
}

pub fn sans_font(weight: f32) -> Font {
    Font {
        weight: FontWeight(weight),
        ..font(sans())
    }
}

pub fn mono_font(weight: f32) -> Font {
    Font {
        weight: FontWeight(weight),
        ..font(mono())
    }
}

pub fn italic(font: Font) -> Font {
    Font {
        style: FontStyle::Italic,
        ..font
    }
}
