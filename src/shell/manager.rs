//! One ShellSession per runbook path, created on the first run.

use std::collections::HashMap;
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use super::env::{Env, build_shell_env, process_env};
use super::pty::PtySize;
use super::session::{
    DEFAULT_SIZE, EventSink, READY_TIMEOUT, RunResult, SessionEvent, SessionOptions, ShellSession,
};
use crate::types::new_id;

const RCFILE: &str = include_str!("rcfile.bash");

pub type SessionId = u64;

pub struct ManagerOptions {
    pub rcfile: PathBuf,
    /// A fresh private folder in the system temp dir when `None`, removed on dispose.
    pub temp_root: Option<PathBuf>,
    pub env: Env,
    pub cwd: PathBuf,
    pub shell: String,
    pub ready_timeout: Duration,
}

impl ManagerOptions {
    pub fn new(rcfile: PathBuf) -> Self {
        Self {
            rcfile,
            temp_root: None,
            env: build_shell_env(&process_env()),
            cwd: home_dir(),
            shell: "bash".into(),
            ready_timeout: READY_TIMEOUT,
        }
    }
}

pub fn home_dir() -> PathBuf {
    std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

/// Events name the session they come from; `path_of` tells which runbook it belongs to by the
/// time they are handled, as a rename moves the session.
pub type ManagerSink = Arc<dyn Fn(SessionId, SessionEvent) + Send + Sync>;

pub struct SessionManager {
    options: ManagerOptions,
    events: ManagerSink,
    sessions: HashMap<PathBuf, (SessionId, ShellSession)>,
    last_id: SessionId,
    /// Every session's runbook, kept after it is closed: its last events are still to come.
    paths: HashMap<SessionId, PathBuf>,
    /// The last size the output panes reported per runbook, so a new session starts at it.
    sizes: HashMap<PathBuf, PtySize>,
    prepared: Option<PathBuf>,
    disposed: bool,
}

impl SessionManager {
    pub fn new(options: ManagerOptions, events: ManagerSink) -> Self {
        Self {
            options,
            events,
            sessions: HashMap::new(),
            last_id: 0,
            paths: HashMap::new(),
            sizes: HashMap::new(),
            prepared: None,
            disposed: false,
        }
    }

    pub fn path_of(&self, id: SessionId) -> Option<&Path> {
        self.paths.get(&id).map(PathBuf::as_path)
    }

    /// Forgets the runbook's closed sessions, so events still to come for them are dropped.
    pub fn forget(&mut self, runbook: &Path) {
        self.close(runbook);
        self.paths.retain(|_, path| path != runbook);
        self.sizes.remove(runbook);
    }

    /// Runs a cell in its runbook's session, starting one if there is none or the old one
    /// ended. The receiver gets the run's final status.
    pub fn run(
        &mut self,
        runbook: &Path,
        cell_id: &str,
        source: &str,
    ) -> io::Result<Receiver<RunResult>> {
        let temp_root = self.prepare()?;
        if self
            .sessions
            .get(runbook)
            .is_none_or(|(_, session)| session.is_dead())
        {
            self.create_session(runbook, temp_root);
        }
        Ok(self.sessions[runbook].1.run(cell_id, source))
    }

    /// Stops the cell's run, or drops it if it is still waiting.
    pub fn cancel(&self, runbook: &Path, cell_id: &str) {
        if let Some((_, session)) = self.sessions.get(runbook) {
            session.cancel(cell_id);
        }
    }

    pub fn send_input(&self, runbook: &Path, data: &[u8]) {
        if let Some((_, session)) = self.sessions.get(runbook) {
            session.send_input(data);
        }
    }

    pub fn resize(&mut self, runbook: &Path, size: PtySize) {
        self.sizes.insert(runbook.to_owned(), size);
        if let Some((_, session)) = self.sessions.get(runbook) {
            session.resize(size);
        }
    }

    /// Kills the runbook's shell and starts a fresh one. The running cell ends interrupted and
    /// queued runs are dropped.
    pub fn restart(&mut self, runbook: &Path) -> io::Result<()> {
        let temp_root = self.prepare()?;
        self.close(runbook);
        self.create_session(runbook, temp_root);
        Ok(())
    }

    /// Moves the runbook's session to its new path, without restarting it.
    pub fn rename(&mut self, from: &Path, to: &Path) {
        if from == to {
            return;
        }
        if let Some(session) = self.sessions.remove(from) {
            self.sessions.insert(to.to_owned(), session);
        }
        if let Some(size) = self.sizes.remove(from) {
            self.sizes.insert(to.to_owned(), size);
        }
        for path in self.paths.values_mut().filter(|path| *path == from) {
            *path = to.to_owned();
        }
    }

    /// Kills the runbook's shell, e.g. when the runbook is deleted. The next run starts a new
    /// session.
    pub fn close(&mut self, runbook: &Path) {
        if let Some((_, session)) = self.sessions.remove(runbook) {
            session.dispose();
        }
    }

    /// Kills every shell. Later runs start new sessions.
    pub fn close_all(&mut self) {
        for (_, (_, session)) in self.sessions.drain() {
            session.dispose();
        }
    }

    /// Kills every shell and removes the temp folder it created (on quit). Nothing runs after.
    pub fn dispose(&mut self) {
        self.disposed = true;
        self.close_all();
        if let Some(dir) = self.prepared.take()
            && self.options.temp_root.is_none()
        {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// Writes the rcfile and creates the temp folder once, before the first session. A failure
    /// isn't remembered, so the next run tries again.
    fn prepare(&mut self) -> io::Result<PathBuf> {
        if self.disposed {
            return Err(io::Error::other("Runbook is closing"));
        }
        if let Some(dir) = &self.prepared {
            return Ok(dir.clone());
        }
        if let Some(parent) = self.options.rcfile.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&self.options.rcfile, RCFILE)?;
        let mut private = std::fs::DirBuilder::new();
        private.mode(0o700);
        let dir = match &self.options.temp_root {
            Some(dir) => {
                private.recursive(true).create(dir)?;
                dir.clone()
            }
            None => {
                // A fresh folder with a random name, only we can write to. A fixed name like
                // /tmp/runbook could be made by another user first, to swap our scripts.
                let dir = std::env::temp_dir().join(format!("runbook-{}", new_id()));
                private.create(&dir)?;
                dir
            }
        };
        self.prepared = Some(dir.clone());
        Ok(dir)
    }

    fn create_session(&mut self, runbook: &Path, temp_root: PathBuf) {
        self.last_id += 1;
        let id = self.last_id;
        self.paths.insert(id, runbook.to_owned());
        let options = SessionOptions {
            rcfile: self.options.rcfile.clone(),
            temp_root,
            env: self.options.env.clone(),
            cwd: self.options.cwd.clone(),
            shell: self.options.shell.clone(),
            size: self.sizes.get(runbook).copied().unwrap_or(DEFAULT_SIZE),
            ready_timeout: self.options.ready_timeout,
        };
        let events = self.events.clone();
        let sink: EventSink = Arc::new(move |event| events(id, event));
        self.sessions
            .insert(runbook.to_owned(), (id, ShellSession::start(options, sink)));
    }
}

impl Drop for SessionManager {
    fn drop(&mut self) {
        self.dispose();
    }
}
