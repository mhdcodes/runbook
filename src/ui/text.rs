//! Text in more than one font on a line, wrapped to a width: rendered markdown and the editors.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, AvailableSpace, Bounds, CursorStyle, ElementId, Font, FontWeight,
    GlobalElementId, Hitbox, HitboxBehavior, Hsla, InspectorElementId, LayoutId, LineLayout,
    MouseButton, Pixels, Point, SharedString, Style as BoxStyle, TextRun, Window, div, fill, point,
    px, size,
};
use unicode_linebreak::{BreakOpportunity, linebreaks};
use unicode_segmentation::UnicodeSegmentation;

use super::html::Place;
use super::picture::{Canvas, Run};
use super::selection::{self, After, Grab, Rich};
use super::theme::{ACC, R_INSET, focus_ring, hex, z};

/// How a run of text looks. Lengths are zoomed already.
#[derive(Clone, Debug, PartialEq)]
pub struct Style {
    pub font: Font,
    pub size: Pixels,
    pub colour: Hsla,
    /// Inline code: a rounded background, and the space it keeps on each side of the text.
    pub pill: Option<(Hsla, Pixels)>,
    pub underline: bool,
    pub strike: bool,
    /// Letter-spacing, in ems.
    pub tracking: f32,
    /// Which of the text's links this is part of.
    pub link: Option<usize>,
}

impl Style {
    pub fn new(font: Font, size: Pixels, colour: Hsla) -> Self {
        Self {
            font,
            size,
            colour,
            pill: None,
            underline: false,
            strike: false,
            tracking: 0.,
            link: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Span {
    /// In bytes.
    pub len: usize,
    pub style: Style,
}

struct Piece {
    range: Range<usize>,
    /// Of the first glyph; a pill's padding is to its left.
    x: Pixels,
    width: Pixels,
    layout: Arc<LineLayout>,
    style: Style,
    /// Whether the pill's left and right ends are in this piece.
    ends: (bool, bool),
    bolder: bool,
}

/// How far apart the two copies of a glyph made bolder are, and how much wider it gets, in ems.
const BOLDER: (f32, f32) = (0.045, 0.028);

/// Whether a font has to be made bold here: GPUI draws a variable font in its regular weight
/// only, whichever is asked for.
pub fn lacks_bold(font: &Font, window: &Window) -> bool {
    let regular = Font {
        weight: FontWeight::NORMAL,
        ..font.clone()
    };
    let system = window.text_system();
    font.weight.0 >= 550. && system.resolve_font(font) == system.resolve_font(&regular)
}

/// Where a second copy of bold text goes, to thicken it.
pub fn bolder_shift(size: Pixels) -> Pixels {
    size * BOLDER.0
}

/// One line in one style.
pub fn plain(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    style: Style,
    line: f32,
) -> RichText {
    let text = text.into();
    RichText::new(
        id,
        text.clone(),
        vec![Span {
            len: text.len(),
            style: style.clone(),
        }],
        style,
        z(line),
    )
}

/// One text of a dialog or the page, that can be selected.
pub fn words(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    font: Font,
    (size, line): (f32, f32),
    colour: Hsla,
) -> RichText {
    plain(id, text, Style::new(font, z(size), colour), line).selectable(After::Line)
}

pub struct Row {
    /// The spaces a line wrapped at are at the end of its row.
    pub range: Range<usize>,
    pub width: Pixels,
    /// The row ends with a newline, or is the last.
    pub hard_end: bool,
    pieces: Vec<Piece>,
}

/// A paragraph laid out in rows of the same height.
pub struct TextLayout {
    pub rows: Vec<Row>,
    pub line_height: Pixels,
    pub width: Pixels,
    baseline: Pixels,
}

impl TextLayout {
    /// `spans` cover the whole of `text`. `base` places the baseline, and is the text's style
    /// where there are no spans.
    pub fn new(
        text: &str,
        spans: &[Span],
        base: &Style,
        line_height: Pixels,
        wrap: Option<Pixels>,
        window: &Window,
    ) -> Self {
        let mut rows = Vec::new();
        let mut start = 0;
        for line in text.split('\n') {
            let range = start..start + line.len();
            start = range.end + 1;
            break_line(text, range, spans, wrap, &mut rows, window);
        }
        let system = window.text_system();
        let font = system.resolve_font(&base.font);
        let (ascent, descent) = (
            system.ascent(font, base.size),
            system.descent(font, base.size).abs(),
        );
        Self {
            width: rows.iter().map(|row| row.width).fold(px(0.), Pixels::max),
            baseline: (line_height - ascent - descent) / 2. + ascent,
            line_height,
            rows,
        }
    }

    /// Moves each row within the width of the widest.
    fn align(&mut self, align: Align) {
        for row in &mut self.rows {
            let shift = match align {
                Align::Left => return,
                Align::Centre => (self.width - row.width) / 2.,
                Align::Right => self.width - row.width,
            };
            for piece in &mut row.pieces {
                piece.x += shift;
            }
        }
    }

    pub fn height(&self) -> Pixels {
        self.line_height * self.rows.len() as f32
    }

    /// The row and x of a caret at `index`. At a wrap, that is the start of the next row,
    /// unless `at_end` keeps it at the end of the row before.
    pub fn position(&self, index: usize, at_end: bool) -> (usize, Pixels) {
        let row = self
            .rows
            .iter()
            .position(|row| {
                index < row.range.end || (index == row.range.end && (at_end || row.hard_end))
            })
            .unwrap_or(self.rows.len().saturating_sub(1));
        (
            row,
            self.rows.get(row).map_or(px(0.), |row| row.x_of(index)),
        )
    }

    /// The character boundary nearest to `x` in a row, and whether it is the row's end.
    pub fn index_at(&self, row: usize, x: Pixels, text: &str) -> (usize, bool) {
        let Some(row) = self.rows.get(row) else {
            return (0, false);
        };
        let index = row.index_at(x);
        // A caret can't sit after the space a line wrapped at: that is the next row's start.
        if index == row.range.end && !row.hard_end && index > row.range.start {
            let before = text[row.range.clone()].trim_end_matches(' ').len() + row.range.start;
            if before < row.range.end {
                let last = previous_boundary(text, row.range.end);
                return (last.max(row.range.start), false);
            }
            return (index, true);
        }
        (index, false)
    }

    /// The parts of `range`, one box per row it is in, from the layout's top left.
    pub fn boxes(&self, range: &Range<usize>) -> Vec<(usize, Bounds<Pixels>)> {
        let mut boxes = Vec::new();
        for (at, row) in self.rows.iter().enumerate() {
            let (start, end) = (
                range.start.max(row.range.start),
                range.end.min(row.range.end),
            );
            if start > end || (start == end && !range.is_empty()) {
                continue;
            }
            let (left, right) = (row.x_of(start), row.x_of(end));
            boxes.push((
                at,
                Bounds::new(
                    point(left, self.line_height * at as f32),
                    size(right - left, self.line_height),
                ),
            ));
        }
        boxes
    }

    /// Paints the rows that can be seen.
    pub fn paint(&self, origin: Point<Pixels>, window: &mut Window, cx: &mut App) {
        let mask = window.content_mask().bounds;
        for (at, row) in self.rows.iter().enumerate() {
            let top = origin.y + self.line_height * at as f32;
            if top + self.line_height < mask.top() || top > mask.bottom() {
                continue;
            }
            for piece in &row.pieces {
                piece.paint(point(origin.x + piece.x, top + self.baseline), window, cx);
            }
        }
    }

    /// Draws `part` of the text for a drag.
    pub fn draw(&self, text: &str, part: &Range<usize>, origin: Point<Pixels>, on: &mut Canvas) {
        for (at, row) in self.rows.iter().enumerate() {
            let baseline = origin.y + self.line_height * at as f32 + self.baseline;
            for piece in &row.pieces {
                let (start, end) = (
                    part.start.max(piece.range.start),
                    part.end.min(piece.range.end),
                );
                let Some(text) = text.get(start..end).filter(|text| !text.is_empty()) else {
                    continue;
                };
                on.write(&Run {
                    text,
                    font: &piece.style.font,
                    size: piece.style.size,
                    colour: piece.style.colour,
                    tracking: piece.style.tracking,
                    at: point(
                        origin.x + piece.x + piece.x_of(start - piece.range.start),
                        baseline,
                    ),
                });
            }
        }
    }

    fn links(&self) -> Vec<(usize, usize, Bounds<Pixels>)> {
        let mut found: Vec<(usize, usize, Bounds<Pixels>)> = Vec::new();
        for (at, row) in self.rows.iter().enumerate() {
            for piece in &row.pieces {
                let Some(link) = piece.style.link else {
                    continue;
                };
                let bounds = Bounds::new(
                    point(piece.x, self.line_height * at as f32),
                    size(piece.width, self.line_height),
                );
                match found.last_mut() {
                    Some((known, row, last)) if *known == link && *row == at => {
                        *last = last.union(&bounds)
                    }
                    _ => found.push((link, at, bounds)),
                }
            }
        }
        found
    }
}

impl Row {
    fn x_of(&self, index: usize) -> Pixels {
        let mut x = px(0.);
        for piece in &self.pieces {
            if index < piece.range.start {
                break;
            }
            x = piece.x + piece.x_of(index.min(piece.range.end) - piece.range.start);
        }
        x
    }

    /// `x_of` for every index in the row, for lines too long to look each up.
    fn places(&self) -> Vec<Pixels> {
        let mut places = Vec::with_capacity(self.range.len() + 1);
        for piece in &self.pieces {
            let first = piece.range.start - self.range.start;
            let mut place = |index: usize, x: Pixels| {
                while places.len() <= first + index {
                    let tracked = piece.tracking() * (places.len() - first) as f32;
                    places.push(piece.x + x + tracked);
                }
            };
            for glyph in piece.layout.runs.iter().flat_map(|run| &run.glyphs) {
                if glyph.index < piece.range.len() {
                    place(glyph.index, glyph.position.x);
                }
            }
            place(piece.range.len() - 1, piece.layout.width);
        }
        let end = self.x_of(self.range.end);
        places.resize(self.range.len() + 1, end);
        places
    }

    fn index_at(&self, x: Pixels) -> usize {
        let mut index = self.range.start;
        for piece in &self.pieces {
            if x < piece.x && piece.range.start > self.range.start {
                break;
            }
            index = piece.range.start + piece.index_at(x - piece.x);
        }
        index.min(self.range.end)
    }
}

fn tracking(style: &Style, bolder: bool) -> Pixels {
    style.size * (style.tracking + if bolder { BOLDER.1 } else { 0. })
}

impl Piece {
    fn tracking(&self) -> Pixels {
        tracking(&self.style, self.bolder)
    }

    fn x_of(&self, index: usize) -> Pixels {
        // One glyph per character is near enough: only headings are tracked.
        self.layout.x_for_index(index) + self.tracking() * index as f32
    }

    fn index_at(&self, x: Pixels) -> usize {
        let count = self.layout.len.max(1) as f32;
        let scale = self.layout.width / (self.layout.width + self.tracking() * count).max(px(1.));
        self.layout.closest_index_for_x(x * scale.max(0.))
    }

    fn paint(&self, baseline: Point<Pixels>, window: &mut Window, _cx: &mut App) {
        let (ascent, descent) = {
            let system = window.text_system();
            let font = system.resolve_font(&self.style.font);
            (
                system.ascent(font, self.style.size),
                system.descent(font, self.style.size).abs(),
            )
        };
        if let Some((colour, pad)) = self.style.pill {
            let left = if self.ends.0 { pad } else { px(0.) };
            let right = if self.ends.1 { pad } else { px(0.) };
            let bounds = Bounds::new(
                point(baseline.x - left, baseline.y - ascent - z(1.)),
                size(self.width + left + right, ascent + descent + z(2.)),
            );
            let radius = z(5.);
            window.paint_quad(fill(bounds, colour).corner_radii(gpui::Corners {
                top_left: if self.ends.0 { radius } else { px(0.) },
                bottom_left: if self.ends.0 { radius } else { px(0.) },
                top_right: if self.ends.1 { radius } else { px(0.) },
                bottom_right: if self.ends.1 { radius } else { px(0.) },
            }));
        }
        let tracking = self.tracking();
        for run in &self.layout.runs {
            for glyph in &run.glyphs {
                let at = baseline + glyph.position + point(tracking * glyph.index as f32, px(0.));
                // A glyph that can't be drawn is left out; nothing better can be done here.
                let _ = if glyph.is_emoji {
                    window.paint_emoji(at, run.font_id, glyph.id, self.layout.font_size)
                } else {
                    if self.bolder {
                        let again = at + point(bolder_shift(self.style.size), px(0.));
                        let _ = window.paint_glyph(
                            again,
                            run.font_id,
                            glyph.id,
                            self.layout.font_size,
                            self.style.colour,
                        );
                    }
                    window.paint_glyph(
                        at,
                        run.font_id,
                        glyph.id,
                        self.layout.font_size,
                        self.style.colour,
                    )
                };
            }
        }
        let thickness = z(1.).max(px(1.));
        for (shown, y) in [
            (self.style.underline, z(3.)),
            (self.style.strike, -ascent * 0.3),
        ] {
            if shown {
                let line = Bounds::new(baseline + point(px(0.), y), size(self.width, thickness));
                window.paint_quad(fill(line, self.style.colour));
            }
        }
    }
}

/// The spans' pieces within `range`, with whether each has its span's start and end.
fn pieces_of(
    spans: &[Span],
    range: Range<usize>,
) -> impl Iterator<Item = (Range<usize>, &Style, (bool, bool))> {
    let mut start = 0;
    spans.iter().filter_map(move |span| {
        let whole = start..start + span.len;
        start = whole.end;
        let piece = whole.start.max(range.start)..whole.end.min(range.end);
        (piece.start < piece.end).then(|| {
            (
                piece.clone(),
                &span.style,
                (piece.start == whole.start, piece.end == whole.end),
            )
        })
    })
}

fn shape(text: &str, style: &Style, window: &Window) -> Arc<LineLayout> {
    // A tab has no glyph of its own; one space per tab keeps the byte offsets.
    let text: SharedString = if text.contains('\t') {
        text.replace('\t', " ").into()
    } else {
        text.to_owned().into()
    };
    let run = TextRun {
        len: text.len(),
        font: style.font.clone(),
        color: style.colour,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window
        .text_system()
        .layout_line(&text, style.size, &[run], None)
}

fn row_of(text: &str, range: Range<usize>, spans: &[Span], hard_end: bool, window: &Window) -> Row {
    let mut x = px(0.);
    let mut pieces = Vec::new();
    for (piece, style, ends) in pieces_of(spans, range.clone()) {
        let layout = shape(&text[piece.clone()], style, window);
        let pad = style.pill.map_or(px(0.), |(_, pad)| pad);
        if ends.0 {
            x += pad;
        }
        let bolder = lacks_bold(&style.font, window);
        let width = layout.width + tracking(style, bolder) * layout.len as f32;
        pieces.push(Piece {
            range: piece,
            x,
            width,
            layout,
            style: style.clone(),
            ends,
            bolder,
        });
        x += width;
        if ends.1 {
            x += pad;
        }
    }
    let mut row = Row {
        range: range.clone(),
        width: x,
        hard_end,
        pieces,
    };
    if !hard_end {
        // Spaces at a wrap hang: they don't count in the row's width.
        let visible = text[range.clone()].trim_end_matches(' ').len() + range.start;
        if visible < range.end {
            row.width = row.x_of(visible);
        }
    }
    row
}

/// Adds one line of `text` (no newline in it) to `rows`, broken where it is too wide.
fn break_line(
    text: &str,
    line: Range<usize>,
    spans: &[Span],
    wrap: Option<Pixels>,
    rows: &mut Vec<Row>,
    window: &Window,
) {
    let whole = row_of(text, line.clone(), spans, true, window);
    let Some(wrap) = wrap.filter(|wrap| whole.width > *wrap && *wrap > px(0.)) else {
        rows.push(whole);
        return;
    };
    let source = &text[line.clone()];
    let mut start = line.start;
    let places = whole.places();
    let x_of = |index: usize| places[index - line.start];
    let mut last_fit = None; // the last place the row could end
    let breaks = linebreaks(source).filter(|(_, kind)| *kind == BreakOpportunity::Allowed);
    let ends = breaks.map(|(at, _)| line.start + at).chain([line.end]);
    let width_to = |start: usize, end: usize| {
        let visible = start + text[start..end].trim_end_matches(' ').len();
        x_of(visible) - x_of(start)
    };
    for end in ends {
        while start < end && width_to(start, end) > wrap {
            let stop = match last_fit.take() {
                Some(stop) => stop,
                // One word wider than the row: break it at the last character that fits.
                None => {
                    let mut stop = start;
                    for (at, grapheme) in text[start..end].grapheme_indices(true) {
                        let next = start + at + grapheme.len();
                        if stop > start && x_of(next) - x_of(start) > wrap {
                            break;
                        }
                        stop = next;
                    }
                    stop
                }
            };
            rows.push(row_of(text, start..stop, spans, false, window));
            start = stop;
        }
        if start < end {
            last_fit = Some(end);
        }
    }
    if start < line.end {
        rows.push(row_of(text, start..line.end, spans, true, window));
    } else if let Some(row) = rows.last_mut() {
        row.hard_end = true;
    }
}

/// CSS's `text-wrap: pretty`, as Chromium has it: where the last row of a paragraph is one word,
/// shorter than a third of the width, its last rows are broken again so that it has two.
fn fill_last_row(text: &str, spans: &[Span], rows: &mut Vec<Row>, wrap: Pixels, window: &Window) {
    const ROWS: usize = 4;
    let Some(last) = rows.last() else { return };
    let least = wrap / 3.;
    let wrapped = rows[..rows.len() - 1]
        .iter()
        .rev()
        .take_while(|row| !row.hard_end)
        .count();
    let breaks = |range: Range<usize>| {
        linebreaks(&text[range])
            .filter(|(_, kind)| *kind == BreakOpportunity::Allowed)
            .map(|(at, _)| at)
    };
    let one_word = breaks(last.range.clone()).next().is_none();
    if last.width >= least || wrapped == 0 || !one_word {
        return;
    }
    let count = (wrapped + 1).min(ROWS);
    let first = rows.len() - count;
    let (start, end) = (rows[first].range.start, last.range.end);
    let whole = row_of(text, start..end, spans, true, window);
    let width = |from: usize, to: usize| {
        let visible = from + text[from..to].trim_end_matches(' ').len();
        whole.x_of(visible) - whole.x_of(from)
    };
    let mut places = vec![start];
    places.extend(
        breaks(start..end)
            .map(|at| start + at)
            .filter(|at| *at < end),
    );
    places.push(end);
    // The best way to come to each place in some number of rows: what it costs, and from where.
    let mut best = vec![vec![None::<(f32, usize)>; places.len()]; count + 1];
    best[0][0] = Some((0., 0));
    for row in 1..=count {
        for to in 1..places.len() {
            for from in (0..to).rev() {
                let used = width(places[from], places[to]);
                if used > wrap {
                    break;
                }
                let Some((before, _)) = best[row - 1][from] else {
                    continue;
                };
                let is_last = to + 1 == places.len();
                let spare = f32::from(wrap - used);
                if is_last && to - from < 2 {
                    continue;
                }
                let cost = before + if is_last { 0. } else { spare * spare };
                if best[row][to].is_none_or(|(known, _)| cost < known) {
                    best[row][to] = Some((cost, from));
                }
            }
        }
    }
    let mut to = places.len() - 1;
    let mut again = Vec::new();
    for row in (1..=count).rev() {
        // A word wider than the row has no such places.
        let Some((_, from)) = best[row][to] else {
            return;
        };
        again.push(row_of(
            text,
            places[from]..places[to],
            spans,
            to + 1 == places.len(),
            window,
        ));
        to = from;
    }
    rows.truncate(first);
    rows.extend(again.into_iter().rev());
}

pub fn previous_boundary(text: &str, index: usize) -> usize {
    text[..index]
        .graphemes(true)
        .next_back()
        .map_or(0, |last| index - last.len())
}

pub fn next_boundary(text: &str, index: usize) -> usize {
    text[index..]
        .graphemes(true)
        .next()
        .map_or(text.len(), |next| index + next.len())
}

/// The width of `count` zeros: CSS's `ch`.
pub fn ch(count: f32, style: &Style, window: &Window) -> Pixels {
    let system = window.text_system();
    let font = system.resolve_font(&style.font);
    system
        .ch_advance(font, style.size)
        .unwrap_or(style.size / 2.)
        * count
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Align {
    #[default]
    Left,
    Centre,
    Right,
}

/// The last layout, with the width it was made for.
type LaidOut = Rc<RefCell<Option<(Option<Pixels>, Rc<TextLayout>)>>>;

/// A paragraph of mixed styles, with links that open in the browser.
pub struct RichText {
    id: ElementId,
    text: SharedString,
    spans: Rc<Vec<Span>>,
    base: Style,
    line_height: Pixels,
    links: Rc<Vec<String>>,
    place: Option<Place>,
    align: Align,
    balance: bool,
    pretty: bool,
    unwrapped: bool,
    truncate: bool,
    selectable: Option<After>,
    laid_out: LaidOut,
}

impl RichText {
    pub fn new(
        id: impl Into<ElementId>,
        text: impl Into<SharedString>,
        spans: Vec<Span>,
        base: Style,
        line_height: Pixels,
    ) -> Self {
        Self {
            id: id.into(),
            text: text.into(),
            spans: Rc::new(spans),
            base,
            line_height,
            links: Rc::default(),
            place: None,
            align: Align::Left,
            balance: false,
            pretty: false,
            unwrapped: false,
            truncate: false,
            selectable: None,
            laid_out: Rc::default(),
        }
    }

    /// The targets `Style::link` counts into.
    pub fn links(mut self, links: Vec<String>) -> Self {
        self.links = Rc::new(links);
        self
    }

    /// What it is in, for a copy.
    pub fn place(mut self, place: Place) -> Self {
        self.place = Some(place);
        self
    }

    pub fn align(mut self, align: Align) -> Self {
        self.align = align;
        self
    }

    /// Rows of about the same length, for headings.
    pub fn balance(mut self) -> Self {
        self.balance = true;
        self
    }

    /// No last row of only a word or two, for paragraphs.
    pub fn pretty(mut self) -> Self {
        self.pretty = true;
        self
    }

    /// As wide as its longest line, whatever room there is.
    pub fn unwrapped(mut self) -> Self {
        self.unwrapped = true;
        self
    }

    /// Can be selected with the pointer and copied; `after` it comes the next text.
    pub fn selectable(mut self, after: After) -> Self {
        self.selectable = Some(after);
        self
    }

    /// One row, cut short with an ellipsis.
    pub fn truncate(mut self) -> Self {
        self.truncate = true;
        self
    }

    /// The width without wrapping.
    pub fn natural_width(&self, window: &Window) -> Pixels {
        TextLayout::new(
            &self.text,
            &self.spans,
            &self.base,
            self.line_height,
            None,
            window,
        )
        .width
    }

    fn label_of(&self, link: usize) -> String {
        let mut at = 0;
        let mut label = String::new();
        for span in self.spans.iter() {
            if span.style.link == Some(link) {
                label.push_str(self.text.get(at..at + span.len).unwrap_or_default());
            }
            at += span.len;
        }
        label
    }

    fn measure(&self) -> impl Fn(Option<Pixels>, &Window) -> Rc<TextLayout> + 'static {
        let (text, spans, base) = (self.text.clone(), self.spans.clone(), self.base.clone());
        let (line_height, balance, laid_out) =
            (self.line_height, self.balance, self.laid_out.clone());
        let (truncate, pretty, align) = (self.truncate, self.pretty, self.align);
        let unwrapped = self.unwrapped;
        move |width, window| {
            let width = width.filter(|_| !unwrapped);
            if let Some((known, layout)) = &*laid_out.borrow()
                && *known == width
            {
                return layout.clone();
            }
            let lay_out = |width| TextLayout::new(&text, &spans, &base, line_height, width, window);
            let mut layout = lay_out(if truncate { None } else { width });
            if let (true, Some(width)) = (truncate, width)
                && layout.width > width.ceil()
            {
                let room = width - lay_out_plain("…", &base, line_height, window).width;
                let (cut, _) = layout.index_at(0, room.max(px(0.)), &text);
                let kept = text[..cut].trim_end();
                let mut left = kept.len();
                let mut cut_spans: Vec<Span> = Vec::new();
                for span in spans.iter() {
                    let len = span.len.min(left);
                    left -= len;
                    if len > 0 {
                        cut_spans.push(Span {
                            len,
                            style: span.style.clone(),
                        });
                    }
                }
                cut_spans.push(Span {
                    len: left + "…".len(),
                    style: base.clone(),
                });
                let shown = format!("{kept}…");
                layout = TextLayout::new(&shown, &cut_spans, &base, line_height, None, window);
            }
            if let (true, Some(width), 2..=6) = (balance, width, layout.rows.len()) {
                // The narrowest width with the same number of rows.
                let (mut low, mut high) = (width / 2., width);
                while high - low > px(4.) {
                    let middle = (low + high) / 2.;
                    if lay_out(Some(middle)).rows.len() > layout.rows.len() {
                        low = middle
                    } else {
                        high = middle
                    }
                }
                layout = lay_out(Some(high));
            }
            if let (true, Some(width)) = (pretty, width) {
                fill_last_row(&text, &spans, &mut layout.rows, width, window);
            }
            layout.align(align);
            let layout = Rc::new(layout);
            *laid_out.borrow_mut() = Some((width, layout.clone()));
            layout
        }
    }
}

fn lay_out_plain(text: &str, base: &Style, line_height: Pixels, window: &Window) -> TextLayout {
    TextLayout::new(
        text,
        &[Span {
            len: text.len(),
            style: base.clone(),
        }],
        base,
        line_height,
        None,
        window,
    )
}

pub struct Prepared {
    hitbox: Option<Hitbox>,
    layout: Rc<TextLayout>,
    origin: Point<Pixels>,
    links: Vec<AnyElement>,
}

impl Element for RichText {
    type RequestLayoutState = ();
    type PrepaintState = Prepared;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        _cx: &mut App,
    ) -> (LayoutId, ()) {
        let measure = self.measure();
        let id = window.request_measured_layout(
            BoxStyle::default(),
            move |known, available, window, _| {
                let width = known.width.or(match available.width {
                    AvailableSpace::Definite(width) => Some(width),
                    AvailableSpace::MinContent => Some(px(1.)),
                    AvailableSpace::MaxContent => None,
                });
                let layout = measure(width, window);
                // Rounded up: laid out again at this width, it must break the same way.
                size(known.width.unwrap_or(layout.width.ceil()), layout.height())
            },
        );
        (id, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Prepared {
        let layout = self.measure()(Some(bounds.size.width), window);
        let spare = (bounds.size.width - layout.width).max(px(0.));
        let origin = bounds.origin
            + match self.align {
                Align::Left => Point::default(),
                Align::Centre => point(spare / 2., px(0.)),
                Align::Right => point(spare, px(0.)),
            };
        // Under the links, which have a pointer of their own.
        let hitbox = self
            .selectable
            .map(|_| window.insert_hitbox(bounds, HitboxBehavior::Normal));
        let mut links = Vec::new();
        for (at, (link, _, place)) in layout.links().into_iter().enumerate() {
            let Some(target) = self.links.get(link).cloned() else {
                continue;
            };
            // The text's own height, so a hover's underline sits just below it.
            let inset = ((self.line_height - self.base.size * 1.3) / 2.).max(px(0.));
            let first = at == 0 || links.len() <= link;
            let mut element = div()
                .id(("link", at))
                .role(gpui::accesskit::Role::Link)
                .aria_label(target.clone())
                .when(first, |link| link.focusable().tab_index(0))
                .cursor_pointer()
                .w(place.size.width)
                .h(place.size.height - inset * 2.)
                .rounded(z(R_INSET / 3.))
                .hover(|style| style.border_b_1().border_color(hex(ACC)))
                .focus_visible(|style| style.shadow(focus_ring(1., super::theme::PAGE)))
                .on_mouse_down(MouseButton::Left, {
                    let target = target.clone();
                    let label = self.label_of(link);
                    move |event, _, cx| {
                        cx.stop_propagation();
                        let whole = crate::links::external_url(&target);
                        let url = whole.unwrap_or_else(|| target.clone());
                        let label = label.clone();
                        selection::pressed_on(event.position, Grab::Link { url, label });
                    }
                })
                .on_click(move |event, _, cx| {
                    cx.stop_propagation();
                    // It was dragged, and let go on itself.
                    if let gpui::ClickEvent::Mouse(click) = event
                        && (click.up.position - click.down.position).magnitude() > 3.
                    {
                        return;
                    }
                    if let Some(url) = crate::links::external_url(&target) {
                        cx.open_url(&url);
                    }
                })
                .on_key_down(|event, _, cx| {
                    // Enter follows the link instead of editing the cell it is in.
                    if event.keystroke.key == "enter" {
                        cx.stop_propagation();
                    }
                })
                .into_any_element();
            element.prepaint_as_root(
                origin + place.origin + point(px(0.), inset),
                size(AvailableSpace::MinContent, AvailableSpace::MinContent),
                window,
                cx,
            );
            links.push(element);
        }
        Prepared {
            hitbox,
            layout,
            origin,
            links,
        }
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        prepared: &mut Prepared,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let (Some(after), Some(id)) = (self.selectable, id) {
            if let Some(hitbox) = &prepared.hitbox {
                window.set_cursor_style(CursorStyle::IBeam, hitbox);
            }
            selection::paint(
                selection::Key::Element(id.clone()),
                self.text.clone(),
                prepared.layout.clone(),
                prepared.origin,
                after,
                Rich {
                    spans: self.spans.clone(),
                    weight: self.base.font.weight.0,
                    links: self.links.clone(),
                    place: self.place.take(),
                },
                window,
            );
        }
        for link in &mut prepared.links {
            link.paint(window, cx);
        }
        prepared.layout.paint(prepared.origin, window, cx);
    }
}
