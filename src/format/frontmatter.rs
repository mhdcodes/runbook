//! The YAML at the top of a runbook. Only `title` and `tags` are read, and a change to one of
//! them replaces just its text, so comments, key order, quoting and other keys survive.

use std::borrow::Cow;
use std::collections::HashSet;
use std::ops::Range;
use std::sync::LazyLock;

use fancy_regex::Regex;
use saphyr_parser::{Event, Parser, ScalarStyle, Span};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fields {
    /// `None` when there is no usable one: missing, empty, or not a scalar.
    pub title: Option<String>,
    pub tags: Vec<String>,
}

/// A parsed node, with where its text is. Collections other than the two entries read here are
/// only checked for duplicate keys.
#[derive(Clone, Debug)]
struct Node {
    /// In bytes. For a block list, from its first dash to the end of its last item.
    range: Range<usize>,
    kind: Kind,
}

#[derive(Clone, Debug)]
enum Kind {
    Alias,
    Null,
    Scalar {
        text: String,
        style: ScalarStyle,
    },
    List {
        flow: bool,
        items: Vec<Node>,
    },
    Map {
        flow: bool,
        entries: Vec<(Node, Node)>,
    },
}

impl Node {
    fn text(&self) -> Option<&str> {
        match &self.kind {
            Kind::Scalar { text, .. } => Some(text),
            _ => None,
        }
    }
}

/// Parsed frontmatter; only a YAML map or an empty block counts.
pub struct Frontmatter<'a> {
    raw: &'a str,
    root: Option<Node>,
}

impl<'a> Frontmatter<'a> {
    pub fn parse(raw: &'a str) -> Option<Self> {
        let root = Self::root(raw)?;
        match root {
            // Not a `null` that is written out, nor a document marker: that is something else.
            None
            | Some(Node {
                kind: Kind::Null, ..
            }) => raw
                .lines()
                .all(|line| line.trim().is_empty() || line.trim_start().starts_with('#'))
                .then_some(Self { raw, root: None }),
            Some(node) if matches!(node.kind, Kind::Map { .. }) => Some(Self {
                raw,
                root: Some(node),
            }),
            Some(_) => None,
        }
    }

    fn root(raw: &str) -> Option<Option<Node>> {
        // An alias of something that isn't there is no reason to take the block for Markdown,
        // but the parser stops at one: it is read again with text of that length in its place.
        let mut text = raw.to_owned();
        let mut unknown = HashSet::new();
        loop {
            let mut reader = Reader::new(&text, &unknown);
            if let Some(root) = reader.document() {
                return Some(root);
            }
            let at = reader.stopped_at?;
            // Far more than anyone writes.
            if unknown.len() == 100 || !text[at..].starts_with('*') {
                return None;
            }
            // Quoted, so that lines after it can't be more of it.
            let length = text[at..]
                .find(|c: char| c.is_whitespace() || ",[]{}".contains(c))
                .unwrap_or(text.len() - at);
            let quoted = format!("\"{}\"", "x".repeat(length.checked_sub(2)?));
            text.replace_range(at..at + length, &quoted);
            unknown.insert(at);
        }
    }

    fn entry(&self, key: &str) -> Option<&(Node, Node)> {
        match &self.root.as_ref()?.kind {
            Kind::Map { entries, .. } => entries.iter().find(|(k, _)| k.text() == Some(key)),
            _ => None,
        }
    }

    /// Aliases aren't followed: one used as the title or a tag is ignored. Scalars that aren't
    /// strings are read as written (`title: 1.10`), and a single one counts as one tag.
    pub fn fields(&self) -> Fields {
        let title = self
            .entry("title")
            .and_then(|(_, node)| node.text())
            .map(str::to_owned);
        let tags = match self.entry("tags").map(|(_, node)| &node.kind) {
            Some(Kind::List { items, .. }) => items
                .iter()
                .filter_map(|item| item.text().map(str::to_owned))
                .collect(),
            Some(Kind::Scalar { text, .. }) => vec![text.clone()],
            _ => Vec::new(),
        };
        Fields { title, tags }
    }

    fn is_flow(&self) -> bool {
        matches!(
            &self.root,
            Some(Node {
                kind: Kind::Map { flow: true, .. },
                ..
            })
        )
    }

    /// The text with `title` set.
    pub fn with_title(&self, title: &str) -> String {
        let Some((key, value)) = self.entry("title") else {
            return self.with_entry("title", &scalar(title, self.is_flow()));
        };
        let text = match &value.kind {
            Kind::Scalar {
                style: ScalarStyle::DoubleQuoted,
                ..
            } => double_quoted(title).into(),
            Kind::Scalar {
                style: ScalarStyle::SingleQuoted,
                ..
            } if !title.contains('\n') => format!("'{}'", title.replace('\'', "''")).into(),
            _ => scalar(title, self.is_flow()),
        };
        self.with_value(key, value, &text)
    }

    /// The text with `tags` set: a block list stays one; anything else becomes `[a, b]`.
    pub fn with_tags(&self, tags: &[String]) -> String {
        let Some((key, value)) = self.entry("tags") else {
            return self.with_entry("tags", &flow_list(tags));
        };
        if matches!(value.kind, Kind::List { flow: false, .. }) && !tags.is_empty() {
            let line_start = self.raw[..value.range.start]
                .rfind('\n')
                .map_or(0, |at| at + 1);
            let indent = &self.raw[line_start..value.range.start];
            let items: Vec<String> = tags
                .iter()
                .map(|tag| format!("- {}", scalar(tag, false)))
                .collect();
            return self.replace(value.range.clone(), &items.join(&format!("\n{indent}")));
        }
        self.with_value(key, value, &flow_list(tags))
    }

    /// Puts `text` in the place of an entry's value.
    fn with_value(&self, key: &Node, value: &Node, text: &str) -> String {
        let colon = key.range.end + self.raw[key.range.end..].find(':').map_or(0, |at| at + 1);
        let range = value.range.clone();
        // A value on the lines after its key, or none at all, goes next to the key.
        if range.is_empty()
            || self.raw[colon..range.start]
                .trim_matches(' ')
                .starts_with('\n')
        {
            let start = if range.is_empty() { colon } else { range.start };
            if start == colon {
                return self.replace(colon..colon, &format!(" {text}"));
            }
            return self.replace(colon..range.end, &format!(" {text}"));
        }
        self.replace(range, text)
    }

    fn replace(&self, range: Range<usize>, text: &str) -> String {
        format!(
            "{}{text}{}",
            &self.raw[..range.start],
            &self.raw[range.end..]
        )
    }

    /// Adds an entry at the end.
    fn with_entry(&self, key: &str, value: &str) -> String {
        if let Some(Node {
            range,
            kind: Kind::Map {
                flow: true,
                entries,
            },
        }) = &self.root
        {
            let end = range.start + self.raw[range.clone()].rfind('}').unwrap_or(0);
            let before = self.raw[..end].trim_end();
            let comma = if entries.is_empty() || before.ends_with(',') {
                ""
            } else {
                ","
            };
            let space = if entries.is_empty() { "" } else { " " };
            return format!("{before}{comma}{space}{key}: {value}{}", &self.raw[end..]);
        }
        let indent = match &self.root {
            Some(Node {
                kind: Kind::Map { entries, .. },
                ..
            }) => entries.first().map_or("", |(first, _)| {
                let at = first.range.start;
                let line_start = self.raw[..at].rfind('\n').map_or(0, |at| at + 1);
                let lead = &self.raw[line_start..at];
                if lead.trim().is_empty() { lead } else { "" }
            }),
            _ => "",
        };
        let before = self.raw.trim_end_matches('\n');
        let newline = if before.is_empty() { "" } else { "\n" };
        format!("{before}{newline}{indent}{key}: {value}")
    }
}

/// Frontmatter for a file that had none.
pub fn create(title: &str, tags: &[String]) -> String {
    format!("title: {}\ntags: {}", scalar(title, false), flow_list(tags))
}

fn flow_list(tags: &[String]) -> String {
    let items: Vec<Cow<str>> = tags.iter().map(|tag| scalar(tag, true)).collect();
    format!("[{}]", items.join(", "))
}

/// The text as a plain scalar, or quoted where plain would read as something else.
fn scalar(text: &str, in_flow: bool) -> Cow<'_, str> {
    static SPECIAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            "^[\\n\\t ,\\[\\]{}#&*!|>'\"%@`]|^[?-]$|^[?-][ \\t]|[\\n:][ \\t]|[ \\t]\\n|[\\n\\t ]#|[\\n\\t :-]$",
        )
        .expect("a valid pattern")
    });
    static NOT_A_STRING: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"^(?:~|[Nn]ull|NULL|[Tt]rue|TRUE|[Ff]alse|FALSE)?$",
            r"|^0o[0-7]+$|^[-+]?[0-9]+$|^0x[0-9a-fA-F]+$",
            r"|^(?:[-+]?\.(?:inf|Inf|INF)|\.nan|\.NaN|\.NAN)$",
            r"|^[-+]?(?:\.[0-9]+|[0-9]+(?:\.[0-9]*)?)[eE][-+]?[0-9]+$",
            r"|^[-+]?(?:\.[0-9]+|[0-9]+\.[0-9]*)$",
        ))
        .expect("a valid pattern")
    });
    let quote = (in_flow && text.contains(['[', ']', '{', '}', ',']))
        || text.contains(char::is_control)
        || SPECIAL.is_match(text).unwrap_or(true)
        || NOT_A_STRING.is_match(text).unwrap_or(true);
    match quote {
        false => Cow::Borrowed(text),
        true if text.contains('"') && !text.contains('\'') && !text.contains(char::is_control) => {
            Cow::Owned(format!("'{text}'"))
        }
        true => Cow::Owned(double_quoted(text)),
    }
}

/// YAML's double quotes escape as JSON does.
fn double_quoted(text: &str) -> String {
    serde_json::Value::from(text).to_string()
}

/// Turns the parser's events into nodes.
struct Reader<'a> {
    parser: Parser<'a, saphyr_parser::StrInput<'a>>,
    /// The byte offset of every character: the parser counts in characters.
    offsets: Vec<usize>,
    raw: &'a str,
    /// Where text stands in for an alias of something that isn't there.
    unknown: &'a HashSet<usize>,
    /// Where another of those is.
    stopped_at: Option<usize>,
}

impl<'a> Reader<'a> {
    fn new(raw: &'a str, unknown: &'a HashSet<usize>) -> Self {
        let offsets = raw
            .char_indices()
            .map(|(at, _)| at)
            .chain([raw.len()])
            .collect();
        Self {
            parser: Parser::new_from_str(raw),
            offsets,
            raw,
            unknown,
            stopped_at: None,
        }
    }

    fn next(&mut self) -> Option<(Event<'a>, Range<usize>)> {
        let (event, span) = match self.parser.next()? {
            Ok(next) => next,
            Err(error) => {
                if error.info().ends_with("unknown anchor") {
                    self.stopped_at = self.offsets.get(error.marker().index()).copied();
                }
                return None;
            }
        };
        let mut range = self.bytes(span);
        // An anchor or a tag before a node is not part of its value.
        while !matches!(event, Event::Alias(_)) && self.raw[range.start..].starts_with(['&', '!']) {
            let rest = &self.raw[range.start..];
            let after = rest
                .trim_start_matches(|c: char| !c.is_whitespace())
                .trim_start();
            range.start += rest.len() - after.len();
            range.end = range.end.max(range.start);
        }
        Some((event, range))
    }

    fn bytes(&self, span: Span) -> Range<usize> {
        let at = |index: usize| self.offsets.get(index).copied().unwrap_or(self.raw.len());
        let (start, end) = (at(span.start.index()), at(span.end.index()));
        start..end.max(start)
    }

    /// The only document's root (`None` inside for an empty one); `None` for invalid YAML or
    /// several documents.
    fn document(&mut self) -> Option<Option<Node>> {
        let mut root = None;
        loop {
            let (event, range) = self.next()?;
            match event {
                Event::StreamStart | Event::DocumentEnd | Event::Nothing => {}
                Event::DocumentStart(_) if root.is_none() => {
                    let first = self.next()?;
                    root = Some(self.node(first)?);
                }
                Event::StreamEnd => return Some(root),
                _ => {
                    let _ = range;
                    return None;
                }
            }
        }
    }

    fn node(&mut self, (event, range): (Event<'a>, Range<usize>)) -> Option<Node> {
        let node = match event {
            Event::Alias(_) => Node {
                range,
                kind: Kind::Alias,
            },
            Event::Scalar(..) if self.unknown.contains(&range.start) => Node {
                range: range.start..self.quote_end(range.start),
                kind: Kind::Alias,
            },
            Event::Scalar(text, style, _, _) => {
                let plain = style == ScalarStyle::Plain;
                if plain && matches!(&*text, "" | "~" | "null" | "Null" | "NULL") {
                    // An empty value has no text of its own.
                    let written = self.raw[range.clone()].trim();
                    let range = if written.is_empty() || !"~nullNULL".contains(written) {
                        range.start..range.start
                    } else {
                        range
                    };
                    Node {
                        range,
                        kind: Kind::Null,
                    }
                } else {
                    let range = match style {
                        ScalarStyle::SingleQuoted | ScalarStyle::DoubleQuoted => {
                            range.start..self.quote_end(range.start)
                        }
                        _ => self.trim_end(range),
                    };
                    Node {
                        range,
                        kind: Kind::Scalar {
                            text: text.into_owned(),
                            style,
                        },
                    }
                }
            }
            Event::SequenceStart(..) => {
                let flow = self.raw[range.start..].starts_with('[');
                let mut items: Vec<Node> = Vec::new();
                let mut end = range.end;
                loop {
                    let (event, at) = self.next()?;
                    if event == Event::SequenceEnd {
                        if flow {
                            end = at.start + 1;
                        }
                        break;
                    }
                    let item = self.node((event, at))?;
                    end = end.max(item.range.end);
                    items.push(item);
                }
                let start = if flow {
                    range.start
                } else {
                    self.first_dash(range.start)
                };
                Node {
                    range: start..end,
                    kind: Kind::List { flow, items },
                }
            }
            Event::MappingStart(..) => {
                let flow = self.raw[range.start..].starts_with('{');
                let mut entries = Vec::new();
                let mut keys = HashSet::new();
                let mut end = range.end;
                loop {
                    let (event, at) = self.next()?;
                    if event == Event::MappingEnd {
                        if flow {
                            end = at.start + 1;
                        }
                        break;
                    }
                    let key = self.node((event, at))?;
                    let value = self.next()?;
                    let value = self.node(value)?;
                    // Duplicate keys make it invalid, and so do tabs before one.
                    if !flow && self.is_after_tab(key.range.start)
                        || key.text().is_some_and(|text| !keys.insert(text.to_owned()))
                    {
                        return None;
                    }
                    end = end.max(value.range.end);
                    entries.push((key, value));
                }
                Node {
                    range: range.start..end,
                    kind: Kind::Map { flow, entries },
                }
            }
            _ => return None,
        };
        Some(node)
    }

    /// Whether what starts here is indented with a tab.
    fn is_after_tab(&self, at: usize) -> bool {
        let line_start = self.raw[..at].rfind('\n').map_or(0, |at| at + 1);
        let lead = &self.raw[line_start..at];
        lead.contains('\t') && lead.trim().is_empty()
    }

    /// Where the block list that starts on this line has its first dash: the parser says where
    /// its first item is when the list isn't indented.
    fn first_dash(&self, at: usize) -> usize {
        let line_start = self.raw[..at].rfind('\n').map_or(0, |at| at + 1);
        let line = &self.raw[line_start..];
        let dash = line_start + line.len() - line.trim_start_matches(' ').len();
        if self.raw[dash..].starts_with('-') {
            dash
        } else {
            at
        }
    }

    /// Where the quoted text starting at `start` ends: the parser counts a comment after it in.
    fn quote_end(&self, start: usize) -> usize {
        let mut chars = self.raw[start..].char_indices().peekable();
        let quote = chars.next().map(|(_, c)| c);
        while let Some((at, c)) = chars.next() {
            if c == '\\' && quote == Some('"') {
                chars.next();
            } else if Some(c) == quote {
                // '' is a quote inside single quotes.
                if c == '\'' && chars.peek().is_some_and(|(_, next)| *next == '\'') {
                    chars.next();
                    continue;
                }
                return start + at + 1;
            }
        }
        self.raw.len()
    }

    fn trim_end(&self, range: Range<usize>) -> Range<usize> {
        range.start..range.start + self.raw[range.clone()].trim_end().len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(raw: &str) -> Option<(Option<String>, Vec<String>)> {
        Frontmatter::parse(raw).map(|doc| {
            let fields = doc.fields();
            (fields.title, fields.tags)
        })
    }
    fn titled(raw: &str, title: &str) -> String {
        let text = Frontmatter::parse(raw).unwrap().with_title(title);
        assert_eq!(fields(&text).unwrap().0.as_deref(), Some(title), "{text}");
        text
    }
    fn tagged(raw: &str, tags: &[&str]) -> String {
        let tags: Vec<String> = tags.iter().map(|tag| (*tag).to_owned()).collect();
        let text = Frontmatter::parse(raw).unwrap().with_tags(&tags);
        assert_eq!(fields(&text).unwrap().1, tags, "{text}");
        text
    }

    #[test]
    fn an_alias_of_nothing_is_left_alone() {
        let raw = "a: *none\ntitle: One\ntags: [*é, two]\nb: *none # why";
        assert_eq!(fields(raw), Some((Some("One".into()), vec!["two".into()])));
        assert_eq!(fields("title: *none"), Some((None, Vec::new())));
        assert_eq!(fields("a: *none\n  more"), None);
        assert_eq!(titled(raw, "Two"), raw.replace("One", "Two"));
        assert_eq!(titled("title: *none # c", "Two"), "title: Two # c");
    }

    #[test]
    fn only_a_valid_map_or_nothing_counts() {
        for raw in ["", "# a comment", "title: x", "{title: x}"] {
            assert!(Frontmatter::parse(raw).is_some(), "{raw}");
        }
        for raw in [
            "just text",
            "~",
            "---",
            "\ttitle: x",
            "a:\n\tb: 1",
            "- a\n- b",
            "a: [",
            "a: 1\na: 2",
            "x: {a: 1, a: 2}",
            "a: b: c",
        ] {
            assert!(Frontmatter::parse(raw).is_none(), "{raw}");
        }
    }

    #[test]
    fn a_title_keeps_its_place_and_quoting() {
        assert_eq!(
            titled("title: Old name  # why\nx: 1", "New"),
            "title: New  # why\nx: 1"
        );
        assert_eq!(
            titled("a: 1\ntitle: \"é\"\nx: 1", "New"),
            "a: 1\ntitle: \"New\"\nx: 1"
        );
        assert_eq!(
            titled("title: 'O''ld' # why", "It's"),
            "title: 'It''s' # why"
        );
        assert_eq!(
            titled("title: \"a \\\" b\" # why", "New"),
            "title: \"New\" # why"
        );
        assert_eq!(
            titled("title: &t Old\nb: *t", "New"),
            "title: &t New\nb: *t"
        );
        assert_eq!(titled("title:\nx: 1", "New"), "title: New\nx: 1");
        assert_eq!(
            titled("title: # none\nx: 1", "New"),
            "title: New # none\nx: 1"
        );
        assert_eq!(titled("title: ~\nx: 1", "New"), "title: New\nx: 1");
        assert_eq!(
            titled("title: >\n  folded\n  text\nx: 1", "New")
                .lines()
                .last(),
            Some("x: 1")
        );
        assert_eq!(titled("title: [a, b]\nx: 1", "New"), "title: New\nx: 1");
        assert_eq!(
            titled("title:\n  - a\n  - b\nx: 1", "New"),
            "title: New\nx: 1"
        );
    }

    #[test]
    fn missing_entries_go_at_the_end() {
        assert_eq!(titled("", "New"), "title: New");
        assert_eq!(titled("a: 1", "New"), "a: 1\ntitle: New");
        assert_eq!(titled("a: |\n  text", "New"), "a: |\n  text\ntitle: New");
        assert_eq!(titled("{a: 1}", "New"), "{a: 1, title: New}");
        assert_eq!(titled("{}", "New"), "{title: New}");
        assert_eq!(tagged("a: 1", &["x"]), "a: 1\ntags: [x]");
        assert_eq!(tagged("tags:", &["x"]), "tags: [x]");
    }

    #[test]
    fn a_tag_list_keeps_its_style() {
        assert_eq!(
            tagged("tags:\n- a\n- b\nx: 1", &["b", "c"]),
            "tags:\n- b\n- c\nx: 1"
        );
        assert_eq!(
            tagged("tags:\n  - a # one\n  - b\nx: 1", &[]),
            "tags: []\nx: 1"
        );
        assert_eq!(tagged("tags: [ a,\n  b ]\nx: 1", &["c"]), "tags: [c]\nx: 1");
        assert_eq!(tagged("tags: a # one", &["b"]), "tags: [b] # one");
    }

    #[test]
    fn quotes_what_would_read_as_something_else() {
        for (text, written) in [
            ("plain text", "plain text"),
            ("2025", "\"2025\""),
            ("1.10", "\"1.10\""),
            ("true", "\"true\""),
            ("null", "\"null\""),
            ("a: b", "\"a: b\""),
            ("a:b", "a:b"),
            ("#1", "\"#1\""),
            ("C# notes", "C# notes"),
            ("say \"hi\": now", "'say \"hi\": now'"),
            ("- item", "\"- item\""),
            ("ends with:", "\"ends with:\""),
            ("a, b", "a, b"),
            ("", "\"\""),
        ] {
            assert_eq!(titled("", text), format!("title: {written}"));
        }
        assert_eq!(
            tagged("", &["a, b", "[x]", "7"]),
            "tags: [\"a, b\", \"[x]\", \"7\"]"
        );
    }
}
