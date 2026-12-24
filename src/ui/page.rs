//! The runbook on screen: notices, its title and tags, and its cells.

use gpui::accesskit::Role;
use gpui::prelude::*;
use gpui::{
    Animation, AnimationExt, AnyElement, ClickEvent, Context, Div, KeyDownEvent, SharedString,
    Stateful, Window, canvas, deferred, div, px,
};

use super::icons::{Icon, icon};
use super::markdown;
use super::reveal::{reveal_on_focus, scroller};
use super::selection::{self, After};
use super::sidebar::field_edge;
use super::text::{Align, RichText, Span, Style, ch, plain, words};
use super::theme::{
    ACC, BLOCK, BODY, BUSY, DEAD, FAINT, INK, MUTED, OK, OUT, PAGE, R_CARD, R_CTL, R_INSET, R_MENU,
    R_ROW, RAISE, RULE, RULE_SOFT, T_META, T_UI, TERM, focus_ring, hex, inset_edge, mix, mono_font,
    sans_font, white, z,
};
use super::widgets::{
    Kind, ScrollX, WithTooltip, banner, button, button_with, icon_button, scrollbar,
    scrollbar_room, session_dot, session_look, spinner, text_button,
};
use super::workspace::{Field, FocusKey, Workspace};
use crate::state::edited::edited_label;
use crate::state::startup_excerpt::startup_excerpt;
use crate::state::status::{StatusIcon, Tone, status_line};
use crate::types::{Cell, CellType, DiskState, RunState, SessionEnd, UpdateState};

/// The title's font size and line height.
pub(super) fn title_size(narrow: bool) -> (f32, f32) {
    if narrow { (26., 32.) } else { (32., 40.) }
}

enum Part<'a> {
    Plain(&'a str),
    Strong(&'a str),
    Code(&'a str),
}

/// A sentence of a banner.
fn sentence(id: &'static str, parts: &[Part]) -> RichText {
    let body = Style::new(sans_font(400.), z(14.), hex(BODY));
    let mut text = String::new();
    let mut spans = Vec::new();
    for part in parts {
        let (piece, style) = match part {
            Part::Plain(piece) => (piece, body.clone()),
            Part::Strong(piece) => (
                piece,
                Style {
                    font: sans_font(600.),
                    colour: hex(INK),
                    ..body.clone()
                },
            ),
            Part::Code(piece) => (
                piece,
                Style {
                    font: mono_font(400.),
                    size: z(13.),
                    colour: hex(INK),
                    pill: Some((white(0.07), z(5.))),
                    ..body.clone()
                },
            ),
        };
        text.push_str(piece);
        spans.push(Span {
            len: piece.len(),
            style,
        });
    }
    RichText::new(id, text, spans, body, z(22.)).selectable(After::Line)
}

/// The `>_` of a shell cell.
fn prompt_tile(side: f32, size: f32, radius: f32) -> Div {
    let style = Style {
        tracking: -0.06,
        ..Style::new(mono_font(700.), z(size), hex(INK))
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(z(side))
        .rounded(z(radius))
        .bg(mix(ACC, 18., BLOCK))
        .child(div().child(plain("prompt", ">_", style, size).selectable(After::Line)))
}

/// ATX ("## Setup") or setext ("Setup" over "===" or "---"), after any blank lines.
fn starts_with_heading(source: &str) -> bool {
    let mut lines = source.split('\n').skip_while(|line| line.trim().is_empty());
    let (first, second) = (lines.next().unwrap_or(""), lines.next().unwrap_or(""));
    let indented = |line: &str| line.len() - line.trim_start_matches(' ').len() > 3;
    if indented(first) {
        return false;
    }
    let marks = first.trim_start_matches(' ');
    let level = marks.len() - marks.trim_start_matches('#').len();
    if (1..=6).contains(&level)
        && marks[level..]
            .chars()
            .next()
            .is_none_or(char::is_whitespace)
    {
        return true;
    }
    let rule = second.trim();
    marks.starts_with(|c: char| !c.is_whitespace())
        && !indented(second)
        && !rule.is_empty()
        && (rule.bytes().all(|b| b == b'=') || rule.bytes().all(|b| b == b'-'))
}

/// The gap above a cell: 16 px between prose, 20 px above a shell card and 24 px below one, and
/// 40 px above a heading, so a new section starts with room above it.
fn gap_above(cell: &Cell, before: &Cell) -> f32 {
    match (cell.kind, before.kind) {
        (CellType::Markdown, _) if starts_with_heading(&cell.source) => 40.,
        (_, CellType::Shell) => 24.,
        (CellType::Shell, _) => 20.,
        _ => 16.,
    }
}

impl Workspace {
    pub(super) fn main_area(
        &mut self,
        narrow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let scroll = self.page_scroll.clone();
        let room = scrollbar_room(&scroll);
        let mut column = div().flex().flex_col().w_full().pr(room);
        for notice in self.banners(window, cx) {
            column = column.child(
                div()
                    .flex()
                    .justify_center()
                    .mt(z(24.))
                    .when(narrow, |row| row.px(z(28.)))
                    .child(notice.w_full().max_w(z(680.))),
            );
        }
        if self.runbook().is_some() {
            column = column.child(self.article(narrow, window, cx));
        } else if self.list.is_empty() {
            column = column.child(
                div().py(z(48.)).px(z(24.)).child(
                    words(
                        "none",
                        format!("No runbooks in {}", self.settings.runbooks_dir.display()),
                        sans_font(400.),
                        (14., 21.),
                        hex(FAINT),
                    )
                    .align(Align::Centre),
                ),
            );
        }
        div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(selection::region())
            .child(
                div()
                    .id("page")
                    .role(Role::Main)
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&scroll)
                    .child(column)
                    .child(scroller(&scroll)),
            )
            .child(scrollbar("page-scrollbar", &scroll, room, window, cx))
    }

    fn banners(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Vec<Div> {
        let mut shown = Vec::new();
        if self.update != UpdateState::Idle
            && self.dismissed != Some(std::mem::discriminant(&self.update))
        {
            shown.push(self.update_banner(window, cx));
        }
        if let Some(error) = &self.error {
            shown.push(
                banner(DEAD, 28., 8., PAGE).px(z(14.)).py(z(12.)).child(
                    div()
                        .id("error")
                        .role(Role::Alert)
                        .child(sentence("text", &[Part::Plain(error)])),
                ),
            );
        }
        let Some(path) = &self.shown else {
            return shown;
        };
        if let Some(conflict) = self.store.conflict(path) {
            let what = match conflict {
                DiskState::Missing => "This runbook's file was moved or deleted outside Runbook.",
                _ => "This runbook was changed outside Runbook since it was last saved here.",
            };
            let read = text_button(
                "read",
                "Read changes from disk",
                Kind::Plain,
                None,
                PAGE,
                window,
                cx,
            )
            .on_click(cx.listener(|this, _, window, cx| this.read_from_disk(window, cx)));
            let overwrite = text_button(
                "overwrite",
                "Overwrite changes on disk",
                Kind::Plain,
                None,
                PAGE,
                window,
                cx,
            )
            .on_click(cx.listener(|this, _, window, cx| this.overwrite(window, cx)));
            let parts = [
                Part::Strong(what),
                Part::Plain(" Your unsaved edits are kept until you choose."),
            ];
            shown.push(
                banner(BUSY, 30., 7., PAGE)
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x(z(16.))
                    .gap_y(z(10.))
                    .px(z(14.))
                    .py(z(12.))
                    .child(
                        div()
                            .id("conflict")
                            .role(Role::Alert)
                            .flex_grow(1.)
                            .flex_shrink(1.)
                            .flex_basis(z(320.))
                            .min_w_0()
                            .child(sentence("text", &parts)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .gap(z(8.))
                            .child(read)
                            .child(overwrite),
                    ),
            );
        }
        if let Some(error) = self.store.error(path) {
            let rest = format!(" {error}. Your changes are kept; the next edit tries again.");
            let parts = [
                Part::Strong("Couldn't save this runbook."),
                Part::Plain(&rest),
            ];
            shown.push(
                banner(DEAD, 28., 8., PAGE)
                    .px(z(14.))
                    .py(z(12.))
                    .child(div().id("save-error").child(sentence("text", &parts))),
            );
        }
        shown
    }

    /// The AppImage's update. Nothing downloads or installs until the user says so.
    fn update_banner(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let (strong, rest) = match &self.update {
            UpdateState::Idle => Default::default(),
            UpdateState::Available { version } => {
                (format!("Runbook {version} is available."), String::new())
            }
            UpdateState::Downloading { version, percent } => (
                format!("Downloading Runbook {version}…"),
                format!(" {percent}%"),
            ),
            UpdateState::Ready { version } => (
                format!("Runbook {version} is ready."),
                " It's installed when you quit.".to_owned(),
            ),
            UpdateState::Failed { version, message } => (
                format!("Couldn't update to Runbook {version}."),
                format!(" {message}."),
            ),
        };
        let action = match &self.update {
            UpdateState::Available { .. } => Some("Update"),
            UpdateState::Failed { .. } => Some("Try again"),
            UpdateState::Ready { .. } => Some("Restart now"),
            _ => None,
        };
        let restarts = matches!(self.update, UpdateState::Ready { .. });
        let action = action.map(|label| {
            text_button("update", label, Kind::Plain, None, PAGE, window, cx).on_click(cx.listener(
                move |this, _, window, cx| {
                    if restarts {
                        this.ask_restart(window, cx)
                    } else {
                        this.download_update()
                    }
                },
            ))
        });
        banner(ACC, 28., 7., PAGE)
            .flex()
            .items_center()
            .gap_x(z(16.))
            .py(z(8.))
            .pr(z(8.))
            .pl(z(14.))
            .child(
                div()
                    .id("update-text")
                    .role(Role::Status)
                    .flex_1()
                    .min_w_0()
                    .py(z(4.))
                    .child(sentence(
                        "text",
                        &[Part::Strong(&strong), Part::Plain(&rest)],
                    )),
            )
            .children(action)
            .child(
                icon_button(
                    "dismiss-update",
                    Icon::X,
                    (28., 14.),
                    "Dismiss",
                    PAGE,
                    window,
                    cx,
                )
                .title("Dismiss")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.dismissed = Some(std::mem::discriminant(&this.update));
                    cx.notify();
                })),
            )
    }

    /// The note: notices, then "Edited …" and the session, the title, the tags, and the cells.
    fn article(&mut self, narrow: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(runbook) = self.runbook().cloned() else {
            return div().into_any_element();
        };
        let path = &runbook.path;
        let session = self.runs.session(path);
        let summary = self.list.iter().find(|summary| summary.path == *path);
        let saved = self
            .store
            .saved_at(path)
            .or(summary.map(|summary| summary.mtime));

        let mut notices = Vec::new();
        if let Some(end) = self.runs.end(path).cloned() {
            let (parts, details) = match &end {
                SessionEnd::StartFailed { output } => (
                    vec![
                        Part::Strong("Shell didn't start."),
                        Part::Plain(" Your "),
                        Part::Code("~/.bashrc"),
                        Part::Plain(" may exec another shell or wait for input."),
                    ],
                    startup_excerpt(output),
                ),
                SessionEnd::Exited { exit_code } => (
                    vec![
                        Part::Strong(if *exit_code == 0 {
                            "Shell session ended (exit 0)."
                        } else {
                            ""
                        }),
                        Part::Plain(" A "),
                        Part::Code("set -e"),
                        Part::Plain(" or "),
                        Part::Code("exit"),
                        Part::Plain(" in a cell ends the session. The next run starts a new one."),
                    ],
                    String::new(),
                ),
            };
            let ended = match &end {
                SessionEnd::Exited { exit_code } => {
                    format!("Shell session ended (exit {exit_code}).")
                }
                SessionEnd::StartFailed { .. } => String::new(),
            };
            let mut parts = parts;
            if !ended.is_empty() {
                parts[0] = Part::Strong(&ended);
            }
            notices.push(
                notice(
                    "session-end",
                    sentence("text", &parts),
                    &details,
                    window,
                    cx,
                )
                .child(
                    dismiss("dismiss-end", window, cx)
                        .on_click(cx.listener(|this, _, window, cx| this.dismiss_end(window, cx))),
                )
                .into_any_element(),
            );
        }
        if let Some(error) = &self.page.restart_error {
            let rest = format!(" {error}");
            let parts = [
                Part::Strong("Couldn't restart the session."),
                Part::Plain(&rest),
            ];
            notices.push(
                notice("restart-error", sentence("text", &parts), "", window, cx)
                    .child(dismiss("dismiss-restart", window, cx).on_click(
                        cx.listener(|this, _, window, cx| this.dismiss_restart_error(window, cx)),
                    ))
                    .into_any_element(),
            );
        }

        let restart = session.is_some().then(|| {
            button_with("restart", &self.handle(FocusKey::RestartShell, cx), PAGE)
                .title("Restart the shell for this runbook")
                .text_color(hex(ACC))
                .hover(|style| style.underline())
                .child("Restart")
                .on_click(cx.listener(|this, _, window, cx| this.restart_session(window, cx)))
        });
        let about = div()
            .flex()
            .items_center()
            .h(z(20.))
            .gap(z(16.))
            .text_size(z(13.))
            .children(saved.map(|saved| {
                let edited = edited_label(saved, self.now);
                words("edited", edited, sans_font(400.), (13., 20.), hex(FAINT))
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(z(8.))
                    .child(session_dot("session", session))
                    .child(words(
                        "session-label",
                        session_look(session).1,
                        sans_font(400.),
                        (13., 20.),
                        hex(MUTED),
                    ))
                    .children(restart),
            );

        let mut cells: Vec<AnyElement> = Vec::new();
        for (index, cell) in runbook.cells.iter().enumerate() {
            let gap = index
                .checked_sub(1)
                .map(|before| gap_above(cell, &runbook.cells[before]));
            let drawn = match cell.kind {
                CellType::Shell => self.shell_cell(cell, narrow, cx),
                CellType::Markdown => self.markdown_cell(cell, narrow, window, cx),
            };
            cells.push(
                div()
                    .id(SharedString::from(cell.id.clone()))
                    .relative()
                    .w_full()
                    .children(gap.map(|gap| div().h(z(gap))))
                    .child(drawn)
                    // After the cell, so that it is drawn over the ones it reaches into.
                    .children(gap.map(|gap| self.insert_bar(cell, index, gap, window, cx)))
                    .into_any_element(),
            );
        }
        let count = runbook.cells.len();
        let end = if count == 0 {
            self.empty_runbook(narrow, window, cx)
        } else {
            self.append_row(count, cx)
        };

        div()
            .flex()
            .justify_center()
            .child(
                div()
                    .id(SharedString::from(format!("article-{}", path.display())))
                    .role(Role::Article)
                    .w_full()
                    .max_w(z(776.))
                    .px(z(if narrow { 28. } else { 48. }))
                    .pt(z(if narrow { 28. } else { 48. }))
                    .pb(z(if narrow { 64. } else { 96. }))
                    .children(notices)
                    .child(about)
                    .child(
                        div()
                            .mt(z(12.))
                            .child(self.title(&runbook.title, narrow, window, cx)),
                    )
                    .child(
                        div()
                            .mt(z(8.))
                            .mb(z(if narrow { 24. } else { 32. }))
                            .child(self.tags(&runbook.tags, narrow, window, cx)),
                    )
                    .children(cells)
                    .child(end),
            )
            .into_any_element()
    }

    /// Text shown as it is until clicked, then edited in place. Enter or clicking away keeps the
    /// change; Esc drops it. The field has the shown text's size, so nothing moves.
    fn in_place(
        &mut self,
        field: Field,
        shown: AnyElement,
        narrow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (id, key, label) = match field {
            Field::Title => ("title", FocusKey::Title, "Edit title"),
            Field::Tags => ("tags", FocusKey::Tags, "Edit tags"),
        };
        if let Some((_, slot)) = self
            .page
            .field
            .as_ref()
            .filter(|(editing, _)| *editing == field)
        {
            let focused = slot.editor.read(cx).focus.is_focused(window);
            return div()
                .id(id)
                .mx(z(-8.))
                .px(z(8.))
                .rounded(z(R_ROW))
                .bg(hex(RAISE))
                .when(focused, |field| field.shadow(field_edge()))
                .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                    let keep = match event.keystroke.key.as_str() {
                        "enter" => true,
                        "escape" => false,
                        _ => return,
                    };
                    window.prevent_default();
                    cx.stop_propagation();
                    this.finish_field(keep, window, cx);
                    this.focus(key.clone(), window, cx);
                }))
                .child(slot.editor.clone())
                .into_any_element();
        }
        button_with(id, &self.handle(key, cx), PAGE)
            .aria_label(label)
            .title(label)
            .cursor_text()
            .mx(z(-8.))
            .px(z(8.))
            .rounded(z(R_ROW))
            .hover(|style| style.bg(white(0.04)))
            .child(shown)
            .on_click(
                cx.listener(move |this, _, window, cx| this.edit_field(field, narrow, window, cx)),
            )
            .into_any_element()
    }

    fn title(
        &mut self,
        title: &str,
        narrow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (size, line) = title_size(narrow);
        let style = Style {
            tracking: -0.02,
            ..Style::new(sans_font(650.), z(size), hex(INK))
        };
        let shown = plain("text", title.to_owned(), style, line)
            .truncate()
            .into_any_element();
        self.in_place(Field::Title, shown, narrow, window, cx)
    }

    fn tags(
        &mut self,
        tags: &[String],
        narrow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let row = div().text_size(z(14.)).line_height(z(20.));
        let shown = if tags.is_empty() {
            row.text_color(hex(FAINT)).child("Add tags")
        } else {
            row.flex()
                .flex_wrap()
                .gap_x(z(12.))
                .text_color(hex(MUTED))
                .children(
                    tags.iter()
                        .map(|tag| div().max_w_full().child(format!("#{tag}"))),
                )
        };
        self.in_place(Field::Tags, shown.into_any_element(), narrow, window, cx)
    }

    /// "+ Markdown" and "+ Shell" in the gap above a cell, shown with the pointer or the
    /// keyboard there. The bar is taller than the gap, so only its buttons take the pointer, and
    /// only while shown: it would cover the edges of the cells otherwise.
    fn insert_bar(
        &mut self,
        cell: &Cell,
        index: usize,
        gap: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let handles =
            [false, true].map(|shell| self.handle(FocusKey::Insert(cell.id.clone(), shell), cx));
        let hovered = self.page.gap.is_some_and(|(at, _)| at == index);
        let shown = hovered || handles.iter().any(|handle| handle.is_focused(window));
        let area = div()
            .id("gap")
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .h(z(gap))
            .on_hover(cx.listener(move |this, on, _, cx| this.on_gap(index, 1, *on, cx)));
        if !shown {
            // Still reached with Tab.
            return area
                .children(handles.iter().enumerate().map(|(at, handle)| {
                    div()
                        .id(("insert", at))
                        .absolute()
                        .size_0()
                        .track_focus(handle)
                }))
                .into_any_element();
        }
        let kinds = [("Markdown", CellType::Markdown), ("Shell", CellType::Shell)];
        let mut buttons = Vec::new();
        for (at, (label, kind)) in kinds.into_iter().enumerate() {
            buttons.push(
                button_with(("insert", at), &handles[at], PAGE)
                    .group(label)
                    .on_hover(
                        cx.listener(move |this, on, _, cx| this.on_gap(index, 2 << at, *on, cx)),
                    )
                    .relative()
                    .flex()
                    .items_center()
                    .h(z(26.))
                    .gap(z(6.))
                    .pr(z(10.))
                    .pl(z(8.))
                    .rounded(z(R_CTL))
                    .bg(hex(PAGE))
                    // Not a shadow, which the focus ring is.
                    .border(z(1.))
                    .border_color(hex(RULE))
                    .text_size(z(T_META))
                    .text_color(hex(MUTED))
                    .hover(|style| style.bg(hex(RAISE)).text_color(hex(INK)))
                    .child(
                        icon(Icon::Plus, 14., hex(MUTED))
                            .group_hover(label, |style| style.text_color(hex(INK))),
                    )
                    .child(label)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.add_cell(kind, index, window, cx)
                    })),
            );
        }
        let bar = div()
            .absolute()
            .left_0()
            .right_0()
            .top(z(gap / 2. - 14.))
            .h(z(28.))
            .flex()
            .items_center()
            .justify_center()
            .gap(z(6.))
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(z(14.))
                    .h(z(1.))
                    .bg(hex(RULE)),
            )
            .children(buttons);
        let bar = if cx.reduce_motion() {
            bar.into_any_element()
        } else {
            let fade = Animation::new(std::time::Duration::from_millis(100));
            bar.with_animation("fade", fade, |bar, shown| bar.opacity(shown))
                .into_any_element()
        };
        area.child(bar).into_any_element()
    }

    /// The pointer came on or left a part of the gap above the cell at `index`.
    fn on_gap(&mut self, index: usize, part: u8, on: bool, cx: &mut Context<Self>) {
        let parts = self
            .page
            .gap
            .filter(|(at, _)| *at == index)
            .map_or(0, |(_, parts)| parts);
        let left = if on { parts | part } else { parts & !part };
        if left != 0 {
            self.page.gap = Some((index, left));
        } else if self.page.gap.is_some_and(|(at, _)| at == index) {
            self.page.gap = None;
        }
        cx.notify();
    }

    /// The "Keep writing…" row under the last cell.
    fn append_row(&mut self, count: usize, cx: &mut Context<Self>) -> AnyElement {
        let handles = [0, 1, 2].map(|at| self.handle(FocusKey::Append(at), cx));
        let add = |at: usize, label: &'static str, kind: CellType, cx: &mut Context<Self>| {
            button_with(("append", at), &handles[at], PAGE)
                .group(label)
                .flex()
                .items_center()
                .h(z(30.))
                .gap(z(6.))
                .pr(z(10.))
                .pl(z(8.))
                .rounded(z(R_CTL))
                .text_color(hex(MUTED))
                .hover(|style| style.bg(hex(RAISE)).text_color(hex(INK)))
                .child(
                    icon(Icon::Plus, 14., hex(MUTED))
                        .group_hover(label, |style| style.text_color(hex(INK))),
                )
                .child(label)
                .on_click(
                    cx.listener(move |this, _, window, cx| this.add_cell(kind, count, window, cx)),
                )
        };
        div()
            .flex()
            .items_center()
            .gap(z(4.))
            .mt(z(32.))
            .text_size(z(14.))
            .line_height(z(21.))
            .child(
                button_with(("append", 0usize), &handles[0], PAGE)
                    .flex_1()
                    .py(z(4.))
                    .rounded(z(R_CTL))
                    .text_color(hex(FAINT))
                    .hover(|style| style.text_color(hex(MUTED)))
                    .child("Keep writing…")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.add_cell(CellType::Markdown, count, window, cx);
                    })),
            )
            .child(add(1, "Markdown", CellType::Markdown, cx))
            .child(add(2, "Shell", CellType::Shell, cx))
            .into_any_element()
    }

    /// Says what a runbook is, and offers the two kinds of cell.
    fn empty_runbook(
        &mut self,
        narrow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let start = self.handle(FocusKey::Start, cx);
        let look = |button: Stateful<Div>, colour: gpui::Hsla, label: &'static str| {
            button
                .flex()
                .items_center()
                .h(z(34.))
                .gap(z(6.))
                .pr(z(14.))
                .pl(z(12.))
                .rounded(z(R_ROW))
                .text_size(z(T_UI))
                .text_color(colour)
                .child(icon(Icon::Plus, 14., colour))
                .child(label)
        };
        let text = "Write down what you're doing in markdown, and add the commands as shell cells. They all run in one bash, in order.";
        let muted = Style::new(sans_font(400.), z(14.), hex(MUTED));
        let width = ch(46., &muted, window);
        div()
            .flex()
            .flex_col()
            .items_center()
            .mt(z(if narrow { 32. } else { 96. }))
            .child(prompt_tile(40., 15., R_MENU))
            .child(
                div().mt(z(16.)).child(
                    plain(
                        "empty",
                        "This runbook is empty",
                        Style::new(sans_font(600.), z(16.), hex(INK)),
                        24.,
                    )
                    .selectable(After::Paragraph),
                ),
            )
            .child(
                div().id("what").mt(z(4.)).w_full().max_w(width).child(
                    plain("text", text, muted, 22.)
                        .align(Align::Centre)
                        .balance()
                        .selectable(After::Paragraph),
                ),
            )
            .child(
                div()
                    .flex()
                    .gap(z(8.))
                    .mt(z(20.))
                    .child(
                        look(
                            button_with("add-markdown", &start, PAGE),
                            hex(INK),
                            "Markdown",
                        )
                        .bg(white(0.08))
                        .hover(|style| style.bg(white(0.13)))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.add_cell(CellType::Markdown, 0, window, cx);
                        })),
                    )
                    .child(
                        look(
                            button("add-shell", PAGE, window, cx),
                            hex(0x18181b),
                            "Shell",
                        )
                        .bg(hex(INK))
                        .hover(|style| style.bg(gpui::white()))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.add_cell(CellType::Shell, 0, window, cx);
                        })),
                    ),
            )
            .when(!narrow, |column| {
                column.child(div().mt(z(20.)).child(words(
                    "hint",
                    "Shift+Enter runs a shell cell and moves to the next one.",
                    sans_font(400.),
                    (T_META, 19.),
                    hex(FAINT),
                )))
            })
            .into_any_element()
    }

    /// A cell's ⋮ with its menu.
    fn cell_menu(&mut self, cell_id: &str, behind: u32, cx: &mut Context<Self>) -> Div {
        let open = self.page.menu.as_deref() == Some(cell_id);
        let id = cell_id.to_owned();
        div()
            .relative()
            .flex_none()
            .child(
                button_with(
                    "menu",
                    &self.handle(FocusKey::CellMenu(id.clone()), cx),
                    behind,
                )
                .group("menu")
                .title("More")
                .aria_label("Cell menu")
                .aria_expanded(open)
                .flex()
                .items_center()
                .justify_center()
                .size(z(28.))
                .rounded(z(R_CTL))
                .when(open, |button| button.bg(white(0.07)))
                .hover(|style| style.bg(white(0.07)))
                .child(
                    icon(Icon::More, 16., hex(if open { INK } else { MUTED }))
                        .group_hover("menu", |style| style.text_color(hex(INK))),
                )
                .on_click(
                    cx.listener(move |this, _, window, cx| this.toggle_cell_menu(&id, window, cx)),
                ),
            )
            .when(open, |wrapper| {
                let menu = div().absolute().top(z(34.)).right_0().child(self.menu(cx));
                wrapper.child(deferred(menu).with_priority(1))
            })
    }

    /// Prose first. While it is edited, the text stays where it was and an accent bar in the
    /// margin marks the cell. Its ⋮ is in the right margin.
    fn markdown_cell(
        &mut self,
        cell: &Cell,
        narrow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let editing = match &self.page.editing {
            Some((id, slot)) if *id == cell.id => Some(slot.editor.clone()),
            _ => None,
        };
        let prose = self.handle(FocusKey::Prose(cell.id.clone()), cx);
        let more = self.handle(FocusKey::CellMenu(cell.id.clone()), cx);
        let inside = self.page.menu.as_ref() == Some(&cell.id)
            || prose.is_focused(window)
            || more.is_focused(window)
            || editing
                .as_ref()
                .is_some_and(|editor| editor.read(cx).focus.is_focused(window));
        // The hover reaches over the margin, to the ⋮ in it.
        let margin = z(if narrow { 28. } else { 36. });

        let body = match editing {
            Some(editor) => div()
                .relative()
                .child(
                    div()
                        .absolute()
                        .top(z(3.))
                        .bottom(z(3.))
                        .left(z(-18.))
                        .w(z(2.))
                        .rounded_full()
                        .bg(hex(ACC)),
                )
                .child(editor)
                .into_any_element(),
            None => {
                let (by_click, by_key) = (cell.id.clone(), cell.id.clone());
                let shown = match cell.source.trim() {
                    "" => words(
                        "empty",
                        "Empty markdown cell. Click to write.",
                        sans_font(400.),
                        (16., 28.),
                        hex(FAINT),
                    )
                    .into_any_element(),
                    _ => markdown::render(&self.document(cell), window).into_any_element(),
                };
                div()
                    .id("prose")
                    .role(Role::Button)
                    .aria_label("Edit markdown cell")
                    .track_focus(&prose)
                    .cursor_text()
                    .relative()
                    .min_h(z(28.))
                    .rounded(z(2.))
                    .focus_visible(|style| style.shadow(focus_ring(4., PAGE)))
                    .child(reveal_on_focus(&prose))
                    .child(shown)
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        // Text let go here isn't a click.
                        if !event.is_keyboard() && !super::editor::is_dragging_text() {
                            this.edit_prose(&by_click, window, cx);
                        }
                    }))
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                        let stroke = &event.keystroke;
                        if stroke.key == "enter"
                            && !stroke.modifiers.modified()
                            && this.is_on_prose(&by_key, window, cx)
                        {
                            window.prevent_default();
                            cx.stop_propagation();
                            this.edit_prose(&by_key, window, cx);
                        }
                    }))
                    .into_any_element()
            }
        };

        let id = cell.id.clone();
        div()
            .id("cell")
            .group("cell")
            .relative()
            .mr(-margin)
            .pr(margin)
            .capture_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                let stroke = &event.keystroke;
                let modifiers = stroke.modifiers;
                let editing = this
                    .page
                    .editing
                    .as_ref()
                    .is_some_and(|(editing, _)| *editing == id);
                if stroke.key == "backspace" && modifiers.control && modifiers.shift {
                    this.remove_cell(&id, window, cx);
                } else if stroke.key == "escape" && editing {
                    this.page.editing = None;
                    this.focus(FocusKey::Prose(id.clone()), window, cx);
                } else {
                    return;
                }
                window.prevent_default();
                cx.stop_propagation();
            }))
            .child(body)
            .child(
                div()
                    .absolute()
                    .top_0()
                    .right_0()
                    .when(!inside, |more| {
                        more.invisible()
                            .group_hover("cell", |style| style.visible())
                    })
                    .child(self.cell_menu(&cell.id, PAGE, cx)),
            )
            .into_any_element()
    }

    fn is_on_prose(&self, cell_id: &str, window: &Window, cx: &Context<Self>) -> bool {
        self.handle(FocusKey::Prose(cell_id.to_owned()), cx)
            .is_focused(window)
    }

    /// One card: header, command, status, output.
    fn shell_cell(&mut self, cell: &Cell, narrow: bool, cx: &mut Context<Self>) -> AnyElement {
        let Some(path) = self.shown.clone() else {
            return div().into_any_element();
        };
        let run = self.runs.cell(&path, &cell.id);
        let (active, state) = (run.is_active(), run.state());
        let line = run.status.as_ref().and_then(status_line);
        let queued = state == RunState::Queued;
        let pane = self.pane(&cell.id).cloned();
        let has_output = pane
            .as_ref()
            .is_some_and(|pane| !pane.read(cx).is_collapsed());

        let run_handle = self.handle(FocusKey::Run(cell.id.clone()), cx);
        let id = cell.id.clone();
        let run_button = button_with("run", &run_handle, BLOCK)
            .title(if active {
                "Stop (Ctrl+.)"
            } else {
                "Run (Ctrl+Enter)"
            })
            .aria_label(if active { "Stop" } else { "Run" })
            .flex()
            .items_center()
            .justify_center()
            .size(z(28.))
            .rounded(z(R_CTL))
            .map(|button| {
                if active {
                    button
                        .bg(mix(BUSY, 18., BLOCK))
                        .hover(|style| style.bg(mix(BUSY, 26., BLOCK)))
                } else {
                    button.bg(white(0.09)).hover(|style| style.bg(white(0.15)))
                }
            })
            .child(icon(
                if active { Icon::Stop } else { Icon::Run },
                14.,
                hex(if active { BUSY } else { INK }),
            ))
            .on_click(cx.listener(move |this, _, window, cx| {
                if active {
                    this.stop_cell(&id, cx)
                } else {
                    this.run_cell(&id, window, cx)
                }
            }));
        let header = div()
            .flex()
            .items_center()
            .h(z(36.))
            .mb(z(6.))
            .gap(z(10.))
            .pr(z(2.))
            .pl(z(4.))
            .child(prompt_tile(24., 11., R_INSET).when(queued, |tile| tile.opacity(0.6)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .when(queued, |info| info.opacity(0.6))
                    .child(
                        words(
                            "info",
                            cell.info.clone().unwrap_or_else(|| "bash".to_owned()),
                            sans_font(400.),
                            (T_UI, 20.),
                            hex(BODY),
                        )
                        .truncate(),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap(z(4.))
                    .child(run_button)
                    .child(self.cell_menu(&cell.id, BLOCK, cx)),
            );

        let command = div()
            .rounded(z(R_INSET))
            .bg(hex(TERM))
            .shadow(inset_edge(hex(RULE_SOFT)))
            .when(queued, |command| command.opacity(0.6))
            .children(
                self.page
                    .editors
                    .get(&cell.id)
                    .map(|slot| slot.editor.clone()),
            );

        let status = line.map(|line| {
            let colour = match line.tone {
                Tone::Ok => OK,
                Tone::Bad => DEAD,
                Tone::Run => BUSY,
                Tone::Idle => FAINT,
            };
            let mark = match line.icon {
                StatusIcon::Spinner => spinner("spinner", colour, cx),
                other => {
                    let shown = match other {
                        StatusIcon::Ok => Icon::Ok,
                        StatusIcon::Bad => Icon::Bad,
                        StatusIcon::Halt => Icon::Halt,
                        _ => Icon::Wait,
                    };
                    icon(shown, 14., hex(colour)).into_any_element()
                }
            };
            // With nothing under it, the row is the card's last: pulled in a little, so its text
            // is evenly between the command and the card's edge.
            let last = !has_output && run.error.is_none();
            div()
                .id("status")
                .role(Role::Status)
                .flex()
                .items_center()
                .h(z(if last { 30. } else { 32. }))
                .when(last, |row| row.mb(z(-4.)))
                .gap(z(8.))
                .px(z(4.))
                .child(mark)
                .child(words(
                    "text",
                    line.text,
                    mono_font(400.),
                    (T_META, 19.),
                    hex(colour),
                ))
                .children(line.detail.map(|detail| {
                    words("detail", detail, mono_font(400.), (T_META, 19.), hex(FAINT))
                }))
                .children(line.hint.filter(|_| !narrow).map(|hint| {
                    let hint = words("hint", hint, sans_font(400.), (T_META, 19.), hex(FAINT));
                    div().ml_auto().child(hint)
                }))
        });

        let copied = self
            .page
            .copied
            .as_ref()
            .is_some_and(|(id, _)| *id == cell.id);
        let tool = |key: FocusKey,
                    id: &'static str,
                    shown: Icon,
                    tip: &'static str,
                    label: &'static str,
                    cx: &mut Context<Self>| {
            button_with(id, &self.handle(key, cx), OUT)
                .group(id)
                .title(tip)
                .aria_label(label)
                .flex()
                .items_center()
                .justify_center()
                .size(z(28.))
                .rounded(z(R_CTL))
                .hover(|style| style.bg(white(0.07)))
                .child(
                    icon(shown, 14., hex(FAINT))
                        .group_hover(id, |style| style.text_color(hex(INK))),
                )
        };
        let tools = has_output.then(|| {
            let (copy, clear) = (cell.id.clone(), cell.id.clone());
            let (shown, tip) = if copied {
                (Icon::Check, "Copied")
            } else {
                (Icon::Copy, "Copy output")
            };
            div()
                .absolute()
                .top(z(6.))
                .right(z(6.))
                .flex()
                .gap(z(2.))
                .child(
                    tool(
                        FocusKey::CopyOutput(copy.clone()),
                        "copy",
                        shown,
                        tip,
                        "Copy output",
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.copy_output(&copy, cx))),
                )
                .child(
                    tool(
                        FocusKey::ClearOutput(clear.clone()),
                        "clear",
                        Icon::Clear,
                        "Clear output",
                        "Clear output",
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.clear_output(&clear, cx))),
                )
        });
        let width = self.pane_width.clone();
        let output = div()
            .relative()
            .w_full()
            .child(
                canvas(
                    move |area, _, _| width.set(area.size.width),
                    |_, (), _, _| {},
                )
                .w_full()
                .h(px(0.)),
            )
            .children(pane)
            .children(tools);

        let id = cell.id.clone();
        div()
            .id("card")
            .relative()
            .rounded(z(R_CARD))
            .border(z(1.))
            .border_color(if state == RunState::Running {
                mix(BUSY, 42., RULE)
            } else {
                hex(RULE)
            })
            .bg(hex(BLOCK))
            .p(z(8.))
            .capture_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                if this.on_cell_key(&id, event, window, cx) {
                    window.prevent_default();
                    cx.stop_propagation();
                }
            }))
            .child(header)
            .child(command)
            .children(status)
            .children(run.error.map(|error| {
                div().px(z(4.)).pb(z(4.)).child(words(
                    "error",
                    error,
                    sans_font(400.),
                    (T_META, 19.),
                    hex(DEAD),
                ))
            }))
            .child(output)
            .into_any_element()
    }

    /// A shell cell's shortcuts, wherever in it the keyboard is. In its output only Esc and
    /// Ctrl+. count; every other key goes to the shell.
    fn on_cell_key(
        &mut self,
        id: &str,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let stroke = &event.keystroke;
        let modifiers = stroke.modifiers;
        let (ctrl, shift) = (modifiers.control, modifiers.shift);
        let other = modifiers.alt || modifiers.platform;
        let in_pane = self
            .pane(id)
            .is_some_and(|pane| pane.read(cx).focus.is_focused(window));
        let in_editor = self
            .page
            .editors
            .get(id)
            .is_some_and(|slot| slot.editor.read(cx).focus.is_focused(window));
        match stroke.key.as_str() {
            "escape" if in_pane || in_editor => {
                self.focus(FocusKey::Run(id.to_owned()), window, cx)
            }
            "." if ctrl && !shift && !other => self.stop_cell(id, cx),
            _ if in_pane => return false,
            "enter" if shift && !ctrl && !other => self.run_from_keyboard(id, true, window, cx),
            "enter" if ctrl && !shift && !other => self.run_from_keyboard(id, false, window, cx),
            "backspace" if ctrl && shift && !other => self.remove_cell(id, window, cx),
            _ => return false,
        }
        true
    }
}

/// A notice at the top of the runbook about its shell session: what happened and what happens
/// next, with the first lines of output when there are some.
fn notice(
    id: &'static str,
    text: RichText,
    details: &str,
    _: &mut Window,
    _: &mut Context<Workspace>,
) -> Stateful<Div> {
    banner(DEAD, 28., 8., PAGE)
        .id(id)
        .role(Role::Alert)
        .flex()
        .items_start()
        .gap(z(12.))
        .mb(z(32.))
        .py(z(12.))
        .pr(z(8.))
        .pl(z(14.))
        .child(
            div()
                .flex_none()
                .mt(z(3.))
                .child(icon(Icon::Alert, 16., hex(DEAD))),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(text.pretty())
                .when(!details.is_empty(), |column| {
                    column.child(
                        div()
                            .relative()
                            .mt(z(8.))
                            .rounded(z(R_INSET))
                            .bg(hex(OUT))
                            .shadow(inset_edge(hex(RULE_SOFT)))
                            .child(ScrollX::new(
                                "details",
                                div().px(z(12.)).py(z(8.)).children(
                                    details.split('\n').enumerate().map(|(at, line)| {
                                        div().h(z(19.)).flex_none().flex().child(
                                            words(
                                                ("line", at),
                                                line.to_owned(),
                                                mono_font(400.),
                                                (T_META, 19.),
                                                hex(0xd6d6da),
                                            )
                                            .unwrapped(),
                                        )
                                    }),
                                ),
                            )),
                    )
                }),
        )
}

fn dismiss(id: &'static str, window: &mut Window, cx: &mut Context<Workspace>) -> Stateful<Div> {
    icon_button(id, Icon::X, (28., 14.), "Dismiss", PAGE, window, cx).title("Dismiss")
}

#[cfg(test)]
mod tests {
    use super::starts_with_heading;

    #[test]
    fn a_heading_starts_a_section() {
        for heading in [
            "# One",
            "\n\n  ## Two",
            "#",
            "Setup\n===",
            "Setup\n---",
            "  Setup\n  ---  ",
        ] {
            assert!(starts_with_heading(heading), "{heading:?}");
        }
        for prose in [
            "Setup",
            "#tag",
            "####### seven",
            "    # code",
            "",
            "Setup\n- item",
            "\n---",
            "a\n\n===",
        ] {
            assert!(!starts_with_heading(prose), "{prose:?}");
        }
    }
}
