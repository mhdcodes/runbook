//! Full-text search over the runbooks: an in-memory index of each runbook's title, tags and
//! cell sources, kept current as runbooks are saved, created, renamed and deleted.
//!
//! Ranking is BM25+ over three weighted fields. Every word of the query must match, exactly, as
//! a prefix (`pipew` finds `pipewire`) or with a typo in every five letters.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use fancy_regex::Regex;

use crate::format::preview::{collapse, preview_of, utf16_len};
use crate::types::{Runbook, SearchResult};

const SNIPPET_LENGTH: usize = 100;
const MAX_RESULTS: usize = 50;

/// Title, tags, text.
const FIELDS: usize = 3;
const BOOSTS: [f64; FIELDS] = [3.0, 2.0, 1.0];
const PREFIX_WEIGHT: f64 = 0.375;
const FUZZY_WEIGHT: f64 = 0.45;
const FUZZY: f64 = 0.2;
const MAX_FUZZY: usize = 6;

type DocId = usize;

struct Document {
    path: PathBuf,
    title: String,
    /// Every cell's source, one after another.
    text: String,
    /// The snippet when no match is in the text.
    preview: String,
    /// How many different words each field has, for scoring.
    lengths: [usize; FIELDS],
    /// Its words, to take them out of the index again.
    terms: HashSet<String>,
}

/// How often a term is in each field of each runbook that has it.
type Postings = BTreeMap<DocId, [u32; FIELDS]>;

#[derive(Default)]
pub struct RunbookIndex {
    documents: BTreeMap<DocId, Document>,
    ids: HashMap<PathBuf, DocId>,
    next_id: DocId,
    /// For each word, how often it is in each field of each document.
    terms: BTreeMap<String, Postings>,
    /// Paths updated or removed while the folder was being loaded: what the loader read may be
    /// older. `None` once it is loaded.
    touched: Option<HashSet<PathBuf>>,
}

#[derive(Default)]
struct Hit {
    score: f64,
    terms: Vec<String>,
}

impl RunbookIndex {
    /// An index whose folder is still to be loaded, see `load`.
    pub fn new() -> Self {
        Self {
            touched: Some(HashSet::new()),
            ..Self::default()
        }
    }

    pub fn is_loaded(&self) -> bool {
        self.touched.is_none()
    }

    /// Adds every runbook read from the folder, except those that changed since.
    pub fn load(&mut self, runbooks: Vec<Runbook>) {
        let touched = self.touched.take().unwrap_or_default();
        for runbook in runbooks {
            if !touched.contains(&runbook.path) {
                self.put(&runbook);
            }
        }
    }

    /// Adds or replaces a runbook, e.g. after a save.
    pub fn update(&mut self, runbook: &Runbook) {
        self.touch(&runbook.path);
        self.put(runbook);
    }

    pub fn remove(&mut self, path: &Path) {
        self.touch(path);
        self.discard(path);
    }

    pub fn rename(&mut self, from: &Path, runbook: &Runbook) {
        self.remove(from);
        self.update(runbook);
    }

    pub fn search(&self, query: &str) -> Vec<SearchResult> {
        let mut words = tokenize(query);
        let Some(first) = words.next() else {
            return Vec::new();
        };
        let mut hits = self.matches(&first);
        let mut different = HashSet::from([first]);
        for word in words {
            let mut before: HashMap<DocId, Hit> = hits.into_iter().collect();
            hits = self
                .matches(&word)
                .into_iter()
                .filter_map(|(id, more)| {
                    let mut hit = before.remove(&id)?;
                    hit.score += more.score;
                    hit.terms.extend(more.terms);
                    Some((id, hit))
                })
                .collect();
            different.insert(word);
        }
        for (_, hit) in &mut hits {
            hit.score *= different.len() as f64;
            let mut seen = HashSet::new();
            hit.terms.retain(|term| seen.insert(term.clone()));
        }
        // Equal ones stay in the order they were found.
        hits.sort_by(|(_, a), (_, b)| b.score.total_cmp(&a.score));
        hits.truncate(MAX_RESULTS);
        // The results mostly share their terms.
        let mut patterns = HashMap::new();
        hits.into_iter()
            .map(|(id, hit)| {
                let document = &self.documents[&id];
                for term in &hit.terms {
                    if !patterns.contains_key(term) {
                        patterns.insert(term.clone(), pattern_of(term));
                    }
                }
                let patterns = hit.terms.iter().filter_map(|term| patterns[term].as_ref());
                SearchResult {
                    path: document.path.clone(),
                    title: document.title.clone(),
                    snippet: snippet_for(&document.text, patterns, SNIPPET_LENGTH)
                        .unwrap_or_else(|| document.preview.clone()),
                    terms: hit.terms,
                }
            })
            .collect()
    }

    fn touch(&mut self, path: &Path) {
        if let Some(touched) = &mut self.touched {
            touched.insert(path.to_owned());
        }
    }

    fn put(&mut self, runbook: &Runbook) {
        self.discard(&runbook.path);
        let id = self.next_id;
        self.next_id += 1;
        let text = runbook
            .cells
            .iter()
            .map(|cell| cell.source.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let mut lengths = [0; FIELDS];
        let mut terms = HashSet::new();
        let tags = runbook.tags.join(" ");
        for (field, content) in [&runbook.title, &tags, &text].into_iter().enumerate() {
            // As written, with the nothing before and after punctuation.
            lengths[field] = pieces(content).collect::<HashSet<_>>().len();
            for term in tokenize(content) {
                let counts = self
                    .terms
                    .entry(term.clone())
                    .or_default()
                    .entry(id)
                    .or_insert([0; FIELDS]);
                counts[field] += 1;
                terms.insert(term);
            }
        }
        self.ids.insert(runbook.path.clone(), id);
        self.documents.insert(
            id,
            Document {
                path: runbook.path.clone(),
                title: runbook.title.clone(),
                preview: preview_of(&runbook.cells),
                text,
                lengths,
                terms,
            },
        );
    }

    fn discard(&mut self, path: &Path) {
        let Some(id) = self.ids.remove(path) else {
            return;
        };
        let Some(document) = self.documents.remove(&id) else {
            return;
        };
        for term in document.terms {
            if let Some(documents) = self.terms.get_mut(&term) {
                documents.remove(&id);
                if documents.is_empty() {
                    self.terms.remove(&term);
                }
            }
        }
    }

    /// The documents one word of the query matches.
    fn matches(&self, word: &str) -> Vec<(DocId, Hit)> {
        let length = utf16_len(word);
        let max_distance = MAX_FUZZY.min((length as f64 * FUZZY).round() as usize);
        let mut found: Vec<(f64, &String, &Postings)> = Vec::new();
        for (term, documents) in &self.terms {
            let term_length = utf16_len(term);
            let distance = term_length.saturating_sub(length) as f64;
            let weight = if term == word {
                1.0
            } else if term.starts_with(word) {
                PREFIX_WEIGHT * term_length as f64 / (term_length as f64 + 0.3 * distance)
            } else if let Some(distance) = edit_distance(word, term, max_distance) {
                FUZZY_WEIGHT * term_length as f64 / (term_length + distance) as f64
            } else {
                continue;
            };
            found.push((weight, term, documents));
        }
        // Exact matches first, then prefixes, then typos: the order of a result's terms.
        found.sort_by_key(|(_, term, _)| (*term != word, !term.starts_with(word)));

        let mut hits: Vec<(DocId, Hit)> = Vec::new();
        let mut places: HashMap<DocId, usize> = HashMap::new();
        let averages = self.average_lengths();
        for (weight, term, documents) in found {
            for (field, average) in averages.into_iter().enumerate() {
                let matching = documents
                    .values()
                    .filter(|counts| counts[field] > 0)
                    .count() as f64;
                for (id, counts) in documents.iter().filter(|(_, counts)| counts[field] > 0) {
                    let score = self.score(
                        counts[field],
                        matching,
                        average,
                        self.documents[id].lengths[field],
                    );
                    let place = *places.entry(*id).or_insert_with(|| {
                        hits.push((*id, Hit::default()));
                        hits.len() - 1
                    });
                    let hit = &mut hits[place].1;
                    hit.score += weight * BOOSTS[field] * score;
                    if !hit.terms.contains(term) {
                        hit.terms.push(term.clone());
                    }
                }
            }
        }
        hits
    }

    /// How many different words each field has on average.
    fn average_lengths(&self) -> [f64; FIELDS] {
        std::array::from_fn(|field| {
            let lengths = self
                .documents
                .values()
                .map(|document| document.lengths[field]);
            lengths.sum::<usize>().max(1) as f64 / self.documents.len() as f64
        })
    }

    /// BM25+.
    fn score(&self, count: u32, matching: f64, average: f64, length: usize) -> f64 {
        const K: f64 = 1.2;
        const B: f64 = 0.7;
        const D: f64 = 0.5;
        let total = self.documents.len() as f64;
        let relative = length as f64 / average;
        let rarity = (1.0 + (total - matching + 0.5) / (matching + 0.5)).ln();
        let count = f64::from(count);
        rarity * (D + count * (K + 1.0) / (count + K * (1.0 - B + B * relative)))
    }
}

/// Lowercase words, split at white space and punctuation. Symbols stay: `$home`, `c++`.
fn tokenize(text: &str) -> impl Iterator<Item = String> {
    pieces(text)
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
}

fn pieces(text: &str) -> impl Iterator<Item = &str> {
    static BREAKS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[\n\r\p{Z}\p{P}]+").expect("a valid pattern"));
    BREAKS.split(text).flatten()
}

/// The number of letters to insert, delete or replace to turn one into the other, or `None`
/// beyond `max`.
fn edit_distance(a: &str, b: &str, max: usize) -> Option<usize> {
    let a: Vec<u16> = a.encode_utf16().collect();
    let b: Vec<u16> = b.encode_utf16().collect();
    if max == 0 || a.len().abs_diff(b.len()) > max {
        return None;
    }
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let next = (diagonal + usize::from(x != y))
                .min(row[j] + 1)
                .min(row[j + 1] + 1);
            diagonal = std::mem::replace(&mut row[j + 1], next);
        }
    }
    row.last().copied().filter(|distance| *distance <= max)
}

/// Finds a term (a matched word, as the index has it: lowercase) in a text.
fn pattern_of(term: &str) -> Option<Regex> {
    // Terms are whole indexed words, so only match at the start of a word: "a" must not match
    // inside "match".
    let term = fancy_regex::escape(term);
    Regex::new(&format!(r"(?i)(?<![\p{{L}}\p{{N}}]){term}")).ok()
}

/// One line of `text` around the first of the terms it contains, cut to about `length` characters with … where it was cut. `None` when
/// none appears: only the title or tags matched.
fn snippet_for<'a>(
    text: &str,
    patterns: impl Iterator<Item = &'a Regex>,
    length: usize,
) -> Option<String> {
    let patterns: Vec<&Regex> = patterns.collect();
    text.lines().map(collapse).find_map(|line| {
        let at = patterns
            .iter()
            .filter_map(|pattern| Some(pattern.find(&line).ok()??.start()))
            .min()?;
        Some(around(&line, utf16_len(&line[..at]), length))
    })
}

/// `length` characters of `line`, starting a little before `at` so the match has some context
/// on the left. An emoji counts as two, and is left out where only half of it fits.
fn around(line: &str, at: usize, length: usize) -> String {
    let total = utf16_len(line);
    if total <= length {
        return line.to_owned();
    }
    let start = at.saturating_sub(length / 4).min(total - length);
    let end = start + length;
    let mut place = 0;
    let part: String = line
        .chars()
        .filter(|c| {
            let from = place;
            place += c.len_utf16();
            from >= start && place <= end
        })
        .collect();
    format!(
        "{}{}{}",
        if start > 0 { "…" } else { "" },
        part.trim(),
        if end < total { "…" } else { "" }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::parse;

    fn terms(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).into()).collect()
    }
    fn cut(text: &str, words: &[&str], length: usize) -> Option<String> {
        let patterns: Vec<Regex> = words.iter().filter_map(|word| pattern_of(word)).collect();
        snippet_for(text, patterns.iter(), length)
    }
    fn snippet(text: &str, words: &[&str]) -> Option<String> {
        cut(text, words, 100)
    }

    #[test]
    fn a_snippet_is_the_first_line_with_a_match() {
        let text = "Intro line\n\nRestart PipeWire with systemctl\nmore";
        assert_eq!(
            snippet(text, &["pipewire"]).unwrap(),
            "Restart PipeWire with systemctl"
        );
        assert_eq!(
            snippet("no match\nb then a", &["a", "b"]).unwrap(),
            "b then a"
        );
        // Symbols in a term are plain text.
        assert_eq!(snippet("run c++ build", &["c++"]).unwrap(), "run c++ build");
        assert_eq!(
            snippet("xaxb\nuse a.b here", &["a.b"]).unwrap(),
            "use a.b here"
        );
        assert_eq!(
            snippet("\n\n  First   real line \nsecond", &["title"]),
            None
        );
        assert_eq!(snippet("", &["title"]), None);
    }

    #[test]
    fn a_long_line_is_cut_around_the_match() {
        let line = format!("{}needle{}", "x ".repeat(100), " y".repeat(100));
        let snippet = cut(&line, &["needle"], 40).unwrap();
        assert!(snippet.contains("needle"));
        assert!(snippet.starts_with('…') && snippet.ends_with('…'));
        assert!(snippet.chars().count() <= 42);
        let line = format!("{} needle", "a".repeat(200));
        assert!(cut(&line, &["needle"], 40).unwrap().ends_with("needle"));
    }

    fn runbook(name: &str, text: &str) -> Runbook {
        parse(text, Path::new(name))
    }
    fn folder() -> Vec<Runbook> {
        vec![
            runbook(
                "/n/audio.md",
                "---\ntitle: Fix audio\ntags: [pipewire, sound]\n---\n\nAfter a kernel update.\n\n```bash\nsystemctl --user restart wireplumber\n```\n",
            ),
            runbook(
                "/n/devbox.md",
                "---\ntitle: New dev box\n---\n\nInstall git and node.\n",
            ),
        ]
    }
    fn index() -> RunbookIndex {
        let mut index = RunbookIndex::new();
        index.load(folder());
        index
    }
    fn paths(index: &RunbookIndex, query: &str) -> Vec<String> {
        index
            .search(query)
            .iter()
            .map(|hit| hit.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn finds_runbooks_by_title_tags_and_content() {
        let index = index();
        for (query, found) in [
            ("dev box", &["devbox.md"][..]),
            ("sound", &["audio.md"]),
            ("wireplumber", &["audio.md"]),
            ("git", &["devbox.md"]),
            // Prefixes and small typos; every word is needed.
            ("wirepl", &["audio.md"]),
            ("kernal", &["audio.md"]),
            ("kernel node", &[]),
            ("   ", &[]),
        ] {
            assert_eq!(paths(&index, query), found, "{query}");
        }
    }

    #[test]
    fn returns_a_snippet_and_the_words_it_matched() {
        let index = index();
        assert_eq!(
            index.search("restart"),
            vec![SearchResult {
                path: "/n/audio.md".into(),
                title: "Fix audio".into(),
                snippet: "systemctl --user restart wireplumber".into(),
                terms: terms(&["restart"]),
            }]
        );
        assert_eq!(index.search("wirepl")[0].terms, ["wireplumber"]);
        assert_eq!(index.search("kernal")[0].terms, ["kernel"]);
        // Only the title or the tags matched.
        assert_eq!(index.search("fix")[0].snippet, "After a kernel update.");
        assert_eq!(index.search("sound")[0].snippet, "After a kernel update.");
    }

    #[test]
    fn a_word_typed_twice_counts_once() {
        let index = index();
        let score = |query| {
            index
                .search(query)
                .into_iter()
                .map(|hit| hit.path)
                .collect::<Vec<_>>()
        };
        assert_eq!(score("audio"), score("audio audio"));
    }

    #[test]
    fn ranks_a_title_match_first() {
        let mut index = index();
        index.update(&runbook(
            "/n/z.md",
            "---\ntitle: Other\n---\n\naudio audio\n",
        ));
        assert_eq!(paths(&index, "audio"), ["audio.md", "z.md"]);
    }

    #[test]
    fn keeps_a_save_made_while_the_folder_was_being_read() {
        let mut index = RunbookIndex::new();
        let read = folder();
        index.update(&runbook("/n/devbox.md", "now with zsh"));
        index.load(read);
        assert_eq!(paths(&index, "zsh"), ["devbox.md"]);
        assert_eq!(paths(&index, "git"), [""; 0]);
    }

    #[test]
    fn stays_current_as_runbooks_are_saved_renamed_and_deleted() {
        let mut index = index();
        index.update(&runbook(
            "/n/devbox.md",
            "```bash\nbrew install ripgrep\n```",
        ));
        assert_eq!(paths(&index, "ripgrep"), ["devbox.md"]);
        assert_eq!(paths(&index, "git"), [""; 0]);

        let renamed = runbook("/n/laptop.md", "```bash\nbrew install ripgrep\n```");
        index.rename(Path::new("/n/devbox.md"), &renamed);
        assert_eq!(paths(&index, "ripgrep"), ["laptop.md"]);
        index.remove(Path::new("/n/laptop.md"));
        assert_eq!(paths(&index, "ripgrep"), [""; 0]);
    }
}
