//! What the window knows about runs and sessions, per runbook. It survives switching runbooks
//! and keeps taking events for runbooks that aren't shown.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::types::{CellRunStatus, RunState, SessionEnd, SessionState};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CellRun {
    /// `None` until the cell's first run.
    pub status: Option<CellRunStatus>,
    /// Run was clicked and the request hasn't ended yet.
    pub requested: bool,
    /// A run request that failed, e.g. "Shell didn't start".
    pub error: Option<String>,
}

impl CellRun {
    /// Whether the cell's toolbar shows Stop rather than Run.
    pub fn is_active(&self) -> bool {
        self.requested || matches!(self.state(), RunState::Running | RunState::Queued)
    }

    pub fn state(&self) -> RunState {
        self.status
            .as_ref()
            .map_or(RunState::Idle, |status| status.state)
    }
}

#[derive(Debug, Default)]
pub struct RunbookRuns {
    /// `None`: no session yet.
    pub session: Option<SessionState>,
    /// Why the session died on its own, until the next one starts.
    pub end: Option<SessionEnd>,
    pub cells: HashMap<String, CellRun>,
}

#[derive(Debug, Default)]
pub struct Runs {
    runbooks: HashMap<PathBuf, RunbookRuns>,
    /// Deleted cells. Their run may still be ending, or a background job they started may still
    /// print; their events are dropped so nothing is recreated for them.
    forgotten: HashSet<(PathBuf, String)>,
}

impl Runs {
    pub fn session(&self, runbook: &Path) -> Option<SessionState> {
        self.runbooks.get(runbook)?.session
    }

    pub fn end(&self, runbook: &Path) -> Option<&SessionEnd> {
        self.runbooks.get(runbook)?.end.as_ref()
    }

    pub fn cell(&self, runbook: &Path, cell_id: &str) -> CellRun {
        self.runbooks
            .get(runbook)
            .and_then(|runs| runs.cells.get(cell_id))
            .cloned()
            .unwrap_or_default()
    }

    pub fn is_running(&self, runbook: &Path, cell_id: &str) -> bool {
        self.cell(runbook, cell_id).state() == RunState::Running
    }

    /// Whether any runbook has a cell running.
    pub fn any_busy(&self) -> bool {
        self.runbooks
            .values()
            .any(|runs| runs.session == Some(SessionState::Busy))
    }

    pub fn is_forgotten(&self, runbook: &Path, cell_id: &str) -> bool {
        self.forgotten
            .contains(&(runbook.to_owned(), cell_id.to_owned()))
    }

    fn cell_mut(&mut self, runbook: &Path, cell_id: &str) -> &mut CellRun {
        self.runbook_mut(runbook)
            .cells
            .entry(cell_id.to_owned())
            .or_default()
    }

    fn runbook_mut(&mut self, runbook: &Path) -> &mut RunbookRuns {
        self.runbooks.entry(runbook.to_owned()).or_default()
    }

    /// Run was clicked.
    pub fn request(&mut self, runbook: &Path, cell_id: &str) {
        self.forgotten
            .remove(&(runbook.to_owned(), cell_id.to_owned()));
        let cell = self.cell_mut(runbook, cell_id);
        cell.requested = true;
        cell.error = None;
    }

    /// False for a deleted cell, whose events are dropped.
    pub fn on_status(&mut self, runbook: &Path, status: CellRunStatus) -> bool {
        if self.is_forgotten(runbook, &status.cell_id) {
            return false;
        }
        let ended = !matches!(status.state, RunState::Queued | RunState::Running);
        let cell_id = status.cell_id.clone();
        let cell = self.cell_mut(runbook, &cell_id);
        cell.requested &= !ended;
        cell.status = Some(status);
        true
    }

    pub fn on_run_failed(&mut self, runbook: &Path, cell_id: &str, message: String) {
        if !self.is_forgotten(runbook, cell_id) {
            let cell = self.cell_mut(runbook, cell_id);
            cell.requested = false;
            cell.error = Some(message);
        }
    }

    pub fn on_session_state(
        &mut self,
        runbook: &Path,
        state: SessionState,
        end: Option<SessionEnd>,
    ) {
        let runs = self.runbook_mut(runbook);
        runs.session = Some(state);
        // A new session makes the notice about the old one out of date.
        if end.is_some() || state == SessionState::Starting {
            runs.end = end;
        }
    }

    pub fn dismiss_end(&mut self, runbook: &Path) {
        if let Some(runs) = self.runbooks.get_mut(runbook) {
            runs.end = None;
        }
    }

    /// The session was closed on purpose: no session, and no notice about an old one.
    pub fn clear_session(&mut self, runbook: &Path) {
        if let Some(runs) = self.runbooks.get_mut(runbook) {
            runs.session = None;
            runs.end = None;
        }
    }

    /// Drops a deleted cell's entry.
    pub fn forget_cell(&mut self, runbook: &Path, cell_id: &str) {
        let Some(runs) = self.runbooks.get_mut(runbook) else {
            return;
        };
        // Only a cell that has run can still get events.
        if runs.cells.remove(cell_id).is_some() {
            self.forgotten
                .insert((runbook.to_owned(), cell_id.to_owned()));
        }
    }

    pub fn rename_runbook(&mut self, from: &Path, to: &Path) {
        if from == to {
            return;
        }
        if let Some(runs) = self.runbooks.remove(from) {
            self.runbooks.insert(to.to_owned(), runs);
        }
        self.forgotten = std::mem::take(&mut self.forgotten)
            .into_iter()
            .map(|(path, id)| (if path == from { to.to_owned() } else { path }, id))
            .collect();
    }

    /// Drops a deleted runbook's entry. Its session's events must be dropped by the caller.
    pub fn forget_runbook(&mut self, runbook: &Path) {
        self.runbooks.remove(runbook);
        self.forgotten.retain(|(path, _)| path != runbook);
    }

    /// Drops everything (the runbooks folder changed), and returns the runbooks there were.
    pub fn clear(&mut self) -> Vec<PathBuf> {
        self.forgotten.clear();
        std::mem::take(&mut self.runbooks).into_keys().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "/n/a.md";
    const B: &str = "/n/b.md";

    fn on(runs: &mut Runs, path: &str, cell: &str, state: RunState) -> bool {
        runs.on_status(Path::new(path), CellRunStatus::new(cell, state))
    }
    fn state(runs: &Runs, path: &str, cell: &str) -> RunState {
        runs.cell(Path::new(path), cell).state()
    }

    #[test]
    fn keeps_statuses_per_runbook_and_cell() {
        let mut runs = Runs::default();
        on(&mut runs, A, "c1", RunState::Running);
        on(&mut runs, B, "c1", RunState::Queued);
        on(&mut runs, A, "c1", RunState::Success);
        assert_eq!(state(&runs, A, "c1"), RunState::Success);
        assert_eq!(state(&runs, B, "c1"), RunState::Queued);
    }

    #[test]
    fn a_requested_cell_is_active_until_its_run_ends() {
        let mut runs = Runs::default();
        let path = Path::new(A);
        assert!(!runs.cell(path, "c1").is_active());
        runs.request(path, "c1");
        assert!(runs.cell(path, "c1").is_active());
        for active in [RunState::Queued, RunState::Running] {
            on(&mut runs, A, "c1", active);
            assert!(runs.cell(path, "c1").is_active());
        }
        for ended in [
            RunState::Idle,
            RunState::Success,
            RunState::Failed,
            RunState::Interrupted,
        ] {
            runs.request(path, "c1");
            on(&mut runs, A, "c1", ended);
            assert!(!runs.cell(path, "c1").is_active());
        }
        runs.request(path, "c1");
        runs.on_run_failed(path, "c1", "Shell didn't start".into());
        assert_eq!(
            runs.cell(path, "c1").error.as_deref(),
            Some("Shell didn't start")
        );
        assert!(!runs.cell(path, "c1").is_active());
        runs.request(path, "c1");
        assert_eq!(runs.cell(path, "c1").error, None);
    }

    #[test]
    fn keeps_why_a_session_died_until_dismissed_or_a_new_one_starts() {
        let mut runs = Runs::default();
        let path = Path::new(A);
        let end = SessionEnd::Exited { exit_code: 3 };
        runs.on_session_state(path, SessionState::Dead, Some(end.clone()));
        runs.on_session_state(path, SessionState::Dead, None);
        assert_eq!(runs.end(path), Some(&end));
        runs.dismiss_end(path);
        assert_eq!(runs.end(path), None);
        runs.on_session_state(path, SessionState::Dead, Some(end));
        runs.on_session_state(path, SessionState::Starting, None);
        assert_eq!(
            (runs.session(path), runs.end(path)),
            (Some(SessionState::Starting), None)
        );
    }

    #[test]
    fn a_session_closed_on_purpose_leaves_the_cells_last_runs() {
        let mut runs = Runs::default();
        let path = Path::new(A);
        on(&mut runs, A, "c1", RunState::Success);
        runs.on_session_state(path, SessionState::Busy, None);
        assert!(runs.any_busy());
        runs.clear_session(path);
        assert_eq!(runs.session(path), None);
        assert!(!runs.any_busy());
        assert_eq!(state(&runs, A, "c1"), RunState::Success);
    }

    #[test]
    fn drops_a_deleted_cells_late_events_also_after_a_rename() {
        let mut runs = Runs::default();
        on(&mut runs, A, "c1", RunState::Running);
        on(&mut runs, A, "c2", RunState::Queued);
        runs.forget_cell(Path::new(A), "c1");
        runs.forget_cell(Path::new(A), "never-ran");
        assert!(!on(&mut runs, A, "c1", RunState::Interrupted));
        runs.on_run_failed(Path::new(A), "c1", "late".into());
        assert_eq!(runs.cell(Path::new(A), "c1"), CellRun::default());

        runs.rename_runbook(Path::new(A), Path::new(B));
        assert!(!on(&mut runs, B, "c1", RunState::Interrupted));
        assert_eq!(state(&runs, B, "c2"), RunState::Queued);
        assert_eq!(state(&runs, A, "c2"), RunState::Idle);
    }

    #[test]
    fn forgets_runbooks() {
        let mut runs = Runs::default();
        on(&mut runs, A, "c1", RunState::Success);
        on(&mut runs, B, "c1", RunState::Success);
        runs.forget_runbook(Path::new(A));
        assert_eq!(state(&runs, A, "c1"), RunState::Idle);
        assert_eq!(runs.clear(), [PathBuf::from(B)]);
        assert_eq!(state(&runs, B, "c1"), RunState::Idle);
    }
}
