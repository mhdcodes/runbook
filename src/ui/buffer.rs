//! A text being edited: its caret and selection, its history, and the editing commands that
//! don't depend on how it is laid out.

use std::ops::Range;
use std::time::{Duration, Instant};

use unicode_segmentation::UnicodeSegmentation;

use super::markdown::{Container, ContainerKind, containers_at};
use super::text::{next_boundary, previous_boundary};

/// Typing or deleting without a longer pause is undone in one go.
const GROUP_DELAY: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditKind {
    Type,
    Delete,
    Other,
}

#[derive(Clone, Debug)]
struct Change {
    /// Where the old text was, and where the new text is.
    old: usize,
    new: usize,
    removed: String,
    inserted: String,
}

type Selection = (usize, usize);

#[derive(Clone, Debug)]
struct Step {
    /// Each a set of changes made at once.
    parts: Vec<Vec<Change>>,
    before: Selection,
    after: Selection,
    kind: EditKind,
    at: Instant,
}

#[derive(Clone, Debug)]
pub struct Buffer {
    text: String,
    /// Where the selection started, and where the caret is.
    pub anchor: usize,
    pub head: usize,
    undo: Vec<Step>,
    redo: Vec<Step>,
    /// Earlier selections, for undoing a selection.
    selections: Vec<Selection>,
    undone_selections: Vec<Selection>,
    /// Counts the changes to the text.
    pub version: u64,
}

impl Buffer {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            anchor: 0,
            head: 0,
            undo: Vec::new(),
            redo: Vec::new(),
            selections: Vec::new(),
            undone_selections: Vec::new(),
            version: 0,
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn selection(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }

    pub fn selected(&self) -> &str {
        &self.text[self.selection()]
    }

    pub fn select(&mut self, anchor: usize, head: usize) {
        if (anchor, head) != (self.anchor, self.head) {
            self.selections.push((self.anchor, self.head));
            self.undone_selections.clear();
            (self.anchor, self.head) = (anchor, head);
        }
        // The next typing is a step of its own.
        if let Some(step) = self.undo.last_mut()
            && step.after != (anchor, head)
        {
            step.kind = EditKind::Other;
        }
    }

    /// Moves the caret, keeping the selection's start with `extend`.
    pub fn move_to(&mut self, head: usize, extend: bool) {
        self.select(if extend { self.anchor } else { head }, head);
    }

    pub fn select_all(&mut self) {
        self.select(0, self.text.len());
    }

    /// Replaces ranges of the text, given in order and not overlapping, as one change.
    pub fn edit(
        &mut self,
        edits: Vec<(Range<usize>, String)>,
        selection: Selection,
        kind: EditKind,
    ) {
        let mut shift = 0isize;
        let changes: Vec<_> = edits
            .into_iter()
            .filter(|(range, inserted)| self.text[range.clone()] != **inserted)
            .map(|(range, inserted)| {
                let new = range.start.saturating_add_signed(shift);
                shift += inserted.len() as isize - range.len() as isize;
                Change {
                    old: range.start,
                    new,
                    removed: self.text[range].to_owned(),
                    inserted,
                }
            })
            .collect();
        let before = (self.anchor, self.head);
        (self.anchor, self.head) = selection;
        if changes.is_empty() {
            return;
        }
        self.apply(&changes);
        self.redo.clear();
        self.selections.clear();
        let now = Instant::now();
        match self.undo.last_mut() {
            Some(step)
                if step.kind == kind
                    && kind != EditKind::Other
                    && step.after == before
                    && before.0 == before.1
                    && now - step.at < GROUP_DELAY =>
            {
                step.parts.push(changes);
                step.after = selection;
                step.at = now;
            }
            _ => self.undo.push(Step {
                parts: vec![changes],
                before,
                after: selection,
                kind,
                at: now,
            }),
        }
    }

    fn apply(&mut self, changes: &[Change]) {
        for change in changes.iter().rev() {
            self.text.replace_range(
                change.old..change.old + change.removed.len(),
                &change.inserted,
            );
        }
        self.version += 1;
    }

    pub fn undo(&mut self) {
        let Some(step) = self.undo.pop() else { return };
        for changes in step.parts.iter().rev() {
            for change in changes.iter().rev() {
                self.text.replace_range(
                    change.new..change.new + change.inserted.len(),
                    &change.removed,
                );
            }
        }
        self.version += 1;
        (self.anchor, self.head) = step.before;
        self.redo.push(step);
    }

    pub fn redo(&mut self) {
        let Some(step) = self.redo.pop() else { return };
        for changes in &step.parts {
            self.apply(changes);
        }
        (self.anchor, self.head) = step.after;
        self.undo.push(step);
    }

    /// Back to the selection before the last move, or the last edit when there is none.
    pub fn undo_selection(&mut self) {
        match self.selections.pop() {
            Some((anchor, head)) => {
                self.undone_selections.push((self.anchor, self.head));
                (self.anchor, self.head) = (anchor, head);
            }
            None => self.undo(),
        }
    }

    pub fn redo_selection(&mut self) {
        match self.undone_selections.pop() {
            Some((anchor, head)) => {
                self.selections.push((self.anchor, self.head));
                (self.anchor, self.head) = (anchor, head);
            }
            None => self.redo(),
        }
    }

    /// Puts `text` in place of the selection, with the caret after it.
    pub fn insert(&mut self, text: &str, kind: EditKind) {
        let range = self.selection();
        let caret = range.start + text.len();
        self.edit(vec![(range, text.to_owned())], (caret, caret), kind);
    }

    /// Moves the selected text to a place outside it, as one change, and keeps it selected.
    pub fn move_selected(&mut self, to: usize) {
        let from = self.selection();
        let text = self.selected().to_owned();
        let len = text.len();
        let gone = (from.clone(), String::new());
        let (edits, start) = if to < from.start {
            (vec![(to..to, text), gone], to)
        } else {
            (vec![gone, (to..to, text)], to - len)
        };
        self.edit(edits, (start, start + len), EditKind::Other);
    }

    pub fn delete(&mut self, range: Range<usize>) {
        let caret = range.start;
        self.edit(
            vec![(range, String::new())],
            (caret, caret),
            EditKind::Delete,
        );
    }

    pub fn line_start(&self, at: usize) -> usize {
        self.text[..at].rfind('\n').map_or(0, |newline| newline + 1)
    }

    pub fn line_end(&self, at: usize) -> usize {
        self.text[at..]
            .find('\n')
            .map_or(self.text.len(), |newline| at + newline)
    }

    /// The whole lines the selection is on, without the last one's newline. A selection that
    /// ends just at a line's start doesn't include that line.
    fn lines(&self) -> Range<usize> {
        let selection = self.selection();
        let mut end = selection.end;
        if !selection.is_empty() && end == self.line_start(end) {
            end -= 1;
        }
        self.line_start(selection.start)..self.line_end(end)
    }

    /// The start of the next word or the like in a direction, as Ctrl+arrow moves.
    pub fn group_boundary(&self, from: usize, forward: bool) -> usize {
        let mut kind = None;
        let mut at = from;
        let step = |grapheme: &str, at: &mut usize, kind: &mut Option<CharKind>| {
            let next = CharKind::of(grapheme);
            if kind.is_none_or(|kind| kind == CharKind::Space) {
                *kind = Some(next);
            }
            if *kind != Some(next) {
                return false;
            }
            *at = if forward {
                *at + grapheme.len()
            } else {
                *at - grapheme.len()
            };
            true
        };
        if forward {
            for grapheme in self.text[from..].graphemes(true) {
                if !step(grapheme, &mut at, &mut kind) {
                    break;
                }
            }
        } else {
            for grapheme in self.text[..from].graphemes(true).rev() {
                if !step(grapheme, &mut at, &mut kind) {
                    break;
                }
            }
        }
        at
    }

    /// The word, the spaces or the symbols around a place, for a double click.
    pub fn group_at(&self, at: usize) -> Range<usize> {
        let line = self.line_start(at)..self.line_end(at);
        let after = self.text[at..line.end].graphemes(true).next();
        let before = self.text[line.start..at].graphemes(true).next_back();
        let Some(kind) = (match (before, after) {
            (Some(before), Some(after)) if CharKind::of(after) != CharKind::Word => {
                let before = CharKind::of(before);
                Some(if before == CharKind::Word {
                    before
                } else {
                    CharKind::of(after)
                })
            }
            (_, Some(after)) => Some(CharKind::of(after)),
            (Some(before), None) => Some(CharKind::of(before)),
            (None, None) => None,
        }) else {
            return at..at;
        };
        let same = |grapheme: &&str| CharKind::of(grapheme) == kind;
        let back: usize = self.text[line.start..at]
            .graphemes(true)
            .rev()
            .take_while(same)
            .map(str::len)
            .sum();
        let on: usize = self.text[at..line.end]
            .graphemes(true)
            .take_while(same)
            .map(str::len)
            .sum();
        at - back..at + on
    }

    pub fn delete_backward(&mut self, by_group: bool) {
        let selection = self.selection();
        if !selection.is_empty() {
            return self.delete(selection);
        }
        let at = self.head;
        let start = self.line_start(at);
        let before = &self.text[start..at];
        let from = if by_group && at > start {
            self.group_boundary(at, false).max(start)
        } else if before.ends_with(' ') && before.trim_matches([' ', '\t']).is_empty() {
            // In the indentation, back to the last multiple of two.
            let column: usize = before.chars().map(|c| if c == '\t' { 4 } else { 1 }).sum();
            let spaces = before.len() - before.trim_end_matches(' ').len();
            at - (if column.is_multiple_of(2) { 2 } else { 1 }).min(spaces)
        } else {
            previous_boundary(&self.text, at)
        };
        self.delete(from..at);
    }

    pub fn delete_forward(&mut self, by_group: bool) {
        let selection = self.selection();
        if !selection.is_empty() {
            return self.delete(selection);
        }
        let (at, end) = (self.head, self.line_end(self.head));
        let to = if by_group && at < end {
            self.group_boundary(at, true).min(end)
        } else {
            next_boundary(&self.text, at)
        };
        self.delete(at..to);
    }

    /// Enter: the new line starts with the old one's indentation.
    pub fn new_line(&mut self) {
        let selection = self.selection();
        let start = self.line_start(selection.start);
        let line = &self.text[start..self.line_end(selection.start)];
        let indent = line[..line.len() - line.trim_start_matches([' ', '\t']).len()].to_owned();
        let between = selection.is_empty()
            && matches!(
                (
                    self.text[..selection.start].chars().next_back(),
                    self.text[selection.end..].chars().next()
                ),
                (Some('('), Some(')')) | (Some('['), Some(']')) | (Some('{'), Some('}'))
            );
        let from = if self.text[start..selection.start].trim().is_empty() {
            start
        } else {
            selection.start
        };
        let line_end = self.line_end(selection.end);
        let rest = &self.text[selection.end..line_end];
        let to = selection.end + rest.len() - rest.trim_start().len();
        let mut inserted = format!("\n{indent}");
        let caret = from + inserted.len();
        if between {
            inserted.push('\n');
            inserted.push_str(&indent);
        }
        self.edit(vec![(from..to, inserted)], (caret, caret), EditKind::Other);
    }

    /// Ctrl+Enter: an empty line below, whatever the caret is in the middle of.
    pub fn insert_blank_line(&mut self) {
        let end = self.line_end(self.selection().end);
        let start = self.line_start(end);
        let line = &self.text[start..end];
        let indent = &line[..line.len() - line.trim_start_matches([' ', '\t']).len()];
        let inserted = format!("\n{indent}");
        let caret = end + inserted.len();
        self.edit(vec![(end..end, inserted)], (caret, caret), EditKind::Other);
    }

    pub fn move_lines(&mut self, down: bool) {
        let lines = self.lines();
        let block = self.text[lines.clone()].to_owned();
        let (edits, shift) = if down {
            if lines.end == self.text.len() {
                return;
            }
            let next = lines.end + 1..self.line_end(lines.end + 1);
            let moved = self.text[next.clone()].to_owned();
            let shift = moved.len() as isize + 1;
            (
                vec![(lines.start..next.end, format!("{moved}\n{block}"))],
                shift,
            )
        } else {
            if lines.start == 0 {
                return;
            }
            let previous = self.line_start(lines.start - 1)..lines.start - 1;
            let moved = self.text[previous.clone()].to_owned();
            let shift = -(moved.len() as isize + 1);
            (
                vec![(previous.start..lines.end, format!("{block}\n{moved}"))],
                shift,
            )
        };
        let moved = |at: usize| at.saturating_add_signed(shift);
        self.edit(
            edits,
            (moved(self.anchor), moved(self.head)),
            EditKind::Other,
        );
    }

    pub fn copy_lines(&mut self, down: bool) {
        let lines = self.lines();
        let block = self.text[lines.clone()].to_owned();
        let shift = if down { block.len() + 1 } else { 0 };
        self.edit(
            vec![(lines.end..lines.end, format!("\n{block}"))],
            (self.anchor + shift, self.head + shift),
            EditKind::Other,
        );
    }

    pub fn delete_lines(&mut self) {
        let lines = self.lines();
        let range = if lines.end < self.text.len() {
            lines.start..lines.end + 1
        } else {
            lines.start.saturating_sub(1)..lines.end
        };
        // The caret keeps its column on the line that takes the place.
        let column = self.head - self.line_start(self.head);
        let start = lines.start.min(self.text.len() - range.len());
        self.edit(
            vec![(range, String::new())],
            (start, start),
            EditKind::Other,
        );
        let start = self.line_start(start);
        let mut caret = (start + column).min(self.line_end(start));
        while !self.text.is_char_boundary(caret) {
            caret -= 1;
        }
        (self.anchor, self.head) = (caret, caret);
        if let Some(step) = self.undo.last_mut() {
            step.after = (caret, caret);
        }
    }

    pub fn select_line(&mut self) {
        let lines = self.lines();
        self.select(lines.start, (lines.end + 1).min(self.text.len()));
    }

    /// Ctrl+I: the word, then the line, then everything.
    pub fn select_more(&mut self) {
        let selection = self.selection();
        let word = self.group_at(self.head);
        let wider = [word, self.lines(), 0..self.text.len()]
            .into_iter()
            .find(|range| {
                range.start <= selection.start && range.end >= selection.end && *range != selection
            });
        if let Some(range) = wider {
            self.select(range.start, range.end);
        }
    }

    /// Two spaces more, or fewer, in front of every line of the selection.
    pub fn indent(&mut self, more: bool) {
        let lines = self.lines();
        let mut edits = Vec::new();
        let mut start = lines.start;
        for line in self.text[lines].split('\n') {
            if more {
                if !line.is_empty() {
                    edits.push((start..start, "  ".to_owned()));
                }
            } else {
                let removed = if line.starts_with('\t') {
                    1
                } else {
                    line.bytes()
                        .take(2)
                        .take_while(|byte| *byte == b' ')
                        .count()
                };
                if removed > 0 {
                    edits.push((start..start + removed, String::new()));
                }
            }
            start += line.len() + 1;
        }
        self.edit_around(edits);
    }

    /// Makes edits the selection isn't about: its ends stay at the text they were at.
    fn edit_around(&mut self, edits: Vec<(Range<usize>, String)>) {
        let mapped = |at: usize| {
            let mut now = at;
            for (range, inserted) in &edits {
                if range.start > at {
                    break;
                }
                now = now + inserted.len() - (range.end.min(at) - range.start);
            }
            now
        };
        let selection = (mapped(self.anchor), mapped(self.head));
        self.edit(edits, selection, EditKind::Other);
    }

    /// Comments the selected lines out with `mark`, or back in when all of them are.
    pub fn toggle_line_comment(&mut self, mark: &str) {
        let lines = self.lines();
        let mut starts = Vec::new();
        let mut start = lines.start;
        for line in self.text[lines].split('\n') {
            if !line.trim().is_empty() {
                starts.push((start, line.len() - line.trim_start().len()));
            }
            start += line.len() + 1;
        }
        let commented = !starts.is_empty()
            && starts
                .iter()
                .all(|(start, indent)| self.text[start + indent..].starts_with(mark));
        let edits = if commented {
            starts
                .iter()
                .map(|(start, indent)| {
                    let from = start + indent;
                    let mut to = from + mark.len();
                    if self.text[to..].starts_with(' ') {
                        to += 1;
                    }
                    (from..to, String::new())
                })
                .collect()
        } else {
            let column = starts.iter().map(|(_, indent)| *indent).min().unwrap_or(0);
            starts
                .iter()
                .map(|(start, _)| (start + column..start + column, format!("{mark} ")))
                .collect()
        };
        self.edit_around(edits);
    }

    /// Wraps the selected lines (or just the selection) in `<!-- -->`, or takes it off.
    pub fn toggle_block_comment(&mut self, whole_lines: bool) {
        const OPEN: &str = "<!--";
        const CLOSE: &str = "-->";
        let range = if whole_lines {
            self.lines()
        } else {
            self.selection()
        };
        let text = &self.text[range.clone()];
        let from = range.start + text.len() - text.trim_start().len();
        let to = (range.start + text.trim_end().len()).max(from);
        let inner = &self.text[from..to];
        let edits = if inner.len() >= OPEN.len() + CLOSE.len()
            && inner.starts_with(OPEN)
            && inner.ends_with(CLOSE)
        {
            let open = OPEN.len() + usize::from(inner[OPEN.len()..].starts_with(' '));
            let body = &inner[open.min(inner.len() - CLOSE.len())..inner.len() - CLOSE.len()];
            let close = CLOSE.len() + usize::from(body.ends_with(' '));
            vec![
                (from..from + open, String::new()),
                (to - close..to, String::new()),
            ]
        } else {
            vec![
                (from..from, format!("{OPEN} ")),
                (to..to, format!(" {CLOSE}")),
            ]
        };
        self.edit_around(edits);
    }

    /// The other bracket of the pair next to the caret.
    pub fn matching_bracket(&self) -> Option<usize> {
        const PAIRS: [(char, char); 3] = [('(', ')'), ('[', ']'), ('{', '}')];
        let before = self.text[..self.head]
            .chars()
            .next_back()
            .map(|c| (self.head - c.len_utf8(), c));
        let after = self.text[self.head..]
            .chars()
            .next()
            .map(|c| (self.head, c));
        for (at, bracket) in before.into_iter().chain(after) {
            for (open, close) in PAIRS {
                let mut depth = 0usize;
                if bracket == open {
                    for (offset, c) in self.text[at..].char_indices() {
                        if c == open {
                            depth += 1;
                        } else if c == close {
                            depth -= 1;
                            if depth == 0 {
                                return Some(at + offset + 1);
                            }
                        }
                    }
                } else if bracket == close {
                    for (offset, c) in self.text[..=at].char_indices().rev() {
                        if c == close {
                            depth += 1;
                        } else if c == open {
                            depth -= 1;
                            if depth == 0 {
                                return Some(offset);
                            }
                        }
                    }
                }
            }
        }
        None
    }

    pub fn paste_lines(&mut self, text: &str) {
        // A line copied without a selection goes back in above the current line.
        let start = self.line_start(self.head);
        let caret = self.head + text.len();
        self.edit(
            vec![(start..start, text.to_owned())],
            (caret, caret),
            EditKind::Other,
        );
    }

    /// Enter in a list or a quote: goes on with its marker, or ends it on an empty line.
    /// False outside them, where Enter does what it always does.
    pub fn continue_markup(&mut self) -> bool {
        if !self.selection().is_empty() {
            return false;
        }
        let at = self.head;
        let start = self.line_start(at);
        let line = self.text[start..self.line_end(at)].to_owned();
        let column = at - start;
        let containers = containers_at(&self.text, at);
        let mut context = self.markers(&containers);
        while context.last().is_some_and(|marker| marker.from > column) {
            context.pop();
        }
        let Some(inner) = context.last() else {
            return false;
        };
        if inner.to - inner.after.len() > column {
            return false;
        }
        let empty = line
            .get(inner.to..)
            .is_none_or(|rest| rest.trim().is_empty());
        if inner.is_item() && empty {
            let whole = line.get(..inner.to).unwrap_or(&line);
            if inner.container.range.start < start && !only(whole, " \t>") {
                return false;
            }
            let items = &inner.container.items;
            let ends_list = items
                .first()
                .is_some_and(|first| self.trimmed_end(first) >= at)
                || items
                    .get(1)
                    .is_some_and(|second| self.trimmed_end(second) < at)
                || (start > 0 && only(&self.text[self.line_start(start - 1)..start - 1], " \t>"))
                || items.len() < 2;
            if !ends_list {
                // The second item of a tight list: a blank line above makes it a loose one.
                let blank = blank_line(&context, &line);
                let caret = at + blank.len() + 1;
                self.edit(
                    vec![(start..start, format!("{blank}\n"))],
                    (caret, caret),
                    EditKind::Other,
                );
                return true;
            }
            let next = context.len().checked_sub(2).map(|at| &context[at]);
            let (from, inserted) = match next {
                // Back to the list around this one, with an item of its own.
                Some(next) if next.is_item() => (start + next.from, next.marker(1)),
                Some(next) => (start + next.to, String::new()),
                None => (start, String::new()),
            };
            let caret = from + inserted.len();
            let mut edits = vec![(from..at, inserted)];
            if inner.container.kind == ContainerKind::Numbered {
                self.renumber(inner.container, -2, &mut edits);
            }
            if let Some(next) = next.filter(|next| next.container.kind == ContainerKind::Numbered) {
                self.renumber(next.container, 0, &mut edits);
            }
            self.edit_in_order(edits, caret);
            return true;
        }
        if inner.container.kind == ContainerKind::Quote && empty && start > 0 {
            let previous_start = self.line_start(start - 1);
            let previous = &self.text[previous_start..start - 1];
            let trimmed = previous.trim_end();
            if trimmed.ends_with('>') && trimmed.len() - 1 == inner.from {
                // Two empty quoted lines in a row end the quote.
                let caret = previous_start + inner.from + 1 + inner.from;
                self.edit(
                    vec![
                        (previous_start + inner.from..start - 1, String::new()),
                        (start + inner.from..start + line.len(), String::new()),
                    ],
                    (caret, caret),
                    EditKind::Other,
                );
                return true;
            }
        }
        let mut edits = Vec::new();
        if inner.container.kind == ContainerKind::Numbered {
            self.renumber(inner.container, 0, &mut edits);
        }
        let continued = inner.is_item() && inner.container.range.start < start;
        let lead = line.len()
            - line
                .trim_start_matches(|c: char| c.is_whitespace() || "0123456789.)-+*>".contains(c))
                .len();
        let mut inserted = String::new();
        if !continued || lead >= inner.to {
            for (level, marker) in context.iter().enumerate() {
                let last = level + 1 == context.len();
                let part = if last && !continued {
                    marker.marker(1)
                } else if last {
                    marker.blank(None, true)
                } else {
                    let width = context[level + 1].from.saturating_sub(inserted.len());
                    marker.blank(Some(width), true)
                };
                inserted.push_str(&part);
            }
        }
        if self.is_loose(inner.container) {
            inserted = format!("{}\n{inserted}", blank_line(&context, &line));
        }
        let from = start + line[..column].trim_end().len();
        let caret = from + inserted.len() + 1;
        edits.push((from..at, format!("\n{inserted}")));
        self.edit_in_order(edits, caret);
        true
    }

    /// Backspace just after a list's or a quote's marker: takes the marker away first.
    pub fn delete_markup(&mut self) -> bool {
        if !self.selection().is_empty() {
            return false;
        }
        let at = self.head;
        let start = self.line_start(at);
        let line = self.text[start..self.line_end(at)].to_owned();
        let column = at - start;
        let containers = containers_at(&self.text, at);
        let context = self.markers(&containers);
        let Some(inner) = context.last() else {
            return false;
        };
        let end = inner.to - inner.after.len() + usize::from(!inner.after.is_empty());
        if column > end
            && line
                .get(end..column)
                .is_some_and(|between| between.trim().is_empty())
        {
            self.delete(start + end..at);
            return true;
        }
        let whole = line.get(..inner.to).unwrap_or(&line);
        let own_line = inner.is_item() && start <= inner.container.range.start;
        if column != end || !(own_line || only(whole, " \t>")) {
            return false;
        }
        let from = start + inner.from;
        let marked = line
            .get(inner.from..inner.to)
            .is_some_and(|text| !text.trim().is_empty());
        if inner.is_item() && inner.container.item > 0 && marked {
            // Spaces in its place, so the line goes on with the item before.
            let caret = from + (inner.to - inner.from);
            self.edit(
                vec![(from..start + inner.to, " ".repeat(inner.to - inner.from))],
                (caret, caret),
                EditKind::Delete,
            );
            return true;
        }
        if from < at {
            self.delete(from..at);
            return true;
        }
        false
    }

    fn edit_in_order(&mut self, mut edits: Vec<(Range<usize>, String)>, caret: usize) {
        edits.sort_by_key(|(range, _)| range.start);
        self.edit(edits, (caret, caret), EditKind::Other);
    }

    fn trimmed_end(&self, range: &Range<usize>) -> usize {
        // To the end of its last line, spaces and all: a marker with nothing after it counts.
        self.line_end(range.start + self.text[range.clone()].trim_end().len())
    }

    fn markers<'a>(&self, containers: &'a [Container]) -> Vec<Marker<'a>> {
        containers
            .iter()
            .filter_map(|container| {
                let start = container.range.start;
                let from = start - self.line_start(start);
                let text = &self.text[start..self.line_end(start)];
                let digits = text.bytes().take_while(u8::is_ascii_digit).count();
                let mut kind = text[digits..].chars().next()?.to_string();
                let mut end = digits + 1;
                let rest = &text[end..];
                let task = rest.trim_start_matches(' ');
                let gap = rest.len() - task.len();
                // A task's box is part of the marker, and the next one is unchecked.
                if container.kind == ContainerKind::Bullet
                    && (1..=4).contains(&gap)
                    && ["[ ] ", "[x] ", "[X] "]
                        .iter()
                        .any(|task_box| task.starts_with(task_box))
                {
                    kind.push_str(&rest[..gap]);
                    kind.push_str("[ ]");
                    end += gap + 3;
                }
                let spaces = text[end..].bytes().take_while(|byte| *byte == b' ').count();
                let after = match container.kind {
                    ContainerKind::Quote => spaces.min(1),
                    ContainerKind::Bullet if spaces > 4 => spaces - 4,
                    ContainerKind::Numbered if spaces >= 4 => spaces - 4,
                    _ => spaces,
                };
                Some(Marker {
                    container,
                    from,
                    to: from + end + after,
                    number: text[..digits].parse().ok(),
                    kind,
                    after: " ".repeat(after),
                })
            })
            .collect()
    }

    /// Moves the numbers after an item up by one, as long as they follow each other.
    fn renumber(&self, list: &Container, offset: i64, edits: &mut Vec<(Range<usize>, String)>) {
        let mut previous: Option<i64> = None;
        for item in &list.items[list.item..] {
            let digits = self.text[item.start..]
                .bytes()
                .take_while(u8::is_ascii_digit)
                .count();
            let place = item.start..item.start + digits;
            let Ok(number) = self.text[place.clone()].parse::<i64>() else {
                return;
            };
            if let Some(previous) = previous {
                if number != previous + 1 {
                    return;
                }
                edits.push((place, (previous + 2 + offset).to_string()));
            }
            previous = Some(number);
        }
    }

    /// Whether the list has a blank line between its first two items.
    fn is_loose(&self, list: &Container) -> bool {
        let [first, second, ..] = &list.items[..] else {
            return false;
        };
        self.text[self.trimmed_end(first)..second.start]
            .matches('\n')
            .count()
            > 1
    }
}

/// A list item's or a quote's marker, as columns in the line it is on.
struct Marker<'a> {
    container: &'a Container,
    from: usize,
    to: usize,
    number: Option<i64>,
    kind: String,
    after: String,
}

impl Marker<'_> {
    fn is_item(&self) -> bool {
        self.container.kind != ContainerKind::Quote
    }

    fn marker(&self, add: i64) -> String {
        let number = self
            .number
            .map(|number| (number + add).to_string())
            .unwrap_or_default();
        format!("{number}{}{}", self.kind, self.after)
    }

    /// What lines after the first start with: a quote's `>`, or spaces as wide as the marker.
    fn blank(&self, width: Option<usize>, trailing: bool) -> String {
        let mut blank = if self.is_item() {
            String::new()
        } else {
            ">".to_owned()
        };
        let width = width.unwrap_or(self.to - self.from - self.after.len());
        while blank.len() < width {
            blank.push(' ');
        }
        if trailing && blank.len() < self.to - self.from {
            blank.push_str(&self.after);
        }
        blank
    }
}

fn blank_line(context: &[Marker], line: &str) -> String {
    let mut blank = String::new();
    for (level, marker) in context
        .iter()
        .enumerate()
        .take(context.len().saturating_sub(1))
    {
        let last = level + 2 == context.len();
        let width = (!last).then(|| {
            context[level + 1]
                .from
                .min(line.len())
                .saturating_sub(blank.len())
        });
        blank.push_str(&marker.blank(width, !last));
    }
    blank
}

fn only(text: &str, allowed: &str) -> bool {
    text.chars().all(|c| allowed.contains(c))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CharKind {
    Word,
    Space,
    Other,
}

impl CharKind {
    fn of(grapheme: &str) -> Self {
        match grapheme.chars().next() {
            Some(c) if c.is_whitespace() => Self::Space,
            Some(c) if c.is_alphanumeric() || c == '_' => Self::Word,
            _ => Self::Other,
        }
    }
}

/// Whether pasting `text` over a selection makes it a link.
pub fn as_link(text: &str) -> Option<String> {
    if ["https://", "http://", "mailto:", "xmpp:"]
        .iter()
        .any(|scheme| text.starts_with(scheme))
    {
        Some(text.to_owned())
    } else {
        text.starts_with("www.").then(|| format!("https://{text}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A buffer from text with `|` at the caret, and `[`…`]`-free `‹` at the anchor.
    fn buffer(marked: &str) -> Buffer {
        let text = marked.replace(['|', '‹'], "");
        let head = marked.replace('‹', "").find('|').unwrap();
        let anchor = marked.replace('|', "").find('‹').unwrap_or(head);
        let mut buffer = Buffer::new(text);
        (buffer.anchor, buffer.head) = (anchor, head);
        buffer
    }

    fn shown(buffer: &Buffer) -> String {
        let mut text = buffer.text().to_owned();
        text.insert(buffer.head, '|');
        text
    }

    #[test]
    fn undoes_typing_in_one_go() {
        let mut buffer = Buffer::new("");
        for c in ["a", "b", "c"] {
            buffer.insert(c, EditKind::Type);
        }
        buffer.delete_backward(false);
        assert_eq!(buffer.text(), "ab");
        buffer.undo();
        assert_eq!(shown(&buffer), "abc|");
        buffer.undo();
        assert_eq!(shown(&buffer), "|");
        buffer.redo();
        assert_eq!(shown(&buffer), "abc|");
        buffer.redo();
        assert_eq!(shown(&buffer), "ab|");
    }

    #[test]
    fn typing_elsewhere_is_a_new_step() {
        let mut buffer = Buffer::new("xy");
        buffer.insert("a", EditKind::Type);
        buffer.move_to(3, false);
        buffer.insert("b", EditKind::Type);
        assert_eq!(buffer.text(), "axyb");
        buffer.undo();
        assert_eq!(buffer.text(), "axy");
    }

    #[test]
    fn moves_by_words() {
        let buffer = Buffer::new("ls -la  $HOME/x\nend");
        let mut at = 0;
        let mut stops = Vec::new();
        while at < buffer.text().len() {
            at = buffer.group_boundary(at, true);
            stops.push(at);
        }
        assert_eq!(stops, [2, 4, 6, 9, 13, 14, 15, 19]);
        assert_eq!(buffer.group_boundary(13, false), 9);
    }

    #[test]
    fn enter_keeps_the_indentation() {
        let mut buffer = buffer("  if x|; then");
        buffer.new_line();
        assert_eq!(shown(&buffer), "  if x\n  |; then");
    }

    #[test]
    fn moves_copies_and_deletes_lines() {
        let mut a = buffer("one\ntw|o\nthree");
        a.move_lines(false);
        assert_eq!(shown(&a), "tw|o\none\nthree");
        a.move_lines(true);
        a.move_lines(true);
        assert_eq!(shown(&a), "one\nthree\ntw|o");
        a.copy_lines(true);
        assert_eq!(shown(&a), "one\nthree\ntwo\ntw|o");
        a.delete_lines();
        assert_eq!(a.text(), "one\nthree\ntwo");
        let mut b = buffer("o|ne\ntwo");
        b.delete_lines();
        assert_eq!(shown(&b), "t|wo");
        b.undo();
        assert_eq!(b.text(), "one\ntwo");
    }

    #[test]
    fn toggles_comments() {
        let mut shell = buffer("  ‹ls\n\n    pwd|");
        shell.toggle_line_comment("#");
        assert_eq!(shell.text(), "  # ls\n\n  #   pwd");
        shell.toggle_line_comment("#");
        assert_eq!(shell.text(), "  ls\n\n    pwd");
        let mut prose = buffer("hel|lo");
        prose.toggle_block_comment(true);
        assert_eq!(prose.text(), "<!-- hello -->");
        prose.toggle_block_comment(true);
        assert_eq!(shown(&prose), "hel|lo");
    }

    #[test]
    fn finds_matching_brackets() {
        assert_eq!(buffer("|(a (b) c)").matching_bracket(), Some(9));
        assert_eq!(buffer("(a (b) c)|").matching_bracket(), Some(0));
        assert_eq!(buffer("a|b").matching_bracket(), None);
    }

    fn after_enter(marked: &str) -> String {
        let mut buffer = buffer(marked);
        if !buffer.continue_markup() {
            buffer.new_line();
        }
        shown(&buffer)
    }

    #[test]
    fn enter_continues_lists_and_quotes() {
        assert_eq!(after_enter("- a|"), "- a\n- |");
        assert_eq!(after_enter("- [x] a|"), "- [x] a\n- [ ] |");
        assert_eq!(after_enter("1. a|\n2. b\n3. c"), "1. a\n2. |\n3. b\n4. c");
        assert_eq!(after_enter("> a|"), "> a\n> |");
        assert_eq!(after_enter("> - a|"), "> - a\n> - |");
        assert_eq!(after_enter("- a\n  b|"), "- a\n  b\n  |");
        assert_eq!(after_enter("- a\n\n- b|"), "- a\n\n- b\n\n- |");
        assert_eq!(after_enter("plain|"), "plain\n|");
    }

    #[test]
    fn enter_on_an_empty_item_ends_the_list() {
        assert_eq!(after_enter("- |"), "|");
        assert_eq!(after_enter("- a\n- b\n- |"), "- a\n- b\n|");
        assert_eq!(
            after_enter("- a\n  - b\n  - c\n  - |"),
            "- a\n  - b\n  - c\n- |"
        );
        assert_eq!(after_enter("- a\n- |"), "- a\n\n- |");
        assert_eq!(after_enter("> a\n>\n> |"), "> a\n\n|");
    }

    #[test]
    fn backspace_after_a_marker_takes_it_away() {
        let after = |marked: &str| {
            let mut buffer = buffer(marked);
            buffer.delete_markup().then(|| shown(&buffer))
        };
        assert_eq!(after("- |").as_deref(), Some("|"));
        assert_eq!(after("- a\n- |b").as_deref(), Some("- a\n  |b"));
        assert_eq!(after("> |a").as_deref(), Some("|a"));
        assert_eq!(after("- a|"), None);
        assert_eq!(after("a|"), None);
    }

    #[test]
    fn makes_links_of_pasted_addresses() {
        assert_eq!(as_link("https://a.b").as_deref(), Some("https://a.b"));
        assert_eq!(as_link("www.a.b").as_deref(), Some("https://www.a.b"));
        assert_eq!(as_link("a.b"), None);
    }
}
