//! What opens over the window: menus and dialogs.

use gpui::accesskit::{Role, Toggled};
use gpui::prelude::*;
use gpui::{
    Animation, AnimationExt, AnyElement, Context, Div, MouseButton, SharedString, Stateful, Window,
    canvas, deferred, div,
};

use super::icons::{Icon, icon};
use super::selection::{self, After};
use super::text::{Style, plain, words};
use super::theme::{
    ACC, BLOCK, BODY, DEAD, FAINT, INK, MUTED, R_CTL, R_INSET, R_MENU, RAISE, RULE, T_META, T_UI,
    hex, mix, mono_font, popup_shadow, sans_font, white, z,
};
use super::widgets::{Kind, WithTooltip, banner, button_with, keycap, text_button};
use super::workspace::{Dialog, FocusKey, Workspace};
use crate::state::with_tilde;

#[derive(Clone, Copy)]
enum Action {
    Rename,
    ShowInFolder,
    ClearSession,
    DeleteRunbook,
    ClearOutput,
    DeleteCell,
}

pub(super) struct MenuItem {
    label: &'static str,
    icon: Icon,
    action: Action,
    /// Shown in red, after a line.
    danger: bool,
    shortcut: Option<&'static str>,
}

/// Every shortcut, as users see them: a new one goes here too.
const SHORTCUTS: &[(&[&str], &str)] = &[
    (&["Ctrl", "N"], "New runbook"),
    (&["Ctrl", "K"], "Search runbooks"),
    (
        &["Shift", "Enter"],
        "Run the shell cell and move to the next cell",
    ),
    (&["Ctrl", "Enter"], "Run the shell cell and stay on it"),
    (&["Ctrl", "."], "Stop the cell, or take it out of the queue"),
    (&["Enter"], "Edit the focused markdown cell"),
    (&["Esc"], "Leave the cell's editor or output"),
    (&["Ctrl", "Shift", "Backspace"], "Delete the focused cell"),
    (&["Ctrl", "C"], "Interrupt a running cell, from its output"),
    (&["?"], "Show these shortcuts"),
];

/// The settings dialog's controls, in the keyboard's order.
const CHANGE: usize = 0;
const UPDATES: usize = 1;
const CANCEL: usize = 2;
const SAVE: usize = 3;

impl Workspace {
    /// What the open menu offers.
    pub(super) fn menu_items(&self, cx: &Context<Self>) -> Vec<MenuItem> {
        let _ = cx;
        let item = |label, icon, action| MenuItem {
            label,
            icon,
            action,
            danger: false,
            shortcut: None,
        };
        if let Some((path, ..)) = &self.sidebar.menu {
            let mut items = vec![
                item("Rename", Icon::Pen, Action::Rename),
                item("Show in folder", Icon::Folder, Action::ShowInFolder),
            ];
            // Only a runbook with a session has one to clear.
            if self.runs.session(path).is_some() {
                items.push(item("Clear session", Icon::Power, Action::ClearSession));
            }
            items.push(MenuItem {
                danger: true,
                ..item("Delete…", Icon::Trash, Action::DeleteRunbook)
            });
            return items;
        }
        let Some(cell_id) = &self.page.menu else {
            return Vec::new();
        };
        let mut items = Vec::new();
        if self.page.editors.contains_key(cell_id) {
            items.push(item("Clear output", Icon::Clear, Action::ClearOutput));
        }
        items.push(MenuItem {
            danger: true,
            shortcut: Some("Ctrl+Shift+Backspace"),
            ..item("Delete cell", Icon::Trash, Action::DeleteCell)
        });
        items
    }

    fn choose(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        // The keyboard goes back first, as the action may move it on.
        if let Some((path, ..)) = self.sidebar.menu.clone() {
            self.close_row_menu(window, cx);
            match action {
                Action::Rename => self.start_rename(&path, window, cx),
                Action::ShowInFolder => self.show_in_folder(&path, cx),
                Action::ClearSession => self.ask_clear_session(&path, window, cx),
                Action::DeleteRunbook => self.ask_delete(&path, window, cx),
                Action::ClearOutput | Action::DeleteCell => {}
            }
        } else if let Some(cell_id) = self.page.menu.clone() {
            self.close_cell_menu(window, cx);
            match action {
                Action::ClearOutput => self.clear_output(&cell_id, cx),
                Action::DeleteCell => self.remove_cell(&cell_id, window, cx),
                _ => {}
            }
        }
    }

    pub(super) fn menu(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mut menu = div()
            .id("popup-menu")
            .role(Role::Menu)
            .occlude()
            .min_w(z(208.))
            .p(z(4.))
            .rounded(z(R_MENU))
            .border(z(1.))
            .border_color(hex(RULE))
            .bg(hex(RAISE))
            .shadow(popup_shadow())
            .on_mouse_down(MouseButton::Left, |_, _, _| selection::pressed_button())
            .on_mouse_down_out(cx.listener(|this, _, _, cx| this.dismiss_menus(cx)));
        for (at, item) in self.menu_items(cx).into_iter().enumerate() {
            if item.danger && at > 0 {
                menu = menu.child(div().mx(z(6.)).my(z(4.)).h(z(1.)).bg(hex(RULE)));
            }
            let handle = self.handle(FocusKey::Item(at), cx);
            let group = SharedString::from(item.label);
            let (colour, glyph) = if item.danger {
                (DEAD, DEAD)
            } else {
                (BODY, MUTED)
            };
            let lit = if item.danger { DEAD } else { INK };
            menu =
                menu.child(
                    div()
                        .id(("item", at))
                        .role(Role::MenuItem)
                        .track_focus(&handle)
                        .cursor_default()
                        .group(group)
                        .flex()
                        .items_center()
                        .h(z(32.))
                        .gap(z(10.))
                        .px(z(10.))
                        .rounded(z(R_INSET))
                        .text_size(z(T_UI))
                        .text_color(hex(colour))
                        .whitespace_nowrap()
                        .hover(move |style| style.bg(white(0.07)).text_color(hex(lit)))
                        .focus_visible(move |style| style.bg(white(0.07)).text_color(hex(lit)))
                        .child(icon(item.icon, 14., hex(glyph)))
                        .child(item.label)
                        .children(
                            item.shortcut
                                .map(|shortcut| keycap(shortcut).ml_auto().pl(z(24.))),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.choose(item.action, window, cx)
                        })),
                );
        }
        menu
    }

    /// The menu of a runbook's row, where it was opened in the window.
    pub(super) fn row_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (_, at, _) = self.sidebar.menu.as_ref()?;
        let menu = div().absolute().left(at.x).top(at.y).child(self.menu(cx));
        Some(deferred(menu).with_priority(2).into_any_element())
    }

    /// The open dialog, and the question over it.
    pub(super) fn dialogs(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut popups = Vec::new();
        let dialog = match &self.dialog {
            Some(Dialog::Shortcuts) => Some(self.shortcuts_dialog(window, cx)),
            Some(Dialog::Settings(_)) => Some(self.settings_dialog(window, cx)),
            None => None,
        };
        if let Some(dialog) = dialog {
            let backdrop = backdrop("dialog", dialog)
                .rounded_bl(self.corners.bottom_left)
                .rounded_br(self.corners.bottom_right)
                .on_click(cx.listener(|this, _, window, cx| this.close_dialog(window, cx)));
            popups.push(deferred(backdrop).with_priority(3).into_any_element());
        }
        if self.asks_here() {
            let question = backdrop("question", self.confirm_dialog(window, cx))
                .rounded_bl(self.corners.bottom_left)
                .rounded_br(self.corners.bottom_right);
            popups.push(deferred(question).with_priority(4).into_any_element());
        }
        popups
    }

    pub(super) fn dialog_controls(&self) -> Vec<usize> {
        match &self.dialog {
            Some(Dialog::Settings(form)) => {
                let mut controls = vec![UPDATES, CANCEL];
                if !form.choosing {
                    controls.insert(0, CHANGE);
                    if self.settings_changed() {
                        controls.push(SAVE);
                    }
                }
                controls
            }
            _ => vec![0],
        }
    }

    fn shortcuts_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let keys = |keys: &[&'static str]| {
            let mut row = div().flex().items_center().whitespace_nowrap();
            for (at, key) in keys.iter().enumerate() {
                if at > 0 {
                    row = row.child(
                        div().mx(z(4.)).child(
                            words(("plus", at), "+", sans_font(400.), (14., 22.), hex(FAINT))
                                .selectable(After::Join),
                        ),
                    );
                }
                row = row.child(
                    div()
                        .flex()
                        .justify_center()
                        .min_w(z(21.))
                        .px(z(6.))
                        .rounded(z(5.))
                        .border(z(1.))
                        .border_b(z(2.))
                        .border_color(hex(RULE))
                        .bg(hex(RAISE))
                        .child(
                            words(("key", at), *key, mono_font(400.), (T_META, 18.), hex(INK))
                                .selectable(if at + 1 == keys.len() {
                                    After::Tab
                                } else {
                                    After::Join
                                }),
                        ),
                );
            }
            row
        };
        // Two columns, the first as wide as its widest keys.
        let column = || div().flex().flex_col().gap(z(10.));
        let line = || div().flex().items_center().h(z(22.));
        let table = div()
            .flex()
            .gap(z(20.))
            .mb(z(20.))
            .text_size(z(14.))
            .line_height(z(22.))
            .child(
                column().flex_none().children(
                    SHORTCUTS
                        .iter()
                        .enumerate()
                        .map(|(at, (shown, _))| line().id(("keys", at)).child(keys(shown))),
                ),
            )
            .child(
                column()
                    .flex_1()
                    .min_w_0()
                    .children(SHORTCUTS.iter().enumerate().map(|(at, (_, does))| {
                        line().child(div().flex_1().min_w_0().child(words(
                            ("does", at),
                            *does,
                            sans_font(400.),
                            (14., 22.),
                            hex(MUTED),
                        )))
                    })),
            );
        let close = self.handle(FocusKey::Control(0), cx);
        dialog("shortcuts", 600., "Keyboard shortcuts", 16.)
            .child(table)
            .child(
                div().flex().justify_end().child(
                    text_button(
                        "close",
                        "Close",
                        Kind::Plain,
                        Some(&close),
                        BLOCK,
                        window,
                        cx,
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.close_dialog(window, cx))),
                ),
            )
    }

    fn settings_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let changed = self.settings_changed();
        let controls =
            [CHANGE, UPDATES, CANCEL, SAVE].map(|at| self.handle(FocusKey::Control(at), cx));
        let Some(Dialog::Settings(form)) = &self.dialog else {
            return div().id("settings-dialog");
        };
        let (choosing, updates) = (form.choosing, form.check_for_updates);

        let kind = if choosing {
            Kind::Disabled
        } else {
            Kind::Plain
        };
        let change = text_button(
            "change",
            "Change…",
            kind,
            Some(&controls[CHANGE]),
            BLOCK,
            window,
            cx,
        )
        .when(!choosing, |change| {
            change.on_click(cx.listener(|this, _, window, cx| this.choose_folder(window, cx)))
        });
        let hint = |text: &'static str| {
            div().child(words(
                text,
                text,
                sans_font(400.),
                (T_META, 22.),
                hex(FAINT),
            ))
        };
        let label = |text: &'static str| {
            div().child(words(text, text, sans_font(500.), (14., 22.), hex(INK)))
        };
        let folder = div()
            .child(label("Runbooks folder").mb(z(6.)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(z(8.))
                    .child(
                        div()
                            .id("folder-path")
                            .title(form.folder.display().to_string())
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .h(z(30.))
                            .px(z(10.))
                            .rounded(z(R_CTL))
                            .bg(hex(RAISE))
                            .child(
                                div().flex_1().min_w_0().child(
                                    words(
                                        "path",
                                        with_tilde(&form.folder),
                                        mono_font(400.),
                                        (T_META, 20.),
                                        hex(BODY),
                                    )
                                    .truncate(),
                                ),
                            ),
                    )
                    .child(change),
            )
            .child(
                hint("Where your runbooks are kept. An empty folder starts with the Welcome runbook.").mt(z(6.)),
            );

        let slides = form.switched && !cx.reduce_motion();
        let slide =
            || Animation::new(std::time::Duration::from_millis(150)).with_easing(gpui::ease_in_out);
        let (on, off) = (mix(ACC, 70., BLOCK), white(0.13));
        let knob = div()
            .absolute()
            .top(z(3.))
            .left(z(if updates { 17. } else { 3. }))
            .size(z(14.))
            .rounded_full()
            .bg(hex(INK));
        let knob = if slides {
            knob.with_animation(
                ("slide", usize::from(updates)),
                slide(),
                move |knob, part| {
                    let part = if updates { part } else { 1. - part };
                    knob.left(z(3. + 14. * part))
                },
            )
            .into_any_element()
        } else {
            knob.into_any_element()
        };
        let switch = button_with("updates", &controls[UPDATES], BLOCK)
            .role(Role::Switch)
            .aria_label("Check for updates")
            .aria_toggled(if updates {
                Toggled::True
            } else {
                Toggled::False
            })
            .relative()
            .flex_none()
            .mt(z(2.))
            .w(z(34.))
            .h(z(20.))
            .rounded_full()
            .bg(if updates { on } else { off })
            .when(slides, |switch| {
                // The colour changes with it.
                let from = if updates { off } else { on };
                switch.child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded_full()
                        .bg(from)
                        .with_animation(("fade", usize::from(updates)), slide(), |old, part| {
                            old.opacity(1. - part)
                        }),
                )
            })
            .child(knob)
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(form) = this.settings_form() {
                    form.check_for_updates = !form.check_for_updates;
                    form.switched = true;
                    cx.notify();
                }
            }));
        let updates = div()
            .flex()
            .items_start()
            .justify_between()
            .gap(z(24.))
            .child(
                div().flex_1().min_w_0().child(label("Check for updates")).child(
                    hint("Looks for a new version when Runbook starts. Applies from the next launch.").mt(z(2.)),
                ),
            )
            .child(switch);

        let cancel = text_button(
            "cancel",
            "Cancel",
            Kind::Plain,
            Some(&controls[CANCEL]),
            BLOCK,
            window,
            cx,
        )
        .on_click(cx.listener(|this, _, window, cx| this.close_dialog(window, cx)));
        let can_save = changed && !choosing;
        let kind = if can_save {
            Kind::Primary
        } else {
            Kind::PrimaryDisabled
        };
        let save = text_button(
            "save",
            "Save",
            kind,
            Some(&controls[SAVE]),
            BLOCK,
            window,
            cx,
        )
        .when(can_save, |save| {
            save.on_click(cx.listener(|this, _, window, cx| this.submit_settings(window, cx)))
        });
        let error = form.error.as_ref().map(|error| {
            banner(DEAD, 28., 8., BLOCK)
                .rounded(z(R_CTL))
                .mb(z(20.))
                .px(z(12.))
                .py(z(8.))
                .child(div().id("settings-error").role(Role::Alert).child(words(
                    "text",
                    error.clone(),
                    sans_font(400.),
                    (14., 22.),
                    hex(BODY),
                )))
        });
        dialog("settings-dialog", 520., "Settings", 20.)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(z(20.))
                    .mb(z(24.))
                    .text_size(z(14.))
                    .line_height(z(22.))
                    .child(folder)
                    .child(updates),
            )
            .children(error)
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(z(8.))
                    .child(cancel)
                    .child(save),
            )
    }

    fn confirm_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let message = self
            .confirm
            .as_ref()
            .map(|confirm| confirm.message.clone())
            .unwrap_or_default();
        let (no, yes) = (
            self.handle(FocusKey::ConfirmControl(0), cx),
            self.handle(FocusKey::ConfirmControl(1), cx),
        );
        let text = message
            .split('\n')
            .map(|line| div().min_h(z(22.)).child(line.to_owned()));
        dialog_box("confirm", 440.)
            .role(Role::AlertDialog)
            .child(
                div()
                    .mb(z(20.))
                    .text_size(z(14.))
                    .line_height(z(22.))
                    .children(text),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(z(8.))
                    .child(
                        text_button("no", "Cancel", Kind::Plain, Some(&no), BLOCK, window, cx)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.answer(false, window, cx)),
                            ),
                    )
                    .child(
                        text_button("yes", "OK", Kind::Primary, Some(&yes), BLOCK, window, cx)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.answer(true, window, cx)),
                            ),
                    ),
            )
    }
}

/// Dims the window, which can't be used until the dialog is closed.
fn backdrop(id: &'static str, dialog: Stateful<Div>) -> Stateful<Div> {
    div()
        .id(id)
        .absolute()
        .inset_0()
        .occlude()
        .flex()
        .items_center()
        .justify_center()
        .p(z(16.))
        .bg(gpui::black().opacity(0.6))
        .child(dialog)
}

fn dialog_box(id: &'static str, width: f32) -> Stateful<Div> {
    div()
        .id(id)
        .w_full()
        .max_w(z(width))
        .occlude()
        // A press in here isn't one on the backdrop.
        .on_mouse_down(MouseButton::Left, |event, _, cx| {
            selection::press(event.position, event.click_count, event.modifiers.shift);
            cx.stop_propagation();
        })
        .child(
            canvas(|_, _, _| {}, |_, (), _, _| selection::begin_dialog())
                .absolute()
                .size_0(),
        )
        .child(selection::region())
        .px(z(28.))
        .pt(z(24.))
        .pb(z(20.))
        .rounded(z(R_MENU))
        .border(z(1.))
        .border_color(hex(RULE))
        .bg(hex(BLOCK))
        .shadow(popup_shadow())
        .text_color(hex(INK))
}

fn dialog(id: &'static str, width: f32, title: &'static str, below: f32) -> Stateful<Div> {
    dialog_box(id, width)
        .role(Role::Dialog)
        .aria_label(title)
        .child(
            div().mb(z(below)).child(
                plain(
                    "title",
                    title,
                    Style::new(sans_font(600.), z(16.), hex(INK)),
                    24.,
                )
                .selectable(After::Paragraph),
            ),
        )
}
