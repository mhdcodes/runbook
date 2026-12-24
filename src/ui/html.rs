//! What is selected on the page as HTML, so that it keeps its formatting where it is pasted.

use std::cell::Cell;
use std::ops::Range;

use super::text::{Align, Span};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tag {
    Paragraph,
    Heading(u8),
    Quote,
    Bullets,
    Numbers(u32),
    Item,
    /// Its texts are lines.
    Code,
    Table,
    Row,
    Cell {
        head: bool,
        align: Align,
    },
}

/// What a text is in, from the outside in. Each has a number, to tell it from the next one.
pub type Place = Vec<(u64, Tag)>;

pub fn numbered(tag: Tag) -> (u64, Tag) {
    thread_local! {
        static LAST: Cell<u64> = const { Cell::new(0) };
    }
    let next = LAST.get() + 1;
    LAST.set(next);
    (next, tag)
}

/// How a text is written, beside its letters.
#[derive(Clone, Copy)]
pub struct Looks<'a> {
    pub spans: &'a [Span],
    /// The weight of what isn't strong.
    pub weight: f32,
    pub links: &'a [String],
}

pub struct Html {
    written: String,
    open: Place,
}

impl Html {
    pub fn new() -> Self {
        Self {
            written: "<meta charset='utf-8'>".to_owned(),
            open: Vec::new(),
        }
    }

    /// Goes to a place. True if it was there already.
    fn enter(&mut self, place: &[(u64, Tag)]) -> bool {
        let same = self
            .open
            .iter()
            .zip(place)
            .take_while(|(open, wanted)| open == wanted)
            .count();
        let stays = same == place.len() && same == self.open.len();
        self.close(same);
        for &(number, tag) in &place[same..] {
            self.written.push_str(&start(tag));
            self.open.push((number, tag));
        }
        stays
    }

    fn close(&mut self, left: usize) {
        for (_, tag) in self.open.drain(left..).rev() {
            self.written.push_str(end(tag));
        }
    }

    /// `part` of a text.
    pub fn text(&mut self, place: &[(u64, Tag)], text: &str, part: Range<usize>, looks: Looks) {
        if self.enter(place) && matches!(place.last(), Some((_, Tag::Code))) {
            self.written.push('\n');
        }
        let mut link = None;
        let mut at = 0;
        for span in looks.spans {
            let range = at.max(part.start)..(at + span.len).min(part.end);
            at += span.len;
            let Some(text) = text.get(range).filter(|text| !text.is_empty()) else {
                continue;
            };
            if link != span.style.link {
                self.end_link(link);
                link = span.style.link;
                if let Some(target) = link.and_then(|link| looks.links.get(link)) {
                    let target = crate::links::external_url(target).unwrap_or(target.clone());
                    self.written
                        .push_str(&format!("<a href=\"{}\">", escaped(&target)));
                }
            }
            let style = &span.style;
            let marks = [
                (style.font.weight.0 > looks.weight, "strong"),
                (style.font.style == gpui::FontStyle::Italic, "em"),
                (style.strike, "s"),
                (style.pill.is_some(), "code"),
            ];
            let marks: Vec<_> = marks.iter().filter(|mark| mark.0).collect();
            for (_, name) in &marks {
                self.written.push_str(&format!("<{name}>"));
            }
            self.written.push_str(&escaped(text).replace('\n', "<br>"));
            for (_, name) in marks.iter().rev() {
                self.written.push_str(&format!("</{name}>"));
            }
        }
        self.end_link(link);
        // One without spans of its own.
        if looks.spans.is_empty() {
            let text = text.get(part).unwrap_or_default();
            self.written.push_str(&escaped(text));
        }
    }

    fn end_link(&mut self, link: Option<usize>) {
        if link.is_some() {
            self.written.push_str("</a>");
        }
    }

    pub fn image(&mut self, place: &[(u64, Tag)], url: &str, alt: &str) {
        self.enter(place);
        self.written.push_str(&image(url, alt));
    }

    /// Between two texts on a line.
    pub fn space(&mut self) {
        self.written.push(' ');
    }

    pub fn finish(mut self) -> String {
        self.close(0);
        self.written
    }
}

pub fn image(url: &str, alt: &str) -> String {
    format!("<img src=\"{}\" alt=\"{}\">", escaped(url), escaped(alt))
}

pub fn link(url: &str, label: &str) -> String {
    format!(
        "<meta charset='utf-8'><a href=\"{}\">{}</a>",
        escaped(url),
        escaped(label)
    )
}

fn start(tag: Tag) -> String {
    match tag {
        Tag::Paragraph => "<p>".to_owned(),
        Tag::Heading(level) => format!("<h{level}>"),
        Tag::Quote => "<blockquote>".to_owned(),
        Tag::Bullets => "<ul>".to_owned(),
        Tag::Numbers(1) => "<ol>".to_owned(),
        Tag::Numbers(first) => format!("<ol start=\"{first}\">"),
        Tag::Item => "<li>".to_owned(),
        Tag::Code => "<pre><code>".to_owned(),
        Tag::Table => "<table>".to_owned(),
        Tag::Row => "<tr>".to_owned(),
        Tag::Cell { head, align } => {
            let name = if head { "th" } else { "td" };
            match align {
                Align::Left => format!("<{name}>"),
                Align::Centre => format!("<{name} style=\"text-align:center\">"),
                Align::Right => format!("<{name} style=\"text-align:right\">"),
            }
        }
    }
}

fn end(tag: Tag) -> &'static str {
    match tag {
        Tag::Paragraph => "</p>",
        Tag::Heading(1) => "</h1>",
        Tag::Heading(2) => "</h2>",
        Tag::Heading(3) => "</h3>",
        Tag::Heading(4) => "</h4>",
        Tag::Heading(5) => "</h5>",
        Tag::Heading(_) => "</h6>",
        Tag::Quote => "</blockquote>",
        Tag::Bullets => "</ul>",
        Tag::Numbers(_) => "</ol>",
        Tag::Item => "</li>",
        Tag::Code => "</code></pre>",
        Tag::Table => "</table>",
        Tag::Row => "</tr>",
        Tag::Cell { head: true, .. } => "</th>",
        Tag::Cell { .. } => "</td>",
    }
}

fn escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAIN: Looks = Looks {
        spans: &[],
        weight: 400.,
        links: &[],
    };

    #[test]
    fn opens_and_closes_what_a_text_is_in() {
        let mut html = Html::new();
        let list = [(1, Tag::Bullets), (2, Tag::Item)];
        let nested = [list[0], list[1], (3, Tag::Numbers(4)), (4, Tag::Item)];
        html.text(&list, "a<b", 0..3, PLAIN);
        html.text(&nested, "one", 0..3, PLAIN);
        html.text(&[list[0], (5, Tag::Item)], "xtwo", 1..4, PLAIN);
        assert_eq!(
            html.finish(),
            "<meta charset='utf-8'><ul><li>a&lt;b<ol start=\"4\"><li>one</li></ol></li>\
             <li>two</li></ul>"
        );
    }

    #[test]
    fn keeps_lines_of_code_together() {
        let mut html = Html::new();
        html.text(&[(1, Tag::Code)], "a", 0..1, PLAIN);
        html.text(&[(1, Tag::Code)], "b", 0..1, PLAIN);
        html.text(&[(2, Tag::Code)], "c", 0..1, PLAIN);
        assert!(
            html.finish()
                .ends_with("<pre><code>a\nb</code></pre><pre><code>c</code></pre>")
        );
    }
}
