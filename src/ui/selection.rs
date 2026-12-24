//! Selecting the text on the page with the pointer, and copying it: everything written there that
//! isn't in a button. The editors and the output panes have selections of their own; the
//! commands in the editors are still part of what a selection across cells copies.
//!
//! What is drawn says so as it is painted, in reading order. The pointer's events come between
//! frames, when the list is whole.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    Bounds, EntityId, GlobalElementId, Pixels, Point, SharedString, Window, canvas, fill, px, size,
};
use unicode_segmentation::UnicodeSegmentation;

use super::html::{Html, Looks, Place as Within, Tag, numbered};
use super::picture::{Canvas, Picture};
use super::text::{Span, TextLayout};
use super::theme::selection as colour;

/// What stands between a text and the next in a copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum After {
    Line,
    Paragraph,
    /// The next one is on the same row of a table.
    Tab,
    /// The next one goes on right after it.
    Join,
}

/// A text, the same one in every frame.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Element(GlobalElementId),
    /// A line of an editor.
    Line(EntityId, usize),
}

/// What a text has beside its letters.
pub struct Rich {
    pub spans: Rc<Vec<Span>>,
    /// The weight of what isn't strong.
    pub weight: f32,
    pub links: Rc<Vec<String>>,
    pub place: Option<Within>,
}

/// Something that is pressed, and dragged once the pointer moves.
#[derive(Clone)]
pub enum Grab {
    Selected,
    Link {
        url: String,
        label: String,
    },
    Image {
        image: std::sync::Arc<gpui::Image>,
        url: String,
        alt: String,
        area: Bounds<Pixels>,
    },
}

struct Shown {
    key: Key,
    text: SharedString,
    layout: Rc<TextLayout>,
    bounds: Bounds<Pixels>,
    after: After,
    rich: Rich,
    /// The part of the window it is in, counted from 1.
    region: usize,
}

#[derive(Clone)]
struct Place {
    key: Key,
    at: usize,
}

#[derive(Default)]
struct State {
    shown: Vec<Shown>,
    /// The images, by which text each comes before: what they are in, address and description.
    images: Vec<(usize, Within, String, String)>,
    /// Where the open dialog's texts start: only they can be selected then.
    scope: usize,
    /// The sidebar, the page and the open dialog.
    regions: Vec<Bounds<Pixels>>,
    anchor: Option<Place>,
    dragging: bool,
    on_button: bool,
    /// The start of a drag, or a click.
    pressed: Option<(Point<Pixels>, Grab)>,
    pointer: Point<Pixels>,
    parts: HashMap<Key, (SharedString, Range<usize>)>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

fn with<R>(act: impl FnOnce(&mut State) -> R) -> R {
    STATE.with_borrow_mut(act)
}

/// Before anything else is painted.
pub fn begin_frame() {
    with(|state| {
        state.shown.clear();
        state.images.clear();
        state.scope = 0;
        state.regions.clear();
    });
}

/// Before a dialog's texts are painted.
pub fn begin_dialog() {
    with(|state| state.scope = state.shown.len());
}

/// Put first in a part of the window: what is painted next is in it.
pub fn region() -> impl IntoElement {
    canvas(
        |_, _, _| {},
        |bounds, (), _, _| with(|state| state.regions.push(bounds)),
    )
    .absolute()
    .inset_0()
}

pub fn in_dialog() -> bool {
    with(|state| state.scope > 0)
}

/// Paints the selected part of a text, under it, and makes the text one that can be selected.
pub fn paint(
    key: Key,
    text: SharedString,
    layout: Rc<TextLayout>,
    origin: Point<Pixels>,
    after: After,
    rich: Rich,
    window: &mut Window,
) {
    let selected = with(|state| {
        let selected = state
            .parts
            .get(&key)
            .filter(|(known, _)| *known == text)
            .map(|(_, part)| part.clone());
        state.shown.push(Shown {
            key,
            text,
            bounds: Bounds::new(origin, size(layout.width, layout.height())),
            layout: layout.clone(),
            after,
            rich,
            region: state.regions.len(),
        });
        selected
    });
    if let Some(part) = selected.filter(|part| !part.is_empty()) {
        for (_, area) in layout.boxes(&part) {
            window.paint_quad(fill(area + origin, colour()));
        }
    }
}

/// The press now being handled was on a button, whose text can't be selected.
pub fn pressed_button() {
    with(|state| state.on_button = true);
}

/// An image is painted here among the texts.
pub fn paint_image(place: Within, url: String, alt: String) {
    with(|state| state.images.push((state.shown.len(), place, url, alt)));
}

/// The press now being handled is on a link or an image: moved, it drags that.
pub fn pressed_on(at: Point<Pixels>, grab: Grab) {
    with(|state| state.pressed = Some((at, grab)));
}

/// True if the press is on what is selected, which stays so for now.
pub fn press_selected(at: Point<Pixels>, clicks: usize) -> bool {
    let is_on = clicks == 1 && with(|state| state.is_selected(at));
    if is_on && text().is_some() {
        with(|state| state.pressed = Some((at, Grab::Selected)));
    }
    is_on
}

/// What the pointer starts dragging by moving here, and where it was pressed.
pub fn dragged_out(at: Point<Pixels>) -> Option<(Point<Pixels>, Grab)> {
    with(|state| {
        let far = |(from, _): &mut (Point<Pixels>, Grab)| (at - *from).magnitude() > 3.;
        state.pressed.take_if(far)
    })
}

/// A press on the page: where a selection starts. Twice selects a word, three times all of the
/// text; with Shift, what is selected grows or shrinks to there.
pub fn press(at: Point<Pixels>, clicks: usize, extend: bool) {
    with(|state| {
        if std::mem::take(&mut state.on_button) {
            return;
        }
        state.pointer = at;
        if state.pressed.is_some() {
            return;
        }
        if extend && state.anchor.is_some() {
            state.dragging = true;
            state.extend_to(at);
            return;
        }
        state.clear();
        let Some((index, place)) = state.nearest(at) else {
            return;
        };
        state.dragging = clicks == 1;
        let shown = &state.shown[index];
        let hit = shown.bounds.contains(&at);
        let part = match clicks {
            2 if hit => word_at(&shown.text, place.at),
            3.. if hit => 0..shown.text.len(),
            _ => place.at..place.at,
        };
        let (key, text) = (shown.key.clone(), shown.text.clone());
        state.anchor = Some(Place {
            key: key.clone(),
            at: part.start,
        });
        if !part.is_empty() {
            state.parts.insert(key, (text, part));
        }
    });
}

/// The pointer moved. True if that changed what is selected.
pub fn drag(to: Point<Pixels>) -> bool {
    with(|state| {
        if !state.dragging {
            return false;
        }
        state.pointer = to;
        state.extend_to(to)
    })
}

/// Where the pointer is, while it selects.
pub fn dragged_to() -> Option<Point<Pixels>> {
    with(|state| state.dragging.then_some(state.pointer))
}

/// True if that was a click on what was selected, which no longer is.
pub fn release() -> bool {
    with(|state| {
        state.dragging = false;
        state.on_button = false;
        let clicked = state.pressed.take();
        clicked.is_some_and(|(at, _)| state.is_selected(at)) && state.clear()
    })
}

/// Selects nothing any more. True if something was.
pub fn clear() -> bool {
    with(State::clear)
}

pub fn select_all() {
    with(|state| {
        state.clear();
        let Some(first) = state.shown.get(state.scope) else {
            return;
        };
        state.anchor = Some(Place {
            key: first.key.clone(),
            at: 0,
        });
        let last = state.shown.len() - 1;
        let end = state.shown[last].text.len();
        state.select((state.scope, 0), (last, end));
    });
}

/// What is selected, as a copy has it.
pub fn text() -> Option<String> {
    with(|state| {
        let mut copied = String::new();
        let mut between = "";
        for shown in &state.shown {
            let Some((_, part)) = state.parts.get(&shown.key) else {
                continue;
            };
            copied.push_str(between);
            copied.push_str(shown.text.get(part.clone()).unwrap_or_default());
            between = match shown.after {
                After::Line => "\n",
                After::Paragraph => "\n\n",
                After::Tab => "\t",
                After::Join => "",
            };
        }
        (!copied.trim().is_empty()).then_some(copied)
    })
}

/// The same, with its formatting.
pub fn html() -> Option<String> {
    text()?;
    with(|state| {
        let selected = |shown: &Shown| state.parts.contains_key(&shown.key);
        let first = state.shown.iter().position(selected)?;
        let last = state.shown.iter().rposition(selected)?;
        let mut html = Html::new();
        let mut images = state
            .images
            .iter()
            .skip_while(|image| image.0 <= first)
            .peekable();
        let mut before: Option<(After, Within)> = None;
        for (index, shown) in state.shown.iter().enumerate().take(last + 1).skip(first) {
            while let Some((_, place, url, alt)) = images.next_if(|image| image.0 <= index) {
                html.image(place, url, alt);
            }
            let Some((_, part)) = state.parts.get(&shown.key) else {
                continue;
            };
            // One of the interface's own: in a line with the one before, or a paragraph.
            let on = before.take_if(|(after, _)| matches!(after, After::Join | After::Tab));
            let place = match (&shown.rich.place, &shown.key, on) {
                (Some(place), ..) => place.clone(),
                (None, Key::Line(editor, _), _) => vec![(editor.as_u64(), Tag::Code)],
                (None, _, Some((after, place))) => {
                    if after == After::Tab {
                        html.space();
                    }
                    place
                }
                _ => vec![numbered(Tag::Paragraph)],
            };
            let rich = &shown.rich;
            let looks = Looks {
                spans: &rich.spans,
                weight: rich.weight,
                links: &rich.links,
            };
            html.text(&place, &shown.text, part.clone(), looks);
            before = Some((shown.after, place));
        }
        Some(html.finish())
    })
}

/// What is selected and can be seen, as it is dragged from `pointer`.
pub fn picture(pointer: Point<Pixels>, window: &Window) -> Option<Picture> {
    let view = Bounds::new(Point::default(), window.viewport_size());
    with(|state| {
        let mut parts = Vec::new();
        for (at, shown) in state.shown.iter().enumerate() {
            let Some((_, part)) = state.parts.get(&shown.key) else {
                continue;
            };
            let region = shown.region.checked_sub(1);
            let view = region.map_or(view, |region| view.intersect(&state.regions[region]));
            for (_, area) in shown.layout.boxes(part) {
                let area = (area + shown.bounds.origin).intersect(&view);
                if area.size.width > px(0.) && area.size.height > px(0.) {
                    parts.push((at, area));
                }
            }
        }
        let area = parts.iter().map(|part| part.1).reduce(|a, b| a.union(&b))?;
        let mut canvas = Canvas::new(area, crate::drag::scale(window));
        parts.dedup_by_key(|part| part.0);
        for (at, _) in parts {
            let shown = &state.shown[at];
            let (_, part) = &state.parts[&shown.key];
            let layout = &shown.layout;
            layout.draw(&shown.text, part, shown.bounds.origin, &mut canvas);
        }
        Some(canvas.finish(pointer))
    })
}

impl State {
    fn clear(&mut self) -> bool {
        self.anchor = None;
        self.dragging = false;
        !std::mem::take(&mut self.parts).is_empty()
    }

    fn is_selected(&self, at: Point<Pixels>) -> bool {
        self.shown.iter().skip(self.scope).any(|shown| {
            // An editor drags its own text.
            let part = self.parts.get(&shown.key);
            let part = part.filter(|_| matches!(shown.key, Key::Element(_)));
            part.is_some_and(|(_, part)| {
                let boxes = shown.layout.boxes(part);
                boxes
                    .iter()
                    .any(|(_, area)| (*area + shown.bounds.origin).contains(&at))
            })
        })
    }

    /// The text nearest to a point, and the place in it.
    fn nearest(&self, at: Point<Pixels>) -> Option<(usize, Place)> {
        let outside = |low: Pixels, high: Pixels, at: Pixels| {
            f32::from((low - at).max(at - high).max(px(0.)))
        };
        // The one on the pointer's row, or else on the nearest one, in the pointer's part.
        let region = self.regions.iter().rposition(|region| region.contains(&at));
        let far = |shown: &Shown| {
            let bounds = &shown.bounds;
            (
                region.is_some_and(|region| shown.region != region + 1),
                outside(bounds.top(), bounds.bottom(), at.y),
                outside(bounds.left(), bounds.right(), at.x),
            )
        };
        let (index, shown) =
            self.shown
                .iter()
                .enumerate()
                .skip(self.scope)
                .min_by(|(_, a), (_, b)| {
                    let (a, b) = (far(a), far(b));
                    a.0.cmp(&b.0)
                        .then(a.1.total_cmp(&b.1))
                        .then(a.2.total_cmp(&b.2))
                })?;
        let y = at.y - shown.bounds.top();
        let index_in = if y < px(0.) {
            0
        } else if y >= shown.bounds.size.height {
            shown.text.len()
        } else {
            let row = (y / shown.layout.line_height) as usize;
            let (index, _) = shown
                .layout
                .index_at(row, at.x - shown.bounds.left(), &shown.text);
            shown.text.floor_char_boundary(index)
        };
        let place = Place {
            key: shown.key.clone(),
            at: index_in,
        };
        Some((index, place))
    }

    fn extend_to(&mut self, at: Point<Pixels>) -> bool {
        let Some((head, place)) = self.nearest(at) else {
            return false;
        };
        // It may be gone by now.
        let anchor = self.anchor.as_ref().and_then(|anchor| {
            let index = self
                .shown
                .iter()
                .position(|shown| shown.key == anchor.key)?;
            Some((index, anchor.at.min(self.shown[index].text.len())))
        });
        let Some(anchor) = anchor else {
            return false;
        };
        let head = (head, place.at);
        self.select(anchor.min(head), anchor.max(head))
    }

    fn select(&mut self, from: (usize, usize), to: (usize, usize)) -> bool {
        let mut parts = HashMap::new();
        for (index, shown) in self.shown.iter().enumerate().take(to.0 + 1).skip(from.0) {
            let start = if index == from.0 { from.1 } else { 0 };
            let end = if index == to.0 {
                to.1
            } else {
                shown.text.len()
            };
            if from != to && start <= end {
                parts.insert(shown.key.clone(), (shown.text.clone(), start..end));
            }
        }
        let changed = parts != self.parts;
        self.parts = parts;
        changed
    }
}

fn word_at(text: &str, at: usize) -> Range<usize> {
    text.split_word_bound_indices()
        .map(|(start, word)| start..start + word.len())
        .find(|word| at < word.end)
        .unwrap_or(text.len()..text.len())
}

#[cfg(test)]
mod tests {
    use super::word_at;

    #[test]
    fn finds_words() {
        assert_eq!(word_at("one two", 1), 0..3);
        assert_eq!(word_at("one two", 4), 4..7);
        assert_eq!(word_at("one two", 7), 7..7);
    }
}
