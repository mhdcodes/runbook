//! The edits the runbook view makes. Each says whether it changed anything.

use std::collections::HashSet;

use crate::format::create_cell;
use crate::types::{CellType, Runbook};

pub fn set_cell_source(runbook: &mut Runbook, cell_id: &str, source: &str) -> bool {
    match runbook.cells.iter_mut().find(|cell| cell.id == cell_id) {
        Some(cell) if cell.source != source => {
            cell.source = source.to_owned();
            true
        }
        _ => false,
    }
}

/// Inserts a new, empty cell at `index` (clamped to the list), and returns its ID.
pub fn insert_cell(runbook: &mut Runbook, kind: CellType, index: usize) -> String {
    let cell = create_cell(kind, "");
    let id = cell.id.clone();
    runbook.cells.insert(index.min(runbook.cells.len()), cell);
    id
}

pub fn delete_cell(runbook: &mut Runbook, cell_id: &str) -> bool {
    let before = runbook.cells.len();
    runbook.cells.retain(|cell| cell.id != cell_id);
    runbook.cells.len() != before
}

pub fn set_tags(runbook: &mut Runbook, text: &str) -> bool {
    let tags = parse_tags(text);
    let changed = tags != runbook.tags;
    runbook.tags = tags;
    changed
}

/// `audio, pipewire,, audio ` → `["audio", "pipewire"]`: trimmed, no empties, no repeats.
pub fn parse_tags(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    text.split(',')
        .map(str::trim)
        .filter(|tag| !tag.is_empty() && seen.insert(*tag))
        .map(str::to_owned)
        .collect()
}

/// Gives a runbook read again from its file the cell IDs it had in the window, wherever the
/// cells still match. Cells without an `{id=…}` in the file get new IDs on every read, and
/// output panes and run state are keyed by cell ID: an unchanged cell keeps its own. A cell
/// matches by its file ID, or else by type and source, in order.
pub fn keep_cell_ids(open: &Runbook, fresh: &mut Runbook) {
    let is_open = |id: &str| open.cells.iter().any(|cell| cell.id == id);
    // IDs the file has itself: they stay, so no other cell may take them.
    let mut taken: HashSet<String> = fresh
        .cells
        .iter()
        .map(|cell| cell.id.clone())
        .filter(|id| is_open(id))
        .collect();
    for cell in fresh.cells.iter_mut().filter(|cell| !is_open(&cell.id)) {
        let same = open.cells.iter().find(|old| {
            old.kind == cell.kind && old.source == cell.source && !taken.contains(&old.id)
        });
        if let Some(same) = same {
            taken.insert(same.id.clone());
            cell.id = same.id.clone();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Cell, LineEnding};

    fn cell(id: &str, kind: CellType, source: &str) -> Cell {
        Cell {
            id: id.into(),
            kind,
            source: source.into(),
            info: None,
        }
    }
    fn runbook(cells: Vec<Cell>) -> Runbook {
        Runbook {
            path: "/n/a.md".into(),
            title: "A".into(),
            tags: vec![],
            frontmatter_raw: None,
            line_ending: LineEnding::Lf,
            cells,
        }
    }
    fn sample() -> Runbook {
        runbook(vec![
            cell("m1", CellType::Markdown, "Hello"),
            cell("s1", CellType::Shell, "echo hi"),
        ])
    }
    fn ids(runbook: &Runbook) -> Vec<&str> {
        runbook.cells.iter().map(|cell| cell.id.as_str()).collect()
    }

    #[test]
    fn change_one_cell() {
        let mut runbook = sample();
        assert!(set_cell_source(&mut runbook, "s1", "echo bye"));
        assert!(!set_cell_source(&mut runbook, "s1", "echo bye"));
        assert_eq!(runbook.cells[0].source, "Hello");
        assert_eq!(runbook.cells[1].source, "echo bye");
    }

    #[test]
    fn insert_and_delete_cells() {
        let mut runbook = sample();
        let id = insert_cell(&mut runbook, CellType::Shell, 1);
        assert_eq!(ids(&runbook), ["m1", &id, "s1"]);
        assert_eq!(runbook.cells[1].info.as_deref(), Some("bash"));
        let last = insert_cell(&mut runbook, CellType::Markdown, 99);
        assert_eq!(runbook.cells.last().unwrap().id, last);
        assert!(delete_cell(&mut runbook, "m1"));
        assert_eq!(ids(&runbook), [&id, "s1", &last]);
    }

    #[test]
    fn set_tags_from_comma_separated_text() {
        assert_eq!(
            parse_tags(" audio, pipewire,,audio ,"),
            ["audio", "pipewire"]
        );
        let mut runbook = sample();
        assert!(!set_tags(&mut runbook, " , "));
        assert!(set_tags(&mut runbook, "x, y"));
        assert_eq!(runbook.tags, ["x", "y"]);
    }

    #[test]
    fn a_runbook_read_again_keeps_the_ids_of_cells_that_match() {
        let mut fresh = runbook(vec![
            cell("new1", CellType::Markdown, "Hello"), // unchanged: keeps m1
            cell("s1", CellType::Shell, "echo changed"), // the file's ID stays
            cell("new2", CellType::Shell, "echo hi"),  // s1 is taken
        ]);
        keep_cell_ids(&sample(), &mut fresh);
        assert_eq!(ids(&fresh), ["m1", "s1", "new2"]);
    }
}
