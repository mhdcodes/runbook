//! The text editors: a shell cell's command, a markdown cell's source, and one-line fields.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{
    App, AvailableSpace, Bounds, ClipboardItem, Context, CursorStyle, DragMoveEvent, ElementId,
    ElementInputHandler, Entity, EntityInputHandler, EventEmitter, ExternalPaths, FocusHandle,
    GlobalElementId, InspectorElementId, KeyDownEvent, Keystroke, LayoutId, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, SharedString, Style as BoxStyle,
    Subscription, Task, UTF16Selection, Window, div, fill, point, px, size,
};

use super::buffer::{Buffer, EditKind, as_link};
use super::markdown::{Colouring, heading_size, highlight, prose_style};
use super::reveal::reveal;
use super::selection;
use super::shell_syntax::{self, Token};
use super::text::{Span, Style, TextLayout, ch, next_boundary, previous_boundary};
use super::theme::{
    ACC, BODY, FAINT, INK, MUTED, hex, italic, mono_font, sans_font, selection as selection_colour,
    z, zoom,
};

use super::picture::{Canvas, Picture};
use crate::drag;

/// Text on its way, with the button held.
struct Dragged {
    /// The editor it is in, if that isn't the page.
    from: Option<Entity<Editor>>,
    /// An image has none.
    text: Option<String>,
}

thread_local! {
    static DRAGGED: RefCell<Option<Dragged>> = const { RefCell::new(None) };
}

/// Drags what is grabbed on the page.
pub fn drag_from_page(text: Option<String>, payload: drag::Payload, picture: Option<Picture>) {
    drag::start(payload, picture);
    DRAGGED.set(Some(Dragged { from: None, text }));
}

pub fn is_dragging_text() -> bool {
    DRAGGED.with_borrow(Option::is_some)
}

/// Leaves the text where it was. True if some was being dragged.
pub fn cancel_drag() -> bool {
    DRAGGED.take().is_some()
}

/// A file's text; nothing for one that isn't text.
fn read_text(path: &std::path::Path) -> Option<String> {
    let text = String::from_utf8_lossy(&std::fs::read(path).ok()?).into_owned();
    let control = |c: &u8| matches!(c, 0..=8 | 14..=31);
    let binary = text
        .as_bytes()
        .windows(2)
        .any(|two| two.iter().all(control));
    (!binary).then_some(text)
}

/// How long the caret is shown, then hidden.
const BLINK: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// One line, in the interface font at a size, line height and weight.
    Field {
        size: f32,
        line: f32,
        weight: f32,
        tracking: f32,
    },
    Shell,
    Markdown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditorEvent {
    Changed,
    Blurred,
}

/// One line of the document, laid out. Kept while its text and look stay the same.
struct DocLine {
    text: SharedString,
    spans: Vec<Span>,
    base: Style,
    layout: Rc<TextLayout>,
}

struct LaidOut {
    lines: Vec<Rc<DocLine>>,
    /// Where each line starts in the text, and its top.
    starts: Vec<usize>,
    tops: Vec<Pixels>,
    height: Pixels,
    gutter: Pixels,
    version: u64,
    width: Option<Pixels>,
    zoom: f32,
}

enum Dragging {
    Characters,
    /// From the word or line first clicked.
    Words(Range<usize>),
    Lines(Range<usize>),
}

pub struct Editor {
    pub focus: FocusHandle,
    kind: Kind,
    buffer: Buffer,
    placeholder: SharedString,
    /// What an input method is composing.
    marked: Option<Range<usize>>,
    /// The caret is at the end of a wrapped row rather than the start of the next.
    at_row_end: bool,
    /// The column that moving up and down keeps to.
    goal: Option<Pixels>,
    laid_out: Option<LaidOut>,
    /// Where the text was last painted, without the gutter and padding.
    bounds: Bounds<Pixels>,
    scroll_x: Pixels,
    dragging: Option<Dragging>,
    /// Pressed on the selection: a drag of its text, or else a click to put the caret there.
    pressed: Option<Point<Pixels>>,
    /// Where dragged text would go.
    drop_at: Option<usize>,
    reveal_caret: bool,
    blink_from: Instant,
    blinking: Option<Task<()>>,
    /// The last line copied without a selection; pasting it puts it in as a line.
    copied_line: Option<String>,
    _subscriptions: [Subscription; 2],
}

impl EventEmitter<EditorEvent> for Editor {}

impl Editor {
    pub fn new(
        kind: Kind,
        text: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle().tab_index(0).tab_stop(true);
        let subscriptions = [
            cx.on_focus(&focus, window, |this, window, cx| {
                if matches!(this.kind, Kind::Field { .. }) && window.last_input_was_keyboard() {
                    this.buffer.select_all();
                }
                this.reveal_caret = true;
                this.restart_blinking(cx);
            }),
            cx.on_blur(&focus, window, |this, _, cx| {
                this.blinking = None;
                this.marked = None;
                cx.emit(EditorEvent::Blurred);
                cx.notify();
            }),
        ];
        Self {
            focus,
            kind,
            buffer: Buffer::new(text),
            placeholder: SharedString::default(),
            marked: None,
            at_row_end: false,
            goal: None,
            laid_out: None,
            bounds: Bounds::default(),
            scroll_x: px(0.),
            dragging: None,
            pressed: None,
            drop_at: None,
            reveal_caret: false,
            blink_from: Instant::now(),
            blinking: None,
            copied_line: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn placeholder(mut self, text: impl Into<SharedString>) -> Self {
        self.placeholder = text.into();
        self
    }

    pub fn text(&self) -> &str {
        self.buffer.text()
    }

    /// Replaces the document, dropping its history. No event: the owner knows.
    pub fn set_text(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        let version = self.buffer.version;
        self.buffer = Buffer::new(text);
        self.buffer.version = version + 1;
        self.marked = None;
        self.scroll_x = px(0.);
        cx.notify();
    }

    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        self.buffer.select_all();
        cx.notify();
    }

    fn restart_blinking(&mut self, cx: &mut Context<Self>) {
        self.blink_from = Instant::now();
        self.blinking = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(BLINK).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        }));
    }

    fn after_move(&mut self, cx: &mut Context<Self>) {
        self.reveal_caret = true;
        self.restart_blinking(cx);
        cx.notify();
    }

    /// Runs an edit, and says so when it changed the text.
    fn change(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut Buffer)) {
        let version = self.buffer.version;
        edit(&mut self.buffer);
        self.goal = None;
        self.at_row_end = false;
        if self.buffer.version != version {
            cx.emit(EditorEvent::Changed);
        }
        self.after_move(cx);
    }

    fn move_to(&mut self, index: usize, extend: bool, cx: &mut Context<Self>) {
        self.buffer.move_to(index, extend);
        self.goal = None;
        self.at_row_end = false;
        self.after_move(cx);
    }

    fn is_field(&self) -> bool {
        matches!(self.kind, Kind::Field { .. })
    }

    // Layout.

    /// Each line's text style, and its runs.
    fn looks(&self) -> Vec<(Style, Pixels, Vec<Span>)> {
        let text = self.buffer.text();
        match self.kind {
            Kind::Field {
                size,
                line,
                weight,
                tracking,
            } => {
                let mut base = Style::new(sans_font(weight), z(size), hex(INK));
                base.tracking = tracking;
                vec![(
                    base.clone(),
                    z(line),
                    vec![Span {
                        len: text.len(),
                        style: base,
                    }],
                )]
            }
            Kind::Shell => {
                let base = Style::new(mono_font(400.), z(14.), hex(INK));
                let styled = |token| {
                    let mut style = base.clone();
                    style.colour = hex(match token {
                        Token::Plain => INK,
                        Token::Command => ACC,
                        Token::Flag => 0xe5c07b,
                        Token::Text => 0xa6d99b,
                        Token::Variable => 0x86d4e0,
                        Token::Number => 0xe9c97a,
                        Token::Operator | Token::Comment => FAINT,
                    });
                    if token == Token::Comment {
                        style.font = italic(style.font);
                    }
                    style
                };
                shell_syntax::highlight(text)
                    .into_iter()
                    .map(|runs| {
                        let spans = runs.into_iter().map(|(len, token)| Span {
                            len,
                            style: styled(token),
                        });
                        (base.clone(), z(22.), spans.collect())
                    })
                    .collect()
            }
            Kind::Markdown => markdown_looks(text),
        }
    }

    fn lay_out(&mut self, width: Option<Pixels>, window: &Window) {
        if self.laid_out.as_ref().is_some_and(|known| {
            known.version == self.buffer.version && known.width == width && known.zoom == zoom()
        }) {
            return;
        }
        let text = self.buffer.text();
        let count = text.matches('\n').count() + 1;
        let (gutter, wrap) = match self.kind {
            Kind::Field { .. } => (px(0.), None),
            Kind::Shell => {
                let base = Style::new(mono_font(400.), z(14.), hex(INK));
                let digits = ch(count.to_string().len() as f32, &base, window);
                let gutter = z(44.).max(digits + z(16.));
                (
                    gutter,
                    width.map(|width| (width - gutter - z(16.)).max(z(40.))),
                )
            }
            Kind::Markdown => {
                let most = ch(66., &prose_style(), window);
                (px(0.), Some(width.map_or(most, |width| width.min(most))))
            }
        };
        let old = self
            .laid_out
            .take()
            .filter(|old| old.width == width && old.zoom == zoom() && old.gutter == gutter)
            .map(|old| old.lines)
            .unwrap_or_default();
        let looks = self.looks();
        let grown = looks.len() as isize - old.len() as isize;
        let mut lines = Vec::with_capacity(looks.len());
        let mut starts = Vec::with_capacity(looks.len());
        let mut tops = Vec::with_capacity(looks.len());
        let (mut start, mut top) = (0, px(0.));
        for (at, (text, (base, line_height, spans))) in text.split('\n').zip(looks).enumerate() {
            // An edit leaves the lines before it where they were, and those after it moved.
            let known = [Some(at), at.checked_add_signed(-grown)]
                .into_iter()
                .flatten()
                .filter_map(|at| old.get(at))
                .find(|line| {
                    line.text == text
                        && line.spans == spans
                        && line.base == base
                        && line.layout.line_height == line_height
                });
            let line = known.cloned().unwrap_or_else(|| {
                let layout = TextLayout::new(text, &spans, &base, line_height, wrap, window).into();
                Rc::new(DocLine {
                    text: text.to_owned().into(),
                    spans,
                    base,
                    layout,
                })
            });
            starts.push(start);
            tops.push(top);
            start += text.len() + 1;
            top += line.layout.height();
            lines.push(line);
        }
        self.laid_out = Some(LaidOut {
            lines,
            starts,
            tops,
            height: top,
            gutter,
            version: self.buffer.version,
            width,
            zoom: zoom(),
        });
    }

    fn vertical_padding(&self) -> Pixels {
        if self.kind == Kind::Shell {
            z(9.)
        } else {
            px(0.)
        }
    }

    /// The caret's box at an index, from the text's top left.
    fn caret_at(&self, index: usize, at_row_end: bool) -> Option<Bounds<Pixels>> {
        let laid_out = self.laid_out.as_ref()?;
        let line = laid_out.line_of(index);
        let layout = &laid_out.lines[line].layout;
        let (row, x) = layout.position(index - laid_out.starts[line], at_row_end);
        let top = laid_out.tops[line] + layout.line_height * row as f32;
        Some(Bounds::new(point(x, top), size(px(1.), layout.line_height)))
    }

    /// The nearest index to a point, from the text's top left.
    fn index_at(&self, place: Point<Pixels>) -> (usize, bool) {
        let Some(laid_out) = &self.laid_out else {
            return (0, false);
        };
        if place.y < px(0.) && !self.is_field() {
            return (0, false);
        }
        if place.y >= laid_out.height && !self.is_field() {
            return (self.buffer.text().len(), false);
        }
        let line = laid_out
            .tops
            .iter()
            .rposition(|top| *top <= place.y)
            .unwrap_or(0);
        let known = &laid_out.lines[line];
        let row = ((place.y - laid_out.tops[line]) / known.layout.line_height).max(0.) as usize;
        let row = row.min(known.layout.rows.len().saturating_sub(1));
        let (index, at_end) = known.layout.index_at(row, place.x, &known.text);
        (laid_out.starts[line] + index, at_end)
    }

    fn index_at_window(&self, position: Point<Pixels>) -> (usize, bool) {
        self.index_at(position - self.bounds.origin + point(self.scroll_x, px(0.)))
    }

    /// One row up or down, or several. False at the first or last row.
    fn move_rows(&mut self, rows: isize, extend: bool, cx: &mut Context<Self>) {
        let selection = self.buffer.selection();
        let from = if extend || selection.is_empty() {
            self.buffer.head
        } else if rows < 0 {
            selection.start
        } else {
            selection.end
        };
        let Some(caret) = self.caret_at(from, self.at_row_end && from == self.buffer.head) else {
            return;
        };
        let Some(laid_out) = &self.laid_out else {
            return;
        };
        let goal = self.goal.unwrap_or(caret.left());
        let y = if rows < 0 {
            caret.top() - caret.size.height * (-rows - 1) as f32 - px(1.)
        } else {
            caret.bottom() + caret.size.height * (rows - 1) as f32 + px(1.)
        };
        let (index, at_end) = if y < px(0.) {
            if rows < -1 && caret.top() > px(0.) {
                self.index_at(point(goal, px(0.)))
            } else {
                (0, false)
            }
        } else if y >= laid_out.height {
            if rows > 1 && caret.bottom() < laid_out.height {
                self.index_at(point(goal, laid_out.height - px(1.)))
            } else {
                (self.buffer.text().len(), false)
            }
        } else {
            self.index_at(point(goal, y))
        };
        self.buffer.move_to(index, extend);
        self.at_row_end = at_end;
        self.goal = Some(goal);
        self.after_move(cx);
    }

    /// The start or end of the row the caret is on; Home goes to the first character that
    /// isn't a space, then to the very start.
    fn row_boundary(&self, end: bool) -> (usize, bool) {
        let index = self.buffer.head;
        let Some(laid_out) = &self.laid_out else {
            return (index, false);
        };
        let line = laid_out.line_of(index);
        let (start, known) = (laid_out.starts[line], &laid_out.lines[line]);
        let (row, _) = known.layout.position(index - start, self.at_row_end);
        let row = &known.layout.rows[row];
        if end {
            return known
                .layout
                .index_at(
                    known.layout.position(index - start, self.at_row_end).0,
                    px(f32::MAX / 4.),
                    &known.text,
                )
                .pipe(|(at, at_end)| (start + at, at_end));
        }
        let text = &known.text[row.range.clone()];
        let indent = row.range.start + text.len() - text.trim_start().len();
        let first = start
            + if indent < row.range.end {
                indent
            } else {
                row.range.start
            };
        (
            if index == first || self.is_field() {
                start + row.range.start
            } else {
                first
            },
            false,
        )
    }

    fn page_rows(&self, window: &Window) -> isize {
        ((window.viewport_size().height / z(22.)) as isize - 4).max(1)
    }

    // Keys.

    /// Runs the key's command. False if it has none here: it may be text, or the page's.
    fn key(&mut self, stroke: &Keystroke, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let modifiers = stroke.modifiers;
        if modifiers.platform || modifiers.function {
            return false;
        }
        let (ctrl, alt, shift) = (modifiers.control, modifiers.alt, modifiers.shift);
        let head = self.buffer.head;
        let selection = self.buffer.selection();
        let len = self.buffer.text().len();
        let field = self.is_field();
        match stroke.key.as_str() {
            "left" | "right" if !alt => {
                let forward = stroke.key == "right";
                let to = if ctrl {
                    self.buffer.group_boundary(head, forward)
                } else if !selection.is_empty() && !shift {
                    if forward {
                        selection.end
                    } else {
                        selection.start
                    }
                } else if forward {
                    next_boundary(self.buffer.text(), head)
                } else {
                    previous_boundary(self.buffer.text(), head)
                };
                self.move_to(to, shift, cx);
            }
            "left" | "right" if !field && !ctrl => {
                let forward = stroke.key == "right";
                let to = self
                    .buffer
                    .matching_bracket()
                    .filter(|to| (*to > head) == forward);
                self.move_to(
                    to.unwrap_or_else(|| self.buffer.group_boundary(head, forward)),
                    shift,
                    cx,
                );
            }
            "up" | "down" if !field && alt && !ctrl => {
                let down = stroke.key == "down";
                self.change(cx, |buffer| {
                    if shift {
                        buffer.copy_lines(down)
                    } else {
                        buffer.move_lines(down)
                    }
                });
            }
            "up" | "down" if !ctrl && !alt => {
                let down = stroke.key == "down";
                if field {
                    self.move_to(if down { len } else { 0 }, shift, cx);
                } else {
                    self.move_rows(if down { 1 } else { -1 }, shift, cx);
                }
            }
            "pageup" | "pagedown" if !field && !ctrl && !alt => {
                let rows = self.page_rows(window);
                self.move_rows(
                    if stroke.key == "pagedown" {
                        rows
                    } else {
                        -rows
                    },
                    shift,
                    cx,
                );
            }
            "home" | "end" if ctrl => {
                self.move_to(if stroke.key == "end" { len } else { 0 }, shift, cx)
            }
            "home" | "end" if !alt => {
                let (to, at_row_end) = self.row_boundary(stroke.key == "end");
                self.move_to(to, shift, cx);
                self.at_row_end = at_row_end;
            }
            "backspace" if !alt => {
                let markdown = self.kind == Kind::Markdown && !ctrl;
                self.change(cx, |buffer| {
                    if !(markdown && buffer.delete_markup()) {
                        buffer.delete_backward(ctrl);
                    }
                });
            }
            "delete" if shift && !ctrl && !alt => self.cut(cx),
            "delete" if !alt => self.change(cx, |buffer| buffer.delete_forward(ctrl)),
            "insert" if ctrl && !shift => self.copy(cx),
            "insert" if shift && !ctrl => self.paste(cx),
            "enter" if !field && ctrl => self.change(cx, Buffer::insert_blank_line),
            "enter" if !field && !alt => {
                let markdown = self.kind == Kind::Markdown;
                self.change(cx, |buffer| {
                    if !(markdown && buffer.continue_markup()) {
                        buffer.new_line();
                    }
                });
            }
            "a" if ctrl && !alt => {
                self.buffer.select_all();
                self.after_move(cx);
                self.reveal_caret = false;
            }
            "c" if ctrl && !alt && !shift => self.copy(cx),
            "x" if ctrl && !alt && !shift => self.cut(cx),
            "v" if ctrl && !alt => self.paste(cx),
            "z" if ctrl && !alt => self.change(cx, |b| if shift { b.redo() } else { b.undo() }),
            "y" if ctrl && !alt => self.change(cx, Buffer::redo),
            "u" if ctrl && !alt && !field => self.change(cx, Buffer::undo_selection),
            "u" if alt && !ctrl && !field => self.change(cx, Buffer::redo_selection),
            "l" if alt && !ctrl && !field => {
                self.buffer.select_line();
                self.after_move(cx);
            }
            "i" if ctrl && !alt && !field => {
                self.buffer.select_more();
                self.after_move(cx);
            }
            "[" | "]" if ctrl && !alt && !field => {
                let more = stroke.key == "]";
                self.change(cx, |buffer| buffer.indent(more));
            }
            "k" if ctrl && shift && !alt && !field => self.change(cx, Buffer::delete_lines),
            "\\" | "|" if ctrl && shift && !alt && !field => {
                if let Some(to) = self.buffer.matching_bracket() {
                    self.move_to(to, false, cx);
                }
            }
            "/" if ctrl && !alt && !field => {
                let shell = self.kind == Kind::Shell;
                self.change(cx, |buffer| {
                    if shell {
                        buffer.toggle_line_comment("#")
                    } else {
                        buffer.toggle_block_comment(true)
                    }
                });
            }
            "a" if alt && shift && !ctrl && self.kind == Kind::Markdown => {
                self.change(cx, |buffer| buffer.toggle_block_comment(false));
            }
            _ => return false,
        }
        true
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // While an input method composes, the keys are its own.
        if self.marked.is_none() && self.key(&event.keystroke, window, cx) {
            window.prevent_default();
            cx.stop_propagation();
        }
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        if !self.buffer.selection().is_empty() {
            self.copied_line = None;
            crate::clipboard::write(self.buffer.selected().to_owned(), cx);
        } else if !self.is_field() {
            let (start, end) = (
                self.buffer.line_start(self.buffer.head),
                self.buffer.line_end(self.buffer.head),
            );
            let line = format!("{}\n", &self.buffer.text()[start..end]);
            self.copied_line = Some(line.clone());
            crate::clipboard::write(line, cx);
        }
    }

    fn cut(&mut self, cx: &mut Context<Self>) {
        self.copy(cx);
        if !self.buffer.selection().is_empty() {
            self.change(cx, |buffer| buffer.delete(buffer.selection()));
        } else if !self.is_field() {
            self.change(cx, Buffer::delete_lines);
        }
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = crate::clipboard::read(cx) {
            self.insert_pasted(&text, cx);
        }
    }

    fn insert_pasted(&mut self, text: &str, cx: &mut Context<Self>) {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        if self.is_field() {
            let text = text.replace('\n', "");
            return self.change(cx, |buffer| buffer.insert(&text, EditKind::Other));
        }
        let selection = self.buffer.selection();
        if selection.is_empty() && self.copied_line.as_deref() == Some(&text) {
            return self.change(cx, |buffer| buffer.paste_lines(&text));
        }
        let link = as_link(&text).filter(|_| self.kind == Kind::Markdown && !selection.is_empty());
        self.change(cx, |buffer| match link {
            Some(link) if !buffer.selected().contains('\n') => {
                let linked = format!("[{}]({link})", buffer.selected());
                buffer.insert(&linked, EditKind::Other);
            }
            _ => buffer.insert(&text, EditKind::Other),
        });
    }

    // The pointer.

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus, cx);
        window.prevent_default();
        cx.stop_propagation();
        let (index, at_row_end) = self.index_at_window(event.position);
        self.goal = None;
        match event.click_count {
            1 if !event.modifiers.shift && self.is_on_selection(event.position) => {
                self.pressed = Some(event.position);
            }
            1 => {
                self.buffer.move_to(index, event.modifiers.shift);
                self.at_row_end = at_row_end;
                self.dragging = Some(Dragging::Characters);
            }
            2 => {
                let word = self.buffer.group_at(index);
                self.buffer.select(word.start, word.end);
                self.dragging = Some(Dragging::Words(word));
            }
            _ => {
                let line = self.line_at(index);
                self.buffer.select(line.start, line.end);
                self.dragging = Some(Dragging::Lines(line));
            }
        }
        self.restart_blinking(cx);
        cx.notify();
    }

    fn is_on_selection(&self, position: Point<Pixels>) -> bool {
        let Some(laid_out) = &self.laid_out else {
            return false;
        };
        let selected = self.buffer.selection();
        let at = position - self.bounds.origin + point(self.scroll_x, px(0.));
        !selected.is_empty()
            && laid_out.lines.iter().enumerate().any(|(line, known)| {
                let start = laid_out.starts[line];
                let end = start + known.text.len();
                if selected.start > end || selected.end < start {
                    return false;
                }
                let part = selected.start.max(start) - start..selected.end.min(end) - start;
                let top = point(px(0.), laid_out.tops[line]);
                let boxes = known.layout.boxes(&part);
                boxes.iter().any(|(_, area)| (*area + top).contains(&at))
            })
    }

    /// The pointer moved with the button held since a press on the selection.
    fn drag_text(
        &mut self,
        position: Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let far = |from: &mut Point<Pixels>| (position - *from).magnitude() > 3.;
        let Some(from) = self.pressed.take_if(far) else {
            return false;
        };
        let text = self.buffer.selected().to_owned();
        drag::start(drag::payload(&text, None), self.picture(from, window));
        DRAGGED.set(Some(Dragged {
            from: Some(cx.entity()),
            text: Some(text),
        }));
        true
    }

    /// The selection as it is dragged from `pointer`.
    fn picture(&self, pointer: Point<Pixels>, window: &Window) -> Option<Picture> {
        let laid_out = self.laid_out.as_ref()?;
        let origin = self.bounds.origin - point(self.scroll_x, px(0.));
        let selected = self.buffer.selection();
        let mut view = Bounds::new(Point::default(), window.viewport_size());
        if self.is_field() {
            view = view.intersect(&self.bounds);
        }
        let lines = laid_out.lines.iter().zip(&laid_out.starts);
        let parts: Vec<_> = lines
            .zip(&laid_out.tops)
            .filter_map(|((line, start), top)| {
                let end = start + line.text.len();
                let part = selected.start.max(*start)..selected.end.min(end);
                (part.start < part.end).then(|| (line, part.start - start..part.end - start, *top))
            })
            .collect();
        let boxes = parts.iter().flat_map(|(line, part, top)| {
            let place = origin + point(px(0.), *top);
            let boxes = line.layout.boxes(part).into_iter();
            boxes.map(move |(_, area)| (area + place).intersect(&view))
        });
        let area = boxes
            .filter(|area| area.size.width > px(0.) && area.size.height > px(0.))
            .reduce(|a, b| a.union(&b))?;
        let mut canvas = Canvas::new(area, drag::scale(window));
        for (line, part, top) in parts {
            let place = origin + point(px(0.), top);
            line.layout.draw(&line.text, &part, place, &mut canvas);
        }
        Some(canvas.finish(pointer))
    }

    /// Released without a drag: the caret goes there after all.
    fn click_selection(&mut self, cx: &mut Context<Self>) {
        if let Some(position) = self.pressed.take() {
            let (index, at_row_end) = self.index_at_window(position);
            self.buffer.move_to(index, false);
            self.at_row_end = at_row_end;
            self.restart_blinking(cx);
            cx.notify();
        }
    }

    fn drag_over(&mut self, at: Option<Point<Pixels>>, cx: &mut Context<Self>) {
        let at = at.map(|at| self.index_at_window(at).0);
        if at != self.drop_at {
            self.drop_at = at;
            cx.notify();
        }
    }

    /// Dragged text is let go over this editor: it moves here, or with Ctrl is copied.
    fn drop_text(
        &mut self,
        at: Point<Pixels>,
        copies: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dragged) = DRAGGED.take() else {
            return;
        };
        self.drop_at = None;
        let Some(text) = dragged.text else {
            return;
        };
        let (at, _) = self.index_at_window(at);
        if dragged.from == Some(cx.entity()) && !copies {
            let from = self.buffer.selection();
            if !(from.start..=from.end).contains(&at) {
                self.change(cx, |buffer| buffer.move_selected(at));
            }
        } else {
            if let Some(from) = dragged.from.filter(|_| !copies) {
                from.update(cx, |editor, cx| {
                    editor.change(cx, |buffer| buffer.delete(buffer.selection()));
                });
            }
            self.insert_dropped(at, &text, cx);
        }
        window.focus(&self.focus, cx);
    }

    /// Puts text in, and selects it.
    fn insert_dropped(&mut self, at: usize, text: &str, cx: &mut Context<Self>) {
        let mut text = text.replace("\r\n", "\n");
        if self.is_field() {
            text = text.replace('\n', "");
        }
        self.change(cx, |buffer| {
            let selection = (at, at + text.len());
            buffer.edit(vec![(at..at, text)], selection, EditKind::Other);
        });
    }

    /// Text files let go over a cell's editor: what is in them goes there.
    fn drop_files(&mut self, files: &ExternalPaths, window: &mut Window, cx: &mut Context<Self>) {
        self.drop_at = None;
        let (at, _) = self.index_at_window(window.mouse_position());
        let texts: Vec<_> = match drag::dropped(files.paths()) {
            drag::Contents::Text(text) => vec![text],
            drag::Contents::Files(files) if !self.is_field() => {
                files.iter().filter_map(|path| read_text(path)).collect()
            }
            _ => Vec::new(),
        };
        if !texts.is_empty() {
            self.insert_dropped(at, &texts.join("\n"), cx);
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    fn line_at(&self, index: usize) -> Range<usize> {
        let end = self.buffer.line_end(index);
        self.buffer.line_start(index)..(end + 1).min(self.buffer.text().len())
    }

    fn on_drag(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let (index, at_row_end) = self.index_at_window(position);
        let around = |first: &Range<usize>, now: Range<usize>| {
            if now.start < first.start {
                (first.end, now.start)
            } else {
                (first.start, now.end.max(first.end))
            }
        };
        let (anchor, head) = match &self.dragging {
            None => return,
            Some(Dragging::Characters) => (self.buffer.anchor, index),
            Some(Dragging::Words(first)) => around(first, self.buffer.group_at(index)),
            Some(Dragging::Lines(first)) => around(first, self.line_at(index)),
        };
        if (anchor, head) != (self.buffer.anchor, self.buffer.head) {
            self.buffer.select(anchor, head);
            self.at_row_end = at_row_end;
            self.after_move(cx);
        }
    }

    fn on_drag_end(&mut self, cx: &mut Context<Self>) {
        self.dragging = None;
        if !self.buffer.selection().is_empty() {
            cx.write_to_primary(ClipboardItem::new_string(self.buffer.selected().to_owned()));
        }
    }

    fn on_middle_click(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus, cx);
        window.prevent_default();
        cx.stop_propagation();
        if let Some(text) = cx.read_from_primary().and_then(|item| item.text()) {
            let (index, _) = self.index_at_window(event.position);
            self.buffer.select(index, index);
            self.insert_pasted(&text, cx);
        }
    }

    // Input methods count in UTF-16.

    fn index_of_utf16(&self, offset: usize) -> usize {
        let mut units = 0;
        for (at, c) in self.buffer.text().char_indices() {
            if units >= offset {
                return at;
            }
            units += c.len_utf16();
        }
        self.buffer.text().len()
    }

    fn to_utf16(&self, offset: usize) -> usize {
        self.buffer.text()[..offset].encode_utf16().count()
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.to_utf16(range.start)..self.to_utf16(range.end)
    }

    fn range_index_of_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.index_of_utf16(range.start)..self.index_of_utf16(range.end)
    }
}

trait Pipe: Sized {
    fn pipe<R>(self, then: impl FnOnce(Self) -> R) -> R {
        then(self)
    }
}
impl Pipe for (usize, bool) {}

impl LaidOut {
    fn line_of(&self, index: usize) -> usize {
        self.starts
            .partition_point(|start| *start <= index)
            .saturating_sub(1)
    }
}

/// While editing, the text stays where the rendered prose has it: the same font and sizes, with
/// the syntax dimmed rather than hidden.
fn markdown_looks(text: &str) -> Vec<(Style, Pixels, Vec<Span>)> {
    let highlighted = highlight(text);
    let mut runs = highlighted.runs.into_iter().peekable();
    let mut start = 0;
    text.split('\n')
        .enumerate()
        .map(|(at, line)| {
            let level = highlighted
                .headings
                .iter()
                .find(|(line, _)| *line == at)
                .map(|(_, level)| *level);
            let (size, height, tracking) = heading_size(level.unwrap_or(6));
            let mut base = prose_style();
            base.size = z(size);
            base.tracking = tracking;
            let end = start + line.len();
            let mut spans = Vec::new();
            while let Some((range, colouring)) = runs.peek() {
                let part = range.start.max(start)..range.end.min(end);
                if part.start < part.end {
                    spans.push(Span {
                        len: part.len(),
                        style: coloured(&base, *colouring),
                    });
                }
                if range.end > end {
                    break;
                }
                runs.next();
            }
            start = end + 1;
            (base, z(height), spans)
        })
        .collect()
}

fn coloured(base: &Style, colouring: Colouring) -> Style {
    let mut style = base.clone();
    let mut weight = 400.;
    if colouring.quote {
        style.colour = hex(MUTED);
    }
    if colouring.heading {
        (weight, style.colour) = (650., hex(INK));
    }
    if colouring.strong {
        (weight, style.colour) = (600., hex(INK));
    }
    if colouring.link {
        style.colour = hex(ACC);
    }
    style.font = sans_font(weight);
    if colouring.code {
        style.font = mono_font(weight);
        style.size = z(14.5);
        style.colour = hex(INK);
    }
    if colouring.em {
        style.font = italic(style.font);
    }
    if colouring.mark {
        style.colour = hex(FAINT);
    }
    style
}

impl EntityInputHandler for Editor {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_index_of_utf16(&range);
        *actual = Some(self.range_to_utf16(&range));
        Some(self.buffer.text()[range].to_owned())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.buffer.selection()),
            reversed: self.buffer.head < self.buffer.anchor,
        })
    }

    fn set_selected_text_range(
        &mut self,
        range: Range<usize>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = self.range_index_of_utf16(&range);
        self.buffer.select(range.start, range.end);
        self.after_move(cx);
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.to_utf16(self.buffer.text().len()))
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range
            .map(|range| self.range_index_of_utf16(&range))
            .or(self.marked.take());
        if let Some(range) = range {
            self.buffer.anchor = range.start;
            self.buffer.head = range.end;
        }
        let text = if self.is_field() {
            text.replace(['\n', '\r'], "")
        } else {
            text.to_owned()
        };
        self.change(cx, |buffer| buffer.insert(&text, EditKind::Type));
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range
            .map(|range| self.range_index_of_utf16(&range))
            .or(self.marked.clone())
            .unwrap_or_else(|| self.buffer.selection());
        let start = range.start;
        self.buffer.anchor = range.start;
        self.buffer.head = range.end;
        self.change(cx, |buffer| buffer.insert(text, EditKind::Type));
        self.marked = (!text.is_empty()).then(|| start..start + text.len());
        if let Some(selected) = selected {
            let from = self.to_utf16(start);
            let selected = self.range_index_of_utf16(&(from + selected.start..from + selected.end));
            self.buffer.anchor = selected.start;
            self.buffer.head = selected.end;
        }
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let range = self.range_index_of_utf16(&range);
        let caret = self.caret_at(range.start, false)?;
        Some(caret + self.bounds.origin - point(self.scroll_x, px(0.)))
    }

    fn character_index_for_point(
        &mut self,
        place: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let (index, _) = self.index_at_window(place);
        Some(self.to_utf16(index))
    }
}

impl Render for Editor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("editor")
            .w_full()
            .track_focus(&self.focus)
            .role(if self.is_field() {
                gpui::accesskit::Role::TextInput
            } else {
                gpui::accesskit::Role::MultilineTextInput
            })
            .aria_value(self.buffer.text().to_owned())
            .cursor(CursorStyle::IBeam)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::on_middle_click))
            .on_drop(cx.listener(Self::drop_files))
            .on_drag_move(
                cx.listener(|this, event: &DragMoveEvent<ExternalPaths>, _, cx| {
                    let at = event.event.position;
                    let takes = !this.is_field() || event.drag(cx).paths().is_empty();
                    let over = takes && event.bounds.contains(&at);
                    this.drag_over(over.then_some(at), cx);
                }),
            )
            .child(EditorElement(cx.entity()))
    }
}

struct EditorElement(Entity<Editor>);

impl Element for EditorElement {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        _: &mut App,
    ) -> (LayoutId, ()) {
        let editor = self.0.clone();
        let mut style = BoxStyle::default();
        style.size.width = gpui::relative(1.).into();
        let id = window.request_measured_layout(style, move |known, available, window, cx| {
            let width = known.width.or(match available.width {
                AvailableSpace::Definite(width) => Some(width),
                _ => None,
            });
            let height = editor.update(cx, |editor, _| {
                editor.lay_out(width, window);
                let text = editor
                    .laid_out
                    .as_ref()
                    .map_or(px(0.), |laid_out| laid_out.height);
                text + editor.vertical_padding() * 2.
            });
            size(width.unwrap_or(z(200.)), height)
        });
        (id, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.0.update(cx, |editor, _| {
            editor.lay_out(Some(bounds.size.width), window);
            let gutter = editor
                .laid_out
                .as_ref()
                .map_or(px(0.), |laid_out| laid_out.gutter);
            let offset = point(gutter, editor.vertical_padding());
            editor.bounds = Bounds::new(
                bounds.origin + offset,
                size(bounds.size.width - gutter, bounds.size.height),
            );
            if editor.is_field() {
                // A long title scrolls under the caret.
                let caret = editor
                    .caret_at(editor.buffer.head, false)
                    .map_or(px(0.), |caret| caret.left());
                let text = editor
                    .laid_out
                    .as_ref()
                    .map_or(px(0.), |l| l.lines[0].layout.width);
                let width = bounds.size.width - px(2.);
                let most = (text - width).max(px(0.));
                editor.scroll_x = editor
                    .scroll_x
                    .clamp((caret - width).max(px(0.)), caret)
                    .min(most);
            }
        });
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let entity = self.0.clone();
        let focus = entity.read(cx).focus.clone();
        window.handle_input(&focus, ElementInputHandler::new(bounds, entity.clone()), cx);
        if entity.read(cx).dragging.is_some() {
            let editor = entity.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                if phase.capture() {
                    editor.update(cx, |editor, cx| editor.on_drag(event.position, cx));
                }
            });
            let editor = entity.clone();
            window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                if phase.capture() {
                    editor.update(cx, |editor, cx| {
                        editor.on_drag_end(cx);
                        cx.notify();
                    });
                }
            });
        }
        if entity.read(cx).pressed.is_some() {
            let editor = entity.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if phase.capture()
                    && editor.update(cx, |editor, cx| {
                        editor.drag_text(event.position, window, cx)
                    })
                {
                    window.refresh();
                }
            });
            let editor = entity.clone();
            window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                if phase.capture() {
                    editor.update(cx, |editor, cx| editor.click_selection(cx));
                }
            });
        }
        if is_dragging_text() {
            let area = bounds.intersect(&window.content_mask().bounds);
            let editor = entity.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                if phase.capture() {
                    let over = area.contains(&event.position).then_some(event.position);
                    editor.update(cx, |editor, cx| editor.drag_over(over, cx));
                }
            });
            let editor = entity.clone();
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                if phase.capture() && area.contains(&event.position) {
                    editor.update(cx, |editor, cx| {
                        editor.drop_text(event.position, event.modifiers.control, window, cx);
                    });
                }
            });
        } else if !cx.has_active_drag() {
            entity.update(cx, |editor, _| editor.drop_at = None);
        }
        let focused = focus.is_focused(window);
        let caret = entity.update(cx, |editor, _| {
            let wanted = std::mem::take(&mut editor.reveal_caret);
            let caret = editor.caret_at(editor.buffer.head, editor.at_row_end)?;
            let caret = caret + editor.bounds.origin - point(editor.scroll_x, px(0.));
            if wanted && focused {
                reveal(caret);
            }
            Some(caret)
        });
        let editor = entity.read(cx);
        let Some(laid_out) = &editor.laid_out else {
            return;
        };
        let origin = editor.bounds.origin - point(editor.scroll_x, px(0.));
        let field = editor.is_field();
        let selected = editor.buffer.selection();
        let marked = editor.marked.clone();
        let blink = editor.blink_from.elapsed().as_millis() / BLINK.as_millis();
        let show_caret =
            focused && window.is_window_active() && selected.is_empty() && blink.is_multiple_of(2);
        let lines: Vec<_> = laid_out
            .lines
            .iter()
            .cloned()
            .zip(
                laid_out
                    .starts
                    .iter()
                    .copied()
                    .zip(laid_out.tops.iter().copied()),
            )
            .collect();
        let gutter = laid_out.gutter;
        let drop_place = editor.drop_at.and_then(|at| editor.caret_at(at, false));
        let empty = editor.buffer.text().is_empty();
        let placeholder = editor.placeholder.clone();
        let mask = if field {
            // The caret at the very end may stick out by its own width.
            Bounds::new(
                bounds.origin,
                size(bounds.size.width + px(1.), bounds.size.height),
            )
        } else {
            window.content_mask().bounds
        };
        window.with_content_mask(Some(gpui::ContentMask { bounds: mask }), |window| {
            for (at, (line, (start, top))) in lines.iter().enumerate() {
                let place = origin + point(px(0.), *top);
                if !field {
                    selection::paint(
                        selection::Key::Line(entity.entity_id(), at),
                        line.text.clone(),
                        line.layout.clone(),
                        place,
                        selection::After::Line,
                        selection::Rich {
                            spans: Rc::default(),
                            weight: 400.,
                            links: Rc::default(),
                            place: None,
                        },
                        window,
                    );
                }
                let mask = window.content_mask().bounds;
                if place.y > mask.bottom() || place.y + line.layout.height() < mask.top() {
                    continue;
                }
                let end = start + line.text.len();
                if focused
                    && !selected.is_empty()
                    && selected.start <= end
                    && selected.end >= *start
                {
                    let part = selected.start.max(*start) - start..selected.end.min(end) - start;
                    for (row, mut part_box) in line.layout.boxes(&part) {
                        // The newline after a selected line shows as a little more.
                        if selected.end > end && row + 1 == line.layout.rows.len() {
                            part_box.size.width += z(5.);
                        }
                        window.paint_quad(fill(part_box + place, selection_colour()));
                    }
                }
                line.layout.paint(place, window, cx);
                if let Some(marked) = marked
                    .as_ref()
                    .filter(|m| m.start <= end && m.end >= *start)
                {
                    let part = marked.start.max(*start) - start..marked.end.min(end) - start;
                    for (_, part_box) in line.layout.boxes(&part) {
                        let under = Bounds::new(
                            point(part_box.left(), part_box.bottom() - z(3.)),
                            size(part_box.size.width, px(1.)),
                        );
                        window.paint_quad(fill(under + place, hex(BODY)));
                    }
                }
                if gutter > px(0.) {
                    let style = Style::new(mono_font(400.), z(14.), hex(FAINT));
                    let number = (at + 1).to_string();
                    let spans = [Span {
                        len: number.len(),
                        style: style.clone(),
                    }];
                    let layout = TextLayout::new(
                        &number,
                        &spans,
                        &style,
                        line.layout.line_height,
                        None,
                        window,
                    );
                    let left = bounds.left() + gutter - z(16.) - layout.width;
                    layout.paint(point(left, place.y), window, cx);
                }
            }
            if empty && !placeholder.is_empty() {
                let mut style = lines[0].0.base.clone();
                style.colour = hex(FAINT);
                let spans = [Span {
                    len: placeholder.len(),
                    style: style.clone(),
                }];
                let height = lines[0].0.layout.line_height;
                TextLayout::new(&placeholder, &spans, &style, height, None, window)
                    .paint(origin, window, cx);
            }
            if let Some(place) = drop_place {
                window.paint_quad(fill(
                    Bounds::new(
                        place.origin + origin,
                        size(z(1.).max(px(1.)), place.size.height),
                    ),
                    hex(INK),
                ));
            }
            if let Some(caret) = caret.filter(|_| show_caret) {
                // As tall as the text rather than the line.
                let line = lines
                    .iter()
                    .rev()
                    .find(|(_, (start, _))| *start <= selected.start);
                let tall = line.map_or(caret.size.height, |(line, _)| line.base.size * 1.3);
                let inset = ((caret.size.height - tall) / 2.).max(px(0.));
                let shown = Bounds::new(
                    caret.origin + point(px(0.), inset),
                    size(z(1.).max(px(1.)), caret.size.height - inset * 2.),
                );
                window.paint_quad(fill(shown, hex(ACC)));
            }
        });
    }
}
