//! The status row in a shell cell, between its command and its output, e.g. ✓ "exit 0"
//! "· 1.2s".

use crate::types::{CellRunStatus, RunState};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusIcon {
    Spinner,
    Ok,
    Bad,
    Wait,
    Halt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Ok,
    Bad,
    Run,
    Idle,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusLine {
    pub icon: StatusIcon,
    /// "exit 0", "running…", "queued", "interrupted".
    pub text: String,
    /// The duration, shown fainter: "· 1.2s".
    pub detail: Option<String>,
    pub tone: Tone,
    /// What the user can do next, shown on the right.
    pub hint: Option<&'static str>,
}

pub fn status_line(status: &CellRunStatus) -> Option<StatusLine> {
    let line = |icon, text: &str, tone, hint| StatusLine {
        icon,
        text: text.into(),
        detail: None,
        tone,
        hint,
    };
    let exit = |icon, tone| StatusLine {
        icon,
        text: status
            .exit_code
            .map_or("exit ?".into(), |code| format!("exit {code}")),
        detail: status
            .started_at
            .zip(status.ended_at)
            .map(|(start, end)| format!("· {}", format_duration(end - start))),
        tone,
        hint: None,
    };
    Some(match status.state {
        RunState::Idle => return None,
        RunState::Queued => line(
            StatusIcon::Wait,
            "queued",
            Tone::Idle,
            Some("Runs when the command above ends."),
        ),
        RunState::Running => line(
            StatusIcon::Spinner,
            "running…",
            Tone::Run,
            Some("Click the output to type. Ctrl+. stops."),
        ),
        RunState::Interrupted => line(StatusIcon::Halt, "interrupted", Tone::Idle, None),
        RunState::Success => exit(StatusIcon::Ok, Tone::Ok),
        RunState::Failed => exit(StatusIcon::Bad, Tone::Bad),
    })
}

/// 0.3s, 1.2s, 59.9s, then 1m 5s.
pub fn format_duration(ms: i64) -> String {
    let tenths = (ms.max(0) + 50) / 100;
    if tenths < 600 {
        return format!("{}.{}s", tenths / 10, tenths % 10);
    }
    let seconds = (ms + 500) / 1000;
    format!("{}m {}s", seconds / 60, seconds % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(state: RunState, exit_code: Option<i32>, times: Option<(i64, i64)>) -> StatusLine {
        let mut status = CellRunStatus::new("c1", state);
        status.exit_code = exit_code;
        status.started_at = times.map(|(start, _)| start);
        status.ended_at = times.map(|(_, end)| end);
        status_line(&status).unwrap()
    }

    #[test]
    fn describes_each_state() {
        let line = status(RunState::Running, None, None);
        assert_eq!((line.icon, line.tone), (StatusIcon::Spinner, Tone::Run));
        assert_eq!(line.hint, Some("Click the output to type. Ctrl+. stops."));

        let line = status(RunState::Success, Some(0), Some((0, 1200)));
        assert_eq!(
            (line.text.as_str(), line.detail.as_deref()),
            ("exit 0", Some("· 1.2s"))
        );
        let line = status(RunState::Failed, Some(2), Some((0, 300)));
        assert_eq!(
            (line.text.as_str(), line.detail.as_deref()),
            ("exit 2", Some("· 0.3s"))
        );
        assert_eq!(line.icon, StatusIcon::Bad);
        // A run that never started has no duration.
        assert_eq!(status(RunState::Failed, Some(1), None).detail, None);

        let line = status(RunState::Queued, None, None);
        assert_eq!(line.hint, Some("Runs when the command above ends."));
        let line = status(RunState::Interrupted, Some(130), Some((0, 2000)));
        assert_eq!((line.text.as_str(), line.detail), ("interrupted", None));
        assert_eq!(status_line(&CellRunStatus::new("c1", RunState::Idle)), None);
    }

    #[test]
    fn formats_durations() {
        for (ms, text) in [
            (0, "0.0s"),
            (49, "0.0s"),
            (1250, "1.3s"),
            (59_949, "59.9s"),
            (59_950, "1m 0s"),
            (65_000, "1m 5s"),
            (-5, "0.0s"),
        ] {
            assert_eq!(format_duration(ms), text);
        }
    }
}
