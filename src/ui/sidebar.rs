//! The list of runbooks, with its search field.

use std::path::Path;

use gpui::accesskit::Role;
use gpui::prelude::*;
use gpui::{
    AnyElement, Context, KeyDownEvent, MouseButton, MouseDownEvent, Window, canvas, div, point,
};

use super::icons::{Icon, icon};
use super::reveal::scroller;
use super::selection;
use super::text::{RichText, Span, Style, words};
use super::theme::{
    ACC, FAINT, INK, MUTED, R_CTL, R_INSET, R_ROW, RAISE, RULE_SOFT, SEL, SIDE, T_META, alpha,
    focus_ring, hex, inset_edge, mono, sans_font, white, z,
};
use super::widgets::{
    WithTooltip, button, button_with, icon_button, keycap, scrollbar, scrollbar_room, session_dot,
};
use super::workspace::{EditorSlot, FocusKey, Workspace};
use crate::format::preview::preview_of;
use crate::state::highlight::{around_match, highlight};
use crate::state::with_tilde;

/// The edge of a field with the keyboard in it.
pub(super) fn field_edge() -> Vec<gpui::BoxShadow> {
    inset_edge(alpha(ACC, 0.55))
}

/// What a runbook's row shows under its title.
enum Under {
    Preview(String),
    /// Where a search matched, with the words it matched.
    Match(String, Vec<String>),
}

impl Workspace {
    pub(super) fn sidebar(
        &mut self,
        narrow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        // Until a search runs again after a delete or a rename, what is gone isn't shown.
        let results = self.sidebar.results.as_ref().map(|results| {
            let listed = |path: &Path| self.list.iter().any(|summary| summary.path == path);
            results
                .iter()
                .filter(|result| listed(&result.path))
                .cloned()
                .collect::<Vec<_>>()
        });
        let heading = match results.as_ref().map(Vec::len) {
            None => "Runbooks".to_owned(),
            Some(0) => "No matches".to_owned(),
            Some(1) => "1 result".to_owned(),
            Some(count) => format!("{count} results"),
        };

        let mut rows: Vec<AnyElement> = Vec::new();
        if let Some(slot) = &self.sidebar.creating {
            rows.push(
                self.row_field("new-title", slot, "New runbook title", window, cx)
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        match event.keystroke.key.as_str() {
                            "enter" => this.submit_create(window, cx),
                            "escape" => this.cancel_create(window, cx),
                            _ => return,
                        }
                        window.prevent_default();
                        cx.stop_propagation();
                    }))
                    .into_any_element(),
            );
        }
        match results {
            Some(results) => {
                for result in results {
                    let title = self.title_of(&result.path);
                    let under = Under::Match(result.snippet, result.terms);
                    rows.push(self.row(&result.path, title, under, narrow, window, cx));
                }
            }
            None => {
                let listed: Vec<_> = self
                    .list
                    .iter()
                    .map(|summary| summary.path.clone())
                    .collect();
                for (at, path) in listed.iter().enumerate() {
                    if let Some((_, slot)) =
                        self.sidebar.renaming.as_ref().filter(|(of, _)| of == path)
                    {
                        rows.push(
                            self.row_field("rename", slot, "New title", window, cx)
                                .on_key_down(cx.listener(
                                    |this, event: &KeyDownEvent, window, cx| {
                                        match event.keystroke.key.as_str() {
                                            "enter" => this.submit_rename(window, cx),
                                            "escape" => this.cancel_rename(window, cx),
                                            _ => return,
                                        }
                                        window.prevent_default();
                                        cx.stop_propagation();
                                    },
                                ))
                                .into_any_element(),
                        );
                        continue;
                    }
                    // As edited, before the file is listed again.
                    let preview = match self.store.get(path) {
                        Some(runbook) => preview_of(&runbook.cells),
                        None => self.list[at].preview.clone(),
                    };
                    rows.push(self.row(
                        path,
                        self.title_of(path),
                        Under::Preview(preview),
                        narrow,
                        window,
                        cx,
                    ));
                }
            }
        }

        let new_runbook = self.handle(FocusKey::NewRunbook, cx);
        let scroll = self.sidebar.scroll.clone();
        let room = scrollbar_room(&scroll);
        div()
            .id("sidebar")
            .role(Role::Navigation)
            .flex()
            .flex_col()
            .flex_none()
            .w(z(if narrow { 224. } else { 272. }))
            .h_full()
            .bg(hex(SIDE))
            .rounded_bl(self.corners.bottom_left)
            .px(z(8.))
            .pt(z(8.))
            .child(selection::region())
            .child(self.search_field(window, cx))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_between()
                    .h(z(40.))
                    .pt(z(4.))
                    .pr(z(4.))
                    .pl(z(10.))
                    .child(words(
                        "heading",
                        heading,
                        sans_font(400.),
                        (T_META, 20.),
                        hex(FAINT),
                    ))
                    .child(
                        button_with("new-runbook", &new_runbook, SIDE)
                            .group("new-runbook")
                            .aria_label("New runbook")
                            .title("New runbook (Ctrl+N)")
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(z(28.))
                            .rounded(z(R_CTL))
                            .hover(|style| style.bg(hex(RAISE)))
                            .child(
                                icon(Icon::Plus, 16., hex(MUTED))
                                    .group_hover("new-runbook", |style| style.text_color(hex(INK))),
                            )
                            .on_click(
                                cx.listener(|this, _, window, cx| this.start_create(window, cx)),
                            ),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    // Out to the sidebar's edges, so the focus rings aren't cut.
                    .mx(z(-8.))
                    .child(
                        div()
                            .id("rows")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&scroll)
                            // The menu stays where it opened, so it closes rather than be left
                            // behind by a scroll.
                            .on_scroll(cx.listener(|this, _, _, cx| {
                                if this.sidebar.menu.take().is_some() {
                                    cx.notify();
                                }
                            }))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(z(2.))
                                    .pl(z(8.))
                                    .pr(z(8.) + room)
                                    .pb(z(8.))
                                    .children(rows),
                            )
                            .child(scroller(&scroll)),
                    )
                    .child(div().absolute().inset_0().right(z(8.)).child(scrollbar(
                        "sidebar-scrollbar",
                        &scroll,
                        room,
                        window,
                        cx,
                    ))),
            )
            .child(self.footer(window, cx))
    }

    fn search_field(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focus = self.search.read(cx).focus.clone();
        let focused = focus.is_focused(window);
        div()
            .id("search")
            .flex()
            .flex_none()
            .items_center()
            .gap(z(8.))
            .h(z(34.))
            .pr(z(8.))
            .pl(z(10.))
            .rounded(z(R_ROW))
            .bg(hex(RAISE))
            .when(focused, |field| field.shadow(field_edge()))
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                window.focus(&focus, cx);
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    this.clear_query(cx);
                    window.prevent_default();
                    cx.stop_propagation();
                }
            }))
            .child(icon(Icon::Search, 14., hex(FAINT)))
            .child(div().flex_1().min_w_0().child(self.search.clone()))
            .child(if self.sidebar.query.is_empty() {
                keycap("Ctrl K")
                    .rounded(z(4.))
                    .bg(white(0.06))
                    .px(z(5.))
                    .line_height(z(18.))
                    .into_any_element()
            } else {
                icon_button(
                    "clear-search",
                    Icon::X,
                    (22., 14.),
                    "Clear search",
                    RAISE,
                    window,
                    cx,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.clear_query(cx);
                    this.focus_search(window, cx);
                }))
                .into_any_element()
            })
    }

    fn row_field(
        &self,
        id: &'static str,
        slot: &EditorSlot,
        label: &'static str,
        window: &Window,
        cx: &Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let focused = slot.editor.read(cx).focus.is_focused(window);
        div()
            .id(id)
            .aria_label(label)
            .flex()
            .flex_none()
            .items_center()
            .h(z(34.))
            .px(z(10.))
            .rounded(z(R_ROW))
            .bg(hex(RAISE))
            .when(focused, |field| field.shadow(field_edge()))
            .child(div().flex_1().min_w_0().child(slot.editor.clone()))
    }

    fn row(
        &self,
        path: &Path,
        title: String,
        under: Under,
        narrow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = path.to_string_lossy().into_owned();
        let group = gpui::SharedString::from(format!("row-{id}"));
        let selected = self.selected.as_deref() == Some(path);
        let menu_open = self
            .sidebar
            .menu
            .as_ref()
            .is_some_and(|(of, ..)| of == path);
        let (row, more) = (
            self.handle(FocusKey::Row(path.to_owned()), cx),
            self.handle(FocusKey::RowMenu(path.to_owned()), cx),
        );
        // As the pointer on the row does, the keyboard in it shows the ⋮ in the dot's place.
        let inside = menu_open || row.is_focused(window) || more.is_focused(window);
        let session = self.runs.session(path);

        let line = |text: &str, spans, base: Style, height| {
            RichText::new("text", text.to_owned(), spans, base, z(height)).truncate()
        };
        let faint = Style::new(sans_font(400.), z(T_META), hex(FAINT));
        let below = match under {
            Under::Preview(_) if narrow => None,
            Under::Preview(text) => {
                let text = if text.is_empty() { "Empty" } else { &text };
                Some(line(
                    text,
                    vec![Span {
                        len: text.len(),
                        style: faint.clone(),
                    }],
                    faint,
                    18.,
                ))
            }
            Under::Match(text, _) if text.is_empty() => None,
            Under::Match(text, terms) => {
                let text = around_match(&text, &terms);
                let marked = Style {
                    colour: hex(INK),
                    pill: Some((alpha(ACC, 0.24), z(1.))),
                    ..faint.clone()
                };
                let (mut spans, mut at) = (Vec::new(), 0);
                for range in highlight(&text, &terms) {
                    spans.push(Span {
                        len: range.start - at,
                        style: faint.clone(),
                    });
                    spans.push(Span {
                        len: range.len(),
                        style: marked.clone(),
                    });
                    at = range.end;
                }
                spans.push(Span {
                    len: text.len() - at,
                    style: faint.clone(),
                });
                spans.retain(|span| span.len > 0);
                Some(line(&text, spans, faint, 18.))
            }
        };
        let heading = Style::new(sans_font(500.), z(14.), hex(INK));
        let heading = line(
            &title,
            vec![Span {
                len: title.len(),
                style: heading.clone(),
            }],
            heading,
            20.,
        );

        let bounds = self.row_bounds.clone();
        let measured = path.to_owned();
        let (open, by_pointer, by_key, by_button) = (
            path.to_owned(),
            path.to_owned(),
            path.to_owned(),
            path.to_owned(),
        );
        let (row_opener, key_opener, more_opener) = (row.clone(), row.clone(), more.clone());
        div()
            .id(gpui::ElementId::Name(id.into()))
            .group(group.clone())
            .relative()
            .flex_none()
            .child(
                button_with("row", &row, SIDE)
                    .aria_label(title.clone())
                    .aria_selected(selected)
                    .title(title.clone())
                    .w_full()
                    .rounded(z(R_ROW))
                    .py(z(8.))
                    .pr(z(32.))
                    .pl(z(10.))
                    .when(selected, |row| row.bg(hex(SEL)))
                    .when(!selected && menu_open, |row| row.bg(hex(RAISE)))
                    .when(!selected, |row| row.hover(|style| style.bg(hex(RAISE))))
                    .child(div().id("title").child(heading))
                    .children(below.map(|below| div().id("below").child(below)))
                    .child(
                        canvas(
                            move |area, _, _| _ = bounds.borrow_mut().insert(measured, area),
                            |_, (), _, _| {},
                        )
                        .absolute()
                        .inset_0(),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| this.open(&open, window, cx)))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                            this.open_row_menu(
                                &by_pointer,
                                event.position,
                                row_opener.clone(),
                                window,
                                cx,
                            );
                        }),
                    )
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                        let stroke = &event.keystroke;
                        let wanted = matches!(stroke.key.as_str(), "menu" | "contextmenu")
                            || (stroke.key == "f10" && stroke.modifiers.shift);
                        if !wanted {
                            return;
                        }
                        cx.stop_propagation();
                        let row = this
                            .row_bounds
                            .borrow()
                            .get(&by_key)
                            .copied()
                            .unwrap_or_default();
                        this.open_row_menu(&by_key, row.center(), key_opener.clone(), window, cx);
                    })),
            )
            // A runbook with a live shell shows its dot, so a run in the background is visible.
            .children(session.filter(|_| !inside).map(|state| {
                div()
                    .absolute()
                    .top(z(15.))
                    .right(z(13.))
                    .group_hover(group.clone(), |style| style.invisible())
                    .child(session_dot("session", Some(state)))
            }))
            .child(
                button_with("more", &more, SIDE)
                    .group("more")
                    .aria_label(format!("More for {title}"))
                    .title("More")
                    .absolute()
                    .top(z(7.))
                    .right(z(6.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(z(24.))
                    .rounded(z(R_INSET))
                    .bg(hex(RAISE))
                    .when(!inside, |more| {
                        more.invisible().group_hover(group, |style| style.visible())
                    })
                    .child(
                        icon(Icon::More, 14., hex(MUTED))
                            .group_hover("more", |style| style.text_color(hex(INK))),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        // Under the row, right-aligned with it.
                        let row = this
                            .row_bounds
                            .borrow()
                            .get(&by_button)
                            .copied()
                            .unwrap_or_default();
                        let at = point(row.right() - z(208.), row.bottom() + z(4.));
                        this.open_row_menu(&by_button, at, more_opener.clone(), window, cx);
                    })),
            )
            .into_any_element()
    }

    /// The runbooks folder, which opens it, and the settings.
    fn footer(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let folder = &self.settings.runbooks_dir;
        // Inside the button: it fills the sidebar's width and bottom edge.
        let ring = |style: gpui::StyleRefinement| style.shadow(focus_ring(-2., SIDE));
        div()
            .flex()
            .flex_none()
            .items_stretch()
            .h(z(40.))
            .mx(z(-8.))
            .border_t(z(1.))
            .border_color(hex(RULE_SOFT))
            .child(
                button("folder", SIDE, window, cx)
                    .group("folder")
                    .title(format!("Open {}", folder.display()))
                    .aria_label(format!("Open {}", folder.display()))
                    .focus_visible(ring)
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(z(8.))
                    .pr(z(8.))
                    .pl(z(18.))
                    .font_family(mono())
                    .text_size(z(T_META))
                    .text_color(hex(FAINT))
                    .hover(|style| style.text_color(hex(INK)))
                    .child(
                        icon(Icon::Folder, 14., hex(FAINT))
                            .group_hover("folder", |style| style.text_color(hex(INK))),
                    )
                    .child(div().min_w_0().truncate().child(with_tilde(folder)))
                    .on_click(cx.listener(|this, _, _, cx| this.open_folder(cx))),
            )
            .child(
                button("settings", SIDE, window, cx)
                    .group("settings")
                    .title("Settings")
                    .aria_label("Settings")
                    .focus_visible(ring)
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .w(z(40.))
                    .child(
                        icon(Icon::Gear, 14., hex(FAINT))
                            .group_hover("settings", |style| style.text_color(hex(INK))),
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.show_settings(window, cx))),
            )
    }
}
