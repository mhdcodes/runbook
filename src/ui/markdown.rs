//! Markdown cells: rendered as prose, and coloured while they are edited.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use base64::Engine;
use gpui::prelude::*;
use gpui::{
    AnyElement, Bounds, Div, ElementId, Image, ImageFormat, MouseButton, Pixels, Window, canvas,
    div, img,
};
use markdown_it::parser::inline::{Text, TextSpecial};
use markdown_it::plugins::cmark::block::blockquote::Blockquote;
use markdown_it::plugins::cmark::block::code::CodeBlock;
use markdown_it::plugins::cmark::block::fence::CodeFence;
use markdown_it::plugins::cmark::block::heading::ATXHeading;
use markdown_it::plugins::cmark::block::hr::ThematicBreak;
use markdown_it::plugins::cmark::block::lheading::SetextHeader;
use markdown_it::plugins::cmark::block::list::{BulletList, ListItem, OrderedList};
use markdown_it::plugins::cmark::block::paragraph::Paragraph;
use markdown_it::plugins::cmark::inline::autolink::Autolink;
use markdown_it::plugins::cmark::inline::backticks::CodeInline;
use markdown_it::plugins::cmark::inline::emphasis::{Em, Strong};
use markdown_it::plugins::cmark::inline::image::Image as ImageNode;
use markdown_it::plugins::cmark::inline::link::Link;
use markdown_it::plugins::cmark::inline::newline::{Hardbreak, Softbreak};
use markdown_it::plugins::extra::strikethrough::Strikethrough;
use markdown_it::plugins::extra::tables::{ColumnAlignment, Table, TableHead};
use markdown_it::{MarkdownIt, Node};

use super::html::{Place, Tag, numbered};
use super::selection::{self, After, Grab};
use super::text::{Align, RichText, Span, Style, ch, words};
use super::theme::{
    ACC, BODY, FAINT, INK, MUTED, R_INSET, RAISE, RULE, RULE_SOFT, TERM, hex, inset_edge, italic,
    mono_font, sans_font, z,
};
use super::widgets::ScrollX;

thread_local! {
    /// What cells render: CommonMark with tables and strikethrough, and no raw HTML.
    static RENDERER: MarkdownIt = {
        let mut parser = commonmark();
        markdown_it::plugins::extra::tables::add(&mut parser);
        markdown_it::plugins::extra::strikethrough::add(&mut parser);
        parser
    };
    /// What the editor colours: plain CommonMark.
    static EDITOR: MarkdownIt = commonmark();
}

fn commonmark() -> MarkdownIt {
    let mut parser = MarkdownIt::new();
    markdown_it::plugins::cmark::add(&mut parser);
    parser
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Marks {
    strong: bool,
    em: bool,
    code: bool,
    strike: bool,
    link: Option<usize>,
}

/// A paragraph's text, with how each part of it looks.
#[derive(Clone, Debug, Default, PartialEq)]
struct Inline {
    text: String,
    runs: Vec<(usize, Marks)>,
    links: Vec<String>,
}

impl Inline {
    fn push(&mut self, text: &str, marks: Marks) {
        let start = self.text.len();
        for c in text.chars() {
            // Whitespace collapses, as it does in a page.
            let c = if matches!(c, '\n' | '\t') { ' ' } else { c };
            if c == ' ' && (self.text.is_empty() || self.text.ends_with([' ', '\n'])) {
                continue;
            }
            self.text.push(c);
        }
        self.mark(start, marks);
    }

    fn mark(&mut self, start: usize, marks: Marks) {
        let len = self.text.len() - start;
        match self.runs.last_mut() {
            _ if len == 0 => {}
            Some((last, known)) if *known == marks => *last += len,
            _ => self.runs.push((len, marks)),
        }
    }

    fn line_break(&mut self) {
        let start = self.text.len();
        self.text.push('\n');
        self.mark(start, Marks::default());
    }
}

#[derive(Clone, Debug)]
enum Part {
    Text(Inline),
    Image(Picture),
}

/// An image in the text itself.
#[derive(Clone, Debug)]
struct Picture {
    image: Arc<Image>,
    url: String,
    alt: String,
    link: Option<String>,
}

#[derive(Clone, Debug)]
enum Block {
    /// Text with no paragraph around it, as in a tight list.
    Plain(Vec<Part>),
    Paragraph(Vec<Part>),
    Heading(u8, Vec<Part>),
    /// Numbered from `start`, or bullets.
    List {
        start: Option<u32>,
        items: Vec<Vec<Block>>,
    },
    Quote(Vec<Block>),
    Code(String),
    Rule,
    Table {
        columns: Vec<Align>,
        head: Vec<Inline>,
        rows: Vec<Vec<Inline>>,
    },
}

/// A markdown cell's parsed source.
#[derive(Clone, Debug)]
pub struct Document(Vec<Block>);

impl Document {
    pub fn parse(source: &str) -> Self {
        Self(RENDERER.with(|parser| blocks(&parser.parse(source).children)))
    }
}

fn is_inline(node: &Node) -> bool {
    node.is::<Text>()
        || node.is::<TextSpecial>()
        || node.is::<Em>()
        || node.is::<Strong>()
        || node.is::<Strikethrough>()
        || node.is::<CodeInline>()
        || node.is::<Link>()
        || node.is::<Autolink>()
        || node.is::<ImageNode>()
        || node.is::<Softbreak>()
        || node.is::<Hardbreak>()
}

fn blocks(nodes: &[Node]) -> Vec<Block> {
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(node) = nodes.get(at) {
        // A tight list's items have their text without a paragraph around it.
        let inline = nodes[at..]
            .iter()
            .take_while(|node| is_inline(node))
            .count();
        if inline > 0 {
            found.push(Block::Plain(parts(&nodes[at..at + inline])));
            at += inline;
            continue;
        }
        at += 1;
        if node.is::<Paragraph>() {
            found.push(Block::Paragraph(parts(&node.children)));
        } else if let Some(heading) = node.cast::<ATXHeading>() {
            found.push(Block::Heading(heading.level, parts(&node.children)));
        } else if let Some(heading) = node.cast::<SetextHeader>() {
            found.push(Block::Heading(heading.level, parts(&node.children)));
        } else if node.is::<BulletList>() || node.is::<OrderedList>() {
            found.push(Block::List {
                start: node.cast::<OrderedList>().map(|list| list.start),
                items: node
                    .children
                    .iter()
                    .map(|item| blocks(&item.children))
                    .collect(),
            });
        } else if node.is::<Blockquote>() {
            found.push(Block::Quote(blocks(&node.children)));
        } else if let Some(code) = node.cast::<CodeFence>() {
            found.push(Block::Code(code.content.clone()));
        } else if let Some(code) = node.cast::<CodeBlock>() {
            found.push(Block::Code(code.content.clone()));
        } else if node.is::<ThematicBreak>() {
            found.push(Block::Rule);
        } else if let Some(table) = node.cast::<Table>() {
            let cells = |row: &Node| {
                row.children
                    .iter()
                    .map(|cell| text_of(&cell.children))
                    .collect()
            };
            let (mut head, mut rows) = (Vec::new(), Vec::new());
            for section in &node.children {
                for row in &section.children {
                    if section.is::<TableHead>() {
                        head = cells(row)
                    } else {
                        rows.push(cells(row))
                    }
                }
            }
            let columns = table.alignments.iter().map(|alignment| match alignment {
                ColumnAlignment::Right => Align::Right,
                ColumnAlignment::Center => Align::Centre,
                _ => Align::Left,
            });
            found.push(Block::Table {
                columns: columns.collect(),
                head,
                rows,
            });
        }
    }
    found
}

/// The text of a table cell, where an image is its description.
fn text_of(nodes: &[Node]) -> Inline {
    let mut inline = Inline::default();
    for part in parts(nodes) {
        if let Part::Text(text) = part {
            let links = inline.links.len();
            inline.text.push_str(&text.text);
            inline
                .runs
                .extend(text.runs.into_iter().map(|(len, marks)| {
                    (
                        len,
                        Marks {
                            link: marks.link.map(|link| link + links),
                            ..marks
                        },
                    )
                }));
            inline.links.extend(text.links);
        }
    }
    inline
}

fn parts(nodes: &[Node]) -> Vec<Part> {
    let mut found = vec![Part::Text(Inline::default())];
    collect(nodes, Marks::default(), &mut found);
    found.retain(|part| !matches!(part, Part::Text(text) if text.text.trim().is_empty()));
    found
}

fn collect(nodes: &[Node], marks: Marks, found: &mut Vec<Part>) {
    for node in nodes {
        if !matches!(found.last(), Some(Part::Text(_))) {
            found.push(Part::Text(Inline::default()));
        }
        let Some(Part::Text(inline)) = found.last_mut() else {
            continue;
        };
        if let Some(text) = node.cast::<Text>() {
            inline.push(&text.content, marks);
        } else if let Some(text) = node.cast::<TextSpecial>() {
            inline.push(&text.content, marks);
        } else if node.is::<Softbreak>() {
            inline.push(" ", marks);
        } else if node.is::<Hardbreak>() {
            inline.line_break();
        } else if node.is::<CodeInline>() {
            collect(
                &node.children,
                Marks {
                    code: true,
                    ..marks
                },
                found,
            );
        } else if node.is::<Em>() {
            collect(&node.children, Marks { em: true, ..marks }, found);
        } else if node.is::<Strong>() {
            collect(
                &node.children,
                Marks {
                    strong: true,
                    ..marks
                },
                found,
            );
        } else if node.is::<Strikethrough>() {
            collect(
                &node.children,
                Marks {
                    strike: true,
                    ..marks
                },
                found,
            );
        } else if let Some(url) = node
            .cast::<Link>()
            .map(|link| &link.url)
            .or_else(|| node.cast::<Autolink>().map(|link| &link.url))
        {
            inline.links.push(url.clone());
            let link = Some(inline.links.len() - 1);
            collect(&node.children, Marks { link, ..marks }, found);
        } else if let Some(image) = node.cast::<ImageNode>() {
            // Pictures in the text itself are shown. Others would have to be fetched, which a
            // note never does: their description stands in for them.
            let mut description = Vec::new();
            collect(&node.children, marks, &mut description);
            match embedded_image(&image.url) {
                Some(shown) => {
                    let link = marks.link.and_then(|link| inline.links.get(link).cloned());
                    let words = description.iter().filter_map(|part| match part {
                        Part::Text(text) => Some(text.text.as_str()),
                        Part::Image(_) => None,
                    });
                    let alt = words.collect();
                    found.push(Part::Image(Picture {
                        image: shown,
                        url: image.url.clone(),
                        alt,
                        link,
                    }));
                }
                None => {
                    let Some(Part::Text(inline)) = found.last_mut() else {
                        continue;
                    };
                    for part in description {
                        if let Part::Text(text) = part {
                            inline.push(&text.text, marks);
                        }
                    }
                }
            }
        }
    }
}

/// A `data:image/png;base64,…` address.
fn embedded_image(url: &str) -> Option<Arc<Image>> {
    let (kind, data) = url.strip_prefix("data:image/")?.split_once(";base64,")?;
    let format = match kind {
        "png" => ImageFormat::Png,
        "gif" => ImageFormat::Gif,
        "jpeg" => ImageFormat::Jpeg,
        "webp" => ImageFormat::Webp,
        _ => return None,
    };
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .ok()?;
    Some(Arc::new(Image::from_bytes(format, bytes)))
}

/// Heading sizes: font, line, letter-spacing.
pub fn heading_size(level: u8) -> (f32, f32, f32) {
    match level {
        1 => (24., 32., -0.015),
        2 => (20., 28., -0.01),
        3 => (17., 28., 0.),
        _ => (16., 28., 0.),
    }
}

pub fn prose_style() -> Style {
    Style::new(sans_font(400.), z(16.), hex(BODY))
}

struct Renderer<'a> {
    window: &'a Window,
    next: usize,
    /// What is drawn now is in.
    place: Place,
}

#[derive(Clone, Copy)]
struct Look {
    colour: u32,
    weight: f32,
    size: f32,
    line: f32,
    tracking: f32,
    align: Align,
    balance: bool,
    after: After,
}

const PROSE: Look = Look {
    colour: BODY,
    weight: 400.,
    size: 16.,
    line: 28.,
    tracking: 0.,
    align: Align::Left,
    balance: false,
    after: After::Paragraph,
};

/// The cell's prose. Ids are given in order, so the caller puts it in an element with its own.
pub fn render(document: &Document, window: &Window) -> Div {
    let mut renderer = Renderer {
        window,
        next: 0,
        place: Place::new(),
    };
    let mut column = div().flex().flex_col().w_full();
    let mut after_heading = false;
    for (at, block) in document.0.iter().enumerate() {
        let heading = matches!(block, Block::Heading(..));
        let gap = match at {
            0 => 0.,
            _ if heading => 32.,
            _ if after_heading => 8.,
            _ => 16.,
        };
        after_heading = heading;
        column = column.child(renderer.block(block, BODY).mt(z(gap)));
    }
    column
}

impl Renderer<'_> {
    fn id(&mut self) -> ElementId {
        self.next += 1;
        ElementId::NamedInteger("part".into(), self.next as u64)
    }

    fn within<R>(&mut self, tag: Tag, draw: impl FnOnce(&mut Self) -> R) -> R {
        self.place.push(numbered(tag));
        let drawn = draw(self);
        self.place.pop();
        drawn
    }

    /// Blocks inside a quote or a list item: only headings have room around them.
    fn nested(&mut self, blocks: &[Block], colour: u32) -> Div {
        let mut column = div().flex().flex_col().min_w_0();
        let mut after_heading = false;
        for (at, block) in blocks.iter().enumerate() {
            let heading = matches!(block, Block::Heading(..));
            let gap = if heading && at > 0 {
                32.
            } else if after_heading {
                8.
            } else {
                0.
            };
            after_heading = heading;
            column = column.child(self.block(block, colour).mt(z(gap)));
        }
        column
    }

    fn block(&mut self, block: &Block, colour: u32) -> Div {
        let base = prose_style();
        match block {
            Block::Plain(parts) => {
                self.parts(parts, Look { colour, ..PROSE })
                    .max_w(ch(66., &base, self.window))
            }
            Block::Paragraph(parts) => self
                .within(Tag::Paragraph, |this| {
                    this.parts(parts, Look { colour, ..PROSE })
                })
                .max_w(ch(66., &base, self.window)),
            Block::Heading(level, parts) => {
                let (size, line, tracking) = heading_size(*level);
                let look = Look {
                    colour: INK,
                    weight: 650.,
                    size,
                    line,
                    tracking,
                    balance: true,
                    ..PROSE
                };
                self.within(Tag::Heading(*level), |this| this.parts(parts, look))
            }
            Block::List { start, items } => {
                let mut list = div()
                    .flex()
                    .flex_col()
                    .pl(z(22.))
                    .max_w(ch(64., &base, self.window))
                    .gap(z(4.));
                self.place.push(numbered(match start {
                    Some(start) => Tag::Numbers(*start),
                    None => Tag::Bullets,
                }));
                for (at, item) in items.iter().enumerate() {
                    let marker = match start {
                        Some(start) => div()
                            .absolute()
                            .top_0()
                            .right_full()
                            .pr(z(4.5))
                            .whitespace_nowrap()
                            .text_size(z(16.))
                            .line_height(z(28.))
                            .text_color(hex(FAINT))
                            .child(format!("{}.", *start as usize + at)),
                        None => div()
                            .absolute()
                            .top(z(11.5))
                            .left(z(-14.))
                            .size(z(5.5))
                            .rounded_full()
                            .bg(hex(FAINT)),
                    };
                    let content = self.within(Tag::Item, |this| this.nested(item, colour));
                    list = list.child(content.relative().min_h(z(28.)).child(marker));
                }
                self.place.pop();
                list
            }
            Block::Quote(blocks) => {
                let content = self.within(Tag::Quote, |this| this.nested(blocks, MUTED));
                div()
                    .border_l(z(2.))
                    .border_color(hex(RULE))
                    .pl(z(14.))
                    .child(content)
            }
            Block::Code(code) => {
                let place = self.within(Tag::Code, |this| this.place.clone());
                let code = code
                    .strip_suffix('\n')
                    .unwrap_or(code)
                    .replace('\t', "        ");
                div().flex().flex_col().child(
                    div()
                        .relative()
                        .rounded(z(R_INSET))
                        .bg(hex(TERM))
                        .shadow(inset_edge(hex(RULE_SOFT)))
                        .child(ScrollX::new(
                            self.id(),
                            div()
                                .px(z(16.))
                                .py(z(10.))
                                .children(code.split('\n').enumerate().map(|(at, line)| {
                                    div().h(z(22.)).flex_none().flex().child(
                                        words(
                                            ("line", at),
                                            line.to_owned(),
                                            mono_font(400.),
                                            (14., 22.),
                                            hex(INK),
                                        )
                                        .place(place.clone())
                                        .unwrapped(),
                                    )
                                })),
                        )),
                )
            }
            Block::Rule => div().border_t(z(1.)).border_color(hex(RULE)),
            Block::Table {
                columns,
                head,
                rows,
            } => self.table(columns, head, rows, colour),
        }
    }

    fn table(
        &mut self,
        columns: &[Align],
        head: &[Inline],
        rows: &[Vec<Inline>],
        colour: u32,
    ) -> Div {
        let count = columns.len().max(head.len());
        let aligned = |at: usize| columns.get(at).copied().unwrap_or_default();
        let mut widths = vec![Pixels::ZERO; count];
        let mut lines = Vec::new();
        self.place.push(numbered(Tag::Table));
        for (row, cells) in std::iter::once(head)
            .chain(rows.iter().map(Vec::as_slice))
            .enumerate()
        {
            let mut line = Vec::new();
            self.place.push(numbered(Tag::Row));
            for (at, width) in widths.iter_mut().enumerate() {
                let align = match (row, aligned(at)) {
                    // A heading with no alignment of its own is centred.
                    (0, Align::Left) => Align::Centre,
                    (_, align) => align,
                };
                let look = Look {
                    colour,
                    weight: if row == 0 { 700. } else { 400. },
                    align,
                    after: if at + 1 == count {
                        After::Line
                    } else {
                        After::Tab
                    },
                    ..PROSE
                };
                let empty = Inline::default();
                let head = row == 0;
                let text = self.within(Tag::Cell { head, align }, |this| {
                    this.text(cells.get(at).unwrap_or(&empty), look)
                });
                *width = (*width).max(text.natural_width(self.window).ceil() + z(25.));
                line.push(text);
            }
            self.place.pop();
            lines.push(line);
        }
        self.place.pop();
        let rule = hex(RULE);
        div().flex().child(
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .border_t(z(1.))
                .border_l(z(1.))
                .border_color(rule)
                .children(lines.into_iter().map(|line| {
                    div()
                        .flex()
                        .children(line.into_iter().zip(&widths).map(|(text, width)| {
                            div()
                                .flex_shrink(1.)
                                .min_w_0()
                                .w(*width)
                                .border_r(z(1.))
                                .border_b(z(1.))
                                .border_color(rule)
                                .px(z(12.))
                                .py(z(4.))
                                .child(div().w_full().child(text.w_full()))
                        }))
                })),
        )
    }

    fn parts(&mut self, parts: &[Part], look: Look) -> Div {
        let mut column = div().flex().flex_col();
        for part in parts {
            column = column.child(match part {
                Part::Text(inline) => self.text(inline, look).w_full(),
                Part::Image(picture) => self.picture(picture),
            });
        }
        column
    }

    fn picture(&mut self, picture: &Picture) -> AnyElement {
        let id = self.id();
        let place = self.place.clone();
        let Picture {
            image,
            url,
            alt,
            link,
        } = picture.clone();
        let whole = link.map(|link| crate::links::external_url(&link).unwrap_or(link));
        let area = Rc::new(Cell::new(Bounds::default()));
        let seen = area.clone();
        let (shown_url, shown_alt) = (url.clone(), alt.clone());
        let placed = canvas(
            move |bounds, _, _| seen.set(bounds),
            move |_, (), _, _| selection::paint_image(place, shown_url, shown_alt),
        );
        let target = whole.clone();
        let shown = img(image.clone()).max_w_full();
        // As wide as the image, or a press beside it would be on it.
        let shown = div()
            .id(id)
            .relative()
            .max_w_full()
            .child(placed.absolute().inset_0())
            .child(shown)
            .on_mouse_down(MouseButton::Left, move |event, _, cx| {
                let grab = match &target {
                    Some(url) => {
                        cx.stop_propagation();
                        Grab::Link {
                            url: url.clone(),
                            label: alt.clone(),
                        }
                    }
                    None => Grab::Image {
                        image: image.clone(),
                        url: url.clone(),
                        alt: alt.clone(),
                        area: area.get(),
                    },
                };
                selection::pressed_on(event.position, grab);
            })
            .when_some(whole, |shown, url| {
                shown.cursor_pointer().on_click(move |event, _, cx| {
                    cx.stop_propagation();
                    let moved = matches!(event, gpui::ClickEvent::Mouse(click)
                        if (click.up.position - click.down.position).magnitude() > 3.);
                    if !moved && let Some(url) = crate::links::external_url(&url) {
                        cx.open_url(&url);
                    }
                })
            });
        div().flex().child(shown).into_any_element()
    }

    fn text(&mut self, inline: &Inline, look: Look) -> RichText {
        let mut base = Style::new(sans_font(look.weight), z(look.size), hex(look.colour));
        base.tracking = look.tracking;
        let spans = inline.runs.iter().map(|(len, marks)| {
            let mut style = base.clone();
            if marks.strong {
                style.font = sans_font(600.);
                style.colour = hex(INK);
            }
            if marks.link.is_some() {
                style.colour = hex(ACC);
                style.link = marks.link;
            }
            if marks.code {
                style.font = mono_font(if marks.strong { 600. } else { look.weight });
                style.size = z(14.5);
                style.colour = hex(INK);
                style.pill = Some((hex(RAISE), z(6.)));
            }
            if marks.em {
                style.font = italic(style.font);
            }
            style.strike = marks.strike;
            Span { len: *len, style }
        });
        let text = RichText::new(
            self.id(),
            inline.text.clone(),
            spans.collect(),
            base.clone(),
            z(look.line),
        )
        .links(inline.links.clone())
        .place(self.place.clone())
        .align(look.align)
        .selectable(look.after);
        if look.balance {
            text.balance()
        } else if look.after == After::Paragraph {
            text.pretty()
        } else {
            text
        }
    }
}

impl RichText {
    fn w_full(self) -> AnyElement {
        div().w_full().child(self).into_any_element()
    }
}

/// How a part of the source looks while it is edited.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Colouring {
    pub heading: bool,
    pub strong: bool,
    pub em: bool,
    pub code: bool,
    pub link: bool,
    pub quote: bool,
    /// `#`, `**`, `>`, addresses: the marks around the text.
    pub mark: bool,
}

/// The source's runs in order, and the level of the heading each line has, if any.
pub struct Highlighted {
    pub runs: Vec<(Range<usize>, Colouring)>,
    pub headings: Vec<(usize, u8)>,
}

pub fn highlight(source: &str) -> Highlighted {
    let mut bytes = vec![Colouring::default(); source.len()];
    let mut headings = Vec::new();
    EDITOR.with(|parser| {
        colour(
            &parser.parse(source).children,
            source,
            Colouring::default(),
            &mut bytes,
            &mut headings,
        );
    });
    let mut runs: Vec<(Range<usize>, Colouring)> = Vec::new();
    for (at, colouring) in bytes.into_iter().enumerate() {
        match runs.last_mut() {
            Some((range, known)) if *known == colouring => range.end = at + 1,
            _ => runs.push((at..at + 1, colouring)),
        }
    }
    Highlighted { runs, headings }
}

fn range_of(node: &Node, source: &str) -> Range<usize> {
    let (start, end) = node.srcmap.map_or((0, 0), |map| map.get_byte_offsets());
    let end = end.min(source.len());
    start.min(end)..end
}

fn colour(
    nodes: &[Node],
    source: &str,
    outer: Colouring,
    bytes: &mut [Colouring],
    headings: &mut Vec<(usize, u8)>,
) {
    let mark = Colouring {
        mark: true,
        ..outer
    };
    for node in nodes {
        let range = range_of(node, source);
        // Everything in the node but its children, which are painted over it.
        let mut own = outer;
        let mut edges = outer;
        if let Some(level) = node
            .cast::<ATXHeading>()
            .map(|heading| heading.level)
            .or_else(|| node.cast::<SetextHeader>().map(|heading| heading.level))
        {
            headings.push((source[..range.start].matches('\n').count(), level));
            own.heading = true;
            edges = Colouring { mark: true, ..own };
        } else if node.is::<Strong>() {
            own.strong = true;
            edges = Colouring { mark: true, ..own };
        } else if node.is::<Em>() {
            own.em = true;
            edges = Colouring { mark: true, ..own };
        } else if node.is::<CodeInline>() {
            own.code = true;
            edges = mark;
        } else if node.is::<Link>() || node.is::<ImageNode>() || node.is::<Autolink>() {
            own.link = true;
            edges = Colouring { mark: true, ..own };
        } else if node.is::<ThematicBreak>() || node.is::<Hardbreak>() {
            bytes[range].fill(mark);
            continue;
        } else if node.is::<CodeBlock>() {
            bytes[range].fill(Colouring {
                code: true,
                ..outer
            });
            continue;
        } else if node.is::<CodeFence>() {
            fence(source, range, outer, bytes);
            continue;
        } else if node.is::<Blockquote>() {
            own.quote = true;
            bytes[range.clone()].fill(own);
            let mut start = range.start;
            for line in source[range.clone()].split_inclusive('\n') {
                let indent = line.len() - line.trim_start().len();
                if line[indent..].starts_with('>') {
                    bytes[start + indent] = Colouring { mark: true, ..own };
                }
                start += line.len();
            }
            colour(&node.children, source, own, bytes, headings);
            continue;
        } else if node.is::<ListItem>() {
            let marker = source[range.clone()]
                .find(char::is_whitespace)
                .unwrap_or(range.len());
            bytes[range.start..range.start + marker].fill(mark);
            colour(&node.children, source, own, bytes, headings);
            continue;
        } else if node.is::<Text>() || node.is::<TextSpecial>() || node.is::<Softbreak>() {
            continue;
        }
        let inner = match (node.children.first(), node.children.last()) {
            (Some(first), Some(last)) => {
                range_of(first, source).start.max(range.start)
                    ..range_of(last, source).end.min(range.end)
            }
            _ => range.start..range.start,
        };
        if own != outer {
            bytes[range.clone()].fill(edges);
            if inner.start < inner.end {
                bytes[inner].fill(own);
            }
        }
        colour(&node.children, source, own, bytes, headings);
    }
}

/// A fenced block: its fences dimmed, its contents as code.
fn fence(source: &str, range: Range<usize>, outer: Colouring, bytes: &mut [Colouring]) {
    let code = Colouring {
        code: true,
        ..outer
    };
    let mark = Colouring {
        mark: true,
        ..outer
    };
    let text = &source[range.clone()];
    let opening = text.find(|c| c != '`' && c != '~').unwrap_or(text.len());
    bytes[range.start..range.start + opening].fill(mark);
    let Some(body) = text.find('\n') else { return };
    let last = text.rfind('\n').unwrap_or(body);
    let closing = text[last + 1..]
        .trim_start_matches([' ', '>', '\t'])
        .trim_end();
    let closed =
        last >= body && closing.len() >= opening && closing.chars().all(|c| text.starts_with(c));
    let end = if closed && opening > 0 {
        last
    } else {
        text.len()
    };
    if end > body {
        bytes[range.start + body..range.start + end].fill(code);
    }
    if closed {
        bytes[range.start + last..range.end].fill(mark);
    }
}

/// A list, a list item or a quote around a place in the source, outermost first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Container {
    pub kind: ContainerKind,
    pub range: Range<usize>,
    /// For a list item: the ranges of all of its list's items, and which one this is.
    pub items: Vec<Range<usize>>,
    pub item: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContainerKind {
    Quote,
    Bullet,
    Numbered,
}

/// The quotes and list items around `at`; none inside a fenced block.
pub fn containers_at(source: &str, at: usize) -> Vec<Container> {
    fn descend(nodes: &[Node], source: &str, at: usize, found: &mut Vec<Container>) -> bool {
        // Within a node up to the end of its last line, so a marker with nothing after it counts.
        let holds = |node: &Node| {
            let range = range_of(node, source);
            let trimmed = range.start + source[range.clone()].trim_end().len();
            let end = source[trimmed..]
                .find('\n')
                .map_or(source.len(), |end| trimmed + end);
            range.start <= at && at <= end
        };
        for node in nodes.iter().filter(|node| holds(node)) {
            if node.is::<CodeFence>() {
                return false;
            }
            if node.is::<Blockquote>() {
                let range = range_of(node, source);
                found.push(Container {
                    kind: ContainerKind::Quote,
                    range,
                    items: Vec::new(),
                    item: 0,
                });
            } else if node.is::<BulletList>() || node.is::<OrderedList>() {
                let items: Vec<_> = node
                    .children
                    .iter()
                    .map(|item| range_of(item, source))
                    .collect();
                // The last item that starts before: one's end may touch the next one's start.
                let item = node.children.iter().rposition(holds);
                let Some(item) = item else { continue };
                let kind = if node.is::<BulletList>() {
                    ContainerKind::Bullet
                } else {
                    ContainerKind::Numbered
                };
                found.push(Container {
                    kind,
                    range: items[item].clone(),
                    items,
                    item,
                });
                return descend(&node.children[item].children, source, at, found);
            }
            return descend(&node.children, source, at, found);
        }
        true
    }
    let mut found = Vec::new();
    let nodes = EDITOR.with(|parser| parser.parse(source));
    if descend(&nodes.children, source, at, &mut found) {
        found
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn first(source: &str) -> Inline {
        match Document::parse(source).0.into_iter().next() {
            Some(Block::Paragraph(parts) | Block::Heading(_, parts)) => {
                match parts.into_iter().next() {
                    Some(Part::Text(inline)) => inline,
                    other => panic!("{other:?}"),
                }
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn joins_lines_and_collapses_spaces() {
        assert_eq!(first("a   b\nc  \nd").text, "a b c\nd");
    }

    #[test]
    fn keeps_raw_html_as_text() {
        assert_eq!(first("a <b>c</b>").text, "a <b>c</b>");
    }

    #[test]
    fn finds_links_and_marks() {
        let inline = first("see **the [docs](https://e.x)** and `ls`");
        assert_eq!(inline.text, "see the docs and ls");
        assert_eq!(inline.links, ["https://e.x"]);
        let marks: Vec<_> = inline
            .runs
            .iter()
            .map(|(_, marks)| (marks.strong, marks.code, marks.link))
            .collect();
        assert_eq!(
            marks,
            [
                (false, false, None),
                (true, false, None),
                (true, false, Some(0)),
                (false, false, None),
                (false, true, None),
            ]
        );
    }

    #[test]
    fn drops_dangerous_links() {
        assert!(first("[x](javascript:alert(1))").links.is_empty());
    }

    #[test]
    fn reads_lists_tables_and_code() {
        let document =
            Document::parse("3. a\n4. b\n\n| a | b |\n|--:|---|\n| 1 | 2 |\n\n```\nx\n```\n");
        assert!(
            matches!(&document.0[0], Block::List { start: Some(3), items } if items.len() == 2)
        );
        assert!(
            matches!(&document.0[1], Block::Table { columns, rows, .. } if columns[0] == Align::Right && rows.len() == 1)
        );
        assert!(matches!(&document.0[2], Block::Code(code) if code == "x\n"));
    }

    fn coloured(source: &str, wanted: impl Fn(&Colouring) -> bool) -> Vec<&str> {
        let runs = highlight(source).runs;
        runs.into_iter()
            .filter(|(_, colouring)| wanted(colouring))
            .map(|(range, _)| &source[range])
            .collect()
    }

    #[test]
    fn dims_marks_while_editing() {
        assert_eq!(
            coloured("# Hi\n\n**a** `b` [c](d)\n\n- e\n\n> f", |c| c.mark),
            ["# ", "**", "**", "`", "`", "[", "](d)", "-", ">"]
        );
        assert_eq!(coloured("```sh\nls\n```", |c| c.mark), ["```", "\n```"]);
        assert_eq!(coloured("```sh\nls\n```", |c| c.code), ["\nls"]);
    }

    #[test]
    fn sizes_the_text_of_headings() {
        assert_eq!(
            highlight("a\n\n## b\n\nc\n===\n").headings,
            [(2, 2), (4, 1)]
        );
    }

    #[test]
    fn highlighting_covers_any_source() {
        for source in [
            "", "é **ü", "- ", "> ", "```", "```\n", "```\n`", "1.", "# ", "|a|\n|-|", "* * *",
            "[", "a  \nb",
        ] {
            let highlighted = highlight(source);
            assert_eq!(
                highlighted
                    .runs
                    .iter()
                    .map(|(range, _)| range.len())
                    .sum::<usize>(),
                source.len()
            );
            assert!(
                highlighted
                    .runs
                    .iter()
                    .all(|(range, _)| source.get(range.clone()).is_some()),
                "{source:?}"
            );
        }
    }

    #[test]
    fn finds_the_lists_and_quotes_around_a_place() {
        let kinds = |source: &str, at| {
            containers_at(source, at)
                .iter()
                .map(|c| c.kind)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            kinds("> - a", 5),
            [ContainerKind::Quote, ContainerKind::Bullet]
        );
        assert_eq!(
            kinds("1. a\n   - b", 11),
            [ContainerKind::Numbered, ContainerKind::Bullet]
        );
        assert_eq!(kinds("- a\n- ", 6), [ContainerKind::Bullet]);
        assert_eq!(kinds("a", 1), []);
        assert_eq!(kinds("- ```\n  x\n  ```", 8), []);
    }
}
