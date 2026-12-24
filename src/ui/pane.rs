//! A shell cell's output: a terminal that grows with what it shows, up to a height, and then
//! scrolls. It takes no room while there is nothing to show.
//!
//! A pane outlives its cell on screen: while its runbook isn't shown it keeps taking output.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event as TermEvent, EventListener, WindowSize};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point as Cell, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::term::{Config, Osc52, Term, TermMode};
use alacritty_terminal::vte::ansi::{
    Color, CursorShape, CursorStyle as TermCursor, NamedColor, Processor, Rgb,
};
use gpui::prelude::*;
use gpui::{
    App, Bounds, BoxShadow, ClipboardItem, Context, CursorStyle, ElementId, ElementInputHandler,
    Entity, EntityInputHandler, EventEmitter, FocusHandle, GlobalElementId, Hsla,
    InspectorElementId, KeyDownEvent, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, Rgba, ScrollEvent, StrikethroughStyle, Style as BoxStyle,
    Subscription, Task, TextAlign, TextRun, UTF16Selection, UnderlineStyle, Window, div, fill,
    point, px, size,
};

use super::keys::{encode, encode_paste};
use super::reveal::reveal_on_focus;
use super::text::{bolder_shift, lacks_bold};
use super::theme::{
    ACC, BUSY, OUT, R_INSET, RULE_SOFT, SCROLL_THUMB, hex, inset_edge, mix, mono_font, selection, z,
};
use crate::shell::pty::PtySize;

const MAX_HEIGHT: f32 = 400.;
const LINE_HEIGHT: f32 = 21.;
const FONT_SIZE: f32 = 13.5;
/// The rows it shows once grown to its height limit; programs are told it has this many.
const MAX_ROWS: usize = (MAX_HEIGHT / LINE_HEIGHT) as usize;
const SCROLLBACK: usize = 5000;
/// The right padding keeps every line clear of the Copy and Clear buttons over its corner.
const PADDING: (f32, f32, f32) = (16., 64., 10.);
/// Kept free for the scrollbar.
const SCROLLBAR: f32 = 14.;

const FOREGROUND: u32 = 0xd6d6da;
const CURSOR: u32 = 0xececef;
/// Soft ANSI colours that stay readable on the pane.
const ANSI: [u32; 16] = [
    0x2a2a2f, 0xf38b82, 0x8fdca2, 0xe9c97a, 0x8ab4f8, 0xd7a6f0, 0x86d4e0, 0xd6d6da, 0x96969f,
    0xff9e96, 0xa6e8b6, 0xf2d892, 0xa8c8ff, 0xe4bdf7, 0xa3e3ec, 0xf4f4f6,
];

#[derive(Clone, Debug, PartialEq)]
pub enum PaneEvent {
    /// For the shell: keys, pastes and answers to what programs ask the terminal.
    Input(Vec<u8>),
    Resized(PtySize),
    /// A link in the output was clicked.
    Link(String),
}

#[derive(Clone, Default)]
struct Replies(Rc<RefCell<Vec<TermEvent>>>);

impl EventListener for Replies {
    fn send_event(&self, event: TermEvent) {
        self.0.borrow_mut().push(event);
    }
}

struct Size {
    cols: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        MAX_ROWS
    }
    fn screen_lines(&self) -> usize {
        MAX_ROWS
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

enum Drag {
    Selecting,
    /// The program gets the pointer; the button it was told is down.
    Reporting(u8),
    Scrollbar {
        grabbed: Pixels,
    },
}

pub struct Pane {
    pub focus: FocusHandle,
    term: Term<Replies>,
    parser: Processor,
    replies: Replies,
    collapsed: bool,
    running: bool,
    /// A trailing newline, written only once more output follows. Output usually ends with one,
    /// and writing it would leave the cursor on an empty last row.
    held_newline: Vec<u8>,
    /// How many lines up from the end the view is.
    scrolled: usize,
    /// A part of a line left over from a smooth scroll.
    wheel: f32,
    bounds: Bounds<Pixels>,
    drag: Option<Drag>,
    pressed: Option<Point<Pixels>>,
    marked: String,
    blink_from: Instant,
    blinking: Option<Task<()>>,
    unfreezing: Option<Task<()>>,
    _subscriptions: [Subscription; 2],
}

impl EventEmitter<PaneEvent> for Pane {}

fn new_term(cols: usize, replies: &Replies) -> Term<Replies> {
    let config = Config {
        scrolling_history: SCROLLBACK,
        default_cursor_style: TermCursor {
            shape: CursorShape::Block,
            blinking: true,
        },
        // Output can't reach the clipboard.
        osc52: Osc52::Disabled,
        ..Config::default()
    };
    Term::new(config, &Size { cols }, replies.clone())
}

impl Pane {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle().tab_index(0).tab_stop(false);
        let subscriptions = [
            cx.on_focus(&focus, window, |this, _, cx| {
                this.blink_from = Instant::now();
                this.blinking = Some(cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor()
                            .timer(Duration::from_millis(600))
                            .await;
                        if this.update(cx, |_, cx| cx.notify()).is_err() {
                            break;
                        }
                    }
                }));
                this.report_focus(true, cx);
                cx.notify();
            }),
            cx.on_blur(&focus, window, |this, _, cx| {
                this.blinking = None;
                this.report_focus(false, cx);
                cx.notify();
            }),
        ];
        let replies = Replies::default();
        Self {
            focus,
            term: new_term(80, &replies),
            parser: Processor::new(),
            replies,
            collapsed: true,
            running: false,
            held_newline: Vec::new(),
            scrolled: 0,
            wheel: 0.,
            bounds: Bounds::default(),
            drag: None,
            pressed: None,
            marked: String::new(),
            blink_from: Instant::now(),
            blinking: None,
            unfreezing: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn is_collapsed(&self) -> bool {
        self.collapsed
    }

    pub fn is_running(&self) -> bool {
        self.running
    }

    pub fn set_running(&mut self, running: bool, cx: &mut Context<Self>) {
        if self.running && !running {
            // What a program was still holding back to draw at once.
            self.parser.stop_sync(&mut self.term);
        }
        self.running = running;
        // A finished pane has nothing to type to.
        self.focus = self.focus.clone().tab_stop(running);
        cx.notify();
    }

    /// The size a program in the pane should assume: its full width, and the rows it shows once
    /// grown to its height limit.
    pub fn size(&self) -> PtySize {
        PtySize {
            cols: self.term.columns() as u16,
            rows: MAX_ROWS as u16,
        }
    }

    /// Columns follow the pane's width.
    pub fn set_width(&mut self, width: Pixels, window: &Window, cx: &mut Context<Self>) {
        let room = width - z(PADDING.0 + PADDING.1 + SCROLLBAR);
        let cols = ((room / cell_width(window)) as usize).clamp(2, 1000);
        if cols != self.term.columns() {
            self.term.resize(Size { cols });
            self.scrolled = self.scrolled.min(self.max_scroll());
            cx.emit(PaneEvent::Resized(self.size()));
        }
    }

    pub fn write(&mut self, data: &[u8], cx: &mut Context<Self>) {
        let mut text = std::mem::take(&mut self.held_newline);
        text.extend_from_slice(data);
        let held = if text.ends_with(b"\r\n") {
            2
        } else {
            usize::from(text.ends_with(b"\n"))
        };
        self.held_newline = text.split_off(text.len() - held);
        if text.is_empty() {
            return;
        }
        self.collapsed = false;
        let before = self.total_rows();
        self.parser.advance(&mut self.term, &text);
        if self.scrolled > 0 {
            // Someone reading further up stays where they are.
            self.scrolled =
                (self.scrolled + self.total_rows().saturating_sub(before)).min(self.max_scroll());
        }
        if self.parser.sync_timeout().sync_timeout().is_some() {
            // A program that asked to draw at once and never finished doesn't freeze the pane.
            self.unfreezing = Some(cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
                let _ = this.update(cx, |this, cx| {
                    if this.parser.sync_timeout().sync_timeout().is_some() {
                        this.parser.stop_sync(&mut this.term);
                        cx.notify();
                    }
                });
            }));
        }
        self.answer(cx);
        cx.notify();
    }

    /// Passes on what programs asked the terminal: its size, colours, where the cursor is.
    fn answer(&mut self, cx: &mut Context<Self>) {
        for event in self.replies.0.take() {
            let reply = match event {
                TermEvent::PtyWrite(text) => text,
                TermEvent::ColorRequest(index, format) => {
                    let colour = self.term.colors()[index].unwrap_or_else(|| default_rgb(index));
                    format(colour)
                }
                TermEvent::TextAreaSizeRequest(format) => format(WindowSize {
                    num_lines: MAX_ROWS as u16,
                    num_cols: self.term.columns() as u16,
                    cell_width: 7,
                    cell_height: LINE_HEIGHT as u16,
                }),
                _ => continue,
            };
            cx.emit(PaneEvent::Input(reply.into_bytes()));
        }
    }

    /// Everything the pane shows, as plain text, without trailing blank lines.
    pub fn text(&self) -> String {
        let mut lines: Vec<String> = Vec::new();
        let mut joined = false;
        for line in -(self.term.history_size() as i32)..self.term.screen_lines() as i32 {
            let row = &self.term.grid()[Line(line)];
            let mut text = String::new();
            for cell in row {
                if cell
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    continue;
                }
                text.push(cell.c);
                text.extend(cell.zerowidth().into_iter().flatten());
            }
            let wraps = row
                .last()
                .is_some_and(|cell| cell.flags.contains(Flags::WRAPLINE));
            let text = if wraps { &text } else { text.trim_end() };
            match lines.last_mut() {
                Some(last) if joined => last.push_str(text),
                _ => lines.push(text.to_owned()),
            }
            joined = wraps;
        }
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        lines.join("\n")
    }

    /// Empties the pane and collapses it until output arrives.
    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.term = new_term(self.term.columns(), &self.replies);
        self.parser = Processor::new();
        self.held_newline.clear();
        self.scrolled = 0;
        self.collapsed = true;
        cx.notify();
    }

    fn mode(&self) -> TermMode {
        *self.term.mode()
    }

    /// Rows with output in them, scrollback included.
    fn total_rows(&self) -> usize {
        let screen = self.term.screen_lines();
        if self.mode().contains(TermMode::ALT_SCREEN) {
            return screen;
        }
        let grid = self.term.grid();
        let cursor = grid.cursor.point.line.0.max(0) as usize;
        let last = (cursor + 1..screen)
            .rev()
            .find(|line| {
                grid[Line(*line as i32)]
                    .into_iter()
                    .any(|cell| !is_blank(cell))
            })
            .unwrap_or(cursor);
        self.term.history_size() + last + 1
    }

    fn rows(&self) -> usize {
        self.total_rows().min(MAX_ROWS)
    }

    fn max_scroll(&self) -> usize {
        self.total_rows() - self.rows()
    }

    /// The grid line of the first row in view.
    fn first_line(&self) -> i32 {
        (self.max_scroll() - self.scrolled.min(self.max_scroll())) as i32
            - self.term.history_size() as i32
    }

    /// Scrolls up by `lines` (down if negative). False at the end it is going to.
    fn scroll(&mut self, lines: isize, cx: &mut Context<Self>) -> bool {
        let to = self
            .scrolled
            .saturating_add_signed(lines)
            .min(self.max_scroll());
        let moved = to != self.scrolled;
        self.scrolled = to;
        if moved {
            cx.notify();
        }
        moved
    }

    // Keys.

    fn send(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        self.scrolled = 0;
        self.term.selection = None;
        self.blink_from = Instant::now();
        cx.emit(PaneEvent::Input(bytes));
        cx.notify();
    }

    fn paste(&mut self, text: Option<String>, cx: &mut Context<Self>) {
        if let Some(text) = text {
            let mode = self.mode();
            self.send(encode_paste(&text, mode), cx);
        }
    }

    fn copy(&self, cx: &mut Context<Self>) -> bool {
        let text = self
            .term
            .selection_to_string()
            .filter(|text| !text.is_empty());
        if let Some(text) = &text {
            crate::clipboard::write(text.clone(), cx);
        }
        text.is_some()
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let stroke = &event.keystroke;
        let (ctrl, shift) = (stroke.modifiers.control, stroke.modifiers.shift);
        let handled = match stroke.key.as_str() {
            "c" if ctrl && shift => self.copy(cx),
            // Between runs there is no shell to type to, so every other key is the page's.
            "c" if ctrl && !self.running => self.copy(cx),
            _ if !self.running => false,
            // Leaving the pane and stopping the run are the cell's keys.
            "escape" => false,
            "." if ctrl => false,
            "v" if ctrl && shift => {
                self.paste(crate::clipboard::read(cx), cx);
                true
            }
            "insert" if shift => {
                self.paste(crate::clipboard::read(cx), cx);
                true
            }
            "pageup" if shift => {
                self.scroll(self.rows() as isize - 1, cx);
                true
            }
            "pagedown" if shift => {
                self.scroll(1 - self.rows() as isize, cx);
                true
            }
            _ => match encode(stroke, self.mode()) {
                Some(bytes) => {
                    self.send(bytes, cx);
                    true
                }
                None => false,
            },
        };
        if handled {
            window.prevent_default();
            cx.stop_propagation();
        }
    }

    fn report_focus(&mut self, focused: bool, cx: &mut Context<Self>) {
        if self.running && self.mode().contains(TermMode::FOCUS_IN_OUT) {
            cx.emit(PaneEvent::Input(if focused {
                b"\x1b[I".to_vec()
            } else {
                b"\x1b[O".to_vec()
            }));
        }
    }

    // The pointer.

    fn cell_at(&self, position: Point<Pixels>, window: &Window) -> (Cell, Side) {
        let place = position - self.bounds.origin;
        let column = (place.x / cell_width(window)).max(0.);
        let row = (place.y / z(LINE_HEIGHT)).max(0.) as i32;
        let line = self.first_line() + row.min(self.rows() as i32 - 1);
        let last = self.term.columns() - 1;
        let side = if column.fract() < 0.5 && column as usize <= last {
            Side::Left
        } else {
            Side::Right
        };
        (
            Cell::new(Line(line), Column((column as usize).min(last))),
            side,
        )
    }

    fn reports_mouse(&self, shift: bool) -> bool {
        self.running && !shift && self.mode().intersects(TermMode::MOUSE_MODE)
    }

    /// Tells the program about the pointer. `button` is xterm's code, with its motion bit.
    fn report_mouse(
        &mut self,
        button: u8,
        pressed: bool,
        position: Point<Pixels>,
        modifiers: gpui::Modifiers,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let (cell, _) = self.cell_at(position, window);
        let button = button
            + 4 * u8::from(modifiers.shift)
            + 8 * u8::from(modifiers.alt)
            + 16 * u8::from(modifiers.control);
        let (column, row) = (cell.column.0 + 1, (cell.line.0 + 1).max(1) as usize);
        let report = if self.mode().contains(TermMode::SGR_MOUSE) {
            format!(
                "\x1b[<{button};{column};{row}{}",
                if pressed { 'M' } else { 'm' }
            )
            .into_bytes()
        } else {
            let button = if pressed { button } else { button | 3 };
            let byte = |value: usize| (value + 32).min(255) as u8;
            vec![0x1b, b'[', b'M', button + 32, byte(column), byte(row)]
        };
        cx.emit(PaneEvent::Input(report));
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus, cx);
        window.prevent_default();
        cx.stop_propagation();
        let button = match event.button {
            MouseButton::Left => 0,
            MouseButton::Middle => 1,
            MouseButton::Right => 2,
            MouseButton::Navigate(_) => return,
        };
        if self.reports_mouse(event.modifiers.shift) {
            self.report_mouse(button, true, event.position, event.modifiers, window, cx);
            self.drag = Some(Drag::Reporting(button));
            return;
        }
        match event.button {
            MouseButton::Middle if self.running => {
                self.paste(cx.read_from_primary().and_then(|item| item.text()), cx)
            }
            MouseButton::Left => {
                if let Some(thumb) = self
                    .thumb()
                    .filter(|_| event.position.x > self.track().left())
                {
                    let grabbed = if thumb.contains(&event.position) {
                        event.position.y - thumb.top()
                    } else {
                        thumb.size.height / 2.
                    };
                    self.drag = Some(Drag::Scrollbar { grabbed });
                    self.on_mouse_move(event.position, None, window, cx);
                    return;
                }
                let (cell, side) = self.cell_at(event.position, window);
                if event.modifiers.shift
                    && let Some(selection) = &mut self.term.selection
                {
                    selection.update(cell, side);
                } else {
                    let kind = match event.click_count {
                        1 => SelectionType::Simple,
                        2 => SelectionType::Semantic,
                        _ => SelectionType::Lines,
                    };
                    self.term.selection = Some(Selection::new(kind, cell, side));
                }
                self.pressed = Some(event.position);
                self.drag = Some(Drag::Selecting);
            }
            _ => {}
        }
        cx.notify();
    }

    fn on_mouse_move(
        &mut self,
        position: Point<Pixels>,
        modifiers: Option<gpui::Modifiers>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        match self.drag {
            Some(Drag::Selecting) => {
                if position.y < self.bounds.top() {
                    self.scroll(1, cx);
                } else if position.y > self.bounds.top() + z(LINE_HEIGHT) * self.rows() as f32 {
                    self.scroll(-1, cx);
                }
                let (cell, side) = self.cell_at(position, window);
                if let Some(selection) = &mut self.term.selection {
                    selection.update(cell, side);
                }
                cx.notify();
            }
            Some(Drag::Reporting(button))
                if self
                    .mode()
                    .intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION) =>
            {
                self.report_mouse(
                    button + 32,
                    true,
                    position,
                    modifiers.unwrap_or_default(),
                    window,
                    cx,
                );
            }
            Some(Drag::Scrollbar { grabbed }) => {
                let (track, Some(thumb)) = (self.track(), self.thumb()) else {
                    return;
                };
                let room = (track.size.height - thumb.size.height).max(px(1.));
                let part = ((position.y - grabbed - track.top()) / room).clamp(0., 1.);
                self.scrolled = ((1. - part) * self.max_scroll() as f32).round() as usize;
                cx.notify();
            }
            _ => {}
        }
    }

    fn on_mouse_up(&mut self, event: &MouseUpEvent, window: &Window, cx: &mut Context<Self>) {
        match self.drag.take() {
            Some(Drag::Reporting(button)) => {
                self.report_mouse(button, false, event.position, event.modifiers, window, cx);
            }
            Some(Drag::Selecting) => {
                if self
                    .pressed
                    .is_some_and(|pressed| (event.position - pressed).magnitude() < 4.)
                    && event.click_count < 2
                    && let Some(link) = self.link_at(event.position, window)
                {
                    cx.emit(PaneEvent::Link(link));
                }
                let selected = self
                    .term
                    .selection_to_string()
                    .filter(|text| !text.is_empty());
                match selected {
                    Some(text) => cx.write_to_primary(ClipboardItem::new_string(text)),
                    None => self.term.selection = None,
                }
            }
            _ => {}
        }
        cx.notify();
    }

    fn link_at(&self, position: Point<Pixels>, window: &Window) -> Option<String> {
        if !self.bounds.contains(&position) {
            return None;
        }
        let (cell, _) = self.cell_at(position, window);
        self.term.grid()[cell]
            .hyperlink()
            .map(|link| link.uri().to_owned())
    }

    fn on_wheel(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(z(LINE_HEIGHT * 3.)).y / z(LINE_HEIGHT);
        if delta == 0. || event.modifiers.control {
            return;
        }
        self.wheel = if self.wheel * delta < 0. {
            delta
        } else {
            self.wheel + delta
        };
        let lines = self.wheel.trunc();
        self.wheel -= lines;
        let count = lines.abs() as usize;
        let up = delta > 0.;
        if self.reports_mouse(event.modifiers.shift) {
            for _ in 0..count {
                self.report_mouse(
                    if up { 64 } else { 65 },
                    true,
                    event.position,
                    event.modifiers,
                    window,
                    cx,
                );
            }
        } else if self.running
            && self
                .mode()
                .contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL)
        {
            let prefix = if self.mode().contains(TermMode::APP_CURSOR) {
                'O'
            } else {
                '['
            };
            let arrows = format!("\x1b{prefix}{}", if up { 'A' } else { 'B' }).repeat(count);
            if count > 0 {
                cx.emit(PaneEvent::Input(arrows.into_bytes()));
            }
        } else {
            let at_end = if up {
                self.scrolled >= self.max_scroll()
            } else {
                self.scrolled == 0
            };
            if at_end {
                // The page goes on from here.
                self.wheel = 0.;
                return;
            }
            self.scroll(lines as isize, cx);
        }
        cx.stop_propagation();
    }

    /// Beside the text, over the right padding.
    fn track(&self) -> Bounds<Pixels> {
        let right = self.bounds.right() + z(PADDING.1);
        Bounds::new(
            point(right - z(11.), self.bounds.top()),
            size(z(8.), z(LINE_HEIGHT) * self.rows() as f32),
        )
    }

    fn thumb(&self) -> Option<Bounds<Pixels>> {
        let (total, rows) = (self.total_rows(), self.rows());
        if total <= rows {
            return None;
        }
        let track = self.track();
        let height = (track.size.height * (rows as f32 / total as f32)).max(z(24.));
        let part = 1. - self.scrolled.min(total - rows) as f32 / (total - rows) as f32;
        let top = track.top() + (track.size.height - height) * part;
        Some(Bounds::new(
            point(track.left(), top),
            size(track.size.width, height),
        ))
    }

    fn colour_of(&self, colour: Color, bold: bool) -> Hsla {
        resolve(colour, bold, self.term.colors())
    }
}

fn is_blank(cell: &alacritty_terminal::term::cell::Cell) -> bool {
    cell.c == ' '
        && cell.bg == Color::Named(NamedColor::Background)
        && !cell
            .flags
            .intersects(Flags::INVERSE | Flags::ALL_UNDERLINES | Flags::STRIKEOUT)
}

pub fn cell_width(window: &Window) -> Pixels {
    let system = window.text_system();
    let font = system.resolve_font(&mono_font(400.));
    system
        .ch_advance(font, z(FONT_SIZE))
        .unwrap_or(z(FONT_SIZE / 2.))
}

fn default_rgb(index: usize) -> Rgb {
    let packed = match index {
        0..16 => ANSI[index],
        16..232 => {
            let part = |value: usize| {
                if value == 0 {
                    0
                } else {
                    55 + 40 * value as u32
                }
            };
            let index = index - 16;
            part(index / 36) << 16 | part(index / 6 % 6) << 8 | part(index % 6)
        }
        232..=255 => (8 + 10 * (index as u32 - 232)) * 0x010101,
        257 => OUT,
        258 => CURSOR,
        259..267 => ANSI[index - 259],
        _ => FOREGROUND,
    };
    Rgb {
        r: (packed >> 16) as u8,
        g: (packed >> 8) as u8,
        b: packed as u8,
    }
}

fn resolve(colour: Color, bold: bool, changed: &Colors) -> Hsla {
    let index = match colour {
        Color::Spec(rgb) => return hsla(rgb),
        Color::Indexed(index) => index as usize,
        Color::Named(name) => name as usize,
    };
    // Bold text in one of the first eight colours is shown in its bright one.
    let index = if bold && index < 8 { index + 8 } else { index };
    hsla(changed[index].unwrap_or_else(|| default_rgb(index)))
}

fn hsla(rgb: Rgb) -> Hsla {
    let part = |value: u8| value as f32 / 255.;
    Rgba {
        r: part(rgb.r),
        g: part(rgb.g),
        b: part(rgb.b),
        a: 1.,
    }
    .into()
}

impl EntityInputHandler for Pane {
    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: 0..0,
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        (!self.marked.is_empty()).then(|| 0..self.marked.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked.clear();
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked.clear();
        if self.running && !text.is_empty() {
            self.send(text.as_bytes().to_vec(), cx);
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = text.to_owned();
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: Bounds<Pixels>,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let cursor = self.term.grid().cursor.point;
        let row = cursor.line.0 - self.first_line();
        let width = cell_width(window);
        let place = point(width * cursor.column.0 as f32, z(LINE_HEIGHT) * row as f32);
        Some(Bounds::new(
            self.bounds.origin + place,
            size(width, z(LINE_HEIGHT)),
        ))
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

impl Render for Pane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.collapsed {
            return div();
        }
        let edge = if self.focus.is_focused(window) {
            hex(ACC)
        } else if self.running {
            mix(BUSY, 38., RULE_SOFT)
        } else {
            hex(RULE_SOFT)
        };
        let over_link = self.link_at(window.mouse_position(), window).is_some();
        div().child(
            div()
                .id("output")
                .relative()
                .track_focus(&self.focus)
                .role(gpui::accesskit::Role::Terminal)
                .aria_label("Output")
                .cursor(if over_link {
                    CursorStyle::PointingHand
                } else {
                    CursorStyle::IBeam
                })
                .rounded(z(R_INSET))
                .bg(hex(OUT))
                .shadow(inset_edge(edge) as Vec<BoxShadow>)
                .pl(z(PADDING.0))
                .pr(z(PADDING.1))
                .py(z(PADDING.2))
                .on_key_down(cx.listener(Self::on_key_down))
                .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
                .on_mouse_down(MouseButton::Middle, cx.listener(Self::on_mouse_down))
                .on_mouse_down(MouseButton::Right, cx.listener(Self::on_mouse_down))
                .on_scroll(cx.listener(Self::on_wheel))
                .child(reveal_on_focus(&self.focus))
                .child(PaneElement(cx.entity())),
        )
    }
}

struct PaneElement(Entity<Pane>);

impl Element for PaneElement {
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
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let rows = self.0.read(cx).rows();
        let mut style = BoxStyle::default();
        style.size.width = gpui::relative(1.).into();
        style.size.height = (z(LINE_HEIGHT) * rows as f32).into();
        (window.request_layout(style, [], cx), ())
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
        self.0.update(cx, |pane, cx| {
            pane.bounds = bounds;
            pane.set_width(bounds.size.width + z(PADDING.0 + PADDING.1), window, cx);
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
        let pane = entity.read(cx);
        let focus = pane.focus.clone();
        let running = pane.running;
        if pane.drag.is_some() {
            let pane = entity.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if phase.capture() {
                    pane.update(cx, |pane, cx| {
                        pane.on_mouse_move(event.position, Some(event.modifiers), window, cx);
                    });
                }
            });
            let pane = entity.clone();
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                if phase.capture() {
                    pane.update(cx, |pane, cx| pane.on_mouse_up(event, window, cx));
                }
            });
        }
        if running {
            window.handle_input(&focus, ElementInputHandler::new(bounds, entity.clone()), cx);
        }
        let pane = entity.read(cx);
        let content = pane.term.renderable_content();
        let blink = pane.blink_from.elapsed().as_millis() / 600;
        let cursor_style = pane.term.cursor_style();
        let cursor = (running
            && pane.scrolled == 0
            && content.mode.contains(TermMode::SHOW_CURSOR)
            && focus.is_focused(window)
            && window.is_window_active()
            && (!cursor_style.blinking || blink.is_multiple_of(2)))
        .then(|| (pane.term.grid().cursor.point, cursor_style.shape));
        let painter = Painter {
            pane,
            origin: bounds.origin,
            cell: size(cell_width(window), z(LINE_HEIGHT)),
            selected: content.selection,
            cursor,
        };
        let mask = window.content_mask().bounds;
        let first = pane.first_line();
        let mut lines = Vec::new();
        for row in 0..pane.rows() {
            let top = bounds.top() + painter.cell.height * row as f32;
            if top <= mask.bottom() && top + painter.cell.height >= mask.top() {
                lines.push(painter.line(Line(first + row as i32), top));
            }
        }
        let thumb = pane.thumb();
        let marked = pane.marked.clone();
        let marked_at = pane.term.grid().cursor.point;
        let marked_top = bounds.top() + painter.cell.height * (marked_at.line.0 - first) as f32;
        let cell = painter.cell;
        for (quads, runs) in lines {
            for quad in quads {
                window.paint_quad(quad);
            }
            for (place, text, run) in runs {
                let bolder = lacks_bold(&run.font, window);
                let shaped = window.text_system().shape_line(
                    text.into(),
                    z(FONT_SIZE),
                    &[run],
                    Some(cell.width),
                );
                let _ = shaped.paint(place, cell.height, TextAlign::Left, None, window, cx);
                if bolder {
                    let again = place + point(bolder_shift(z(FONT_SIZE)), px(0.));
                    let _ = shaped.paint(again, cell.height, TextAlign::Left, None, window, cx);
                }
            }
        }
        if !marked.is_empty() {
            let run = TextRun {
                len: marked.len(),
                font: mono_font(400.),
                color: hex(FOREGROUND),
                background_color: Some(hex(OUT)),
                underline: Some(UnderlineStyle {
                    thickness: px(1.),
                    color: None,
                    wavy: false,
                }),
                strikethrough: None,
            };
            let shaped = window
                .text_system()
                .shape_line(marked.into(), z(FONT_SIZE), &[run], None);
            let place = point(
                bounds.left() + cell.width * marked_at.column.0 as f32,
                marked_top,
            );
            let _ = shaped.paint_background(place, cell.height, TextAlign::Left, None, window, cx);
            let _ = shaped.paint(place, cell.height, TextAlign::Left, None, window, cx);
        }
        if let Some(thumb) = thumb {
            window.paint_quad(fill(thumb, hex(SCROLL_THUMB)).corner_radii(z(4.)));
        }
    }
}

struct Painter<'a> {
    pane: &'a Pane,
    origin: Point<Pixels>,
    cell: gpui::Size<Pixels>,
    selected: Option<alacritty_terminal::selection::SelectionRange>,
    cursor: Option<(Cell, CursorShape)>,
}

type PaintedLine = (Vec<gpui::PaintQuad>, Vec<(Point<Pixels>, String, TextRun)>);

impl Painter<'_> {
    fn line(&self, line: Line, top: Pixels) -> PaintedLine {
        let row = &self.pane.term.grid()[line];
        let mut quads = Vec::new();
        let mut runs: Vec<(Point<Pixels>, String, TextRun)> = Vec::new();
        // The column after the last run's end, while cells can still be added to it.
        let mut open = None;
        let at = |column: usize| point(self.origin.x + self.cell.width * column as f32, top);
        for (column, cell) in row.into_iter().enumerate() {
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            let wide = cell.flags.contains(Flags::WIDE_CHAR);
            let width = if wide { 2. } else { 1. };
            let bold = cell.flags.contains(Flags::BOLD);
            let mut fore = self.pane.colour_of(cell.fg, bold);
            let mut back = (cell.bg != Color::Named(NamedColor::Background))
                .then(|| self.pane.colour_of(cell.bg, false));
            if cell.flags.contains(Flags::INVERSE) {
                (fore, back) = (back.unwrap_or(hex(OUT)), Some(fore));
            }
            if cell.flags.contains(Flags::DIM) {
                fore.a *= 0.5;
            }
            let here = Cell::new(line, Column(column));
            let bounds = Bounds::new(at(column), size(self.cell.width * width, self.cell.height));
            let cursor = self
                .cursor
                .filter(|(point, _)| *point == here)
                .map(|(_, shape)| shape);
            if let Some(back) = back {
                quads.push(fill(bounds, back));
            }
            if self.selected.is_some_and(|range| range.contains(here)) {
                quads.push(fill(bounds, selection()));
            }
            match cursor {
                Some(CursorShape::Block) => {
                    quads.push(fill(bounds, hex(CURSOR)));
                    fore = hex(OUT);
                }
                Some(CursorShape::Underline) => {
                    let place = point(bounds.left(), bounds.bottom() - z(2.));
                    quads.push(fill(
                        Bounds::new(place, size(bounds.size.width, z(1.))),
                        hex(CURSOR),
                    ));
                }
                Some(CursorShape::Beam) => {
                    quads.push(fill(
                        Bounds::new(bounds.origin, size(z(1.), bounds.size.height)),
                        hex(CURSOR),
                    ));
                }
                _ => {}
            }
            let underlined =
                cell.flags.intersects(Flags::ALL_UNDERLINES) || cell.hyperlink().is_some();
            let hidden = cell.flags.contains(Flags::HIDDEN);
            let blank = matches!(cell.c, ' ' | '\t' | '\0') || hidden;
            if blank && !underlined && !cell.flags.contains(Flags::STRIKEOUT) {
                open = None;
                continue;
            }
            let mut font = mono_font(if bold { 700. } else { 400. });
            if cell.flags.contains(Flags::ITALIC) {
                font = super::theme::italic(font);
            }
            let line_colour = cell
                .underline_color()
                .map(|colour| self.pane.colour_of(colour, false));
            let run = TextRun {
                len: 0,
                font,
                color: fore,
                background_color: None,
                underline: underlined.then(|| UnderlineStyle {
                    thickness: px(1.),
                    color: Some(line_colour.unwrap_or(fore)),
                    wavy: cell.flags.contains(Flags::UNDERCURL),
                }),
                strikethrough: cell.flags.contains(Flags::STRIKEOUT).then_some(
                    StrikethroughStyle {
                        thickness: px(1.),
                        color: Some(fore),
                    },
                ),
            };
            let alone = wide || cell.zerowidth().is_some();
            if open != Some(column)
                || alone
                || runs
                    .last()
                    .is_none_or(|(_, _, last)| !same_look(last, &run))
            {
                runs.push((at(column), String::new(), run));
            }
            if let Some((_, text, run)) = runs.last_mut() {
                text.push(if blank { ' ' } else { cell.c });
                text.extend(cell.zerowidth().into_iter().flatten());
                run.len = text.len();
            }
            open = (!alone).then_some(column + 1);
        }
        (quads, runs)
    }
}

fn same_look(a: &TextRun, b: &TextRun) -> bool {
    a.font == b.font
        && a.color == b.color
        && a.underline == b.underline
        && a.strikethrough == b.strikethrough
}
