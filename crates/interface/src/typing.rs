//! What's typed into a window of a program on another computer
//! (`crate::remote`) shows at once, before that computer's answer.
//!
//! The program says where its caret is and sends a sheet of drawn letters
//! ([`Painter::expect_typing`](crate::Painter::expect_typing)). The viewer
//! guesses that a letter typed goes at the caret, draws it there from the
//! sheet, and lets go of the guess when the program's own drawing has it.
//!
//! A guess must never show what the program keeps hidden (a password), so
//! none shows until the program has drawn a letter typed on this line as
//! itself. One it draws as something else (`*`) ends guessing for the line.
//! A prompt that did so is known by its mark (`$`, `❯`): at one like it of
//! the same program, guesses show from the first letter. At a shell's own
//! command line they do from the start.
//!
//! A text editor's line ([`TypingText`]) hides nothing, so guesses show on
//! it at once. Its letters are each as wide as they are, and what follows
//! the caret moves along.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use crate::{Bounds, Hsla, Pixels, Point, ScaledPixels, Size, point, stage::Recording};

/// Letters drawn ahead, one to every second cell: the printable ASCII in
/// order from the space, then the caret on an empty cell.
#[derive(Clone)]
pub struct TypingSheet(pub(crate) Arc<Recording>);

/// How many cells of a [`TypingSheet`] hold a letter.
pub const SHEET_LETTERS: u32 = 95;
const CARET: u32 = SHEET_LETTERS;

/// The line being typed on, for [`Painter::expect_typing`](crate::Painter::expect_typing).
#[derive(Clone)]
pub struct TypingLine {
    /// Its first cell's top left, in the window.
    pub at: Point<Pixels>,
    pub cell: Size<Pixels>,
    /// The cell the caret is in, and how many there are.
    pub col: u32,
    pub cols: u32,
    /// What the cells before the caret show, a character to each.
    pub before: String,
    /// Which program reads it (its process group; 0: not known).
    pub by: u32,
    /// A shell reads it, editing its own command line: it shows what is
    /// typed.
    pub at_shell: bool,
    pub sheet: TypingSheet,
    /// A text editor's line, not a terminal's cells.
    pub text: Option<TypingText>,
}

/// A line of text in a [`TypingLine`], whose letters have their own widths.
/// Its sheet's letters have nothing behind them. Places are from
/// [`TypingLine::at`] across.
#[derive(Clone)]
pub struct TypingText {
    /// The caret's place and width.
    pub caret: Pixels,
    pub caret_width: Pixels,
    /// Where what follows the caret starts: at the caret, or after a
    /// selection from there, which a letter typed takes the place of.
    pub rest: Pixels,
    /// Where the line's text ends, and where it would have to wrap.
    pub end: Pixels,
    pub room: Pixels,
    /// How far a hint goes, which goes away as something is typed.
    pub hint: Pixels,
    /// How far each letter of the sheet goes.
    pub advances: Arc<[f32]>,
    /// What's behind the text. None: not known, and the drawing the line
    /// is in has nothing else there, so that is left out instead.
    pub ground: Option<Hsla>,
}

/// [`TypingLine`] in device pixels, in a commit.
#[derive(Clone)]
pub(crate) struct Typing {
    pub(crate) at: Point<ScaledPixels>,
    pub(crate) cell: Size<ScaledPixels>,
    pub(crate) col: u32,
    pub(crate) cols: u32,
    pub(crate) before: Arc<str>,
    pub(crate) program: u32,
    pub(crate) at_shell: bool,
    pub(crate) sheet: Arc<Recording>,
    /// The layer it's in, and how far the drawing it's on goes from where
    /// it was painted (`Item::by`).
    pub(crate) layer: u32,
    pub(crate) by: Point<ScaledPixels>,
    pub(crate) text: Option<Flowing>,
}

/// [`TypingText`] in device pixels, with the drawing its line is in: what
/// follows the caret is drawn again from that, moved.
#[derive(Clone)]
pub(crate) struct Flowing {
    pub(crate) caret: f32,
    pub(crate) caret_width: f32,
    pub(crate) rest: f32,
    pub(crate) end: f32,
    pub(crate) room: f32,
    pub(crate) hint: f32,
    pub(crate) advances: Arc<[f32]>,
    pub(crate) ground: Option<Hsla>,
    pub(crate) drawing: Arc<Recording>,
    /// How far the drawing goes from where it was painted.
    pub(crate) moved: Point<ScaledPixels>,
}

impl Flowing {
    fn advance(&self, c: char) -> Option<f32> {
        self.advances.get((c as usize).checked_sub(usize::from(b' '))?).copied()
    }
}

/// A piece of what's drawn ahead.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Piece {
    /// A cell of the sheet.
    Cell(u32),
    /// The line's ground, over what was there.
    Ground(Hsla),
    /// What was there in the line's own drawing, left out.
    Without,
    /// What followed the caret, this much further along.
    Rest(f32),
}

impl Typing {
    fn same_line(&self, other: &Typing) -> bool {
        self.at == other.at && self.cell == other.cell && self.cols == other.cols && self.program == other.program
    }

    fn cell_at(&self, col: u32) -> Bounds<ScaledPixels> {
        Bounds { origin: point(self.at.x + self.cell.width * col as f32, self.at.y), size: self.cell }
    }
}

/// What was typed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Typed {
    Letter(u8),
    Backspace,
    /// Anything whose effect isn't guessed (Enter, an arrow, a click).
    Other,
}

/// How long the program's drawing may disagree with what was guessed: a
/// shell draws its line again in steps.
const DOUBT: Duration = Duration::from_millis(150);
/// How long a guess waits to be drawn, once the program has taken it.
const LONGEST: Duration = Duration::from_secs(2);
/// How many prompts are known at once.
const PROMPTS: usize = 16;

struct Guess {
    at: u32,
    letter: u8,
    /// Where the caret is after it.
    after: u32,
    made: Instant,
}

/// The guesses for a window.
#[derive(Default)]
pub(crate) struct Typist {
    /// When the program had last taken all that was sent.
    heard: Option<Instant>,
    /// The line as last drawn in agreement with the guesses, and as last
    /// drawn.
    base: Option<Typing>,
    latest: Option<Typing>,
    guesses: Vec<Guess>,
    /// The program drew a letter typed on this line: guesses show.
    trusted: bool,
    /// It drew something else for one: none is made until the next line.
    refused: bool,
    /// Since this input, whose effect isn't known yet.
    stopped: Option<u64>,
    /// What was typed that the program hasn't taken, by its number among
    /// the input: guessed again where the line starts again.
    sent: Vec<(Typed, u64)>,
    /// The prompt typing began at on this line, if it can be known again.
    prompt: Option<(u32, Arc<str>)>,
    /// Prompts after which a letter was drawn as itself, the latest last.
    known: Vec<(u32, Arc<str>)>,
    /// How many letters typed here are left of the caret: no more than
    /// those are taken back by a guess.
    typed: u32,
    doubt: Option<Instant>,
}

impl Typist {
    /// Something was typed, number `number` among the input.
    pub(crate) fn typed(&mut self, what: Typed, number: u64, now: Instant) {
        // (At a prompt that's known, and with nothing on its way to the
        // program: a password typed ahead of its prompt isn't typed at this
        // one.)
        if matches!(what, Typed::Letter(_)) && self.sent.is_empty() && self.guesses.is_empty() && self.typed == 0 && self.stopped.is_none() {
            self.prompt = self.base.as_ref().and_then(prompt);
            self.trusted |= self.prompt.as_ref().is_some_and(|p| self.known.contains(p)) || self.base.as_ref().is_some_and(command_line);
        }
        if self.base.is_some() {
            self.sent.push((what, number));
        }
        self.guess(what, number, now);
    }

    fn guess(&mut self, what: Typed, number: u64, now: Instant) {
        let Some(base) = &self.base else { return };
        let caret = self.guesses.last().map_or(base.col, |g| g.after);
        let guess = match what {
            Typed::Other => {
                self.stopped = Some(number);
                return;
            }
            _ if self.stopped.is_some() || self.refused => return,
            Typed::Letter(letter) if caret + 1 < base.cols => {
                self.typed += 1;
                Guess { at: caret, letter, after: caret + 1, made: now }
            }
            // (A selection goes, whatever is before it.)
            Typed::Backspace if self.guesses.is_empty() && base.text.as_ref().is_some_and(|t| t.rest > t.caret) => {
                self.stopped = Some(number);
                return;
            }
            Typed::Backspace if caret > 0 && (self.typed > 0 || base.text.as_ref().is_some_and(|t| self.line(base).get(caret as usize - 1).is_some_and(|c| t.advance(*c).is_some()))) => {
                self.typed = self.typed.saturating_sub(1);
                Guess { at: caret - 1, letter: b' ', after: caret - 1, made: now }
            }
            // (The line's end, or before what was typed here.)
            _ => {
                self.stopped = Some(number);
                return;
            }
        };
        self.guesses.push(guess);
        // (Past where the line wraps, what follows can't be told.)
        if let Some(base) = &self.base
            && let Some(text) = &base.text
            && self.flow(base, text).is_none_or(|f| text.end.max(text.rest) + f.by > text.room)
        {
            self.guesses.pop();
            self.stopped = Some(number);
        }
    }

    /// The line's characters with the guesses done, up to the caret.
    fn line(&self, base: &Typing) -> Vec<char> {
        let mut cells: Vec<char> = base.before.chars().collect();
        for g in &self.guesses {
            cells.resize((g.at as usize + 1).max(cells.len()), ' ');
            cells[g.at as usize] = char::from(g.letter);
            cells.truncate(g.after as usize);
        }
        cells
    }

    /// Where the guesses leave a line of text.
    fn flow(&self, base: &Typing, text: &Flowing) -> Option<Flow> {
        let first = self.guesses.iter().map(|g| g.at).min()?.min(base.col) as usize;
        let mut from = text.caret;
        for c in base.before.chars().skip(first) {
            from -= text.advance(c)?;
        }
        let letters: Vec<char> = self.line(base).into_iter().skip(first).collect();
        let mut to = from;
        for c in &letters {
            to += text.advance(*c)?;
        }
        Some(Flow { from, letters, caret: to, by: to - text.rest })
    }

    /// The program drew, having taken the input up to `answered`.
    pub(crate) fn drawn(&mut self, line: Option<&Typing>, answered: u64, now: Instant) {
        self.taken(answered);
        let Some(line) = line else {
            // (Hidden for a moment while a line is drawn again, or for good.)
            self.latest = None;
            self.doubt.get_or_insert(now);
            return;
        };
        self.latest = Some(line.clone());
        let Some(base) = self.base.as_ref().filter(|b| b.same_line(line)) else { return self.go_on(now) };
        match self.agrees(base, line) {
            Some(taken) => {
                // (Not by a letter a hidden field may show for any other.)
                let told = self.guesses.drain(..taken).any(|g| g.letter.is_ascii_alphanumeric() && !g.letter.eq_ignore_ascii_case(&b'x'));
                self.trusted |= told;
                if told && let Some(prompt) = self.prompt.take_if(|p| !self.known.contains(p)) {
                    if self.known.len() == PROMPTS {
                        self.known.remove(0);
                    }
                    self.known.push(prompt);
                }
                self.base = Some(line.clone());
                self.doubt = None;
            }
            None if self.guesses.is_empty() => return self.go_on(now),
            None if line.text.is_none() && self.hides(line) => {
                let prompt = self.prompt.take();
                self.known.retain(|known| Some(known) != prompt.as_ref());
                self.start_again();
                self.refused = true;
                return;
            }
            None => {
                self.doubt.get_or_insert(now);
            }
        }
        if self.guesses.is_empty() && self.stopped.is_some_and(|number| answered >= number) {
            self.go_on(now);
        }
    }

    /// The program took the input up to `answered`.
    pub(crate) fn taken(&mut self, answered: u64) {
        let waited = !self.sent.is_empty();
        self.sent.retain(|(_, number)| *number > answered);
        if waited && self.sent.is_empty() {
            self.heard = Some(Instant::now());
        }
    }

    /// Starts again from the line as last drawn, what's still on its way to
    /// the program guessed on it.
    fn go_on(&mut self, now: Instant) {
        let sent = std::mem::take(&mut self.sent);
        self.start_again();
        for (what, number) in &sent {
            self.guess(*what, *number, now);
        }
        self.sent = sent;
    }

    fn start_again(&mut self) {
        *self = Typist {
            base: self.latest.clone(),
            latest: self.latest.take(),
            known: std::mem::take(&mut self.known),
            // (What's on its way is: nothing is known of it but that.)
            stopped: self.sent.last().map(|(_, number)| *number),
            sent: std::mem::take(&mut self.sent),
            ..Default::default()
        };
    }

    /// How many of the guesses `line` shows done, the fewest it can be.
    fn agrees(&self, base: &Typing, line: &Typing) -> Option<usize> {
        let mut cells: Vec<char> = base.before.chars().collect();
        let mut caret = base.col;
        for taken in 0..=self.guesses.len() {
            if let Some(g) = taken.checked_sub(1).map(|i| &self.guesses[i]) {
                cells.resize((g.at as usize + 1).max(cells.len()), ' ');
                cells[g.at as usize] = char::from(g.letter);
                caret = g.after;
            }
            if caret == line.col && cells.iter().take(caret as usize).copied().eq(line.before.chars()) {
                return Some(taken);
            }
        }
        None
    }

    /// Whether `line` has something else where a letter was typed.
    fn hides(&self, line: &Typing) -> bool {
        let Some(g) = self.guesses.first().filter(|g| g.letter != b' ' && g.at < line.col) else { return false };
        line.before.chars().nth(g.at as usize).is_some_and(|c| c != char::from(g.letter))
    }

    /// Time passes: guesses that came to nothing go. How long until it
    /// matters again.
    pub(crate) fn wait(&mut self, now: Instant) -> Option<Duration> {
        let left = |since: Instant, most: Duration| most.checked_sub(now.saturating_duration_since(since)).filter(|d| !d.is_zero());
        let doubt = self.doubt.map(|since| left(since, DOUBT));
        // (While any is on its way, however long that is, they stay.)
        let oldest = self.guesses.first().filter(|_| self.sent.is_empty()).map(|g| left(self.heard.map_or(g.made, |heard| heard.max(g.made)), LONGEST));
        if doubt == Some(None) || oldest == Some(None) {
            self.start_again();
            return None;
        }
        doubt.flatten().into_iter().chain(oldest.flatten()).min()
    }

    /// What to draw over the program's drawing: from which cell of the
    /// sheet, and where.
    pub(crate) fn shown(&self) -> Vec<(Piece, Bounds<ScaledPixels>)> {
        let (Some(base), Some(last)) = (&self.base, self.guesses.last()) else { return Vec::new() };
        if let Some(text) = &base.text {
            return self.flow(base, text).map_or_else(Vec::new, |flow| flow.pieces(base, text));
        }
        if !self.trusted {
            return Vec::new();
        }
        // (The caret the program drew goes, under a letter or not.)
        let mut cells = std::collections::BTreeMap::from([(base.col, 0)]);
        cells.extend(self.guesses.iter().map(|g| (g.at, u32::from(g.letter - b' '))));
        cells.insert(last.after, CARET);
        cells.into_iter().map(|(col, from)| (Piece::Cell(from), base.cell_at(col))).collect()
    }

    pub(crate) fn sheet(&self) -> Option<&Typing> {
        self.base.as_ref()
    }
}

/// A line of text as guessed: the letters from `from` on, where that leaves
/// the caret, and how far what followed it goes along.
struct Flow {
    from: f32,
    letters: Vec<char>,
    caret: f32,
    by: f32,
}

impl Flow {
    fn pieces(&self, base: &Typing, text: &Flowing) -> Vec<(Piece, Bounds<ScaledPixels>)> {
        let across = |from: f32, to: f32| {
            let (from, to) = (from.round(), to.round());
            Bounds { origin: point(base.at.x + ScaledPixels(from), base.at.y), size: Size { width: ScaledPixels((to - from).max(0.)), height: base.cell.height } }
        };
        // (Some letters reach a little past their own width.)
        let reach = base.cell.width.0 / 4.;
        let start = if text.rest > text.caret { text.rest } else { text.caret + text.caret_width };
        let end = text.end.max(start) + reach;
        let cover = text.ground.map_or(Piece::Without, Piece::Ground);
        let mut covered = across(self.from, end.max(end + self.by).max(text.hint + reach));
        if cover == Piece::Without {
            // (A selection's edges, rounded the other way than the line's.)
            covered.origin.y.0 -= 1.;
            covered.size.height.0 += 2.;
        }
        let mut pieces = vec![(cover, covered)];
        let rest = (start, end);
        if text.end > rest.0 {
            let by = self.by.round();
            pieces.push((Piece::Rest(by), across(rest.0 + by, rest.1 + by)));
        }
        let mut at = self.from;
        for c in &self.letters {
            pieces.push((Piece::Cell(*c as u32 - u32::from(b' ')), across(at, at + base.cell.width.0)));
            at += text.advance(*c).unwrap_or_default();
        }
        pieces.push((Piece::Cell(CARET), across(self.caret, self.caret + base.cell.width.0)));
        pieces
    }
}

/// What's before the caret, if typing there can be known again: text, then
/// a space. Not what asks for something (`Password: `), which the same
/// program may ask for hidden and not.
fn prompt(line: &Typing) -> Option<(u32, Arc<str>)> {
    let text = line.before.trim_end();
    if line.program == 0 || text.is_empty() || text.len() == line.before.len() || asks(&line.before) {
        return None;
    }
    // (By its mark, where it has one: the rest may be a clock, a folder.)
    let mark = text.chars().next_back().filter(|c| is_mark(*c)).map(|c| c.to_string().into());
    Some((line.program, mark.unwrap_or_else(|| line.before.clone())))
}

fn asks(before: &str) -> bool {
    before.trim_end().ends_with([':', '?'])
}

/// What a shell's prompt ends in, or begins with: `$`, `❯`, `➜`.
fn is_mark(c: char) -> bool {
    matches!(c, '$' | '%' | '#' | '>') || (!c.is_ascii() && !c.is_alphanumeric() && !c.is_whitespace())
}

/// Whether a shell is at its command line: nothing typed there is hidden, so
/// the first letter shows at once.
fn command_line(line: &Typing) -> bool {
    let marked = line.before.chars().zip(line.before.chars().skip(1)).any(|(c, next)| is_mark(c) && next.is_whitespace());
    line.at_shell && marked && !asks(&line.before)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Scene, size};

    /// A shell's line, its prompt two cells, and what its drawing shows.
    fn line(row: f32, text: &str) -> Typing {
        let sheet = Arc::new(Recording { scene: Scene::recording(), bounds: Default::default() });
        let before = format!("$ {text}");
        let cell = size(ScaledPixels(10.), ScaledPixels(20.));
        Typing { at: point(ScaledPixels(0.), ScaledPixels(row)), cell, col: before.chars().count() as u32, cols: 80, before: before.into(), program: 1, at_shell: false, sheet, layer: 0, by: Default::default(), text: None }
    }

    struct Desk(Typist, Instant, u64);

    impl Desk {
        fn new() -> Desk {
            let mut desk = Desk(Typist::default(), Instant::now(), 0);
            desk.draws(Some(line(0., "")), 0);
            desk
        }
        fn types(&mut self, text: &str) {
            for b in text.bytes() {
                self.2 += 1;
                self.0.typed(if b == 8 { Typed::Backspace } else if b == b'\n' { Typed::Other } else { Typed::Letter(b) }, self.2, self.1);
            }
        }
        /// The program draws, having taken the first `answered` keys.
        fn draws(&mut self, line: Option<Typing>, answered: u64) {
            self.0.drawn(line.as_ref(), answered, self.1);
        }
        /// The letters guessed, `_` the caret.
        fn shows(&self) -> String {
            self.0
                .shown()
                .iter()
                .filter_map(|(piece, _)| match piece {
                    Piece::Cell(CARET) => Some('_'),
                    Piece::Cell(from) => Some(char::from(*from as u8 + b' ')),
                    _ => None,
                })
                .collect()
        }
    }

    #[test]
    fn letters_show_before_the_answer_once_one_was_drawn() {
        let mut desk = Desk::new();
        desk.types("ls");
        assert_eq!(desk.shows(), "", "the program hasn't drawn one yet");
        desk.draws(Some(line(0., "l")), 1);
        assert_eq!(desk.shows(), "s_");
        desk.types("\x08\x08");
        assert_eq!(desk.shows(), "_ ");
        desk.types("\x08cd");
        assert_eq!(desk.shows(), "_ ", "the prompt isn't taken back, and nothing guessed after trying");
        desk.draws(Some(line(0., "ls")), 2);
        desk.draws(Some(line(0., "l")), 3);
        desk.draws(Some(line(0., "")), 4);
        assert_eq!(desk.shows(), "");
    }

    #[test]
    fn a_prompt_that_showed_letters_shows_the_first_at_once() {
        let mut desk = Desk::new();
        desk.types("ls");
        desk.draws(Some(line(0., "ls")), 2);
        desk.types("\n");
        desk.draws(Some(line(20., "")), 3);
        desk.types("c");
        assert_eq!(desk.shows(), "c_");
        desk.draws(Some(line(20., "c")), 4);
        // Typed on past Enter, before the next prompt: not until one shows.
        desk.types("\nls");
        desk.draws(Some(line(40., "")), 5);
        assert_eq!(desk.shows(), "");
        desk.draws(Some(line(40., "l")), 6);
        assert_eq!(desk.shows(), "s_");
        // Another program's, though it reads the same.
        desk.types("\n");
        desk.draws(Some(Typing { program: 2, ..line(60., "") }), 8);
        desk.types("c");
        assert_eq!(desk.shows(), "");
    }

    #[test]
    fn a_prompt_that_changes_shows_the_first_at_once() {
        let at = |row: f32, before: &str, at_shell| Some(Typing { at_shell, col: before.chars().count() as u32, before: before.into(), ..line(row, "") });
        // A shell's own, never seen before; not what it asks.
        for (before, shows) in [("10:31 ~ $ ", "l_"), ("➜  olo git:(main) ", "l_"), ("$ ls -a ", "l_"), ("Password for $ : ", ""), ("Password ", "")] {
            let mut desk = Desk::new();
            desk.draws(at(20., before, true), 0);
            desk.types("l");
            assert_eq!(desk.shows(), shows, "{before}");
        }
        // Another program's (ssh, tmux), once one like it showed a letter.
        let mut desk = Desk::new();
        desk.draws(at(0., "10:31 ~ $ ", false), 0);
        desk.types("l");
        assert_eq!(desk.shows(), "");
        desk.draws(at(0., "10:31 ~ $ l", false), 1);
        desk.types("\n");
        desk.draws(at(20., "10:32 /usr $ ", false), 2);
        desk.types("c");
        assert_eq!(desk.shows(), "c_");
    }

    #[test]
    fn a_hidden_password_never_shows() {
        // (Echoed as stars; not at all; stars for a password that begins
        // with one; asked by another program, or by the same one; on the
        // same row after a command that was trusted.)
        for (typed, drawn) in [("secret", "*"), ("secret", ""), ("*secret", "*")] {
            for (by, asks) in [(2, "$ "), (1, "Password: "), (1, "")] {
                let asking = |shown: &str| {
                    let before = format!("{asks}{shown}");
                    Some(Typing { program: by, col: before.chars().count() as u32, before: before.into(), ..line(0., "") })
                };
                let mut desk = Desk::new();
                desk.types("su");
                desk.draws(Some(line(0., "s")), 1);
                assert_eq!(desk.shows(), "u_");
                desk.draws(Some(line(0., "su")), 2);
                desk.types("\n");
                // The first three ahead of the prompt, the rest at it.
                desk.types(&typed[..3]);
                assert_eq!(desk.shows(), "");
                desk.draws(Some(line(0., "su")), 3);
                assert_eq!(desk.shows(), "");
                desk.draws(asking(""), 3);
                assert_eq!(desk.shows(), "");
                for n in 0..typed.len() {
                    if n >= 3 {
                        desk.types(&typed[n..=n]);
                    }
                    assert_eq!(desk.shows(), "");
                    desk.draws(asking(&drawn.repeat(n + 1)), 4 + n as u64);
                    assert_eq!(desk.shows(), "");
                }
            }
        }
    }

    #[test]
    fn a_wrong_guess_goes() {
        let mut desk = Desk::new();
        desk.types("ab");
        desk.draws(Some(line(0., "a")), 1);
        assert_eq!(desk.shows(), "b_");
        // The line drawn again in steps: kept through it.
        desk.draws(None, 2);
        assert_eq!(desk.shows(), "b_");
        desk.draws(Some(line(0., "ab")), 2);
        assert_eq!(desk.shows(), "");
        assert_eq!(desk.0.wait(desk.1), None);
        // The program did something else with the key.
        desk.types("c");
        desk.draws(Some(line(0., "elsewhere")), 3);
        desk.1 += DOUBT;
        desk.0.wait(desk.1);
        assert_eq!(desk.shows(), "");
        // Another program's line: nothing is carried over to it.
        desk.draws(Some(line(0., "elsewhered")), 4);
        desk.types("e");
        desk.draws(Some(Typing { program: 2, ..line(20., "") }), 5);
        desk.types("f");
        assert_eq!(desk.shows(), "");
    }

    /// An editor's line: "$ " and `text` before the caret, `rest` points of
    /// text after it, room for 100, every letter 10 wide but the i, 4.
    fn text(text: &str, rest: f32) -> Typing {
        let line = line(0., text);
        let advances: Arc<[f32]> = (b' '..=b'~').map(|b| if b == b'i' { 4. } else { 10. }).collect();
        let caret = line.before.bytes().map(|b| advances[usize::from(b - b' ')]).sum();
        let text = Flowing { caret, caret_width: 1., rest: caret, end: caret + rest, room: 100., hint: 0., advances, ground: None, drawing: line.sheet.clone(), moved: Default::default() };
        Typing { program: 0, text: Some(text), ..line }
    }

    /// Where what followed the caret went, and where the caret is.
    fn moved(desk: &Desk) -> (Option<f32>, Option<f32>) {
        let shown = desk.0.shown();
        let rest = shown.iter().find_map(|(p, _)| if let Piece::Rest(by) = p { Some(*by) } else { None });
        (rest, shown.iter().find(|(p, _)| *p == Piece::Cell(CARET)).map(|(_, b)| b.origin.x.0))
    }

    #[test]
    fn an_editors_line_makes_room_for_what_is_typed_in_it() {
        let mut desk = Desk::new();
        desk.draws(Some(text("ab", 30.)), 0);
        // At once, each as wide as it is, what follows moved along.
        desk.types("iw");
        assert_eq!((desk.shows().as_str(), moved(&desk)), ("iw_", (Some(14.), Some(54.))));
        // Taken back, and what was there before with it.
        desk.types("\u{8}\u{8}\u{8}");
        assert_eq!((desk.shows().as_str(), moved(&desk)), ("_", (Some(-10.), Some(30.))));
        desk.draws(Some(text("a", 30.)), 5);
        assert_eq!(desk.shows(), "");
        // As far as the line goes: the rest waits to be wrapped.
        desk.types("wwwwww");
        assert_eq!(desk.shows(), "wwww_");
    }

    #[test]
    fn what_is_typed_takes_a_selections_place() {
        let selected = || {
            let mut line = text("", 50.);
            line.text.as_mut().unwrap().rest += 30.;
            line
        };
        let mut desk = Desk::new();
        desk.draws(Some(selected()), 0);
        desk.types("w");
        assert_eq!((desk.shows().as_str(), moved(&desk)), ("w_", (Some(-20.), Some(30.))));
        // Backspace takes the selection, not the letter before it.
        let mut desk = Desk::new();
        desk.draws(Some(selected()), 0);
        desk.types("\u{8}w");
        assert_eq!(desk.shows(), "");
    }
}
