//! The data the whole app shares: runbooks, their cells, and the state of runs and sessions.

use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellType {
    Markdown,
    Shell,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cell {
    /// Eight URL-safe characters; stable across saves for shell cells.
    pub id: String,
    pub kind: CellType,
    /// Raw text of the cell, no trailing newline.
    pub source: String,
    /// Shell cells only: the fence info string without the `{id=…}` attribute, e.g. `bash`,
    /// `sh`, `shell title=x`. New cells use `bash`.
    pub info: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineEnding {
    Lf,
    CrLf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Runbook {
    /// Absolute path to the .md file.
    pub path: PathBuf,
    /// From the frontmatter, or else the file's name.
    pub title: String,
    pub tags: Vec<String>,
    /// The original YAML text without the `---` lines, `None` if there is none.
    pub frontmatter_raw: Option<String>,
    /// Detected from the file; new files use LF.
    pub line_ending: LineEnding,
    pub cells: Vec<Cell>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunState {
    Idle,
    Queued,
    Running,
    Success,
    Failed,
    Interrupted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellRunStatus {
    pub cell_id: String,
    pub state: RunState,
    pub exit_code: Option<i32>,
    /// Epoch milliseconds.
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
}

impl CellRunStatus {
    pub fn new(cell_id: impl Into<String>, state: RunState) -> Self {
        Self {
            cell_id: cell_id.into(),
            state,
            exit_code: None,
            started_at: None,
            ended_at: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum SessionState {
    Starting,
    Ready,
    Busy,
    Dead,
}

/// Why a session became dead on its own, for the runbook's notice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionEnd {
    /// The first output, to help find the cause.
    StartFailed {
        output: String,
    },
    Exited {
        exit_code: i32,
    },
}

/// A runbook as listed in the sidebar, without its cells.
#[derive(Clone, Debug, PartialEq)]
pub struct RunbookSummary {
    pub path: PathBuf,
    pub title: String,
    pub tags: Vec<String>,
    /// Epoch milliseconds.
    pub mtime: i64,
    /// The first line of its prose; empty when it has nothing.
    pub preview: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub runbooks_dir: PathBuf,
    /// The AppImage looks for a newer release at launch.
    pub check_for_updates: bool,
}

/// Where an AppImage update stands, for the banner. `Idle` also covers no update, a failed
/// check, and the .deb, which never checks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateState {
    Idle,
    Available {
        version: String,
    },
    Downloading {
        version: String,
        percent: u8,
    },
    /// Installed when the app quits.
    Ready {
        version: String,
    },
    Failed {
        version: String,
        message: String,
    },
}

/// A runbook's file compared with what the app last read or wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskState {
    Same,
    /// By another editor, git or a cell.
    Changed,
    /// Moved away or deleted.
    Missing,
}

/// A search hit for the sidebar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchResult {
    pub path: PathBuf,
    pub title: String,
    /// One line around the first match, or the runbook's preview.
    pub snippet: String,
    /// The indexed words it matched, lowercase: `pipewire` for `pipew`.
    pub terms: Vec<String>,
}

/// Now, in epoch milliseconds.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as i64)
}

/// Eight random URL-safe characters, for cells, runs and sessions.
pub fn new_id() -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_-";
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).expect("the system has no source of randomness");
    bytes
        .iter()
        .map(|byte| ALPHABET[(byte & 63) as usize] as char)
        .collect()
}
