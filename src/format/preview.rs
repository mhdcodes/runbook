//! The one-line preview the sidebar shows under a runbook's title: the first line of its
//! prose, without markdown syntax. A runbook with only shell cells shows its first command; an
//! empty one shows nothing.

use std::sync::LazyLock;

use fancy_regex::{Captures, Regex};

use crate::types::{Cell, CellType};

const PREVIEW_LENGTH: usize = 120;

pub fn preview_of(cells: &[Cell]) -> String {
    let of = |kind: CellType, line_of: fn(&str) -> String| {
        cells
            .iter()
            .filter(|cell| cell.kind == kind)
            .map(|cell| line_of(&cell.source))
            .find(|line| !line.is_empty())
    };
    of(CellType::Markdown, first_prose_line)
        .or_else(|| of(CellType::Shell, first_line))
        .map(|line| cut(&line))
        .unwrap_or_default()
}

/// Runs of white space become one space, and none is left at the ends.
pub fn collapse(line: &str) -> String {
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn first_line(text: &str) -> String {
    text.split('\n')
        .map(collapse)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
}

/// The marker opening or closing a fence on this line: at least three backticks or tildes,
/// indented by at most three spaces.
pub fn fence_marker(line: &str) -> Option<&str> {
    let rest = line.trim_start_matches(' ');
    if line.len() - rest.len() > 3 {
        return None;
    }
    let first = rest.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let length = rest.len() - rest.trim_start_matches(first).len();
    (length >= 3).then(|| &rest[..length])
}

/// The first line with text, not counting fenced code: a markdown cell keeps the fences that
/// aren't shell cells (```python), and those are code, not prose.
fn first_prose_line(source: &str) -> String {
    let mut fence: Option<&str> = None; // the opening ``` or ~~~ while inside a block
    for line in source.split('\n') {
        let marker = fence_marker(line);
        if let Some(open) = fence {
            let closes = marker.is_some_and(|marker| {
                marker.as_bytes()[0] == open.as_bytes()[0]
                    && marker.len() >= open.len()
                    && line.trim() == marker
            });
            if closes {
                fence = None;
            }
            continue;
        }
        if marker.is_some() {
            fence = marker;
            continue;
        }
        let clean = collapse(&strip_markdown(line));
        if !clean.is_empty() {
            return clean;
        }
    }
    String::new()
}

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a valid pattern")
}

/// Enough markdown to read naturally in one line: block markers, emphasis, inline code and
/// links lose their syntax and keep their text. Code spans go first, swapped for private-use
/// markers and put back as written, so `rm *.tmp` or `__pycache__` aren't read as emphasis.
fn strip_markdown(line: &str) -> String {
    static CODE: LazyLock<Regex> = LazyLock::new(|| regex(r"(`+)(.+?)(?<!`)\1(?!`)"));
    static MARK: LazyLock<Regex> = LazyLock::new(|| regex("\u{E000}([0-9]+)\u{E001}"));
    static BEFORE_CODE: LazyLock<[Regex; 2]> = LazyLock::new(|| {
        [
            regex(r"^\s{0,3}(#{1,6}\s+|>\s?|[-*+]\s+(\[[ xX]\]\s+)?|[0-9]+[.)]\s+)"),
            regex(r"^\s{0,3}([-*_]\s*){3,}$"),
        ]
    });
    static AFTER_CODE: LazyLock<[(Regex, &str); 5]> = LazyLock::new(|| {
        [
            (regex(r"!\[([^\]]*)\]\([^)]*\)"), "$1"),
            (regex(r"\[([^\]]*)\]\([^)]*\)"), "$1"),
            // Emphasis hugs its text: "5 * 3 and 2 * 4" has none.
            (regex(r"(\*\*|__)(?=\S)(.+?)(?<=\S)\1"), "$2"),
            (
                regex(r"(^|[^\w*])[*_](?=[^\s*_])([^*_]*?[^\s*_])[*_](?![\w*])"),
                "$1$2",
            ),
            (regex(r"~~(?=\S)(.+?)(?<=\S)~~"), "$1"),
        ]
    });

    let mut text = line.to_owned();
    for pattern in BEFORE_CODE.iter() {
        text = pattern.replace(&text, "").into_owned();
    }
    let mut code: Vec<String> = Vec::new();
    text = CODE
        .replace_all(&text, |found: &Captures<'_, str>| {
            code.push(found[2].trim().to_owned());
            format!("\u{E000}{}\u{E001}", code.len() - 1)
        })
        .into_owned();
    for (pattern, to) in AFTER_CODE.iter() {
        text = pattern.replace_all(&text, *to).into_owned();
    }
    MARK.replace_all(&text, |found: &Captures<'_, str>| {
        found[1]
            .parse::<usize>()
            .ok()
            .and_then(|index| code.get(index).cloned())
            .unwrap_or_default()
    })
    .into_owned()
}

fn cut(line: &str) -> String {
    if utf16_len(line) <= PREVIEW_LENGTH {
        return line.to_owned();
    }
    format!("{}…", take_utf16(line, PREVIEW_LENGTH - 1).trim_end())
}

/// A letter or a number of any script, but not one in a circle or a square: those are symbols.
pub fn is_letter_or_number(c: char) -> bool {
    let enclosed = matches!(
        c,
        'Ⓐ'..='ⓩ' | '\u{1F130}'..='\u{1F149}' | '\u{1F150}'..='\u{1F169}' | '\u{1F170}'..='\u{1F189}'
    );
    c.is_alphanumeric() && !enclosed
}

/// The length as the web counts it: an emoji is two.
pub fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The start of a text, up to that length. Half an emoji is left out.
pub fn take_utf16(text: &str, length: usize) -> &str {
    let mut place = 0;
    let end = text.char_indices().find(|(_, c)| {
        place += c.len_utf16();
        place > length
    });
    &text[..end.map_or(text.len(), |(at, _)| at)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cell(kind: CellType, source: &str) -> Cell {
        Cell {
            id: "x".into(),
            kind,
            source: source.into(),
            info: None,
        }
    }
    fn md(source: &str) -> Cell {
        cell(CellType::Markdown, source)
    }
    fn sh(source: &str) -> Cell {
        cell(CellType::Shell, source)
    }

    #[test]
    fn is_the_first_line_of_the_first_markdown_cell() {
        assert_eq!(
            preview_of(&[
                md("Restart PipeWire first.\nThen check the sink."),
                sh("ls")
            ]),
            "Restart PipeWire first."
        );
    }

    #[test]
    fn drops_markdown_syntax_and_keeps_the_text() {
        for (source, preview) in [
            ("## Check the **default** sink", "Check the default sink"),
            (
                "- See [the docs](https://example.com) for `wpctl`",
                "See the docs for wpctl",
            ),
            ("> _Muted_ at 0.00?", "Muted at 0.00?"),
            ("1. Stop the app", "Stop the app"),
            // Underscores and asterisks inside words.
            (
                "Update authorized_keys and snd_pcm_avail",
                "Update authorized_keys and snd_pcm_avail",
            ),
            // Inline code as written.
            (
                "Clean up with `rm *.tmp` and `ls *.log`",
                "Clean up with rm *.tmp and ls *.log",
            ),
            ("Set `__pycache__` aside", "Set __pycache__ aside"),
            ("Run ``echo `date` `` now", "Run echo `date` now"),
            // Asterisks with spaces around them are text.
            ("Price is 5 * 3 and 2 * 4", "Price is 5 * 3 and 2 * 4"),
            (
                "a ** b ** c, but *this* and __that__",
                "a ** b ** c, but this and that",
            ),
        ] {
            assert_eq!(preview_of(&[md(source)]), preview);
        }
    }

    #[test]
    fn skips_fenced_code_blank_lines_and_rules() {
        assert_eq!(
            preview_of(&[md("```python\nprint(1)\n```\nThen the prose.")]),
            "Then the prose."
        );
        assert_eq!(preview_of(&[md("~~~~\n```\nstill code\n~~~~\nOut")]), "Out");
        assert_eq!(
            preview_of(&[md("```js\nconsole.log(1)\n```"), sh("node app.js")]),
            "node app.js"
        );
        assert_eq!(
            preview_of(&[md("\n---\n\n  Watch the log  ")]),
            "Watch the log"
        );
    }

    #[test]
    fn falls_back_to_the_first_command_then_to_nothing() {
        assert_eq!(
            preview_of(&[sh("\nsystemctl --user restart pipewire")]),
            "systemctl --user restart pipewire"
        );
        assert_eq!(preview_of(&[md("   "), sh("")]), "");
        assert_eq!(preview_of(&[]), "");
    }

    #[test]
    fn cuts_long_lines_with_an_ellipsis() {
        let preview = preview_of(&[md(&"word ".repeat(60))]);
        assert_eq!(preview.chars().count(), 120);
        assert!(preview.ends_with('…'));
        // Half of the last one would not fit.
        let preview = preview_of(&[md(&"🎉".repeat(61))]);
        assert_eq!(preview, "🎉".repeat(59) + "…");
        assert_eq!(preview_of(&[md(&"🎉".repeat(60))]), "🎉".repeat(60));
    }
}
