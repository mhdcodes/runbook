//! The runbooks folder as the window sees it: the runbooks open in it, their autosave, and the
//! search index.
//!
//! A change is saved 500 ms after the last edit, or at once on flush (runbook switch, window
//! close). Each runbook is kept as first opened, so its cell IDs stay stable: runs and output
//! are keyed by them, and cells without an `{id=…}` in the file get fresh IDs on every read.
//!
//! A save that finds the file changed (or gone) outside the app since it was last read or
//! saved here writes nothing: the runbook is in conflict until the user reads the file again
//! or overwrites it, and its autosave waits until then.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::edits::keep_cell_ids;
use crate::storage::runbooks::{Library, Result, SaveResult, list_runbooks};
use crate::storage::search::RunbookIndex;
use crate::types::{DiskState, Runbook, RunbookSummary, SearchResult, now_ms};

pub const SAVE_DELAY: Duration = Duration::from_millis(500);

struct Open {
    runbook: Runbook,
    /// When the unsaved edits are due to be saved; `None` when there are none.
    unsaved: Option<Instant>,
    /// Why the last save failed, until one succeeds.
    error: Option<String>,
    /// Its file changed or went away outside the app.
    conflict: Option<DiskState>,
    /// When it was last saved from this window.
    saved_at: Option<i64>,
}

pub struct Store {
    library: Library,
    index: RunbookIndex,
    open: HashMap<PathBuf, Open>,
}

impl Store {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            library: Library::new(dir),
            index: RunbookIndex::new(),
            open: HashMap::new(),
        }
    }

    pub fn dir(&self) -> &Path {
        self.library.dir()
    }

    pub fn resolve(&self, path: &Path) -> Result<PathBuf> {
        self.library.resolve(path)
    }

    pub fn list(&self) -> Result<Vec<RunbookSummary>> {
        list_runbooks(self.dir())
    }

    /// Reads the runbook unless it is open already.
    pub fn open(&mut self, path: &Path) -> Result<()> {
        if !self.open.contains_key(path) {
            let runbook = self.library.read(path)?;
            // It may have changed outside the app since it was indexed.
            self.index.update(&runbook);
            self.keep(runbook);
        }
        Ok(())
    }

    fn keep(&mut self, runbook: Runbook) {
        let open = Open {
            unsaved: None,
            error: None,
            conflict: None,
            saved_at: None,
            runbook,
        };
        self.open.insert(open.runbook.path.clone(), open);
    }

    pub fn get(&self, path: &Path) -> Option<&Runbook> {
        self.open.get(path).map(|open| &open.runbook)
    }

    pub fn error(&self, path: &Path) -> Option<&str> {
        self.open.get(path)?.error.as_deref()
    }

    pub fn conflict(&self, path: &Path) -> Option<DiskState> {
        self.open.get(path)?.conflict
    }

    pub fn saved_at(&self, path: &Path) -> Option<i64> {
        self.open.get(path)?.saved_at
    }

    /// Changes an open runbook. `change` says whether it did, and then a save is due after
    /// `SAVE_DELAY`: call `flush_due` by then.
    pub fn edit(&mut self, path: &Path, change: impl FnOnce(&mut Runbook) -> bool) -> bool {
        let Some(open) = self.open.get_mut(path) else {
            return false;
        };
        let changed = change(&mut open.runbook);
        if changed {
            open.unsaved = Some(Instant::now() + SAVE_DELAY);
        }
        changed
    }

    /// Saves the runbook now if it has unsaved changes. An error is also kept for the view.
    pub fn flush(&mut self, path: &Path) -> Result<()> {
        self.save(path, false)
    }

    fn save(&mut self, path: &Path, force: bool) -> Result<()> {
        let Some(open) = self.open.get_mut(path) else {
            return Ok(());
        };
        if !force && open.unsaved.is_none() {
            return Ok(());
        }
        let changed = |runbook: &Runbook| {
            Err(format!(
                "The file of “{}” changed outside Runbook",
                runbook.title
            ))
        };
        // Nothing is written over the file until the user decides.
        if open.conflict.is_some() && !force {
            return changed(&open.runbook);
        }
        match self.library.save(&open.runbook, force) {
            Ok(SaveResult::Saved) => {
                open.unsaved = None;
                open.error = None;
                open.conflict = None;
                open.saved_at = Some(now_ms());
                self.index.update(&open.runbook);
                Ok(())
            }
            Ok(SaveResult::Refused(state)) => {
                open.conflict = Some(state);
                changed(&open.runbook)
            }
            // Still unsaved: the next edit or flush tries again.
            Err(error) => {
                open.error = Some(error.clone());
                Err(error)
            }
        }
    }

    /// Saves the runbooks whose last edit was long enough ago. True if there were any.
    pub fn flush_due(&mut self, now: Instant) -> bool {
        let due =
            self.paths(|open| open.conflict.is_none() && open.unsaved.is_some_and(|at| at <= now));
        for path in &due {
            if self.flush(path).is_err()
                && let Some(open) = self.open.get_mut(path)
            {
                // Not retried until the next edit or flush.
                open.unsaved = open
                    .unsaved
                    .map(|_| now + Duration::from_secs(365 * 24 * 3600));
            }
        }
        !due.is_empty()
    }

    pub fn flush_all(&mut self) {
        for path in self.unsaved_paths() {
            let _ = self.flush(&path);
        }
    }

    /// The runbooks with edits not in their file: after `flush_all`, the ones whose save failed
    /// or that are in conflict.
    pub fn unsaved_paths(&self) -> Vec<PathBuf> {
        self.paths(|open| open.unsaved.is_some())
    }

    fn paths(&self, which: impl Fn(&Open) -> bool) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = self
            .open
            .iter()
            .filter(|(_, open)| which(open))
            .map(|(path, _)| path.clone())
            .collect();
        paths.sort();
        paths
    }

    pub fn create(&mut self, title: &str) -> Result<PathBuf> {
        let runbook = self.library.create(title)?;
        self.index.update(&runbook);
        let path = runbook.path.clone();
        self.keep(runbook);
        Ok(path)
    }

    /// Renames the file after the title and updates the title. Keeps an open runbook's cells
    /// (their IDs key the run state). `None` if the file changed outside the app, which is a
    /// conflict to resolve first: renaming rewrites the file from the window's copy.
    pub fn rename(&mut self, path: &Path, title: &str) -> Result<Option<Runbook>> {
        if let Some(open) = self.open.get_mut(path) {
            let state = self.library.check(path)?;
            if state != DiskState::Same {
                open.conflict = Some(state);
                return Ok(None);
            }
            // Whatever was edited goes into the file before it moves.
            self.flush(path)?;
        }
        let renamed = self.library.rename(path, title)?;
        self.index.rename(path, &renamed);
        if let Some(open) = self.open.remove(path) {
            self.keep(Runbook {
                cells: open.runbook.cells,
                ..renamed.clone()
            });
        }
        Ok(Some(renamed))
    }

    pub fn delete(&mut self, path: &Path, trash: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
        let path = self.library.delete(path, trash)?;
        self.index.remove(&path);
        self.open.remove(&path);
        Ok(())
    }

    /// Takes the file as it is now, dropping the window's unsaved edits. Unchanged cells keep
    /// their IDs. False if the file is gone, and so the runbook too.
    pub fn read_from_disk(&mut self, path: &Path) -> Result<bool> {
        if self.conflict(path) == Some(DiskState::Missing) {
            self.open.remove(path);
            self.index.remove(path);
            return Ok(false);
        }
        let mut fresh = self.library.read(path)?;
        self.index.update(&fresh);
        if let Some(open) = self.get(path) {
            keep_cell_ids(open, &mut fresh);
        }
        self.keep(fresh);
        Ok(true)
    }

    /// Writes the window's copy over the file, even with no edits pending: it is what the user
    /// chose.
    pub fn overwrite(&mut self, path: &Path) -> Result<()> {
        self.save(path, true)
    }

    /// The runbooks to index, read from the folder; may run on another thread. Hand them to
    /// `load_index` before the first search.
    pub fn read_for_index(dir: PathBuf) -> Vec<Runbook> {
        let mut library = Library::new(dir.clone());
        list_runbooks(&dir)
            .unwrap_or_default()
            .iter()
            .filter_map(|summary| library.read(&summary.path).ok())
            .collect()
    }

    pub fn is_index_loaded(&self) -> bool {
        self.index.is_loaded()
    }

    pub fn load_index(&mut self, runbooks: Vec<Runbook>) {
        if !self.index.is_loaded() {
            self.index.load(runbooks);
        }
    }

    pub fn search(&self, query: &str) -> Vec<SearchResult> {
        self.index.search(query)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::edits::{set_cell_source, set_tags};
    use crate::testing::TempDir;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    const TEXT: &str = "Hello\n\n```bash {id=s1}\necho hi\n```\n";

    fn setup() -> (TempDir, Store, PathBuf) {
        let root = TempDir::new();
        let path = root.join("a.md");
        fs::write(&path, TEXT).unwrap();
        let mut store = Store::new(root.to_owned());
        store.open(&path).unwrap();
        (root, store, path)
    }
    fn tag(store: &mut Store, path: &Path, tags: &str) {
        assert!(store.edit(path, |runbook| set_tags(runbook, tags)));
    }
    fn text(path: &Path) -> String {
        fs::read_to_string(path).unwrap()
    }
    fn later() -> Instant {
        Instant::now() + SAVE_DELAY
    }

    #[test]
    fn keeps_a_runbook_as_first_opened() {
        let (_root, mut store, path) = setup();
        let id = store.get(&path).unwrap().cells[0].id.clone();
        store.open(&path).unwrap();
        assert_eq!(store.get(&path).unwrap().cells[0].id, id);
    }

    #[test]
    fn saves_once_the_last_edit_is_old_enough() {
        let (_root, mut store, path) = setup();
        assert!(!store.edit(&path, |runbook| set_tags(runbook, "")));
        assert!(!store.flush_due(later()));
        tag(&mut store, &path, "b");
        assert!(!store.flush_due(Instant::now()));
        assert_eq!(text(&path), TEXT);
        assert!(store.flush_due(later()));
        assert!(text(&path).contains("tags: [b]"));
        assert!(store.saved_at(&path).is_some());
        assert!(!store.flush_due(later()));
    }

    #[test]
    fn a_failed_save_is_reported_and_tried_again() {
        let (_root, mut store, path) = setup();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
        tag(&mut store, &path, "b");
        assert!(store.flush_due(later()));
        assert_eq!(store.error(&path), Some("a.md is read-only"));
        assert!(!store.flush_due(later()));
        assert_eq!(store.unsaved_paths(), std::slice::from_ref(&path));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        store.flush_all();
        assert_eq!(store.error(&path), None);
        assert!(text(&path).contains("tags: [b]"));
    }

    #[test]
    fn a_file_changed_outside_is_a_conflict_until_overwritten() {
        let (_root, mut store, path) = setup();
        fs::write(&path, "Theirs\n").unwrap();
        tag(&mut store, &path, "mine");
        assert!(
            store
                .flush(&path)
                .unwrap_err()
                .contains("changed outside Runbook")
        );
        assert_eq!(store.conflict(&path), Some(DiskState::Changed));
        assert_eq!(store.error(&path), None);
        tag(&mut store, &path, "mine, more");
        assert!(!store.flush_due(later()));
        assert_eq!(text(&path), "Theirs\n");

        store.overwrite(&path).unwrap();
        assert_eq!(store.conflict(&path), None);
        assert!(text(&path).contains("tags: [mine, more]"));
        // Autosave goes on as before.
        tag(&mut store, &path, "again");
        store.flush(&path).unwrap();
        assert!(text(&path).contains("tags: [again]"));
    }

    #[test]
    fn reading_the_file_again_drops_the_edits_and_keeps_cell_ids() {
        let (_root, mut store, path) = setup();
        let id = store.get(&path).unwrap().cells[0].id.clone();
        fs::write(&path, format!("---\ntitle: Theirs\n---\n\n{TEXT}")).unwrap();
        tag(&mut store, &path, "mine");
        assert!(store.flush(&path).is_err());
        assert!(store.read_from_disk(&path).unwrap());
        let runbook = store.get(&path).unwrap();
        assert_eq!(
            (runbook.title.as_str(), &runbook.cells[0].id),
            ("Theirs", &id)
        );
        assert_eq!(store.conflict(&path), None);
        assert!(store.unsaved_paths().is_empty());
    }

    #[test]
    fn a_runbook_whose_file_is_gone_closes_when_read_again() {
        let (_root, mut store, path) = setup();
        fs::remove_file(&path).unwrap();
        tag(&mut store, &path, "mine");
        assert!(store.flush(&path).is_err());
        assert_eq!(store.conflict(&path), Some(DiskState::Missing));
        assert!(!store.read_from_disk(&path).unwrap());
        assert!(store.get(&path).is_none());
    }

    #[test]
    fn renaming_saves_pending_edits_and_keeps_the_cells() {
        let (root, mut store, path) = setup();
        let ids = |store: &Store, path: &Path| -> Vec<String> {
            store
                .get(path)
                .unwrap()
                .cells
                .iter()
                .map(|cell| cell.id.clone())
                .collect()
        };
        let before = ids(&store, &path);
        store.edit(&path, |runbook| {
            set_cell_source(runbook, "s1", "echo edited")
        });
        let moved = store.rename(&path, "B").unwrap().unwrap().path;
        assert_eq!(moved, root.join("b.md"));
        assert!(text(&moved).contains("echo edited"));
        assert_eq!(ids(&store, &moved), before);
        assert_eq!(store.saved_at(&moved), None);
        assert!(store.get(&path).is_none());
        tag(&mut store, &moved, "later");
        store.flush(&moved).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn a_rename_waits_for_a_conflict_to_be_resolved() {
        let (_root, mut store, path) = setup();
        fs::write(&path, "Theirs\n").unwrap();
        assert_eq!(store.rename(&path, "B").unwrap(), None);
        assert_eq!(store.conflict(&path), Some(DiskState::Changed));
        assert_eq!(text(&path), "Theirs\n");
    }

    #[test]
    fn renames_a_runbook_that_is_not_open() {
        let (root, _, path) = setup();
        let mut store = Store::new(root.to_owned());
        let moved = store.rename(&path, "B").unwrap().unwrap().path;
        assert!(store.get(&moved).is_none());
        assert!(moved.exists());
    }

    #[test]
    fn a_failed_delete_keeps_the_runbook_and_its_edits() {
        let (_root, mut store, path) = setup();
        tag(&mut store, &path, "kept");
        assert!(store.delete(&path, |_| Err("no trash".into())).is_err());
        assert_eq!(store.unsaved_paths(), std::slice::from_ref(&path));
        store
            .delete(&path, |path| {
                fs::remove_file(path).map_err(|e| e.to_string())
            })
            .unwrap();
        assert!(store.get(&path).is_none());
        assert!(!store.flush_due(later()));
        assert!(!path.exists());
    }

    #[test]
    fn search_follows_the_store() {
        let (root, mut store, path) = setup();
        store.load_index(Store::read_for_index(root.to_owned()));
        assert_eq!(store.search("hello").len(), 1);
        store.edit(&path, |runbook| {
            set_cell_source(runbook, "s1", "brew install")
        });
        store.flush(&path).unwrap();
        assert_eq!(store.search("brew")[0].path, path);
        let moved = store.create("Zebra").unwrap();
        assert_eq!(store.search("zebra")[0].path, moved);
    }
}
