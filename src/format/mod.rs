//! Converts between a runbook's Markdown text and a `Runbook`.

pub mod frontmatter;
pub mod preview;

use std::collections::HashSet;
use std::path::Path;
use std::sync::LazyLock;

use fancy_regex::Regex;
use markdown_it::MarkdownIt;
use markdown_it::plugins::cmark::block::fence::CodeFence;
use markdown_it::plugins::{cmark, extra};

use crate::types::{Cell, CellType, LineEnding, Runbook, new_id};
use frontmatter::Frontmatter;
use preview::fence_marker;

const SHELL_LANGUAGES: [&str; 3] = ["bash", "sh", "shell"];
const DEFAULT_SHELL_INFO: &str = "bash";

pub fn create_cell(kind: CellType, source: &str) -> Cell {
    Cell {
        id: new_id(),
        kind,
        source: source.to_owned(),
        info: (kind == CellType::Shell).then(|| DEFAULT_SHELL_INFO.to_owned()),
    }
}

pub fn parse(text: &str, path: &Path) -> Runbook {
    let crlf = text.find('\n').is_some_and(|at| text[..at].ends_with('\r'));
    // Lone CRs are normalized too. A BOM would hide the frontmatter; it is not written back.
    let text = text
        .strip_prefix('\u{FEFF}')
        .unwrap_or(text)
        .replace("\r\n", "\n")
        .replace('\r', "\n");

    // Only a YAML map (or an empty block) counts as frontmatter. Anything else, e.g. a leading
    // `---` horizontal rule or broken YAML, stays visible as Markdown.
    let split = split_frontmatter(&text)
        .and_then(|(raw, body)| Some((raw, body, Frontmatter::parse(raw)?.fields())));
    let (raw, body, fields) = match split {
        Some((raw, body, fields)) => (Some(raw.to_owned()), body, fields),
        None => (None, text.as_str(), Default::default()),
    };
    Runbook {
        path: path.to_owned(),
        title: fields.title.unwrap_or_else(|| file_stem(path)),
        tags: fields.tags,
        frontmatter_raw: raw,
        line_ending: if crlf {
            LineEnding::CrLf
        } else {
            LineEnding::Lf
        },
        cells: parse_cells(body),
    }
}

pub fn serialize(runbook: &Runbook) -> String {
    let mut blocks: Vec<String> = Vec::new();
    match write_frontmatter(runbook).as_deref() {
        Some("") => blocks.push("---\n---".to_owned()),
        Some(yaml) => blocks.push(format!("---\n{yaml}\n---")),
        None => {}
    }
    blocks.extend(runbook.cells.iter().map(|cell| match cell.kind {
        CellType::Shell => write_shell_cell(cell),
        CellType::Markdown => cell.source.clone(),
    }));
    if blocks.is_empty() {
        return String::new();
    }
    let text = format!("{}\n", blocks.join("\n\n"));
    match runbook.line_ending {
        LineEnding::Lf => text,
        LineEnding::CrLf => text.replace('\n', "\r\n"),
    }
}

/// The YAML between the leading `---` lines, and the text after them.
fn split_frontmatter(text: &str) -> Option<(&str, &str)> {
    let is_marker = |line: &str| {
        line.strip_prefix("---")
            .is_some_and(|rest| rest.trim_matches([' ', '\t']).is_empty())
    };
    let (first, rest) = text.split_once('\n')?;
    if !is_marker(first) {
        return None;
    }
    // An empty block is only one if nothing further down ends it.
    let mut empty = None;
    let mut start = 0;
    loop {
        let end = rest[start..].find('\n').map_or(rest.len(), |at| start + at);
        if is_marker(&rest[start..end]) {
            let split = (
                &rest[..start.saturating_sub(1)],
                rest.get(end + 1..).unwrap_or(""),
            );
            if start > 0 {
                return Some(split);
            }
            empty = Some(split);
        }
        if end == rest.len() {
            return empty;
        }
        start = end + 1;
    }
}

fn parse_cells(body: &str) -> Vec<Cell> {
    // Blocks only: what is inside them doesn't matter here.
    static BLOCKS: LazyLock<MarkdownIt> = LazyLock::new(|| {
        let mut parser = MarkdownIt::new();
        cmark::block::code::add(&mut parser);
        cmark::block::fence::add(&mut parser);
        cmark::block::blockquote::add(&mut parser);
        cmark::block::hr::add(&mut parser);
        cmark::block::list::add(&mut parser);
        cmark::block::reference::add(&mut parser);
        cmark::block::heading::add(&mut parser);
        cmark::block::lheading::add(&mut parser);
        cmark::block::paragraph::add(&mut parser);
        extra::tables::add(&mut parser);
        parser
    });

    let lines: Vec<&str> = body.split('\n').collect();
    let mut cells: Vec<Cell> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut markdown_start = 0;

    let push_markdown = |cells: &mut Vec<Cell>, start: usize, end: usize| {
        let chunk = trim_blank_lines(lines.get(start..end).unwrap_or_default());
        if !chunk.is_empty() {
            cells.push(create_cell(CellType::Markdown, &chunk.join("\n")));
        }
    };
    let line_of = |offset: usize| body[..offset].matches('\n').count();

    // Only the top level: a fence inside a list item or a blockquote is part of the prose.
    // Spaces at the very end aren't a line, not even of a fence that is never closed.
    let last = body.rfind('\n').map_or(0, |at| at + 1);
    let has_last = !body[last..].trim_matches([' ', '\t']).is_empty();
    let blocks = if has_last { body } else { &body[..last] };
    for node in &BLOCKS.parse(blocks).children {
        let (Some(fence), Some(map)) = (node.cast::<CodeFence>(), node.srcmap) else {
            continue;
        };
        let (from, to) = map.get_byte_offsets();
        let (start, end) = (line_of(from), line_of(to) + 1);

        // Read the info string from the raw line: the parser's may have escapes resolved.
        let (id, info) = split_info(lines[start].trim_start()[fence.marker_len..].trim());
        if !SHELL_LANGUAGES.contains(&info.split_whitespace().next().unwrap_or("")) {
            continue;
        }
        push_markdown(&mut cells, markdown_start, start);
        // Duplicate IDs (e.g. a copy-pasted cell) would mix up run output, so replace them.
        let id = id.filter(|id| !seen.contains(id)).unwrap_or_else(new_id);
        seen.insert(id.clone());
        cells.push(Cell {
            id,
            kind: CellType::Shell,
            source: fence
                .content
                .strip_suffix('\n')
                .unwrap_or(&fence.content)
                .to_owned(),
            info: Some(info),
        });
        markdown_start = end;
    }
    push_markdown(&mut cells, markdown_start, lines.len());
    cells
}

/// Removes every `{id=…}` attribute, keeping the first ID, so a stray second one can't take
/// over the ID on the next save.
fn split_info(raw: &str) -> (Option<String>, String) {
    static ID_ATTRIBUTE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\s*\{id=([^\s}]+)\}\s*").expect("a valid pattern"));
    match ID_ATTRIBUTE.captures(raw) {
        Ok(Some(found)) => (
            Some(found[1].to_owned()),
            ID_ATTRIBUTE.replace_all(raw, " ").trim().to_owned(),
        ),
        _ => (None, raw.to_owned()),
    }
}

fn trim_blank_lines<'a, 'b>(lines: &'a [&'b str]) -> &'a [&'b str] {
    let is_text = |line: &&str| !line.trim().is_empty();
    match lines.iter().position(is_text) {
        Some(start) => &lines[start..=lines.iter().rposition(is_text).unwrap_or(start)],
        None => &[],
    }
}

fn write_shell_cell(cell: &Cell) -> String {
    let info = cell.info.as_deref().unwrap_or(DEFAULT_SHELL_INFO);
    let fence = fence_for(&cell.source, info);
    let newline = if cell.source.is_empty() { "" } else { "\n" };
    format!(
        "{fence}{info} {{id={}}}\n{}{newline}{fence}",
        cell.id, cell.source
    )
}

/// A fence longer than any fence of the same character inside the source, so the source can't
/// close it early. Backticks unless the info string has one, which only ~~~ allows.
fn fence_for(source: &str, info: &str) -> String {
    let char = if info.contains('`') { "~" } else { "`" };
    let longest = source
        .split('\n')
        .filter_map(fence_marker)
        .filter(|marker| marker.starts_with(char))
        .map(|marker| marker.len() + 1)
        .max();
    char.repeat(longest.unwrap_or(3))
}

/// The YAML text between the `---` lines, `None` when no frontmatter should be written.
fn write_frontmatter(runbook: &Runbook) -> Option<String> {
    let stem = file_stem(&runbook.path);
    let Some(raw) = &runbook.frontmatter_raw else {
        if runbook.title == stem && runbook.tags.is_empty() {
            return None;
        }
        return Some(frontmatter::create(&runbook.title, &runbook.tags));
    };
    // Edited in place, so everything else survives.
    let mut text = raw.clone();
    if let Some(edited) = Frontmatter::parse(&text)
        .filter(|doc| doc.fields().title.unwrap_or(stem) != runbook.title)
        .map(|doc| doc.with_title(&runbook.title))
    {
        text = edited;
    }
    if let Some(edited) = Frontmatter::parse(&text)
        .filter(|doc| doc.fields().tags != runbook.tags)
        .map(|doc| doc.with_tags(&runbook.tags))
    {
        text = edited;
    }
    Some(text)
}

/// The file's name without `.md`.
pub fn file_stem(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_default();
    match name
        .len()
        .checked_sub(3)
        .and_then(|at| Some((name.get(..at)?, name.get(at..)?)))
    {
        Some((stem, extension)) if extension.eq_ignore_ascii_case(".md") => stem.to_owned(),
        _ => name.into_owned(),
    }
}
