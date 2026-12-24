//! Marks the words in a search snippet that the search matched, for the sidebar. The terms
//! come with each result: the indexed words it matched, so a prefix (`pipew`) or a typo
//! (`pipwire`) marks the word it found (`pipewire`).

use std::collections::HashSet;
use std::ops::Range;

use unicode_normalization::char::is_combining_mark;

use crate::format::preview::is_letter_or_number;

/// A character of a word as the sidebar splits them: letters (with their combining marks) and
/// numbers.
fn in_word(c: char) -> bool {
    is_letter_or_number(c) || is_combining_mark(c)
}

/// The byte ranges of the words in the text.
fn words(text: &str) -> Vec<Range<usize>> {
    let mut words: Vec<Range<usize>> = Vec::new();
    for (at, c) in text.char_indices().filter(|(_, c)| in_word(*c)) {
        let end = at + c.len_utf8();
        match words.last_mut() {
            Some(word) if word.end == at => word.end = end,
            _ => words.push(at..end),
        }
    }
    words
}

/// The index keeps symbols inside a term (`$home`, `c++`); a snippet word is only the letters
/// and numbers, so compare those.
fn words_of(terms: &[String]) -> HashSet<String> {
    terms
        .iter()
        .map(|term| term.to_lowercase())
        .flat_map(|term| {
            words(&term)
                .into_iter()
                .map(|at| term[at].to_owned())
                .collect::<Vec<_>>()
        })
        .collect()
}

/// A snippet shortened so its first match is near the start: the sidebar shows only its first
/// few dozen characters. It starts at a word up to 12 characters ahead of the match, marked
/// with "…" where text was cut.
pub fn around_match(text: &str, terms: &[String]) -> String {
    const BEFORE: usize = 12;
    let matched = words_of(terms);
    let Some(word) = words(text)
        .into_iter()
        .find(|at| matched.contains(&text[at.clone()].to_lowercase()))
    else {
        return text.to_owned();
    };
    // Counted as the web does: an emoji is two.
    let ahead = &text[..word.start];
    let length = ahead.encode_utf16().count();
    if length <= BEFORE + 1 {
        return text.to_owned();
    }
    let mut place = 0;
    let near: Vec<(usize, char)> = ahead
        .char_indices()
        .filter(|(_, c)| {
            place += c.len_utf16();
            place > length - BEFORE
        })
        .collect();
    let start = near
        .windows(2)
        .find(|pair| pair[0].1.is_whitespace() && !pair[1].1.is_whitespace())
        .map_or(word.start, |pair| pair[1].0);
    format!("…{}", text[start..].trim_start_matches('…'))
}

/// The byte ranges of the matched words, neighbours joined.
pub fn highlight(text: &str, terms: &[String]) -> Vec<Range<usize>> {
    let matched = words_of(terms);
    words(text)
        .into_iter()
        .filter(|at| matched.contains(&text[at.clone()].to_lowercase()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn terms(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).into()).collect()
    }

    #[test]
    fn starts_within_twelve_characters_of_the_match() {
        for (text, cut) in [
            ("one two three words12345 match", "…words12345 match"),
            ("one two three words123456 match", "…match"),
            ("one two three words1234🎉 match", "…match"),
        ] {
            assert_eq!(around_match(text, &terms(&["match"])), cut);
        }
    }

    #[test]
    fn marks_whole_words_ignoring_case() {
        for (text, words, marked) in [
            (
                "Restart PipeWire first",
                &["pipewire"][..],
                &["PipeWire"][..],
            ),
            (
                "apt install pipewire-audio wireplumber",
                &["audio", "wireplumber"],
                &["audio", "wireplumber"],
            ),
            ("wireplumber", &["wire"], &[]),
            ("echo $HOME", &["$home"], &["HOME"]),
            ("नमस्ते दुनिया", &["नमस्ते"], &["नमस्ते"]),
            ("sink sink!", &["sink"], &["sink", "sink"]),
            ("Welcome", &[], &[]),
            ("", &["x"], &[]),
        ] {
            let found: Vec<&str> = highlight(text, &terms(words))
                .into_iter()
                .map(|at| &text[at])
                .collect();
            assert_eq!(found, marked, "{text}");
        }
    }

    #[test]
    fn starts_a_little_before_the_first_match() {
        for (text, expected) in [
            (
                "…ernel update the sound sometimes disappears. Restart PipeWire first;",
                "…Restart PipeWire first;",
            ),
            ("Restart PipeWire first", "Restart PipeWire first"),
            ("No match here", "No match here"),
            ("aaaaaaaaaaaaaaaaaaaaaaaa pipewire", "…pipewire"),
        ] {
            assert_eq!(around_match(text, &terms(&["pipewire"])), expected);
        }
    }
}
