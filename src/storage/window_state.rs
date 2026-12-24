//! The window's size and position, remembered across launches.

use std::io;
use std::path::Path;

use serde_json::{Map, Value, json};

/// `position` is missing when it isn't known or wouldn't be on screen; the window is then
/// centred.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowState {
    pub position: Option<(i32, i32)>,
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Copy, Debug)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

pub const MIN_SIZE: (i32, i32) = (800, 500);
const DEFAULT_SIZE: (i32, i32) = (1200, 800);

/// How much of a restored window's top edge must be on a display for its position to be kept.
/// The title bar sits along that edge, so the window can always be dragged. Less, and the
/// display it was on is probably gone (an unplugged monitor).
const MIN_VISIBLE: (i32, i32) = (100, 50);

/// Reads a stored state, or `None` if the text isn't one.
pub fn parse_window_state(text: &str) -> Option<WindowState> {
    let stored: Map<String, Value> = serde_json::from_str(text).ok()?;
    let integer = |key: &str| {
        let value = stored
            .get(key)?
            .as_f64()
            .filter(|value| value.fract() == 0.0)?;
        (value.abs() < 1e9).then_some(value as i32)
    };
    Some(WindowState {
        position: integer("x").zip(integer("y")),
        width: integer("width")?,
        height: integer("height")?,
    })
}

/// Fits a stored state to the displays there are now. The position is kept only when the
/// window's top edge is on one of them; otherwise the window is centred on the primary one.
/// Either way the size is shrunk to fit that display, but never below the minimum.
pub fn restore_window_state(
    saved: Option<WindowState>,
    displays: &[Rect],
    primary: Rect,
) -> WindowState {
    let state = saved.unwrap_or(WindowState {
        position: None,
        width: DEFAULT_SIZE.0,
        height: DEFAULT_SIZE.1,
    });
    let on = state.position.and_then(|position| {
        displays
            .iter()
            .find(|d| top_edge_on(position, state.width, d))
    });
    let fit = on.copied().unwrap_or(primary);
    WindowState {
        position: on.and(state.position),
        width: state.width.min(fit.width).max(MIN_SIZE.0),
        height: state.height.min(fit.height).max(MIN_SIZE.1),
    }
}

pub fn load_window_state(file: &Path) -> io::Result<Option<WindowState>> {
    match std::fs::read_to_string(file) {
        Ok(text) => Ok(parse_window_state(&text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Atomic like runbook saves: a failed write leaves the previous state, and no temp file.
pub fn save_window_state(file: &Path, state: WindowState) -> io::Result<()> {
    let mut map = Map::new();
    if let Some((x, y)) = state.position {
        map.insert("x".into(), json!(x));
        map.insert("y".into(), json!(y));
    }
    map.insert("width".into(), json!(state.width));
    map.insert("height".into(), json!(state.height));
    super::settings::write_atomically(file, format!("{:#}\n", Value::Object(map)).as_bytes())
}

/// The window's top edge is on the display: at least MIN_VISIBLE.0 of it, and at least
/// MIN_VISIBLE.1 of the display below it.
fn top_edge_on((x, y): (i32, i32), width: i32, display: &Rect) -> bool {
    let overlap = (x + width).min(display.x + display.width) - x.max(display.x);
    overlap >= MIN_VISIBLE.0 && y >= display.y && y <= display.y + display.height - MIN_VISIBLE.1
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;

    const SCREEN: Rect = Rect {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    };
    const RIGHT_SCREEN: Rect = Rect {
        x: 1920,
        y: 0,
        width: 2560,
        height: 1440,
    };

    fn state(position: Option<(i32, i32)>, width: i32, height: i32) -> WindowState {
        WindowState {
            position,
            width,
            height,
        }
    }

    #[test]
    fn parses_size_and_position() {
        for (text, expected) in [
            (
                r#"{"x":10,"y":20,"width":1000,"height":700}"#,
                state(Some((10, 20)), 1000, 700),
            ),
            (
                r#"{"x":10,"width":1000,"height":700}"#,
                state(None, 1000, 700),
            ),
            (
                r#"{"x":1.5,"y":2,"width":1000,"height":700}"#,
                state(None, 1000, 700),
            ),
        ] {
            assert_eq!(parse_window_state(text), Some(expected));
        }
        for text in [
            "{ nope",
            "[]",
            "null",
            r#"{"width":1000}"#,
            r#"{"width":"1000","height":700}"#,
        ] {
            assert_eq!(parse_window_state(text), None);
        }
    }

    #[test]
    fn defaults_to_1200_by_800_fitted_to_the_display() {
        assert_eq!(
            restore_window_state(None, &[SCREEN], SCREEN),
            state(None, 1200, 800)
        );
        let small = Rect {
            width: 1024,
            height: 600,
            ..SCREEN
        };
        assert_eq!(
            restore_window_state(None, &[small], small),
            state(None, 1024, 600)
        );
        let tiny = Rect {
            width: 640,
            height: 480,
            ..SCREEN
        };
        assert_eq!(
            restore_window_state(None, &[tiny], tiny),
            state(None, 800, 500)
        );
    }

    #[test]
    fn keeps_what_is_on_screen_and_fits_the_size() {
        let displays = [SCREEN, RIGHT_SCREEN];
        let saved = state(Some((2000, 100)), 1400, 900);
        assert_eq!(restore_window_state(Some(saved), &displays, SCREEN), saved);
        let small = state(Some((0, 0)), 300, 200);
        assert_eq!(
            restore_window_state(Some(small), &[SCREEN], SCREEN),
            state(Some((0, 0)), 800, 500)
        );
        let large = state(Some((2000, 0)), 2400, 1350);
        assert_eq!(restore_window_state(Some(large), &displays, SCREEN), large);
        assert_eq!(
            restore_window_state(Some(large), &[SCREEN], SCREEN),
            state(None, 1920, 1080)
        );
    }

    #[test]
    fn drops_a_position_that_is_off_screen() {
        for position in [(2000, 100), (1880, 100), (100, -800), (100, 1060)] {
            let saved = state(Some(position), 1000, 700);
            assert_eq!(
                restore_window_state(Some(saved), &[SCREEN], SCREEN),
                state(None, 1000, 700)
            );
        }
    }

    #[test]
    fn saves_and_loads() {
        let root = TempDir::new();
        let file = root.join("window-state.json");
        assert_eq!(load_window_state(&file).unwrap(), None);
        std::fs::write(&file, "{ nope").unwrap();
        assert_eq!(load_window_state(&file).unwrap(), None);
        let saved = state(Some((5, 6)), 1000, 700);
        save_window_state(&file, saved).unwrap();
        assert_eq!(load_window_state(&file).unwrap(), Some(saved));
        assert!(std::fs::read_to_string(&file).unwrap().ends_with('\n'));
    }

    #[test]
    fn removes_its_temp_file_when_the_save_fails() {
        let root = TempDir::new();
        let file = root.join("window-state.json");
        std::fs::create_dir(&file).unwrap();
        assert!(save_window_state(&file, state(None, 1000, 700)).is_err());
        assert_eq!(std::fs::read_dir(&*root).unwrap().count(), 1);
    }
}
