//! The window's state, and everything that can be done in it. What it looks like is in
//! `sidebar`, `page`, `popups` and `titlebar`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{
    App, Bounds, Context, Corners, Entity, FocusHandle, KeyDownEvent, Pixels, Point, ScrollHandle,
    Subscription, Task, Window, WindowHandle, point, px,
};

use super::editor::{self, Editor, EditorEvent, Kind};
use super::markdown::Document;
use super::pane::{Pane, PaneEvent};
use super::question::{self, Question};
use super::selection;
use super::theme::{set_zoom, z, zoom};
use crate::shell::manager::{ManagerOptions, SessionId, SessionManager};
use crate::shell::session::SessionEvent;
use crate::state::edits::{delete_cell, insert_cell, set_cell_source, set_tags};
use crate::state::runs::Runs;
use crate::state::store::{SAVE_DELAY, Store};
use crate::storage::runbooks::{ensure_runbooks_dir, sort_summaries};
use crate::storage::settings::save_settings;
use crate::storage::window_state::{WindowState, save_window_state};
use crate::types::{
    CellType, RunState, Runbook, RunbookSummary, SearchResult, SessionState, Settings, UpdateState,
    now_ms,
};
use crate::updater::Updater;

/// How often output from the shells is drawn, at most.
const OUTPUT_INTERVAL: Duration = Duration::from_millis(16);
/// Searches wait this long after the last keystroke.
const SEARCH_DELAY: Duration = Duration::from_millis(150);
/// How often "Edited 5 min ago" is brought up to date.
const CLOCK_INTERVAL: Duration = Duration::from_secs(30);

/// Puts a file in the desktop's trash.
pub type Trash = Rc<dyn Fn(&Path) -> Result<(), String>>;

pub struct WorkspaceOptions {
    pub settings: Settings,
    pub settings_file: PathBuf,
    pub window_state_file: PathBuf,
    /// The window was opened with room for the shadow the app draws around it.
    pub has_shadow_room: bool,
    /// Questions are asked inside the window, rather than in one of their own.
    pub asks_in_window: bool,
    pub manager: ManagerOptions,
    pub trash: Trash,
    /// `None` where updates are off, with where its news arrives.
    pub updater: Option<(Arc<Updater>, async_channel::Receiver<UpdateState>)>,
}

/// What can have the keyboard given back to it once what had it is gone.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum FocusKey {
    Row(PathBuf),
    NewRunbook,
    Title,
    Tags,
    /// The empty runbook's "+ Markdown".
    Start,
    /// A shell cell's Run button.
    Run(String),
    /// A markdown cell, as rendered.
    Prose(String),
    /// "+ Markdown" (or, if true, "+ Shell") above a cell, and at the end of the runbook.
    Insert(String, bool),
    Append(usize),
    RestartShell,
    CopyOutput(String),
    ClearOutput(String),
    CellMenu(String),
    RowMenu(PathBuf),
    /// The entries of the open menu, and the controls of the open dialog.
    Item(usize),
    Control(usize),
    ConfirmControl(usize),
}

/// The title or the tags, edited in place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Title,
    Tags,
}

pub struct EditorSlot {
    pub editor: Entity<Editor>,
    _subscription: Subscription,
}

#[derive(Default)]
pub struct SidebarState {
    pub query: String,
    /// `None` shows every runbook.
    pub results: Option<Vec<SearchResult>>,
    pub search_task: Option<Task<()>>,
    /// The title of the runbook being created.
    pub creating: Option<EditorSlot>,
    before_create: Option<FocusHandle>,
    pub renaming: Option<(PathBuf, EditorSlot)>,
    /// A row's menu, where it is open, and what gets the keyboard back when it closes.
    pub menu: Option<(PathBuf, Point<Pixels>, FocusHandle)>,
    pub scroll: ScrollHandle,
}

/// What the runbook on screen has besides its text. Gone when another one is shown.
#[derive(Default)]
pub struct PageState {
    /// The shell cells' editors, by cell.
    pub editors: HashMap<String, EditorSlot>,
    /// The markdown cells as parsed, with the source each was parsed from.
    pub documents: HashMap<String, (String, Rc<Document>)>,
    /// The markdown cell being edited.
    pub editing: Option<(String, EditorSlot)>,
    pub field: Option<(Field, EditorSlot)>,
    pub restart_error: Option<String>,
    /// The cell whose output was just copied: its button shows a tick for a moment.
    pub copied: Option<(String, Task<()>)>,
    /// The cell whose menu is open.
    pub menu: Option<String>,
    /// The gap between cells with the pointer on it, and which parts of it are under the
    /// pointer, a bit each.
    pub gap: Option<(usize, u8)>,
}

type Continue = Box<dyn FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>)>;

pub struct Confirm {
    pub message: String,
    then: Option<Continue>,
    before: Option<FocusHandle>,
    /// `None` where it is asked inside this window.
    pub place: Option<Place>,
}

/// The question's own window.
pub enum Place {
    Opening,
    Open(WindowHandle<Question>),
}

pub struct SettingsForm {
    pub folder: PathBuf,
    pub check_for_updates: bool,
    pub error: Option<String>,
    pub choosing: bool,
    /// The switch was used, so it slides to where it is.
    pub switched: bool,
}

pub enum Dialog {
    Shortcuts,
    Settings(SettingsForm),
}

pub struct PaneSlot {
    pub pane: Entity<Pane>,
    _subscription: Subscription,
}

pub struct Workspace {
    pub(super) settings: Settings,
    settings_file: PathBuf,
    window_state_file: PathBuf,
    trash: Trash,
    pub(super) store: Store,
    sessions: SessionManager,
    events: async_channel::Receiver<(SessionId, SessionEvent)>,
    pub(super) runs: Runs,
    pub(super) panes: HashMap<(PathBuf, String), PaneSlot>,
    /// Where the sidebar's rows are, for the menu under one.
    pub(super) row_bounds: Rc<RefCell<HashMap<PathBuf, Bounds<Pixels>>>>,
    /// The width of a shell cell's output, measured as it is drawn.
    pub(super) pane_width: Rc<Cell<Pixels>>,
    pub(super) list: Vec<RunbookSummary>,
    pub(super) selected: Option<PathBuf>,
    /// The runbook on screen.
    pub(super) shown: Option<PathBuf>,
    pub(super) error: Option<String>,
    pub(super) search: Entity<Editor>,
    pub(super) sidebar: SidebarState,
    pub(super) page: PageState,
    pub(super) page_scroll: ScrollHandle,
    pub(super) dialog: Option<Dialog>,
    before_dialog: Option<FocusHandle>,
    pub(super) confirm: Option<Confirm>,
    asks_in_window: bool,
    updater: Option<Arc<Updater>>,
    pub(super) update: UpdateState,
    pub(super) dismissed: Option<std::mem::Discriminant<UpdateState>>,
    restart_after_quit: bool,
    is_shut_down: bool,
    /// Of the window, where the app draws its own frame.
    pub(super) corners: Corners<Pixels>,
    /// The window has its size without the frame's shadow.
    pub(super) has_grown: bool,
    handles: RefCell<HashMap<FocusKey, FocusHandle>>,
    /// Has the keyboard when nothing in the page does.
    pub(super) root_focus: FocusHandle,
    pending_focus: Option<(FocusKey, Instant)>,
    pub(super) now: i64,
    save_task: Option<Task<()>>,
    /// The menu the press that is now being released has closed.
    closed_menu: Option<String>,
    _tasks: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

fn close_question(question: WindowHandle<Question>, cx: &mut App) {
    // It may be the one telling its answer.
    cx.defer(move |cx| {
        let _ = question.update(cx, |_, window, _| window.remove_window());
    });
}

impl Workspace {
    pub fn new(options: WorkspaceOptions, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (sender, events) = async_channel::unbounded();
        let sessions = SessionManager::new(
            options.manager,
            Arc::new(move |id, event| _ = sender.try_send((id, event))),
        );
        let search = cx.new(|cx| {
            let kind = Kind::Field {
                size: 13.5,
                line: 20.,
                weight: 400.,
                tracking: 0.,
            };
            Editor::new(kind, "", window, cx).placeholder("Search runbooks")
        });
        let root_focus = cx.focus_handle();
        window.focus(&root_focus, cx);
        let subscriptions = vec![
            cx.subscribe_in(&search, window, |this, search, event, _, cx| {
                if *event == EditorEvent::Changed {
                    let query = search.read(cx).text().to_owned();
                    this.search_for(query, cx);
                }
            }),
            cx.on_focus_lost(window, |this, window, cx| this.on_focus_lost(window, cx)),
            cx.observe_window_activation(window, |this, window, cx| {
                if !window.is_window_active() {
                    this.sidebar.menu = None;
                }
                cx.notify();
            }),
        ];
        let news = options.updater.as_ref().map(|(_, news)| news.clone());
        let mut tasks = vec![
            cx.spawn_in(window, {
                let events = events.clone();
                async move |this, cx| {
                    while let Ok((id, event)) = events.recv().await {
                        let handled = this.update_in(cx, |this, window, cx| {
                            this.on_session_event(id, event, window, cx);
                            this.pump(window, cx);
                        });
                        if handled.is_err() {
                            break;
                        }
                        // What comes meanwhile is drawn together.
                        cx.background_executor().timer(OUTPUT_INTERVAL).await;
                    }
                }
            }),
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(CLOCK_INTERVAL).await;
                    let ticked = this.update(cx, |this, cx| {
                        this.now = now_ms();
                        cx.notify();
                    });
                    if ticked.is_err() {
                        break;
                    }
                }
            }),
        ];
        if let Some(news) = news {
            tasks.push(cx.spawn(async move |this, cx| {
                while let Ok(state) = news.recv().await {
                    let shown = this.update(cx, |this, cx| {
                        this.update = state;
                        cx.notify();
                    });
                    if shown.is_err() {
                        break;
                    }
                }
            }));
        }
        let mut this = Self {
            store: Store::new(options.settings.runbooks_dir.clone()),
            settings: options.settings,
            settings_file: options.settings_file,
            window_state_file: options.window_state_file,
            trash: options.trash,
            sessions,
            events,
            runs: Runs::default(),
            panes: HashMap::new(),
            row_bounds: Rc::default(),
            pane_width: Rc::new(Cell::new(px(660.))),
            list: Vec::new(),
            selected: None,
            shown: None,
            error: None,
            search,
            sidebar: SidebarState::default(),
            page: PageState::default(),
            page_scroll: ScrollHandle::new(),
            dialog: None,
            before_dialog: None,
            confirm: None,
            asks_in_window: options.asks_in_window,
            updater: options.updater.map(|(updater, _)| updater),
            update: UpdateState::Idle,
            dismissed: None,
            restart_after_quit: false,
            is_shut_down: false,
            corners: Corners::default(),
            has_grown: options.has_shadow_room,
            handles: RefCell::default(),
            root_focus,
            pending_focus: None,
            now: now_ms(),
            save_task: None,
            closed_menu: None,
            _tasks: tasks,
            _subscriptions: subscriptions,
        };
        this.load(window, cx);
        this
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.store.list() {
            Ok(list) => {
                self.list = list;
                if let Some(first) = self.list.first() {
                    let path = first.path.clone();
                    self.open(&path, window, cx);
                }
            }
            Err(error) => self.error = Some(error),
        }
        cx.notify();
    }

    /// Shows a result: a failure in the page's banner, or nothing there any more.
    fn report<T>(&mut self, result: Result<T, String>, cx: &mut Context<Self>) -> Option<T> {
        cx.notify();
        match result {
            Ok(value) => {
                self.error = None;
                Some(value)
            }
            Err(error) => {
                self.error = Some(error);
                None
            }
        }
    }

    // The keyboard's place.

    /// The focus handle something keeps for as long as the window is open.
    pub(super) fn handle(&self, key: FocusKey, cx: &App) -> FocusHandle {
        self.handles
            .borrow_mut()
            .entry(key)
            .or_insert_with(|| cx.focus_handle().tab_index(0).tab_stop(true))
            .clone()
    }

    pub(super) fn focus(&mut self, key: FocusKey, window: &mut Window, cx: &mut Context<Self>) {
        let handle = self.handle(key, cx);
        self.pending_focus = None;
        window.focus(&handle, cx);
        cx.notify();
    }

    /// Whether nothing in the page has the keyboard.
    fn is_focus_free(&self, window: &Window, cx: &App) -> bool {
        window
            .focused(cx)
            .is_none_or(|focused| focused == self.root_focus)
    }

    /// Gives the keyboard to `key` if what has it now is about to go away, or nothing has it.
    pub(super) fn refocus(&mut self, key: FocusKey, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_focus_free(window, cx) {
            self.focus(key, window, cx);
        } else {
            self.pending_focus = Some((key, Instant::now()));
        }
    }

    fn on_focus_lost(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.pending_focus.take() {
            Some((key, at)) if at.elapsed() < Duration::from_secs(1) => self.focus(key, window, cx),
            _ => window.focus(&self.root_focus, cx),
        }
    }

    // Opening runbooks.

    pub(super) fn runbook(&self) -> Option<&Runbook> {
        self.store.get(self.shown.as_deref()?)
    }

    pub(super) fn title_of(&self, path: &Path) -> String {
        match (
            self.store.get(path),
            self.list.iter().find(|summary| summary.path == path),
        ) {
            (Some(runbook), _) => runbook.title.clone(),
            (None, Some(summary)) => summary.title.clone(),
            _ => path.display().to_string(),
        }
    }

    pub(super) fn open(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        // Save the runbook being left now, rather than in up to 500 ms.
        if let Some(left) = self.selected.clone().filter(|left| left != path) {
            let _ = self.store.flush(&left);
        }
        self.selected = Some(path.to_owned());
        // A runbook is kept as first opened and reused on return: cells without an id in the
        // file get fresh ones on every read, and runs and output are kept by cell.
        let opened = self.store.open(path);
        let shown = self.report(opened, cx).map(|()| path.to_owned());
        self.show(shown, window, cx);
    }

    fn show(&mut self, path: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if self.shown == path {
            return;
        }
        self.shown = path;
        self.page = PageState::default();
        self.page_scroll = ScrollHandle::new();
        self.sync_page(window, cx);
        cx.notify();
    }

    /// Makes the editors match the cells on screen.
    pub(super) fn sync_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cells = self
            .runbook()
            .map(|runbook| runbook.cells.clone())
            .unwrap_or_default();
        let known = |id: &String| cells.iter().any(|cell| cell.id == *id);
        self.page.editors.retain(|id, _| known(id));
        self.page.documents.retain(|id, _| known(id));
        if self.page.editing.as_ref().is_some_and(|(id, _)| !known(id)) {
            self.page.editing = None;
        }
        for cell in &cells {
            match cell.kind {
                CellType::Shell => match self.page.editors.get(&cell.id) {
                    // Changed on disk and read again.
                    Some(slot) if slot.editor.read(cx).text() != cell.source => {
                        slot.editor
                            .update(cx, |editor, cx| editor.set_text(&*cell.source, cx));
                    }
                    Some(_) => {}
                    None => {
                        let slot =
                            self.cell_editor(Kind::Shell, &cell.id, &cell.source, window, cx);
                        self.page.editors.insert(cell.id.clone(), slot);
                    }
                },
                CellType::Markdown => {}
            }
        }
    }

    /// A markdown cell as parsed, again only once its source has changed.
    pub(super) fn document(&mut self, cell: &crate::types::Cell) -> Rc<Document> {
        match self.page.documents.get(&cell.id) {
            Some((source, document)) if *source == cell.source => document.clone(),
            _ => {
                let document = Rc::new(Document::parse(&cell.source));
                self.page
                    .documents
                    .insert(cell.id.clone(), (cell.source.clone(), document.clone()));
                document
            }
        }
    }

    fn cell_editor(
        &self,
        kind: Kind,
        cell_id: &str,
        source: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> EditorSlot {
        let editor = cx.new(|cx| Editor::new(kind, source, window, cx));
        let id = cell_id.to_owned();
        let subscription =
            cx.subscribe_in(
                &editor,
                window,
                move |this, editor, event, _, cx| match event {
                    EditorEvent::Changed => {
                        let source = editor.read(cx).text().to_owned();
                        this.edit(cx, |runbook| set_cell_source(runbook, &id, &source));
                    }
                    // Leaving a markdown cell's editor renders it again.
                    EditorEvent::Blurred => {
                        if this
                            .page
                            .editing
                            .as_ref()
                            .is_some_and(|(_, slot)| slot.editor == *editor)
                        {
                            this.page.editing = None;
                            cx.notify();
                        }
                    }
                },
            );
        EditorSlot {
            editor,
            _subscription: subscription,
        }
    }

    // Editing.

    /// Every change to the runbook on screen goes through here, and is saved a moment later.
    fn edit(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Runbook) -> bool) {
        let Some(path) = self.shown.clone() else {
            return;
        };
        if !self.store.edit(&path, change) {
            return;
        }
        self.save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(SAVE_DELAY + Duration::from_millis(5))
                .await;
            // Timers and `Instant` don't tick alike in every executor; the save is due.
            let _ = this.update(cx, |this, cx| {
                this.store.flush_due(Instant::now() + SAVE_DELAY);
                this.now = now_ms();
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn add_cell(
        &mut self,
        kind: CellType,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut added = String::new();
        self.edit(cx, |runbook| {
            added = insert_cell(runbook, kind, index);
            true
        });
        self.page.gap = None;
        self.sync_page(window, cx);
        // It starts with the keyboard in it.
        match kind {
            CellType::Markdown => self.edit_prose(&added, window, cx),
            CellType::Shell => {
                if let Some(slot) = self.page.editors.get(&added) {
                    let focus = slot.editor.read(cx).focus.clone();
                    window.focus(&focus, cx);
                }
            }
        }
    }

    pub(super) fn edit_prose(
        &mut self,
        cell_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cells = self.runbook().map(|runbook| &runbook.cells);
        let Some(source) = cells
            .and_then(|cells| cells.iter().find(|cell| cell.id == cell_id))
            .map(|cell| cell.source.clone())
        else {
            return;
        };
        let slot = self.cell_editor(Kind::Markdown, cell_id, &source, window, cx);
        let focus = slot.editor.read(cx).focus.clone();
        self.page.editing = Some((cell_id.to_owned(), slot));
        window.focus(&focus, cx);
        cx.notify();
    }

    /// Puts the keyboard on the cell at `index`: a shell cell's editor, or a markdown cell as
    /// rendered. Nothing past the last cell.
    fn focus_cell(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cell) = self.runbook().and_then(|runbook| runbook.cells.get(index)) else {
            return;
        };
        let (id, kind) = (cell.id.clone(), cell.kind);
        let editor = match (kind, &self.page.editing) {
            (CellType::Shell, _) => self.page.editors.get(&id).map(|slot| &slot.editor),
            (CellType::Markdown, Some((editing, slot))) if *editing == id => Some(&slot.editor),
            _ => None,
        };
        match editor {
            Some(editor) => {
                let focus = editor.read(cx).focus.clone();
                window.focus(&focus, cx);
            }
            None => self.focus(FocusKey::Prose(id), window, cx),
        }
    }

    /// Deletes a cell. The one that takes its place gets the keyboard, so several can be deleted
    /// in a row; after the last one, the empty runbook's "+ Markdown".
    pub(super) fn remove_cell(
        &mut self,
        cell_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((path, runbook)) = self.shown.clone().zip(self.runbook()) else {
            return;
        };
        let Some(index) = runbook.cells.iter().position(|cell| cell.id == cell_id) else {
            return;
        };
        if self.runs.cell(&path, cell_id).is_active() {
            self.sessions.cancel(&path, cell_id);
        }
        self.runs.forget_cell(&path, cell_id);
        self.panes.remove(&(path, cell_id.to_owned()));
        self.edit(cx, |runbook| delete_cell(runbook, cell_id));
        self.page.menu = None;
        self.sync_page(window, cx);
        let left = self.runbook().map_or(0, |runbook| runbook.cells.len());
        if left == 0 {
            self.focus(FocusKey::Start, window, cx);
        } else {
            self.focus_cell(index.min(left - 1), window, cx);
        }
    }

    // The title and the tags, edited in place.

    pub(super) fn edit_field(
        &mut self,
        field: Field,
        narrow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(runbook) = self.runbook() else {
            return;
        };
        let (value, kind, placeholder) = match field {
            Field::Title => {
                let (size, line) = super::page::title_size(narrow);
                (
                    runbook.title.clone(),
                    Kind::Field {
                        size,
                        line,
                        weight: 650.,
                        tracking: -0.02,
                    },
                    "",
                )
            }
            Field::Tags => (
                runbook.tags.join(", "),
                Kind::Field {
                    size: 14.,
                    line: 20.,
                    weight: 400.,
                    tracking: 0.,
                },
                "Comma-separated, e.g. audio, pipewire",
            ),
        };
        let slot = self.field_editor(kind, &value, placeholder, window, cx, |this, window, cx| {
            this.finish_field(true, window, cx);
        });
        self.page.field = Some((field, slot));
        cx.notify();
    }

    /// A one-line editor with its text selected and the keyboard in it.
    fn field_editor(
        &self,
        kind: Kind,
        text: &str,
        placeholder: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_blur: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> EditorSlot {
        let editor =
            cx.new(|cx| Editor::new(kind, text, window, cx).placeholder(placeholder.to_owned()));
        let subscription = cx.subscribe_in(&editor, window, move |this, _, event, window, cx| {
            if *event == EditorEvent::Blurred {
                on_blur(this, window, cx);
            }
        });
        let focus = editor.update(cx, |editor, cx| {
            editor.select_all(cx);
            editor.focus.clone()
        });
        window.focus(&focus, cx);
        EditorSlot {
            editor,
            _subscription: subscription,
        }
    }

    pub(super) fn finish_field(&mut self, keep: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((field, slot)) = self.page.field.take() else {
            return;
        };
        cx.notify();
        let Some(runbook) = self.runbook().filter(|_| keep) else {
            return;
        };
        let (path, title) = (runbook.path.clone(), runbook.title.clone());
        let text = slot.editor.read(cx).text().to_owned();
        match field {
            Field::Tags => self.edit(cx, |runbook| set_tags(runbook, &text)),
            // The title also names the file, so editing it renames the runbook.
            Field::Title if !text.trim().is_empty() && text.trim() != title => {
                self.rename(&path, &text, window, cx);
            }
            Field::Title => {}
        }
    }

    // Creating, renaming, deleting.

    pub(super) fn start_create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar.before_create = window
            .focused(cx)
            .filter(|focused| *focused != self.root_focus);
        self.clear_query(cx);
        let kind = Kind::Field {
            size: 13.5,
            line: 20.,
            weight: 400.,
            tracking: 0.,
        };
        let slot = self.field_editor(
            kind,
            "",
            "Title of the new runbook",
            window,
            cx,
            |this, _, cx| {
                let empty = |slot: &EditorSlot| slot.editor.read(cx).text().trim().is_empty();
                if this.sidebar.creating.as_ref().is_some_and(empty) {
                    this.sidebar.creating = None;
                    cx.notify();
                }
            },
        );
        self.sidebar.creating = Some(slot);
        self.sidebar.scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    pub(super) fn cancel_create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar.creating = None;
        match self.sidebar.before_create.take() {
            Some(before) if before.is_rendered(window) => window.focus(&before, cx),
            _ => self.focus(FocusKey::NewRunbook, window, cx),
        }
        cx.notify();
    }

    pub(super) fn submit_create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(slot) = &self.sidebar.creating else {
            return;
        };
        let title = slot.editor.read(cx).text().trim().to_owned();
        if title.is_empty() {
            self.sidebar.creating = None;
            return cx.notify();
        }
        let created = self.store.create(&title);
        // On a failure the field stays, with the title in it.
        let Some(path) = self.report(created, cx) else {
            return;
        };
        self.sidebar.creating = None;
        let title = self.title_of(&path);
        self.list.push(RunbookSummary {
            path: path.clone(),
            title,
            tags: Vec::new(),
            mtime: now_ms(),
            preview: String::new(),
        });
        sort_summaries(&mut self.list);
        self.open(&path, window, cx);
        // The keyboard moves from the sidebar to the new runbook.
        self.focus(FocusKey::Start, window, cx);
    }

    /// In the list: a search result has no field for it, so the search is cleared first.
    pub(super) fn start_rename(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = self.title_of(path);
        self.clear_query(cx);
        let kind = Kind::Field {
            size: 14.,
            line: 20.,
            weight: 500.,
            tracking: 0.,
        };
        let slot = self.field_editor(kind, &title, "", window, cx, |this, window, cx| {
            this.submit_rename(window, cx);
        });
        self.sidebar.renaming = Some((path.to_owned(), slot));
        cx.notify();
    }

    pub(super) fn cancel_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((path, _)) = self.sidebar.renaming.take() {
            self.focus(FocusKey::Row(path), window, cx);
        }
    }

    pub(super) fn submit_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((path, slot)) = &self.sidebar.renaming else {
            return;
        };
        let (path, title) = (path.clone(), slot.editor.read(cx).text().trim().to_owned());
        let focused = slot.editor.read(cx).focus.is_focused(window);
        let row = if title.is_empty() || title == self.title_of(&path) {
            path
        } else {
            match self.rename(&path, &title, window, cx) {
                Some(moved) => moved,
                None => return,
            }
        };
        self.sidebar.renaming = None;
        cx.notify();
        if focused {
            self.focus(FocusKey::Row(row), window, cx);
        }
    }

    /// Renames the file after the title and updates the title. Gives the new path, or none if
    /// it failed.
    fn rename(
        &mut self,
        path: &Path,
        title: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<PathBuf> {
        let renamed = self.store.rename(path, title);
        let Some(moved) = self.report(renamed, cx)? else {
            // Changed outside the app: a conflict to resolve first, on its page.
            if self.shown.as_deref() != Some(path) {
                self.open(path, window, cx);
            }
            return None;
        };
        // A running cell keeps running in the renamed runbook.
        self.sessions.rename(path, &moved.path);
        self.runs.rename_runbook(path, &moved.path);
        let panes = std::mem::take(&mut self.panes);
        self.panes = panes
            .into_iter()
            .map(|((of, cell), slot)| {
                (
                    (if of == path { moved.path.clone() } else { of }, cell),
                    slot,
                )
            })
            .collect();
        if let Some(summary) = self.list.iter_mut().find(|summary| summary.path == path) {
            summary.path = moved.path.clone();
            summary.title = moved.title.clone();
            summary.mtime = now_ms();
        }
        sort_summaries(&mut self.list);
        for place in [&mut self.selected, &mut self.shown] {
            if place.as_deref() == Some(path) {
                *place = Some(moved.path.clone());
            }
        }
        self.search_again(cx);
        Some(moved.path)
    }

    pub(super) fn ask_delete(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let message = format!(
            "Delete “{}”? It goes to the trash, and its shell session is closed.",
            self.title_of(path)
        );
        let path = path.to_owned();
        self.ask(message, window, cx, move |this, window, cx| {
            this.delete(&path, window, cx)
        });
    }

    fn delete(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let trash = self.trash.clone();
        let deleted = self.store.delete(path, |path| trash(path));
        if self.report(deleted, cx).is_none() {
            return;
        }
        self.sessions.close(path);
        self.pump(window, cx);
        self.sessions.forget(path);
        self.runs.forget_runbook(path);
        self.panes.retain(|(of, _), _| of != path);
        self.leave(path, window, cx);
    }

    /// The runbook is gone: shows the first one there is instead.
    fn leave(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        self.list.retain(|summary| summary.path != path);
        if self.selected.as_deref() == Some(path) || self.shown.as_deref() == Some(path) {
            self.selected = None;
            match self.list.first().map(|summary| summary.path.clone()) {
                Some(next) => self.open(&next, window, cx),
                None => self.show(None, window, cx),
            }
        }
        self.search_again(cx);
        let key = self
            .selected
            .clone()
            .map_or(FocusKey::NewRunbook, FocusKey::Row);
        self.refocus(key, window, cx);
        cx.notify();
    }

    // A file changed outside the app: take it as it is now, or write the window's copy over it.

    pub(super) fn read_from_disk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.shown.clone() else {
            return;
        };
        let read = self.store.read_from_disk(&path);
        match self.report(read, cx) {
            Some(true) => {
                self.page.editing = None;
                self.page.field = None;
                self.sync_page(window, cx);
                self.refocus(FocusKey::Title, window, cx);
            }
            Some(false) => self.leave(&path, window, cx),
            None => {}
        }
    }

    pub(super) fn overwrite(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.shown.clone() else {
            return;
        };
        let written = self.store.overwrite(&path);
        if self.report(written, cx).is_some() {
            self.refocus(FocusKey::Title, window, cx);
        }
    }

    pub(super) fn show_in_folder(&mut self, path: &Path, cx: &mut Context<Self>) {
        let resolved = self.store.resolve(path);
        if let Some(path) = self.report(resolved, cx) {
            cx.reveal_path(&path);
        }
    }

    pub(super) fn open_folder(&mut self, cx: &mut Context<Self>) {
        let dir = self.settings.runbooks_dir.clone();
        let there = std::fs::read_dir(&dir).map_err(|error| crate::storage::describe(&error));
        if self.report(there, cx).is_some() {
            cx.open_with_system(&dir);
        }
    }

    // Search.

    pub(super) fn search_for(&mut self, query: String, cx: &mut Context<Self>) {
        self.sidebar.query = query;
        self.sidebar.search_task = None;
        cx.notify();
        if self.sidebar.query.trim().is_empty() {
            self.sidebar.results = None;
            return;
        }
        let dir = self.store.dir().to_owned();
        self.sidebar.search_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SEARCH_DELAY).await;
            // The first search reads every runbook, away from the window.
            let Ok(loaded) = this.update(cx, |this, _| this.store.is_index_loaded()) else {
                return;
            };
            let runbooks = if loaded {
                None
            } else {
                let dir = dir.clone();
                Some(
                    cx.background_spawn(async move { Store::read_for_index(dir) })
                        .await,
                )
            };
            let _ = this.update(cx, |this, cx| {
                if this.store.dir() != dir {
                    return;
                }
                if let Some(runbooks) = runbooks {
                    this.store.load_index(runbooks);
                }
                this.sidebar.results = Some(this.store.search(&this.sidebar.query));
                cx.notify();
            });
        }));
    }

    /// A runbook was deleted or renamed during a search.
    fn search_again(&mut self, cx: &mut Context<Self>) {
        if !self.sidebar.query.trim().is_empty() {
            self.search_for(self.sidebar.query.clone(), cx);
        }
    }

    pub(super) fn clear_query(&mut self, cx: &mut Context<Self>) {
        self.search.update(cx, |search, cx| {
            if !search.text().is_empty() {
                search.set_text("", cx);
            }
        });
        self.search_for(String::new(), cx);
    }

    pub(super) fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = self.search.update(cx, |search, cx| {
            search.select_all(cx);
            search.focus.clone()
        });
        window.focus(&focus, cx);
    }

    // Running cells.

    fn pane_for(
        &mut self,
        path: &Path,
        cell_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<Pane> {
        let key = (path.to_owned(), cell_id.to_owned());
        if let Some(slot) = self.panes.get(&key) {
            return slot.pane.clone();
        }
        let pane = cx.new(|cx| Pane::new(window, cx));
        let subscription = cx.subscribe_in(&pane, window, |this, pane, event, window, cx| {
            // Looked up again: the runbook may have been renamed since.
            let Some((path, cell_id)) = this
                .panes
                .iter()
                .find(|(_, slot)| slot.pane == *pane)
                .map(|(key, _)| key.clone())
            else {
                return;
            };
            match event {
                // Only the running cell's pane types into the shell.
                PaneEvent::Input(data) if this.runs.is_running(&path, &cell_id) => {
                    this.sessions.send_input(&path, data);
                }
                PaneEvent::Resized(size) if this.runs.is_running(&path, &cell_id) => {
                    this.sessions.resize(&path, *size);
                }
                PaneEvent::Link(uri) => this.ask_open_link(uri, window, cx),
                _ => {}
            }
        });
        self.panes.insert(
            key,
            PaneSlot {
                pane: pane.clone(),
                _subscription: subscription,
            },
        );
        pane
    }

    pub(super) fn pane(&self, cell_id: &str) -> Option<&Entity<Pane>> {
        let key = (self.shown.clone()?, cell_id.to_owned());
        self.panes.get(&key).map(|slot| &slot.pane)
    }

    /// What a cell of the runbook on screen has printed.
    pub fn output_text(&self, cell_id: &str, cx: &App) -> String {
        self.pane(cell_id)
            .map(|pane| pane.read(cx).text())
            .unwrap_or_default()
    }

    /// The question on screen, if one is asked.
    pub fn question(&self) -> Option<&str> {
        self.confirm.as_ref().map(|confirm| &*confirm.message)
    }

    /// The runbooks listed, in order.
    pub fn listed(&self) -> Vec<String> {
        self.list.iter().map(|one| one.title.clone()).collect()
    }

    /// What is selected on the page, as it is copied with its formatting.
    pub fn selected_html(&self) -> Option<String> {
        selection::html()
    }

    /// The state of the shell of the runbook on screen, if it has one.
    pub fn session(&self) -> Option<SessionState> {
        self.runs.session(self.shown.as_ref()?)
    }

    /// Why the shell of the runbook on screen ended, if it did on its own.
    pub fn session_end(&self) -> Option<&crate::types::SessionEnd> {
        self.runs.end(self.shown.as_ref()?)
    }

    /// Whether a cell of the runbook on screen is running.
    pub fn is_running(&self, cell_id: &str) -> bool {
        self.shown
            .as_ref()
            .is_some_and(|path| self.runs.is_running(path, cell_id))
    }

    /// Output can name any address, so a link in it is opened only after a look at it.
    fn ask_open_link(&mut self, uri: &str, window: &mut Window, cx: &mut Context<Self>) {
        let message = format!(
            "Do you want to navigate to {uri}?\n\nWARNING: This link could potentially be dangerous"
        );
        let uri = uri.to_owned();
        self.ask(message, window, cx, move |_, _, cx| {
            if let Some(url) = crate::links::external_url(&uri) {
                cx.open_url(&url);
            }
        });
    }

    pub(super) fn run_cell(&mut self, cell_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some((path, runbook)) = self.shown.clone().zip(self.runbook()) else {
            return;
        };
        let Some(cell) = runbook.cells.iter().find(|cell| cell.id == cell_id) else {
            return;
        };
        let source = cell.source.clone();
        if self.runs.cell(&path, cell_id).is_active() {
            return;
        }
        let pane = self.pane_for(&path, cell_id, window, cx);
        let width = self.pane_width.get();
        let size = pane.update(cx, |pane, cx| {
            pane.set_width(width, window, cx);
            pane.size()
        });
        self.runs.request(&path, cell_id);
        // Every pane in a runbook has the same width, so sizing the shell to this one is right
        // even if another cell is still running ahead of it.
        self.sessions.resize(&path, size);
        if let Err(error) = self.sessions.run(&path, cell_id, &source) {
            self.runs
                .on_run_failed(&path, cell_id, crate::storage::describe(&error));
        }
        cx.notify();
    }

    pub(super) fn stop_cell(&mut self, cell_id: &str, cx: &mut Context<Self>) {
        let Some(path) = self.shown.clone() else {
            return;
        };
        if self.runs.cell(&path, cell_id).is_active() {
            self.sessions.cancel(&path, cell_id);
            cx.notify();
        }
    }

    /// Shift+Enter and Ctrl+Enter. A cell already running or queued isn't run again.
    pub(super) fn run_from_keyboard(
        &mut self,
        cell_id: &str,
        move_on: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_cell(cell_id, window, cx);
        let cells = self.runbook().map(|runbook| &runbook.cells);
        let index = cells.and_then(|cells| cells.iter().position(|cell| cell.id == cell_id));
        if let Some(index) = index.filter(|_| move_on) {
            self.focus_cell(index + 1, window, cx);
        }
    }

    pub(super) fn clear_output(&mut self, cell_id: &str, cx: &mut Context<Self>) {
        if let Some(pane) = self.pane(cell_id) {
            pane.clone().update(cx, |pane, cx| pane.clear(cx));
        }
        cx.notify();
    }

    pub(super) fn copy_output(&mut self, cell_id: &str, cx: &mut Context<Self>) {
        let text = self.output_text(cell_id, cx);
        crate::clipboard::write(text, cx);
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1200))
                .await;
            let _ = this.update(cx, |this, cx| {
                this.page.copied = None;
                cx.notify();
            });
        });
        self.page.copied = Some((cell_id.to_owned(), task));
        cx.notify();
    }

    pub(super) fn restart_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.shown.clone() else {
            return;
        };
        self.page.restart_error = None;
        if let Err(error) = self.sessions.restart(&path) {
            self.page.restart_error = Some(crate::storage::describe(&error));
        }
        self.pump(window, cx);
        cx.notify();
    }

    pub(super) fn dismiss_end(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = &self.shown {
            self.runs.dismiss_end(path);
        }
        self.dismissed_notice(window, cx);
    }

    pub(super) fn dismiss_restart_error(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.page.restart_error = None;
        self.dismissed_notice(window, cx);
    }

    /// The notice had the keyboard on its button: put it on the title below.
    fn dismissed_notice(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refocus(FocusKey::Title, window, cx);
        cx.notify();
    }

    /// Ends a runbook's shell. A running cell would be stopped with it, so that asks first.
    pub(super) fn ask_clear_session(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owned = path.to_owned();
        let clear = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            this.sessions.close(&owned);
            this.pump(window, cx);
            this.runs.clear_session(&owned);
            this.error = None;
            cx.notify();
        };
        if self.runs.session(path) == Some(SessionState::Busy) {
            let title = self.title_of(path);
            let message =
                format!("A cell is still running in “{title}”. Clear its session and stop it?");
            self.ask(message, window, cx, clear);
        } else {
            clear(self, window, cx);
        }
    }

    /// Handles what the shells have sent so far.
    fn pump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Not for ever: a command that never stops printing must not hold the window up.
        for _ in 0..512 {
            let Ok((id, event)) = self.events.try_recv() else {
                break;
            };
            self.on_session_event(id, event, window, cx);
        }
    }

    fn on_session_event(
        &mut self,
        id: SessionId,
        event: SessionEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = self.sessions.path_of(id).map(Path::to_owned) else {
            return;
        };
        cx.notify();
        match event {
            SessionEvent::Output { cell_id, data } => {
                if self.runs.is_forgotten(&path, &cell_id) {
                    return;
                }
                let Some(slot) = self.panes.get(&(path.clone(), cell_id.clone())) else {
                    return;
                };
                let pane = slot.pane.clone();
                pane.update(cx, |pane, cx| pane.write(&data.bytes, cx));
                // It may be waiting for input: a password, a [Y/n].
                if self.runs.is_running(&path, &cell_id) && self.shown.as_ref() == Some(&path) {
                    self.offer_focus(&pane, &cell_id, window, cx);
                }
            }
            SessionEvent::Status(status) => {
                let (cell_id, state) = (status.cell_id.clone(), status.state);
                if !self.runs.on_status(&path, status) {
                    return;
                }
                let running = state == RunState::Running;
                let pane = if running {
                    Some(self.pane_for(&path, &cell_id, window, cx))
                } else {
                    self.panes
                        .get(&(path.clone(), cell_id.clone()))
                        .map(|slot| slot.pane.clone())
                };
                let Some(pane) = pane else { return };
                let had_focus = pane.update(cx, |pane, cx| {
                    let ended = pane.is_running() && !running;
                    if running {
                        pane.clear(cx);
                    }
                    pane.set_running(running, cx);
                    ended && pane.focus.is_focused(window)
                });
                // Nothing typed in the pane reaches a shell any more: back to Run.
                if had_focus {
                    if self.shown.as_ref() == Some(&path) {
                        self.focus(FocusKey::Run(cell_id), window, cx);
                    } else {
                        window.focus(&self.root_focus, cx);
                    }
                }
            }
            SessionEvent::State { state, end } => self.runs.on_session_state(&path, state, end),
            SessionEvent::RunFailed { cell_id, message } => {
                self.runs.on_run_failed(&path, &cell_id, message)
            }
        }
    }

    /// Moves the keyboard into the pane, so typing goes to a prompt without a click, but only
    /// while it is on nothing or still on the cell's Run/Stop button. It is never taken from
    /// where the user put it.
    fn offer_focus(
        &mut self,
        pane: &Entity<Pane>,
        cell_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane = pane.read(cx);
        if pane.is_collapsed() || self.confirm.is_some() || self.dialog.is_some() {
            return;
        }
        let run = self.handle(FocusKey::Run(cell_id.to_owned()), cx);
        if self.is_focus_free(window, cx) || run.is_focused(window) {
            let focus = pane.focus.clone();
            window.focus(&focus, cx);
        }
    }

    // Menus.

    pub(super) fn open_row_menu(
        &mut self,
        path: &Path,
        at: Point<Pixels>,
        opener: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Kept inside the window; with all its items it is about 210 × 160.
        let room = window.viewport_size();
        let x = at.x.min(room.width - z(220.)).max(z(8.));
        let y = at.y.min(room.height - z(170.)).max(z(8.));
        self.page.menu = None;
        self.sidebar.menu = Some((path.to_owned(), point(x, y), opener));
        self.focus(FocusKey::Item(0), window, cx);
    }

    /// The keyboard was in the menu: gives it back, before the choice's action moves it on.
    pub(super) fn close_row_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, _, opener)) = self.sidebar.menu.take() {
            window.focus(&opener, cx);
        }
        cx.notify();
    }

    pub(super) fn toggle_cell_menu(
        &mut self,
        cell_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The press on this button closed its menu already.
        if self.closed_menu.take().as_deref() == Some(cell_id) {
            return;
        }
        if self.page.menu.as_deref() == Some(cell_id) {
            return self.close_cell_menu(window, cx);
        }
        self.page.menu = Some(cell_id.to_owned());
        self.focus(FocusKey::Item(0), window, cx);
    }

    pub(super) fn close_cell_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(cell_id) = self.page.menu.take() {
            self.focus(FocusKey::CellMenu(cell_id), window, cx);
        }
        cx.notify();
    }

    /// A press outside the open menu.
    pub(super) fn dismiss_menus(&mut self, cx: &mut Context<Self>) {
        self.closed_menu = self.page.menu.take();
        self.sidebar.menu = None;
        cx.notify();
    }

    pub(super) fn on_any_press(&mut self) {
        self.closed_menu = None;
    }

    pub(super) fn move_in_menu(
        &mut self,
        down: bool,
        count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let at = (0..count).find(|at| self.handle(FocusKey::Item(*at), cx).is_focused(window));
        let next = match (at, down) {
            (None, true) => 0,
            (None, false) => count - 1,
            (Some(at), true) => (at + 1) % count,
            (Some(at), false) => (at + count - 1) % count,
        };
        self.focus(FocusKey::Item(next), window, cx);
    }

    // Dialogs.

    /// Asks before something that can't be taken back. Cancel does nothing.
    fn ask(
        &mut self,
        message: String,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let opening = if self.asks_in_window {
            None
        } else {
            question::ask(message.clone(), window, cx)
        };
        self.confirm = Some(Confirm {
            message,
            then: Some(Box::new(then)),
            before: window.focused(cx),
            place: opening.is_some().then_some(Place::Opening),
        });
        let Some(opening) = opening else {
            return self.focus(FocusKey::ConfirmControl(1), window, cx);
        };
        cx.spawn_in(window, async move |this, cx| {
            let opened = opening.await;
            let _ = this.update_in(cx, |this, window, cx| match (&mut this.confirm, opened) {
                (Some(confirm), Ok(question)) => confirm.place = Some(Place::Open(question)),
                (None, Ok(question)) => close_question(question, cx),
                // Better asked in here than not at all.
                (Some(confirm), Err(error)) => {
                    eprintln!("Could not open a window for a question: {error}");
                    confirm.place = None;
                    this.focus(FocusKey::ConfirmControl(1), window, cx);
                }
                (None, Err(_)) => {}
            });
        })
        .detach();
    }

    /// Whether a question is asked inside this window.
    pub(super) fn asks_here(&self) -> bool {
        matches!(&self.confirm, Some(confirm) if confirm.place.is_none())
    }

    pub(super) fn answer(&mut self, yes: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut confirm) = self.confirm.take() else {
            return;
        };
        if let Some(Place::Open(question)) = confirm.place {
            close_question(question, cx);
        }
        window.focus(confirm.before.as_ref().unwrap_or(&self.root_focus), cx);
        cx.notify();
        if let Some(then) = confirm.then.take().filter(|_| yes) {
            then(self, window, cx);
        }
    }

    fn open_dialog(&mut self, dialog: Dialog, window: &mut Window, cx: &mut Context<Self>) {
        self.before_dialog = window.focused(cx);
        self.dialog = Some(dialog);
        self.focus(FocusKey::Control(0), window, cx);
    }

    pub(super) fn show_shortcuts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_dialog(Dialog::Shortcuts, window, cx);
    }

    pub(super) fn show_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let form = SettingsForm {
            folder: self.settings.runbooks_dir.clone(),
            check_for_updates: self.settings.check_for_updates,
            error: None,
            choosing: false,
            switched: false,
        };
        self.open_dialog(Dialog::Settings(form), window, cx);
    }

    pub(super) fn close_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The picker's answer has to land somewhere.
        if matches!(&self.dialog, Some(Dialog::Settings(form)) if form.choosing) {
            return;
        }
        if self.dialog.take().is_some() {
            window.focus(
                self.before_dialog
                    .take()
                    .as_ref()
                    .unwrap_or(&self.root_focus),
                cx,
            );
        }
        cx.notify();
    }

    pub(super) fn settings_form(&mut self) -> Option<&mut SettingsForm> {
        match &mut self.dialog {
            Some(Dialog::Settings(form)) => Some(form),
            _ => None,
        }
    }

    pub(super) fn choose_folder(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(form) = self.settings_form() else {
            return;
        };
        form.choosing = true;
        cx.notify();
        let picked = super::folder_picker::pick(form.folder.clone(), window, cx);
        cx.spawn(async move |this, cx| {
            let picked = picked.await;
            let _ = this.update(cx, |this, cx| {
                let Some(form) = this.settings_form() else {
                    return;
                };
                form.choosing = false;
                match picked {
                    Ok(Some(folder)) => return this.set_folder(folder, cx),
                    Ok(None) => {}
                    Err(error) => form.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The folder picked in the settings dialog, used once it is saved.
    pub fn set_folder(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        if let Some(form) = self.settings_form() {
            form.folder = folder;
        }
        cx.notify();
    }

    pub(super) fn settings_changed(&self) -> bool {
        matches!(&self.dialog, Some(Dialog::Settings(form))
            if form.folder != self.settings.runbooks_dir || form.check_for_updates != self.settings.check_for_updates)
    }

    pub(super) fn submit_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.settings_changed() {
            return;
        }
        let new_folder = self.settings.runbooks_dir.clone();
        let Some(form) = self.settings_form() else {
            return;
        };
        form.error = None;
        if form.folder != new_folder && self.runs.any_busy() {
            let message = "Cells are still running. Change the folder and stop them?".to_owned();
            return self.ask(message, window, cx, Self::save_settings);
        }
        self.save_settings(window, cx);
    }

    fn save_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let applied = self.apply_settings(window, cx);
        match (applied, self.settings_form()) {
            (Ok(()), _) => self.close_dialog(window, cx),
            (Err(error), Some(form)) => form.error = Some(error),
            _ => {}
        }
        cx.notify();
    }

    /// Nothing changes unless all of it can: the new folder is prepared (an empty one gets the
    /// Welcome runbook) and the settings written before anything switches.
    fn apply_settings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let Some(form) = self.settings_form() else {
            return Ok(());
        };
        let next = Settings {
            runbooks_dir: crate::shell::env::normalize(&form.folder),
            check_for_updates: form.check_for_updates,
        };
        let folder_changes = next.runbooks_dir != self.settings.runbooks_dir;
        if folder_changes {
            // Every edit goes into its file first. One that can't be saved would be lost with
            // the old folder, so it stops here.
            self.store.flush_all();
            if let Some(stuck) = self.store.unsaved_paths().first() {
                return Err(format!(
                    "“{}” has edits that couldn't be saved, so the folder wasn't changed. Save it or resolve its conflict first.",
                    self.title_of(stuck)
                ));
            }
            ensure_runbooks_dir(&next.runbooks_dir)?;
        }
        save_settings(&self.settings_file, &next)
            .map_err(|error| crate::storage::describe(&error))?;
        self.settings = next;
        if folder_changes {
            self.sessions.close_all();
            self.pump(window, cx);
            for path in self.runs.clear() {
                self.sessions.forget(&path);
            }
            self.panes.clear();
            self.store = Store::new(self.settings.runbooks_dir.clone());
            self.clear_query(cx);
            self.sidebar = SidebarState::default();
            self.list.clear();
            self.selected = None;
            self.error = None;
            self.show(None, window, cx);
            self.load(window, cx);
        }
        Ok(())
    }

    // Updates.

    pub(super) fn download_update(&mut self) {
        if let Some(updater) = self.updater.clone() {
            std::thread::spawn(move || updater.download());
        }
    }

    /// Quitting closes every shell, as it always does; a running cell is asked about.
    pub(super) fn ask_restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let restart = |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            this.restart_after_quit = true;
            this.shut_down(window);
            cx.quit();
        };
        if self.runs.any_busy() {
            let message = "A cell is still running. Restart Runbook and stop it?".to_owned();
            self.ask(message, window, cx, restart);
        } else {
            restart(self, window, cx);
        }
    }

    /// Before the window closes, whatever closes it: saves what is pending, ends the shells, and
    /// puts a downloaded update in place.
    pub fn shut_down(&mut self, window: &Window) {
        if std::mem::replace(&mut self.is_shut_down, true) {
            return;
        }
        self.store.flush_all();
        self.remember_window(window);
        self.sessions.dispose();
        if let Some(updater) = self.updater.take() {
            updater.install();
            // If the install failed, that's the old version again.
            if self.restart_after_quit {
                crate::updater::start_after_exit(updater.app_image());
            }
        }
    }

    /// The size and position for the next launch: when maximised, the ones before that. On
    /// Wayland the desktop places windows, and a position isn't known.
    fn remember_window(&self, window: &Window) {
        let bounds = window.window_bounds().get_bounds();
        let wayland = matches!(
            raw_window_handle::HasWindowHandle::window_handle(window).map(|handle| handle.as_raw()),
            Ok(raw_window_handle::RawWindowHandle::Wayland(_))
        );
        // The shadow the app draws is part of its window.
        let around = if self.has_grown {
            super::titlebar::SHADOW * 2.
        } else {
            px(0.)
        };
        let round = |length: Pixels| f32::from(length).round() as i32;
        let state = WindowState {
            position: (!wayland).then(|| (round(bounds.origin.x), round(bounds.origin.y))),
            width: round(bounds.size.width - around),
            height: round(bounds.size.height - around),
        };
        if let Err(error) = save_window_state(&self.window_state_file, state) {
            eprintln!("Could not save the window state: {error}");
        }
    }

    // Keys.

    pub(super) fn zoom_by(
        &mut self,
        steps: Option<f32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let level = steps.map_or(0., |steps| zoom().log(1.2) + steps);
        set_zoom(1.2f32.powf(level.clamp(-4., 6.)));
        window.refresh();
        cx.notify();
    }

    /// Whether a `?` typed now is text: in a field, an editor, or a running cell's output.
    fn is_typing(&self, window: &Window, cx: &App) -> bool {
        let in_editor = |editor: &Entity<Editor>| editor.read(cx).focus.is_focused(window);
        in_editor(&self.search)
            || self
                .page
                .editors
                .values()
                .any(|slot| in_editor(&slot.editor))
            || self
                .page
                .editing
                .iter()
                .any(|(_, slot)| in_editor(&slot.editor))
            || self
                .page
                .field
                .iter()
                .any(|(_, slot)| in_editor(&slot.editor))
            || self
                .sidebar
                .creating
                .iter()
                .any(|slot| in_editor(&slot.editor))
            || self
                .sidebar
                .renaming
                .iter()
                .any(|(_, slot)| in_editor(&slot.editor))
    }

    /// Keys before anything in the page gets them: an open dialog or menu has the keyboard.
    pub(super) fn on_key_first(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let stroke = &event.keystroke;
        let handled = match stroke.key.as_str() {
            "escape" if self.confirm.is_some() => {
                self.answer(false, window, cx);
                true
            }
            "escape" if editor::cancel_drag() => {
                crate::drag::cancel();
                window.refresh();
                true
            }
            "escape" if self.dialog.is_some() => {
                self.close_dialog(window, cx);
                true
            }
            "escape" if self.sidebar.menu.is_some() => {
                self.close_row_menu(window, cx);
                true
            }
            "escape" if self.page.menu.is_some() => {
                self.close_cell_menu(window, cx);
                true
            }
            "tab" if self.confirm.is_some() || self.dialog.is_some() => {
                self.move_in_dialog(!stroke.modifiers.shift, window, cx);
                true
            }
            "up" | "down" if self.sidebar.menu.is_some() || self.page.menu.is_some() => {
                let count = self.menu_items(cx).len();
                self.move_in_menu(stroke.key == "down", count, window, cx);
                true
            }
            _ => false,
        };
        if handled {
            window.prevent_default();
            cx.stop_propagation();
        }
    }

    fn move_in_dialog(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let keys: Vec<FocusKey> = if self.confirm.is_some() {
            (0..2).map(FocusKey::ConfirmControl).collect()
        } else {
            self.dialog_controls()
                .into_iter()
                .map(FocusKey::Control)
                .collect()
        };
        let at = keys
            .iter()
            .position(|key| self.handle(key.clone(), cx).is_focused(window));
        let next = match at {
            Some(at) if forward => (at + 1) % keys.len(),
            Some(at) => (at + keys.len() - 1) % keys.len(),
            None => 0,
        };
        self.focus(keys[next].clone(), window, cx);
    }

    /// Keys nothing in the page wanted: the window's shortcuts. All that are the app's own are
    /// listed in the shortcuts dialog.
    pub(super) fn on_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let stroke = &event.keystroke;
        let modifiers = stroke.modifiers;
        let (ctrl, alt, shift) = (modifiers.control, modifiers.alt, modifiers.shift);
        if modifiers.platform {
            return;
        }
        let in_dialog = self.confirm.is_some() || self.dialog.is_some();
        let typing = self.is_typing(window, cx);
        let typed = stroke.key_char.as_deref().unwrap_or(&stroke.key);
        match stroke.key.as_str() {
            "tab" if !ctrl && !alt => {
                if shift {
                    window.focus_prev(cx)
                } else {
                    window.focus_next(cx)
                }
            }
            "f11" => window.toggle_fullscreen(),
            "q" if ctrl && !shift && !alt => {
                self.shut_down(window);
                cx.quit();
            }
            "w" if ctrl && !shift && !alt => {
                self.shut_down(window);
                window.remove_window();
            }
            "m" if ctrl && !shift && !alt => window.minimize_window(),
            "=" | "+" if ctrl && !alt => self.zoom_by(Some(0.5), window, cx),
            "-" if ctrl && !alt => self.zoom_by(Some(-0.5), window, cx),
            "0" if ctrl && !alt => self.zoom_by(None, window, cx),
            "c" if ctrl && !alt && !typing => match selection::text() {
                Some(text) => match selection::html() {
                    Some(html) => crate::clipboard::write_formatted(text, html, cx),
                    None => crate::clipboard::write(text, cx),
                },
                None => return,
            },
            "a" if ctrl && !shift && !alt && !typing => {
                selection::select_all();
                window.refresh();
            }
            _ if in_dialog => return,
            _ if (typed == "?" || (shift && stroke.key == "/")) && !ctrl && !alt => {
                if typing {
                    return;
                }
                self.show_shortcuts(window, cx);
            }
            "n" if ctrl && !shift && !alt => self.start_create(window, cx),
            "k" if ctrl && !shift && !alt => self.focus_search(window, cx),
            "pageup" | "pagedown" | "home" | "end" | "up" | "down" | "space"
                if !typing && !ctrl && !alt =>
            {
                if !self.scroll_page(&stroke.key, shift, window) {
                    return;
                }
            }
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
    }

    fn scroll_page(&self, key: &str, shift: bool, window: &mut Window) -> bool {
        let page = self.page_scroll.bounds().size.height * 0.875;
        let by = match key {
            "pageup" => -page,
            "pagedown" => page,
            "space" if shift => -page,
            "space" => page,
            "up" => z(-40.),
            "down" => z(40.),
            "home" => px(-1e9),
            _ => px(1e9),
        };
        let offset = self.page_scroll.offset();
        let y = (offset.y - by).clamp(-self.page_scroll.max_offset().y, px(0.));
        self.page_scroll.set_offset(point(offset.x, y));
        window.refresh();
        y != offset.y
    }
}
