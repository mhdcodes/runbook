//! One persistent bash per runbook, driven over a pty. Each session runs on a thread of its
//! own, which takes commands and the shell's output from one channel, and reports everything
//! as events.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use super::env::Env;
use super::markers::{Marker, MarkerParser, Piece};
use super::process_tree::{end_tree, interrupt_last_child};
use super::pty::{self, PtySize};
use crate::types::{CellRunStatus, RunState, SessionEnd, SessionState, new_id, now_ms};

#[derive(Clone)]
pub struct SessionOptions {
    pub rcfile: PathBuf,
    /// The session keeps its run scripts in a folder of its own inside.
    pub temp_root: PathBuf,
    pub env: Env,
    pub cwd: PathBuf,
    pub shell: String,
    pub size: PtySize,
    pub ready_timeout: Duration,
}

pub const DEFAULT_SIZE: PtySize = PtySize {
    cols: 120,
    rows: 30,
};
pub const READY_TIMEOUT: Duration = Duration::from_secs(10);

/// The startup output kept for the "didn't start" notice; the notice shows its first lines.
const STARTUP_OUTPUT_LIMIT: usize = 8192;
/// Output read from the shell but not yet taken by the receiver. Beyond it the shell waits, as
/// it does behind a slow terminal, so a noisy command can't fill the memory.
const OUTPUT_LIMIT: usize = 1 << 20;

#[derive(Debug)]
pub enum SessionEvent {
    Output {
        cell_id: String,
        data: Output,
    },
    Status(CellRunStatus),
    /// `end` comes with `Dead` when the shell failed to start or exited on its own.
    State {
        state: SessionState,
        end: Option<SessionEnd>,
    },
    /// The run was refused or lost: the shell didn't start, or ended before its turn.
    RunFailed {
        cell_id: String,
        message: String,
    },
}

pub type EventSink = Arc<dyn Fn(SessionEvent) + Send + Sync>;
pub type RunResult = Result<CellRunStatus, String>;

/// A piece of output. Dropping it lets the shell write more.
pub struct Output {
    pub bytes: Vec<u8>,
    held: usize,
    flow: Arc<Flow>,
}

impl std::fmt::Debug for Output {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", String::from_utf8_lossy(&self.bytes))
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        self.flow.release(self.held);
    }
}

#[derive(Default)]
struct Flow {
    held: Mutex<usize>,
    freed: Condvar,
}

impl Flow {
    fn hold(&self, bytes: usize) {
        let held = self.held.lock().unwrap();
        let mut held = self
            .freed
            .wait_while(held, |held| *held > OUTPUT_LIMIT)
            .unwrap();
        *held += bytes;
    }
    fn release(&self, bytes: usize) {
        let mut held = self.held.lock().unwrap();
        *held = held.saturating_sub(bytes);
        self.freed.notify_all();
    }
}

enum Message {
    Run {
        cell_id: String,
        source: String,
        reply: Sender<RunResult>,
    },
    Cancel {
        cell_id: String,
    },
    Input(Vec<u8>),
    Resize(PtySize),
    Dispose {
        done: Sender<()>,
    },
    /// From the pty's reader.
    Data(Vec<u8>),
    OutputEnded,
    Exited(i32),
}

/// The handle to a session's thread.
pub struct ShellSession {
    messages: Sender<Message>,
    state: Arc<AtomicU8>,
}

impl ShellSession {
    pub fn start(options: SessionOptions, events: EventSink) -> Self {
        let (messages, inbox) = channel();
        let state = Arc::new(AtomicU8::new(SessionState::Starting as u8));
        let actor = Actor {
            temp_dir: options.temp_root.join(new_id()),
            options,
            events,
            state: SessionState::Starting,
            shared_state: state.clone(),
            parser: MarkerParser::default(),
            flow: Arc::default(),
            pty: None,
            waiting: VecDeque::new(),
            current: None,
            output_cell: None,
            startup_output: Vec::new(),
            ready_by: None,
            exit: None,
            output_ended: false,
        };
        let loopback = messages.clone();
        std::thread::Builder::new()
            .name("shell-session".into())
            .spawn(move || actor.run(loopback, inbox))
            .expect("could not start a thread");
        Self { messages, state }
    }

    pub fn is_dead(&self) -> bool {
        self.state.load(Ordering::SeqCst) == SessionState::Dead as u8
    }

    /// Runs a cell's source in the session; the receiver gets its final status. Runs requested
    /// before the shell is ready, or while another run is going, wait in order; one waiting
    /// behind another run is reported as queued.
    pub fn run(&self, cell_id: &str, source: &str) -> Receiver<RunResult> {
        let (reply, result) = channel();
        self.send(Message::Run {
            cell_id: cell_id.into(),
            source: source.into(),
            reply,
        });
        result
    }

    /// Stops the cell's running run with Ctrl+C, and drops its waiting runs. A dropped run, or
    /// one stopped before the shell got it, ends idle: it never ran.
    pub fn cancel(&self, cell_id: &str) {
        self.send(Message::Cancel {
            cell_id: cell_id.into(),
        });
    }

    /// Keystrokes for the running cell, ignored between runs.
    pub fn send_input(&self, data: &[u8]) {
        self.send(Message::Input(data.to_vec()));
    }

    pub fn resize(&self, size: PtySize) {
        self.send(Message::Resize(size));
    }

    /// Kills the shell on purpose (restart, close, quit) and waits until it is told to end: the
    /// running run ends interrupted, waiting runs are dropped as idle, and no death is
    /// reported.
    pub fn dispose(self) {
        let (done, wait) = channel();
        self.send(Message::Dispose { done });
        let _ = wait.recv_timeout(Duration::from_secs(2));
    }

    fn send(&self, message: Message) {
        // It fails once the thread has ended, when there is nothing left to do.
        let _ = self.messages.send(message);
    }
}

struct Run {
    id: String,
    cell_id: String,
    source: String,
    script: PathBuf,
    /// Set when the run line is written to the shell.
    started_at: Option<(i64, Instant)>,
    /// The shell has printed rb-start.
    started: bool,
    stop_requested: bool,
    interrupted_once: bool,
    interrupt_again_at: Option<Instant>,
    reply: Sender<RunResult>,
}

struct Shell {
    master: File,
    /// To the pty's writer: writing blocks while nothing reads the terminal's input.
    input: Sender<Vec<u8>>,
    pid: i32,
}

struct Actor {
    options: SessionOptions,
    temp_dir: PathBuf,
    events: EventSink,
    state: SessionState,
    shared_state: Arc<AtomicU8>,
    parser: MarkerParser,
    flow: Arc<Flow>,
    pty: Option<Shell>,
    waiting: VecDeque<Run>,
    current: Option<Run>,
    /// Output goes to the cell that ran last, including output after its run ended (e.g. from
    /// a background job), until the next run starts.
    output_cell: Option<String>,
    startup_output: Vec<u8>,
    ready_by: Option<Instant>,
    /// The shell's exit status, once it has one, and when to stop waiting for the rest of its
    /// output: a background job can keep the pty open for good.
    exit: Option<(i32, Instant)>,
    output_ended: bool,
}

impl Actor {
    fn run(mut self, loopback: Sender<Message>, inbox: Receiver<Message>) {
        self.emit(SessionEvent::State {
            state: SessionState::Starting,
            end: None,
        });
        self.spawn(loopback);
        loop {
            let message = match self.next_deadline() {
                None => inbox.recv().map_err(|_| RecvTimeoutError::Disconnected),
                Some(at) => inbox.recv_timeout(at.saturating_duration_since(Instant::now())),
            };
            match message {
                Ok(Message::Run {
                    cell_id,
                    source,
                    reply,
                }) => self.request(cell_id, source, reply),
                Ok(Message::Cancel { cell_id }) => self.cancel(&cell_id),
                Ok(Message::Input(data)) => {
                    // Before the shell has started the run, it would end up in the run line.
                    if self.current.as_ref().is_some_and(|run| run.started) {
                        self.write(&data);
                    }
                }
                Ok(Message::Resize(size)) => {
                    if let Some(shell) = &self.pty {
                        pty::resize(&shell.master, size);
                    }
                }
                Ok(Message::Data(data)) => self.on_data(&data),
                Ok(Message::OutputEnded) => self.output_ended = true,
                Ok(Message::Exited(code)) => {
                    self.exit = Some((code, Instant::now() + Duration::from_millis(100)));
                }
                Ok(Message::Dispose { done }) => {
                    self.dispose();
                    let _ = done.send(());
                    return;
                }
                Err(RecvTimeoutError::Timeout) => {}
                // The handle is gone, and with it the runbook's need for a shell.
                Err(RecvTimeoutError::Disconnected) => return self.dispose(),
            }
            self.check_deadlines();
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        let interrupt = self.current.as_ref().and_then(|run| run.interrupt_again_at);
        [self.ready_by, interrupt, self.exit.map(|(_, by)| by)]
            .into_iter()
            .flatten()
            .min()
    }

    fn check_deadlines(&mut self) {
        let now = Instant::now();
        // A ~/.bashrc that execs another shell or waits for input never lets us get ready.
        if self.ready_by.is_some_and(|by| by <= now) {
            self.ready_by = None;
            let output = self.take_startup_output();
            self.die(SessionEnd::StartFailed { output });
            self.kill();
        }
        if let Some(run) = &mut self.current
            && run.interrupt_again_at.is_some_and(|at| at <= now)
        {
            run.interrupt_again_at = None;
            self.write(b"\x03");
            // A Ctrl+C that comes as bash starts a command can make it take the terminal back
            // from that command, which no Ctrl+C reaches any more.
            if let Some(shell) = &self.pty
                && pty::foreground_group(&shell.master) == shell.pid
            {
                interrupt_last_child(shell.pid);
            }
        }
        if let Some((code, by)) = self.exit
            && (self.output_ended || by <= now)
        {
            self.exit = None;
            self.on_exit(code);
        }
    }

    fn emit(&self, event: SessionEvent) {
        (self.events)(event);
    }

    fn spawn(&mut self, messages: Sender<Message>) {
        let SessionOptions {
            rcfile,
            env,
            cwd,
            shell,
            size,
            ..
        } = &self.options;
        let rcfile = rcfile.to_string_lossy();
        // --noediting turns off readline, so the output holds only command output and markers.
        let args = ["--noediting", "--rcfile", &rcfile, "-i"];
        let started = pty::spawn(shell, &args, env, cwd, *size)
            .and_then(|pty| Ok((pty.master.try_clone()?, pty.master.try_clone()?, pty)));
        let (mut reader, mut writer, pty::Pty { master, mut child }) = match started {
            Ok(started) => started,
            // Dead, so the next run starts a fresh session instead of waiting on this one.
            Err(error) => {
                return self.die(SessionEnd::StartFailed {
                    output: error.to_string(),
                });
            }
        };
        let (input, to_write) = channel::<Vec<u8>>();
        self.pty = Some(Shell {
            master,
            input,
            pid: child.id() as i32,
        });
        self.ready_by = Some(Instant::now() + self.options.ready_timeout);

        std::thread::spawn(move || {
            while let Ok(data) = to_write.recv() {
                if writer.write_all(&data).is_err() {
                    return;
                }
            }
        });
        let flow = self.flow.clone();
        let output = messages.clone();
        std::thread::spawn(move || {
            let mut buffer = vec![0u8; 16 * 1024];
            loop {
                match reader.read(&mut buffer) {
                    Ok(length) if length > 0 => {
                        flow.hold(length);
                        if output
                            .send(Message::Data(buffer[..length].to_vec()))
                            .is_err()
                        {
                            return;
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    // EIO: every process on the pty has closed it.
                    _ => break,
                }
            }
            let _ = output.send(Message::OutputEnded);
        });
        std::thread::spawn(move || {
            let code = child.wait().map_or(-1, |status| {
                // Like a shell's $?, a shell killed by a signal reports 128 + the signal.
                status
                    .code()
                    .or(status.signal().map(|signal| 128 + signal))
                    .unwrap_or(-1)
            });
            let _ = messages.send(Message::Exited(code));
        });
    }

    fn request(&mut self, cell_id: String, source: String, reply: Sender<RunResult>) {
        let id = new_id();
        let run = Run {
            script: self.temp_dir.join(format!("{id}.sh")),
            id,
            cell_id,
            source,
            started_at: None,
            started: false,
            stop_requested: false,
            interrupted_once: false,
            interrupt_again_at: None,
            reply,
        };
        if self.state == SessionState::Dead {
            return self.fail(run, "Shell session ended".into());
        }
        if self.current.is_some() || !self.waiting.is_empty() {
            self.emit(SessionEvent::Status(CellRunStatus::new(
                &run.cell_id,
                RunState::Queued,
            )));
        }
        self.waiting.push_back(run);
        self.next();
    }

    fn cancel(&mut self, cell_id: &str) {
        let (dropped, kept) = std::mem::take(&mut self.waiting)
            .into_iter()
            .partition(|run| run.cell_id == cell_id);
        self.waiting = kept;
        let dropped: VecDeque<Run> = dropped;
        for run in dropped {
            self.settle(run, RunState::Idle, None);
        }
        if let Some(run) = &mut self.current
            && run.cell_id == cell_id
        {
            run.stop_requested = true;
            // Before rb-start, bash may not have read the run line yet, and Ctrl+C would
            // discard it unrun, so no done marker would ever come. on_marker sends it then.
            if run.started {
                self.interrupt();
            }
        }
    }

    fn dispose(&mut self) {
        if let Some(run) = self.current.take() {
            self.settle(run, RunState::Interrupted, None);
        }
        for run in std::mem::take(&mut self.waiting) {
            self.settle(run, RunState::Idle, None);
        }
        self.kill();
        let _ = std::fs::remove_dir_all(&self.temp_dir);
        self.shared_state
            .store(SessionState::Dead as u8, Ordering::SeqCst);
    }

    /// Kills bash and everything still running under it: the command it was running, and that
    /// command's children.
    fn kill(&mut self) {
        if let Some(shell) = &self.pty {
            end_tree(shell.pid);
        }
    }

    fn write(&self, data: &[u8]) {
        if let Some(shell) = &self.pty {
            // A pty that closed in the meantime is reported by the shell's exit.
            let _ = shell.input.send(data.to_vec());
        }
    }

    fn next(&mut self) {
        while self.state == SessionState::Ready && self.current.is_none() {
            let Some(mut run) = self.waiting.pop_front() else {
                return;
            };
            self.set_state(SessionState::Busy, None);
            if let Err(error) = write_script(&self.temp_dir, &run.script, &run.source) {
                self.fail(run, error.to_string());
                self.set_state(SessionState::Ready, None);
                continue;
            }
            let started_at = now_ms();
            run.started_at = Some((started_at, Instant::now()));
            let mut status = CellRunStatus::new(&run.cell_id, RunState::Running);
            status.started_at = Some(started_at);
            // `source` (not a subshell) is what makes cd, export and aliases persist.
            let line = format!("__rb_run {} {}\n", run.id, shell_quote(&run.script));
            self.current = Some(run);
            self.emit(SessionEvent::Status(status));
            self.write(line.as_bytes());
        }
    }

    fn on_data(&mut self, chunk: &[u8]) {
        let mut forwarded = 0;
        for piece in self.parser.push(chunk) {
            match piece {
                Piece::Marker(marker) => self.on_marker(marker),
                // Output before the ready marker (rc noise, MOTD) isn't shown, only kept in
                // case the shell never gets ready.
                Piece::Data(data) if self.state == SessionState::Starting => {
                    self.keep_startup_output(&data);
                }
                Piece::Data(data) => {
                    let held = data.len().min(chunk.len() - forwarded);
                    if self.forward(data, held) {
                        forwarded += held;
                    }
                }
            }
        }
        self.flow.release(chunk.len() - forwarded);
    }

    fn keep_startup_output(&mut self, data: &[u8]) {
        let room = STARTUP_OUTPUT_LIMIT.saturating_sub(self.startup_output.len());
        self.startup_output
            .extend_from_slice(&data[..room.min(data.len())]);
    }

    fn take_startup_output(&mut self) -> String {
        String::from_utf8_lossy(&std::mem::take(&mut self.startup_output)).into_owned()
    }

    /// Sends output to the cell that ran last. `held` is what the reader holds for it.
    fn forward(&self, bytes: Vec<u8>, held: usize) -> bool {
        let Some(cell_id) = &self.output_cell else {
            return false;
        };
        if bytes.is_empty() || matches!(self.state, SessionState::Starting | SessionState::Dead) {
            return false;
        }
        let data = Output {
            bytes,
            held,
            flow: self.flow.clone(),
        };
        self.emit(SessionEvent::Output {
            cell_id: cell_id.clone(),
            data,
        });
        true
    }

    fn on_marker(&mut self, marker: Marker) {
        match marker {
            Marker::Ready => {
                if self.state != SessionState::Starting {
                    return;
                }
                self.ready_by = None;
                self.startup_output = Vec::new();
                self.set_state(SessionState::Ready, None);
                self.next();
            }
            Marker::Start { run_id } => {
                let Some(run) = self.current.as_mut().filter(|run| run.id == run_id) else {
                    return;
                };
                run.started = true;
                self.output_cell = Some(run.cell_id.clone());
                if run.stop_requested {
                    self.interrupt();
                }
            }
            Marker::Done { run_id, exit_code } => {
                let Some(run) = self.current.take_if(|run| run.id == run_id) else {
                    return;
                };
                let _ = std::fs::remove_file(&run.script);
                let state = end_state(&run, exit_code);
                self.settle(run, state, Some(exit_code));
                self.set_state(SessionState::Ready, None);
                self.next();
            }
        }
    }

    /// Sends Ctrl+C. One sent just as a run starts can be lost: before the command owns the
    /// terminal, it reaches bash, which ignores it while waiting for the command. So a stop
    /// within a second of the start is sent once more after 500 ms, if the run is still going.
    /// Later stops are sent once: to many programs (terraform, docker compose) a second Ctrl+C
    /// means "skip the clean shutdown".
    fn interrupt(&mut self) {
        self.write(b"\x03");
        let Some(run) = &mut self.current else { return };
        let just_started = run
            .started_at
            .is_some_and(|(_, at)| at.elapsed() <= Duration::from_secs(1));
        if just_started && !run.interrupted_once {
            run.interrupt_again_at = Some(Instant::now() + Duration::from_millis(500));
        }
        run.interrupted_once = true;
    }

    fn on_exit(&mut self, exit_code: i32) {
        let rest = self.parser.flush();
        self.pty = None;
        self.ready_by = None;
        let _ = std::fs::remove_dir_all(&self.temp_dir);
        match self.state {
            // Already reported (the ready timeout).
            SessionState::Dead => {}
            // E.g. a ~/.bashrc that ran `exit`.
            SessionState::Starting => {
                self.keep_startup_output(&rest);
                let output = self.take_startup_output();
                self.die(SessionEnd::StartFailed { output });
            }
            SessionState::Ready | SessionState::Busy => {
                self.forward(rest, 0);
                // Unlike a run's own exit code, the shell's exit status means failure even if
                // it is 0, unless the user had asked for a stop.
                if let Some(run) = self.current.take() {
                    let state = if run.stop_requested {
                        RunState::Interrupted
                    } else {
                        RunState::Failed
                    };
                    self.settle(run, state, Some(exit_code));
                }
                self.die(SessionEnd::Exited { exit_code });
            }
        }
    }

    /// Marks the session dead on its own, refusing the runs still waiting. Each is reported
    /// idle first: one shown as queued would otherwise stay queued.
    fn die(&mut self, end: SessionEnd) {
        let message = match end {
            SessionEnd::StartFailed { .. } => "Shell didn't start",
            SessionEnd::Exited { .. } => "Shell session ended",
        };
        let waiting = std::mem::take(&mut self.waiting);
        self.set_state(SessionState::Dead, Some(end));
        for run in waiting {
            self.fail(run, message.into());
        }
    }

    fn fail(&self, run: Run, message: String) {
        self.emit(SessionEvent::Status(CellRunStatus::new(
            &run.cell_id,
            RunState::Idle,
        )));
        self.emit(SessionEvent::RunFailed {
            cell_id: run.cell_id,
            message: message.clone(),
        });
        let _ = run.reply.send(Err(message));
    }

    /// Reports a run's final status.
    fn settle(&self, run: Run, state: RunState, exit_code: Option<i32>) {
        let status = CellRunStatus {
            cell_id: run.cell_id,
            state,
            exit_code,
            started_at: run.started_at.map(|(at, _)| at),
            ended_at: Some(now_ms()),
        };
        self.emit(SessionEvent::Status(status.clone()));
        let _ = run.reply.send(Ok(status));
    }

    fn set_state(&mut self, state: SessionState, end: Option<SessionEnd>) {
        if state == self.state {
            return;
        }
        self.state = state;
        self.shared_state.store(state as u8, Ordering::SeqCst);
        self.emit(SessionEvent::State { state, end });
    }
}

/// Exit 130 is a Ctrl+C, whether from Stop or typed into the pane. After a stop, any exit
/// counts: the cell may catch Ctrl+C and exit with a code of its own.
fn end_state(run: &Run, exit_code: i32) -> RunState {
    match exit_code {
        _ if run.stop_requested => RunState::Interrupted,
        130 => RunState::Interrupted,
        0 => RunState::Success,
        _ => RunState::Failed,
    }
}

/// Writes a run's script where only this user can read it.
fn write_script(dir: &Path, script: &Path, source: &str) -> io::Result<()> {
    // Not recursive: once the temp root is removed on quit, nothing may recreate it.
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
        _ => {}
    }
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(script)?
        .write_all(source.as_bytes())
}

fn shell_quote(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
}
