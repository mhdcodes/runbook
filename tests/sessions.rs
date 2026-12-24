//! Runs real bash on real ptys. Each test has its own folder and manager.

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use runbook::shell::env::{build_shell_env, process_env};
use runbook::shell::manager::{ManagerOptions, SessionManager};
use runbook::shell::pty::PtySize;
use runbook::shell::session::{RunResult, SessionEvent};
use runbook::types::{CellRunStatus, RunState, SessionEnd, SessionState, new_id};

const RUNBOOK: &str = "/runbooks/test.md";

#[derive(Default)]
struct Events {
    output: HashMap<String, Vec<u8>>,
    statuses: Vec<CellRunStatus>,
    states: Vec<SessionState>,
    ends: Vec<SessionEnd>,
}

struct Setup {
    root: PathBuf,
    manager: SessionManager,
    events: Arc<Mutex<Events>>,
}

impl Setup {
    fn new() -> Self {
        Self::with(|_| {})
    }

    fn with(change: impl FnOnce(&mut ManagerOptions)) -> Self {
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("rb-test-{}", new_id()));
        fs::create_dir_all(root.join("home")).unwrap();
        let mut env = process_env();
        // An empty HOME, so the user's own ~/.bashrc stays out of the tests.
        env.insert(
            "HOME".into(),
            root.join("home").to_string_lossy().into_owned(),
        );
        let mut options = ManagerOptions::new(root.join("userData/rcfile.bash"));
        options.temp_root = Some(root.join("tmp"));
        options.env = build_shell_env(&env);
        options.cwd = root.clone();
        change(&mut options);
        let events: Arc<Mutex<Events>> = Arc::default();
        let sink = events.clone();
        let manager = SessionManager::new(
            options,
            Arc::new(move |_, event| {
                let mut events = sink.lock().unwrap();
                match event {
                    SessionEvent::Output { cell_id, data } => {
                        events
                            .output
                            .entry(cell_id)
                            .or_default()
                            .extend(&data.bytes);
                    }
                    SessionEvent::Status(status) => events.statuses.push(status),
                    SessionEvent::State { state, end } => {
                        events.states.push(state);
                        events.ends.extend(end);
                    }
                    SessionEvent::RunFailed { .. } => {}
                }
            }),
        );
        Self {
            root,
            manager,
            events,
        }
    }

    fn start(&mut self, cell: &str, source: &str) -> Receiver<RunResult> {
        self.manager.run(Path::new(RUNBOOK), cell, source).unwrap()
    }
    fn run(&mut self, cell: &str, source: &str) -> CellRunStatus {
        end_of(&self.start(cell, source)).unwrap()
    }
    fn state(&mut self, cell: &str, source: &str) -> (RunState, Option<i32>) {
        let status = self.run(cell, source);
        (status.state, status.exit_code)
    }
    fn cancel(&self, cell: &str) {
        self.manager.cancel(Path::new(RUNBOOK), cell);
    }
    fn input(&self, data: &str) {
        self.manager.send_input(Path::new(RUNBOOK), data.as_bytes());
    }
    fn output(&self, cell: &str) -> String {
        let events = self.events.lock().unwrap();
        String::from_utf8_lossy(events.output.get(cell).map_or(&[], Vec::as_slice))
            .replace("\r\n", "\n")
    }
    fn states(&self) -> Vec<SessionState> {
        self.events.lock().unwrap().states.clone()
    }
    fn ends(&self) -> Vec<SessionEnd> {
        self.events.lock().unwrap().ends.clone()
    }
    fn wait_output(&self, cell: &str, text: &str) {
        wait_for(|| self.output(cell).contains(text));
    }
    fn wait_running(&self, cell: &str) {
        wait_for(|| {
            let events = self.events.lock().unwrap();
            events
                .statuses
                .iter()
                .any(|s| s.cell_id == cell && s.state == RunState::Running)
        });
    }
    /// `cell:state`, in order.
    fn statuses(&self) -> Vec<String> {
        let events = self.events.lock().unwrap();
        events
            .statuses
            .iter()
            .map(|s| format!("{}:{:?}", s.cell_id, s.state))
            .collect()
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        self.manager.dispose();
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn end_of(run: &Receiver<RunResult>) -> RunResult {
    run.recv_timeout(Duration::from_secs(20))
        .expect("the run ends")
}

fn wait_for(condition: impl Fn() -> bool) {
    let start = Instant::now();
    while !condition() {
        assert!(start.elapsed() < Duration::from_secs(10), "timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn alive(pid: &str) -> bool {
    // A killed process nobody has waited for yet still has an entry.
    fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        !stat
            .rsplit(')')
            .next()
            .unwrap_or("")
            .trim()
            .starts_with('Z')
    })
}

use RunState::{Failed, Idle, Interrupted, Success};

#[test]
fn keeps_the_shells_state_between_runs() {
    let mut s = Setup::new();
    assert_eq!(s.state("c1", "echo hello"), (Success, Some(0)));
    assert_eq!(s.output("c1"), "hello\n");
    s.run("c2", "cd /tmp; export FOO=bar");
    s.run("c3", "pwd; echo $FOO");
    assert_eq!(s.output("c3"), "/tmp\nbar\n");
    assert_eq!(s.output("c2"), "");
}

#[test]
fn reports_exit_codes() {
    let mut s = Setup::new();
    assert_eq!(s.state("c1", "false"), (Failed, Some(1)));
    assert_eq!(s.state("c2", "(exit 42)"), (Failed, Some(42)));
    assert_eq!(s.state("c3", "kill -9 $$"), (Failed, Some(137)));
}

#[test]
fn runs_multi_line_scripts_and_shows_no_markers() {
    let mut s = Setup::new();
    s.run(
        "c1",
        "name=world\ncat <<EOF\nhello $name\n  indented\nEOF\necho done",
    );
    assert_eq!(s.output("c1"), "hello world\n  indented\ndone\n");
    s.run("c2", r"printf '\e[32mgreen\e[0m\n'");
    assert_eq!(s.output("c2"), "\u{1b}[32mgreen\u{1b}[0m\n");
    // Another program's sequence of the same kind doesn't stall the run.
    assert_eq!(s.state("c3", r"printf '\e]777;notify;hi\e\\'").0, Success);
    assert_eq!(s.state("c4", "echo next").0, Success);
}

#[test]
fn reports_states_and_times() {
    let mut s = Setup::new();
    let done = s.run("c1", "true");
    use SessionState::{Busy, Ready, Starting};
    wait_for(|| s.states().len() == 4);
    assert_eq!(s.states(), [Starting, Ready, Busy, Ready]);
    assert_eq!(s.statuses(), ["c1:Running", "c1:Success"]);
    assert!(done.ended_at >= done.started_at && done.started_at.is_some());
    assert_eq!(
        s.events.lock().unwrap().statuses[0].started_at,
        done.started_at
    );
}

#[test]
fn queues_runs_in_order_and_drops_cancelled_ones() {
    let mut s = Setup::new();
    let runs: Vec<_> = (1..=4)
        .map(|n| s.start(&format!("c{n}"), &format!("sleep 0.1; echo {n}")))
        .collect();
    s.cancel("c3");
    let ends: Vec<RunState> = runs.iter().map(|run| end_of(run).unwrap().state).collect();
    assert_eq!(ends, [Success, Success, Idle, Success]);
    let statuses = s.statuses();
    assert_eq!(
        statuses
            .iter()
            .filter(|s| !s.starts_with("c3"))
            .collect::<Vec<_>>(),
        [
            "c2:Queued",
            "c4:Queued",
            "c1:Running",
            "c1:Success",
            "c2:Running",
            "c2:Success",
            "c4:Running",
            "c4:Success"
        ]
    );
    assert_eq!(s.output("c3"), "");
    assert_eq!(s.output("c4"), "4\n");
}

#[test]
fn stops_sleeps_and_busy_loops_within_a_second() {
    let mut s = Setup::new();
    for (cell, source) in [("c1", "sleep 10"), ("c2", "while true; do :; done")] {
        let run = s.start(cell, source);
        s.wait_running(cell);
        let stopped = Instant::now();
        s.cancel(cell);
        assert_eq!(end_of(&run).unwrap().state, Interrupted);
        assert!(
            stopped.elapsed() < Duration::from_secs(1),
            "{:?}",
            stopped.elapsed()
        );
    }
    assert_eq!(s.state("c3", "echo next").0, Success);
    assert_eq!(s.output("c3"), "next\n");
}

#[test]
fn stops_a_run_stopped_as_soon_as_it_is_sent() {
    let mut s = Setup::new();
    let run = s.start("c1", "sleep 10");
    s.cancel("c1");
    let state = end_of(&run).unwrap().state;
    assert!(matches!(state, Interrupted | Idle), "{state:?}");
    let run = s.start("c2", "sleep 10");
    s.wait_running("c2");
    s.cancel("c2");
    assert_eq!(end_of(&run).unwrap().state, Interrupted);
    assert_eq!(s.state("c3", "true").0, Success);
}

#[test]
fn survives_ctrl_c_typed_while_the_run_is_ending() {
    let mut s = Setup::new();
    let run = s.start("c1", "echo go; sleep 10");
    let next = s.start("c2", "echo next");
    s.wait_output("c1", "go");
    let end = loop {
        s.input("\x03");
        if let Ok(end) = run.recv_timeout(Duration::from_millis(5)) {
            break end.unwrap();
        }
    };
    assert_eq!((end.state, end.exit_code), (Interrupted, Some(130)));
    assert_eq!(end_of(&next).unwrap().state, Success);
    assert_eq!(s.output("c2"), "next\n");
}

#[test]
fn sends_a_single_ctrl_c_for_a_stop_well_after_the_start() {
    let mut s = Setup::new();
    let run = s.start(
        "c1",
        "trap : INT\nsleep 1.2\necho armed\nsleep 1\nsleep 1\necho end",
    );
    s.wait_output("c1", "armed");
    s.cancel("c1");
    assert_eq!(end_of(&run).unwrap().state, Interrupted);
    assert_eq!(s.output("c1"), "armed\n^C\nend\n");
}

#[test]
fn traps_and_set_e_end_with_their_cell() {
    let mut s = Setup::new();
    s.run("c1", "trap 'echo caught' INT");
    s.run("c2", "trap -p INT");
    assert_eq!(s.output("c2"), "");
    assert_eq!(s.state("c3", "set -e").0, Success);
    assert_eq!(s.state("c4", "false"), (Failed, Some(1)));
    assert!(!s.states().contains(&SessionState::Dead));
    // Any exit after a stop counts as interrupted.
    let run = s.start(
        "c5",
        "trap 'stop=1' INT\nstop=\necho armed\nwhile [ -z \"$stop\" ]; do :; done\n(exit 3)",
    );
    s.wait_output("c5", "armed");
    s.cancel("c5");
    let end = end_of(&run).unwrap();
    assert_eq!((end.state, end.exit_code), (Interrupted, Some(3)));
}

#[test]
fn passes_input_to_the_running_cell_only() {
    let mut s = Setup::new();
    let run = s.start("c1", "echo ready; read -r line; echo \"got $line\"");
    s.wait_output("c1", "ready");
    s.input("hello\r");
    assert_eq!(end_of(&run).unwrap().state, Success);
    assert!(s.output("c1").contains("got hello"));

    // Unread input is never run, with or without Enter, nor is what is typed between runs.
    let pwned = s.root.join("pwned");
    let run = s.start("c2", "echo started; sleep 0.3");
    s.wait_output("c2", "started");
    s.input(&format!("touch '{}'\r", pwned.display()));
    s.input(&format!("touch '{}'", pwned.display()));
    assert_eq!(end_of(&run).unwrap().state, Success);
    s.input(&format!("touch '{}'\r", pwned.display()));
    s.run("c3", "echo next");
    assert_eq!(s.output("c3"), "next\n");
    assert!(!pwned.exists());
}

#[test]
fn never_echoes_a_password() {
    let mut s = Setup::new();
    let run = s.start(
        "c1",
        "python3 -c 'import getpass; print(len(getpass.getpass(\"Password: \")))'",
    );
    s.wait_output("c1", "Password: ");
    s.input("hunter2\r");
    assert_eq!(end_of(&run).unwrap().state, Success);
    assert!(
        s.output("c1").ends_with("Password: \n7\n"),
        "{}",
        s.output("c1")
    );
}

#[test]
fn applies_the_reported_size() {
    let mut s = Setup::new();
    s.manager
        .resize(Path::new(RUNBOOK), PtySize { cols: 80, rows: 24 });
    s.run("c1", "stty size");
    s.manager.resize(
        Path::new(RUNBOOK),
        PtySize {
            cols: 100,
            rows: 10,
        },
    );
    s.run("c2", "stty size");
    assert_eq!(
        (s.output("c1"), s.output("c2")),
        ("24 80\n".into(), "10 100\n".into())
    );
}

#[test]
fn runs_scripts_from_private_files() {
    let mut s = Setup::new();
    s.run("c1", "stat -c %a \"${BASH_SOURCE[0]}\"");
    assert_eq!(s.output("c1"), "600\n");
    let dirs: Vec<_> = fs::read_dir(s.root.join("tmp"))
        .unwrap()
        .flatten()
        .collect();
    assert_eq!(dirs.len(), 1);
    assert_eq!(
        dirs[0].metadata().unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(fs::read_dir(dirs[0].path()).unwrap().count(), 0);
}

#[test]
fn late_output_goes_to_the_last_run_cell() {
    let mut s = Setup::new();
    s.run("c1", "(sleep 0.2; echo late) &");
    s.wait_output("c1", "late\n");
}

#[test]
fn an_exit_ends_the_session_and_the_next_run_starts_one() {
    let mut s = Setup::new();
    let exiting = s.start("c1", "sleep 0.2; exit 3");
    let queued = s.start("c2", "echo never");
    let end = end_of(&exiting).unwrap();
    assert_eq!((end.state, end.exit_code), (Failed, Some(3)));
    assert_eq!(end_of(&queued).unwrap_err(), "Shell session ended");
    wait_for(|| s.ends() == [SessionEnd::Exited { exit_code: 3 }]);
    assert_eq!(s.states().last(), Some(&SessionState::Dead));
    let of_queued: Vec<String> = s
        .statuses()
        .into_iter()
        .filter(|status| status.starts_with("c2"))
        .collect();
    assert_eq!(of_queued, ["c2:Queued", "c2:Idle"]);
    assert_eq!(s.state("c3", "echo again").0, Success);
    assert_eq!(s.output("c3"), "again\n");
}

#[test]
fn a_shell_that_does_not_start_says_what_it_printed() {
    for (bashrc, printed) in [
        ("echo hello from bashrc\nsleep 60\n", "hello from bashrc"),
        ("echo bye\nexit 7\n", "bye"),
    ] {
        let mut s = Setup::with(|options| options.ready_timeout = Duration::from_millis(400));
        let file = s.root.join("home/.bashrc");
        fs::write(&file, bashrc).unwrap();
        let error = end_of(&s.start("c1", "true")).unwrap_err();
        assert!(error.contains("Shell didn't start"), "{error}");
        wait_for(|| s.ends().len() == 1);
        assert!(
            matches!(&s.ends()[0], SessionEnd::StartFailed { output } if output.contains(printed)),
            "{:?}",
            s.ends()
        );
        // Once it is fixed, the next run works.
        fs::write(&file, "").unwrap();
        assert_eq!(s.state("c2", "true").0, Success);
    }
}

#[test]
fn a_restart_interrupts_the_run_and_drops_the_queue() {
    let mut s = Setup::new();
    s.run("c1", "cd /tmp");
    let running = s.start("c2", "sleep 10");
    let queued = s.start("c3", "echo never");
    s.wait_running("c2");
    s.manager.restart(Path::new(RUNBOOK)).unwrap();
    assert_eq!(end_of(&running).unwrap().state, Interrupted);
    assert_eq!(end_of(&queued).unwrap().state, Idle);
    s.run("c4", "pwd");
    assert_eq!(s.output("c4"), format!("{}\n", s.root.display()));
    assert!(!s.states().contains(&SessionState::Dead));
    assert!(s.ends().is_empty());

    let running = s.start("c5", "sleep 10");
    s.wait_running("c5");
    s.manager.close(Path::new(RUNBOOK));
    assert_eq!(end_of(&running).unwrap().state, Interrupted);
    assert!(s.ends().is_empty());
}

#[test]
fn restart_and_close_end_the_running_commands_children() {
    let mut s = Setup::new();
    for n in [1, 2] {
        let file = s.root.join(format!("pids{n}"));
        let run = s.start(
            &format!("c{n}"),
            &format!("sh -c 'sleep 30 & echo $$ $! > pids{n}; wait'"),
        );
        let pids = || -> Vec<String> {
            let text = fs::read_to_string(&file).unwrap_or_default();
            text.split_whitespace().map(str::to_owned).collect()
        };
        wait_for(|| pids().len() == 2);
        assert!(pids().iter().all(|pid| alive(pid)));
        if n == 1 {
            s.manager.restart(Path::new(RUNBOOK)).unwrap();
        } else {
            s.manager.close(Path::new(RUNBOOK));
        }
        assert_eq!(end_of(&run).unwrap().state, Interrupted);
        wait_for(|| !pids().iter().any(|pid| alive(pid)));
    }
}

#[test]
fn sessions_follow_their_runbook() {
    let mut s = Setup::new();
    let (a, b, c) = (
        Path::new("/n/a.md"),
        Path::new("/n/b.md"),
        Path::new("/n/c.md"),
    );
    end_of(&s.manager.run(a, "a1", "cd /tmp").unwrap()).unwrap();
    end_of(&s.manager.run(b, "b1", "pwd").unwrap()).unwrap();
    s.manager.rename(a, c);
    end_of(&s.manager.run(c, "a2", "pwd").unwrap()).unwrap();
    assert_eq!(s.output("b1"), format!("{}\n", s.root.display()));
    assert_eq!(s.output("a2"), "/tmp\n");
    assert_eq!(
        s.states()
            .iter()
            .filter(|s| **s == SessionState::Starting)
            .count(),
        2
    );
}

#[test]
fn fails_without_hanging_and_tries_the_setup_again() {
    let mut s = Setup::with(|options| options.cwd = "/does/not/exist".into());
    assert!(end_of(&s.start("c1", "true")).is_err());
    assert!(end_of(&s.start("c2", "true")).is_err());

    // A file where the rcfile's folder should be makes writing the rcfile fail.
    let mut s = Setup::new();
    let blocked = s.root.join("userData");
    fs::write(&blocked, "").unwrap();
    assert!(s.manager.run(Path::new(RUNBOOK), "c1", "true").is_err());
    fs::remove_file(blocked).unwrap();
    assert_eq!(s.state("c2", "true").0, Success);
}

#[test]
fn dispose_removes_its_own_temp_folder_only() {
    let mut s = Setup::new();
    s.run("c1", "true");
    s.manager.dispose();
    assert!(s.root.join("tmp").exists());

    let mut own = Setup::with(|options| options.temp_root = None);
    own.run("c1", "dirname \"$(dirname \"${BASH_SOURCE[0]}\")\"");
    let dir = PathBuf::from(own.output("c1").trim());
    assert!(dir.to_string_lossy().contains("/runbook-") && dir.exists());
    own.manager.dispose();
    assert!(!dir.exists());
    assert!(own.manager.run(Path::new(RUNBOOK), "c2", "true").is_err());
}

#[test]
fn a_flood_of_output_arrives_whole() {
    let mut s = Setup::new();
    assert_eq!(s.state("c1", "seq 1 200000").0, Success);
    let output = s.output("c1");
    assert_eq!(output.lines().count(), 200_000);
    assert!(output.ends_with("\n200000\n"));
}
