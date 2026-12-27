//! A Markdown document as the slides of a talk (Viewer's Present), with
//! what the speaker says over each.
//!
//! Slides split by Pandoc's rule: a rule (`---`, a blank line above it)
//! ends one, and a heading at the slide level starts one. The slide level
//! is the highest heading level followed by content somewhere in the
//! document (`slide-level: N` in the front matter says another), so an
//! ordinary document is a deck as it stands. A heading above that level
//! is a slide of its own, a section's title. Two breaks in a row are one.
//!
//! A slide's notes are its HTML comments, which every reading view hides.
//! `notes: paragraphs` in the front matter makes each paragraph a note
//! too. A comment that only sets something for another program (Marp's
//! `<!-- _class: lead -->`) is not a note.

use std::path::Path;

use crate::doc::{self, Block, Span};

/// Slides are laid out this tall, in units of their own, whatever the
/// display: a unit is a pixel on a 1080p television.
pub const HEIGHT: f32 = 1080.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    Light,
    Dark,
}

/// What a deck's front matter says of it.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub title: Option<String>,
    /// The desktop's look when it names none.
    pub look: Option<Look>,
    /// Width to height.
    pub aspect: (u32, u32),
    pub slide_level: Option<u8>,
    /// Paragraphs are notes too.
    pub paragraphs: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { title: None, look: None, aspect: (16, 9), slide_level: None, paragraphs: false }
    }
}

impl Settings {
    fn read(front: &[(String, String)]) -> Settings {
        let mut s = Settings::default();
        for (key, value) in front {
            let word = value.to_ascii_lowercase();
            match key.to_ascii_lowercase().as_str() {
                "title" if !value.is_empty() => s.title = Some(value.clone()),
                "look" => {
                    s.look = match word.as_str() {
                        "light" => Some(Look::Light),
                        "dark" => Some(Look::Dark),
                        _ => None,
                    }
                }
                "aspect" => s.aspect = aspect(&word).unwrap_or(s.aspect),
                "slide-level" => s.slide_level = word.parse().ok().filter(|l| (1..=6).contains(l)),
                "notes" => s.paragraphs = word == "paragraphs",
                _ => {}
            }
        }
        s
    }

    /// A slide's width in its own units.
    pub fn width(&self) -> f32 {
        (HEIGHT * self.aspect.0 as f32 / self.aspect.1 as f32).round()
    }
}

/// `4:3` and the like. No wider than 4 to 1, nor taller.
fn aspect(value: &str) -> Option<(u32, u32)> {
    let (w, h) = value.split_once(':')?;
    let (w, h) = (w.trim().parse::<u32>().ok()?, h.trim().parse::<u32>().ok()?);
    (w > 0 && h > 0 && w <= 1000 && h <= 1000 && w <= 4 * h && h <= 4 * w).then_some((w, h))
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Slide {
    /// Its first heading, or its first words; empty for one with none.
    pub title: String,
    pub blocks: Vec<Block>,
    pub notes: Vec<Block>,
    /// The line of the file it starts on, from 1.
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Deck {
    pub settings: Settings,
    pub slides: Vec<Slide>,
    /// The line each block of the document starts on, in order, for the
    /// slide of what a reading view shows ([`Deck::at_block`]).
    blocks: Vec<usize>,
}

/// Whether the file at `path` is Markdown by its name: what Present makes
/// slides of.
pub fn presents(path: &Path) -> bool {
    // (Those StyledEdit writes Markdown under.)
    const NAMES: [&str; 10] = ["md", "markdown", "mdown", "mkd", "mkdn", "mdwn", "mdtxt", "mdtext", "mdx", "ronn"];
    path.extension().is_some_and(|e| NAMES.iter().any(|md| e.eq_ignore_ascii_case(md)))
}

/// The slides of the Markdown document at `path`.
pub fn read(path: &Path) -> Result<Deck, String> {
    Ok(parse(&doc::read_text(path)?, path.parent()))
}

/// The slides `text` makes, its pictures found from `dir`.
pub fn parse(text: &str, dir: Option<&Path>) -> Deck {
    let read = doc::read_slides(text, dir);
    let settings = Settings::read(&read.front);
    let level = settings.slide_level.unwrap_or_else(|| slide_level(&read.blocks));
    let mut slides = split(read.blocks, &read.lines, level);
    for slide in &mut slides {
        slide.title = title(&slide.blocks);
    }
    // Each note with its line, so a slide's come in the order written.
    let mut notes: Vec<Vec<(usize, Vec<Block>)>> = vec![Vec::new(); slides.len()];
    if settings.paragraphs {
        for (slide, notes) in slides.iter_mut().zip(&mut notes) {
            take_paragraphs(slide, notes);
        }
    }
    for (line, said) in read.comments {
        if slides.is_empty() || setting_only(&said) {
            continue;
        }
        let of = slides.partition_point(|s| s.line <= line).saturating_sub(1);
        notes[of].push((line, doc::parse_markdown(&unindented(&said))));
    }
    for (slide, mut notes) in slides.iter_mut().zip(notes) {
        notes.sort_by_key(|(line, _)| *line);
        slide.notes = notes.into_iter().flat_map(|(_, blocks)| blocks).collect();
    }
    Deck { settings, slides: slides.into_iter().map(|s| Slide { line: s.line, title: s.title, blocks: s.blocks.into_iter().map(|(_, b)| b).collect(), notes: s.notes }).collect(), blocks: read.lines }
}

/// A slide being made: its blocks keep their lines.
#[derive(Default)]
struct Making {
    title: String,
    blocks: Vec<(usize, Block)>,
    notes: Vec<Block>,
    line: usize,
}

/// The highest heading level followed by content (not a heading, a rule
/// or the document's end) somewhere in `blocks`; every heading's when
/// none is.
fn slide_level(blocks: &[Block]) -> u8 {
    blocks
        .windows(2)
        .filter_map(|pair| match pair {
            [Block::Heading(level, _), next] if !matches!(next, Block::Heading(..) | Block::Rule) => Some(*level),
            _ => None,
        })
        .min()
        .unwrap_or(6)
}

fn split(blocks: Vec<Block>, lines: &[usize], level: u8) -> Vec<Making> {
    // What the rules part first, each from its rule's line.
    let mut parts: Vec<(usize, Vec<(usize, Block)>)> = vec![(1, Vec::new())];
    let mut quotes = 0usize;
    for (block, line) in blocks.into_iter().zip(lines.iter().copied()) {
        match block {
            Block::Rule if quotes == 0 => parts.push((line, Vec::new())),
            block => {
                match block {
                    Block::QuoteStart(_) => quotes += 1,
                    Block::QuoteEnd => quotes = quotes.saturating_sub(1),
                    _ => {}
                }
                if let Some((_, part)) = parts.last_mut() {
                    part.push((line, block));
                }
            }
        }
    }
    let ruled = parts.len() > 1;
    let mut slides = Vec::new();
    for (start, part) in parts {
        if part.is_empty() {
            continue;
        }
        // A title and its subtitle between two rules are one slide: the
        // rules say so, whatever levels they are.
        let whole = ruled && subtitled(&part);
        let mut now = Making { line: start, ..Default::default() };
        let mut quotes = 0usize;
        for (line, block) in part {
            match &block {
                Block::QuoteStart(_) => quotes += 1,
                Block::QuoteEnd => quotes = quotes.saturating_sub(1),
                Block::Heading(l, _) if quotes == 0 && *l <= level && !whole && !now.blocks.is_empty() => {
                    slides.push(std::mem::replace(&mut now, Making { line, ..Default::default() }));
                }
                _ => {}
            }
            now.blocks.push((line, block));
        }
        slides.push(now);
    }
    slides
}

/// Nothing but headings, each deeper than the one above it.
fn subtitled(part: &[(usize, Block)]) -> bool {
    let mut above = 0;
    part.iter().all(|(_, b)| match b {
        Block::Heading(l, _) if *l > above => {
            above = *l;
            true
        }
        _ => false,
    })
}

/// Moves the slide's own paragraphs (not a quote's or a list's) to its
/// notes.
fn take_paragraphs(slide: &mut Making, notes: &mut Vec<(usize, Vec<Block>)>) {
    let mut quotes = 0usize;
    for (line, block) in std::mem::take(&mut slide.blocks) {
        match block {
            Block::QuoteStart(_) => quotes += 1,
            Block::QuoteEnd => quotes = quotes.saturating_sub(1),
            _ => {}
        }
        if quotes == 0 && matches!(block, Block::Para(_)) {
            notes.push((line, vec![block]));
        } else {
            slide.blocks.push((line, block));
        }
    }
}

/// A comment's lines moved to the margin together, so that notes indented
/// under their `<!--` aren't read as code.
fn unindented(text: &str) -> String {
    let (first, rest) = text.split_once('\n').unwrap_or((text, ""));
    let indent = |l: &str| l.len() - l.trim_start_matches([' ', '\t']).len();
    let by = rest.lines().filter(|l| !l.trim().is_empty()).map(indent).min().unwrap_or(0);
    let mut out = first.trim_start().to_owned();
    for line in rest.lines() {
        out.push('\n');
        out.push_str(line.get(by..).unwrap_or(""));
    }
    out
}

/// Whether a comment only sets something for another program: Marp's
/// directives and `fit`, and the checkers' that people keep in Markdown.
fn setting_only(comment: &str) -> bool {
    const MARP: [&str; 24] = [
        "marp",
        "theme",
        "style",
        "headingDivider",
        "size",
        "math",
        "title",
        "author",
        "description",
        "keywords",
        "url",
        "image",
        "lang",
        "transition",
        "paginate",
        "header",
        "footer",
        "class",
        "color",
        "backgroundColor",
        "backgroundImage",
        "backgroundPosition",
        "backgroundRepeat",
        "backgroundSize",
    ];
    let text = comment.trim();
    if text.is_empty() || text == "fit" || text.starts_with("prettier-ignore") || text.starts_with("markdownlint-") {
        return true;
    }
    let mut any = false;
    comment.lines().filter(|l| !l.trim().is_empty()).all(|line| {
        // (Indented under a directive: more of its value.)
        if any && line.starts_with([' ', '\t']) {
            return true;
        }
        any = line.trim().split_once(':').is_some_and(|(key, _)| MARP.contains(&key.trim_start_matches(['_', '$'])));
        any
    })
}

fn plain(spans: &[Span]) -> String {
    spans.iter().map(|s| s.text.as_str()).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ")
}

fn title(blocks: &[(usize, Block)]) -> String {
    let heading = blocks.iter().find_map(|(_, b)| match b {
        Block::Heading(_, spans) => Some(plain(spans)).filter(|t| !t.is_empty()),
        _ => None,
    });
    let first = || {
        blocks.iter().find_map(|(_, b)| match b {
            Block::Para(spans) | Block::Item(_, _, spans) => Some(plain(spans)),
            Block::PictureFile { alt, .. } | Block::Picture { alt, .. } => Some(alt.trim().to_owned()),
            _ => None,
        })
    };
    let title = heading.or_else(first).unwrap_or_default();
    match title.char_indices().nth(80) {
        Some((at, _)) => format!("{}…", title[..at].trim_end()),
        None => title,
    }
}

/// What `blocks` say, a line a block: what an agent reads of a slide or
/// its notes.
pub fn words(blocks: &[Block]) -> String {
    let mut lines: Vec<String> = Vec::new();
    for block in blocks {
        match block {
            Block::Heading(_, spans) | Block::Para(spans) => lines.push(plain(spans)),
            Block::Item(depth, mark, spans) => {
                let indent = "  ".repeat(*depth as usize);
                lines.push(if mark.is_empty() { format!("{indent}  {}", plain(spans)) } else { format!("{indent}{mark} {}", plain(spans)) });
            }
            Block::QuoteStart(Some(callout)) => lines.push(callout.title().to_owned()),
            Block::Code { lines: code, .. } => lines.extend(code.iter().cloned()),
            Block::Table { rows, .. } => lines.extend(rows.iter().map(|row| row.iter().map(|cell| plain(cell)).collect::<Vec<_>>().join("\t"))),
            Block::Picture { alt, .. } | Block::PictureFile { alt, .. } => lines.push(alt.trim().to_owned()),
            Block::QuoteStart(None) | Block::QuoteEnd | Block::Rule => {}
        }
    }
    lines.retain(|l| !l.trim().is_empty());
    lines.join("\n")
}

impl Deck {
    /// The slide line `line` of the file is on, from 0.
    pub fn at_line(&self, line: usize) -> usize {
        self.slides.partition_point(|s| s.line <= line).saturating_sub(1)
    }

    /// The slide block `i` of the document, as its reading view has them,
    /// is on.
    pub fn at_block(&self, i: usize) -> usize {
        self.blocks.get(i).map_or(self.slides.len().saturating_sub(1), |line| self.at_line(*line))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn titles(deck: &Deck) -> Vec<&str> {
        deck.slides.iter().map(|s| s.title.as_str()).collect()
    }

    fn notes(deck: &Deck) -> Vec<String> {
        deck.slides.iter().map(|s| words(&s.notes)).collect()
    }

    #[test]
    fn an_ordinary_document_is_a_deck_at_its_slide_level() {
        let deck = parse(
            "---\ntitle: \"Olo: a talk\"\nlook: dark # the room is dark\naspect: 4:3\n---\n\n# Olo\n\n<!-- Say hello. -->\n\n## Why\n\n- fast\n- light\n\n<!--\n  Two **reasons**:\n\n  - one\n  - two\n-->\n\n### Detail\n\nMore.\n\n## How\n\nWith kits.\n\n# Part two\n\n## Last\n\nBye.\n",
            None,
        );
        assert_eq!(titles(&deck), ["Olo", "Why", "How", "Part two", "Last"]);
        assert_eq!(notes(&deck), ["Say hello.", "Two reasons:\n• one\n• two", "", "", ""]);
        assert_eq!(words(&deck.slides[1].blocks), "Why\n• fast\n• light\nDetail\nMore.");
        assert_eq!((deck.settings.title.as_deref(), deck.settings.look, deck.settings.width()), (Some("Olo: a talk"), Some(Look::Dark), 1440.0));
        // The caret's line names its slide: in the front matter the
        // first, on a slide's last line that one.
        assert_eq!([1, 7, 10, 11, 26, 28].map(|l| deck.at_line(l)), [0, 0, 0, 1, 1, 2]);
    }

    #[test]
    fn decks_written_for_deckset_and_marp_split_as_they_do_there() {
        // Deckset: rules, a heading under each, a title with a subtitle.
        let deckset = parse("# Title\n\n## With a subtitle\n\n---\n\n## First\n\ntext\n\n---\n\n## Second\n\n### And more\n\ntext\n\n---\n\n![](https://example.com/a.png)\n\nJust words\n", None);
        assert_eq!(titles(&deckset), ["Title", "First", "Second", "Just words"]);
        // Marp: front matter, directives that are no notes, notes that
        // are, and rules with no blank line under them.
        let marp = parse(
            "---\nmarp: true\ntheme: default\n---\n<!-- _class: lead -->\n# Hello <!-- fit -->\n<!-- Smile: they can see you. -->\n\n---\n# Agenda\n- one\n\n<!--\npaginate: true\nstyle: |\n  h1 { color: red }\n-->\n\n---\n\n---\n# End\ntext\n",
            None,
        );
        assert_eq!(titles(&marp), ["Hello", "Agenda", "End"]);
        assert_eq!(notes(&marp), ["Smile: they can see you.", "", ""]);
    }

    #[test]
    fn the_front_matter_says_the_level_and_whose_the_paragraphs_are() {
        let text = "slide-level: 1\nnotes: paragraphs\n---\n\n# One\n\nSpoken first.\n\n- shown\n\n<!-- Then this. -->\n\nAnd last.\n\n## Under one\n\n> Quoted, shown\n\n# Two\n";
        let deck = parse(&format!("---\n{text}"), None);
        assert_eq!(titles(&deck), ["One", "Two"]);
        assert_eq!(notes(&deck), ["Spoken first.\nThen this.\nAnd last.", ""]);
        assert_eq!(words(&deck.slides[0].blocks), "One\n• shown\nUnder one\nQuoted, shown");
    }

    #[test]
    fn rules_and_headings_that_are_no_breaks() {
        // In code and in a quote nothing breaks; a deck that opens with a
        // rule has no front matter; headings alone are a slide each.
        assert_eq!(titles(&parse("# A\n\n```\n---\n# not one\n```\n\n> # quoted\n>\n> ---\n>\n> text\n", None)), ["A"]);
        assert_eq!(titles(&parse("---\n# A\ntext\n\n---\n# B\ntext\n", None)), ["A", "B"]);
        assert_eq!(titles(&parse("# A\n\n## B\n\n# C\n", None)), ["A", "B", "C"]);
        assert!(parse("", None).slides.is_empty() && parse("---\n\n---\n", None).slides.is_empty());
    }
}
