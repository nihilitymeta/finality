//! The computer's screen and keyboard: a terminal emulator, and the line editor that programs get
//! unless they ask for single keys, as Vim does.
use std::collections::VecDeque;
use std::num::NonZeroU16;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthChar;
use vt100::{Color, Parser};

/// Modes, as `programs/posix-extra.c` sets them.
pub const LINES: i32 = 1;
pub const ECHOES: i32 = 2;
pub const SIGNALS: i32 = 4;
pub const NEWLINES: i32 = 8;
const COOKED: i32 = LINES | ECHOES | SIGNALS | NEWLINES;

const SCROLLBACK: usize = 500;
const HISTORY: usize = 200;
const INPUT_BYTES: usize = 32 * 1024;
const LINE_CHARS: usize = 4096;
/// Lines of a paste entered at once, and how much may be left for later.
const AT_ONCE: usize = 16;
const TYPED_BYTES: usize = 32 * 1024;
/// Bytes drawn before looking at the clock, and how long one write may draw. A few bytes can mean
/// thousands of characters.
const DRAWN_AT_ONCE: usize = 16;
const DRAW_TIME: Duration = Duration::from_millis(1);
/// Differently coloured pieces shown of a screen. Beyond them it loses its colours: each is work
/// for the server and the player.
const PIECES: usize = 2000;
/// A program printing faster than the screen is shown waits.
const UNSEEN_BYTES: usize = 32 * 1024;
/// How often the emulator may fail before it only gets ASCII, which does not break it, and before it gets nothing more.
/// Each failure is a panic, which the server's log shows.
const BREAKS_PLAIN: u8 = 3;
const BREAKS_OFF: u8 = 10;
pub const MIN_SIZE: (u16, u16) = (4, 20);
pub const MAX_SIZE: (u16, u16) = (100, 250);

/// What a player does at the keyboard.
#[derive(Clone, Debug)]
pub enum Input {
    /// Typed characters.
    Text(String),
    Paste(String),
    /// Any other key, by egui's name.
    Key {
        name: String,
        ctrl: bool,
        shift: bool,
        alt: bool,
    },
}
/// What the computer has to do about it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Signal {
    /// Ctrl+C.
    Interrupt,
    /// Ctrl+Alt+C: also ends programs that handle Ctrl+C themselves.
    Kill,
}

/// A piece of a screen row in one style.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Span {
    pub text: String,
    /// Columns before it and columns it takes.
    pub at: u16,
    pub width: u16,
    /// Red, green, blue. None: the window's own color.
    pub color: Option<[u8; 3]>,
    pub background: Option<[u8; 3]>,
}
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Screen {
    pub rows: Vec<Vec<Span>>,
    /// Row and column, if visible.
    pub cursor: Option<(u16, u16)>,
}

impl Screen {
    /// Plain text, for a computer that cannot start.
    pub fn message(text: &str) -> Self {
        let mut terminal = Terminal::new();
        terminal.print(text.as_bytes());
        terminal.screen()
    }
}

pub struct Terminal {
    parser: Parser,
    mode: i32,
    /// Who set the mode, to undo it when they end.
    owner: Option<i32>,
    input: VecDeque<u8>,
    eof: bool,
    /// Lines and keys for the line editor, while programs are behind.
    typed: VecDeque<Input>,
    /// The line did not fit and will not be entered.
    too_long: bool,
    line: Vec<char>,
    /// Place in `line`.
    cursor: usize,
    /// Where on the screen the line starts.
    start: (u16, u16),
    history: Vec<String>,
    /// How far back in the history, 0 for the new line kept in `draft`.
    back: usize,
    draft: Vec<char>,
    unseen: usize,
    /// How often the emulator has failed since the computer was turned on.
    breaks: u8,
    /// Counts changes of the screen.
    pub changes: u64,
}

/// `data` with a `?` for each character that is not ASCII. It may begin or end within one.
fn ascii(data: &[u8]) -> Vec<u8> {
    let continues = |b: u8| (0x80..0xc0).contains(&b);
    let bytes = data.iter().filter(|&&b| !continues(b));
    bytes.map(|&b| if b.is_ascii() { b } else { b'?' }).collect()
}

fn size(rows: u16, cols: u16) -> (NonZeroU16, NonZeroU16) {
    let limit = |n: u16, min: u16, max: u16| NonZeroU16::new(n.clamp(min, max));
    (
        limit(rows, MIN_SIZE.0, MAX_SIZE.0).unwrap_or(NonZeroU16::MIN),
        limit(cols, MIN_SIZE.1, MAX_SIZE.1).unwrap_or(NonZeroU16::MIN),
    )
}

impl Terminal {
    pub fn new() -> Self {
        let (rows, cols) = size(24, 80);
        Self {
            parser: Parser::new(rows, cols, SCROLLBACK),
            mode: COOKED,
            owner: None,
            input: VecDeque::new(),
            eof: false,
            typed: VecDeque::new(),
            too_long: false,
            line: Vec::new(),
            cursor: 0,
            start: (0, 0),
            history: Vec::new(),
            back: 0,
            draft: Vec::new(),
            unseen: 0,
            breaks: 0,
            changes: 0,
        }
    }

    // For programs.

    /// Bytes accepted; none if the screen is behind.
    pub fn write(&mut self, data: &[u8]) -> usize {
        let n = data.len().min(UNSEEN_BYTES.saturating_sub(self.unseen));
        if n == 0 {
            return 0;
        }
        let breaks = self.breaks;
        let n = self.draw(&data[..n], Some(Instant::now() + DRAW_TIME));
        self.unseen += n;
        if self.breaks != breaks {
            // One failure for each time the screen is shown.
            self.unseen = UNSEEN_BYTES;
        }
        n
    }
    /// Print even if the screen is behind.
    pub fn print(&mut self, data: &[u8]) {
        self.draw(data, None);
    }
    /// Draws until it is `late`, and says how much.
    fn draw(&mut self, data: &[u8], late: Option<Instant>) -> usize {
        let typing = !self.line.is_empty() && self.mode & ECHOES != 0;
        if typing {
            let (row, col) = (self.start.0 + 1, self.start.1 + 1);
            self.show(format!("\x1b[{row};{col}H\x1b[J").as_bytes());
        }
        let mut drawn = 0;
        let breaks = self.breaks;
        for some in data.chunks(DRAWN_AT_ONCE) {
            if self.mode & NEWLINES == 0 {
                self.show(some);
            } else {
                for part in some.split_inclusive(|&b| b == b'\n') {
                    if let Some(part) = part.strip_suffix(b"\n") {
                        self.show(part);
                        self.show(b"\r\n");
                    } else {
                        self.show(part);
                    }
                }
            }
            drawn += some.len();
            if late.is_some_and(|late| Instant::now() >= late || self.breaks != breaks) {
                break;
            }
        }
        // The line being typed moves below what was printed.
        if typing {
            self.start = self.position();
            self.draw_line();
        }
        drawn
    }
    fn show(&mut self, data: &[u8]) {
        self.changes += 1;
        let plain: Vec<u8>;
        let data = match self.breaks {
            BREAKS_OFF.. => return,
            BREAKS_PLAIN.. => {
                plain = ascii(data);
                &plain
            }
            _ => data,
        };
        let parser = AssertUnwindSafe(|| self.parser.process(data));
        if catch_unwind(parser).is_err() {
            // vt100 0.18.1 fails on some wide characters at the edge. Only the screen is lost.
            self.breaks += 1;
            let (rows, cols) = self.parser.screen().size();
            self.parser = Parser::new(rows, cols, SCROLLBACK);
            let what: &[u8] = match self.breaks {
                BREAKS_PLAIN => b"[the screen broke down again: only plain letters until the computer is restarted]\r\n",
                BREAKS_OFF => b"[the screen is broken until the computer is restarted]\r\n",
                _ => b"[the screen broke down and was emptied]\r\n",
            };
            self.parser.process(what);
        }
    }
    /// Bytes of input a read may take now: a whole line, or anything if single keys are wanted.
    fn available(&self) -> Option<usize> {
        if self.mode & LINES == 0 {
            return (!self.input.is_empty()).then_some(self.input.len());
        }
        match self.input.iter().position(|&b| b == b'\n') {
            Some(end) => Some(end + 1),
            None if self.eof => Some(self.input.len()),
            None => None,
        }
    }
    /// `None`: nothing to read yet. The login shell never sees the end of its input.
    pub fn read(&mut self, max: usize, login: bool, out: &mut Vec<u8>) -> Option<usize> {
        if login && self.eof && self.input.is_empty() {
            self.eof = false;
        }
        let line = self.available()?;
        if self.mode & LINES != 0 && line == self.input.len() && self.input.back() != Some(&b'\n') {
            self.eof = line > 0;
        }
        let n = line.min(max);
        out.extend(self.input.drain(..n));
        Some(n)
    }
    pub fn ready(&self) -> bool {
        self.available().is_some()
    }
    pub fn mode(&self) -> i32 {
        self.mode
    }
    pub fn set_mode(&mut self, mode: i32, pid: i32) {
        if self.mode & LINES != 0 && mode & LINES == 0 {
            // What was typed so far is no longer a line.
            let typed: String = self.line.drain(..).collect();
            self.feed(&typed);
            self.cursor = 0;
            for input in std::mem::take(&mut self.typed) {
                let bytes = self.encode(input);
                self.take_in(bytes);
            }
        }
        self.mode = mode & COOKED;
        self.owner = Some(pid);
    }
    /// A program ended: leave the terminal as the next one expects it.
    pub fn ended(&mut self, pid: i32) {
        if self.owner == Some(pid) {
            self.reset();
        }
    }
    pub fn reset(&mut self) {
        let screen = self.parser.screen();
        let odd = screen.alternate_screen() || screen.hide_cursor() || screen.application_cursor();
        if self.mode != COOKED || odd {
            self.mode = COOKED;
            self.show(b"\x1b[?1049l\x1b[?1l\x1b>\x1b[?25h\x1b[?2004l\x1b7\x1b[r\x1b8\x1b[0m");
            if self.position().1 != 0 {
                self.show(b"\r\n");
            }
        }
        self.owner = None;
    }
    pub fn size(&self) -> (u16, u16) {
        let (rows, cols) = self.parser.screen().size();
        (rows.get(), cols.get())
    }

    // For the player.

    /// Text a program reads as if typed, without editing or echo. False if too much is waiting.
    pub fn feed(&mut self, text: &str) -> bool {
        self.take_in(text.as_bytes().to_vec())
    }
    /// Adds input for programs to read, unless too much is waiting already.
    fn take_in(&mut self, bytes: Vec<u8>) -> bool {
        let fits = self.input.len() + bytes.len() <= INPUT_BYTES;
        if fits {
            self.input.extend(bytes);
        }
        fits
    }
    /// Forget what was typed but not read.
    pub fn flush_input(&mut self) {
        self.input.clear();
        self.line.clear();
        self.typed.clear();
        self.too_long = false;
        (self.cursor, self.back, self.eof) = (0, 0, false);
    }
    /// True if the size changed.
    pub fn resize(&mut self, rows: u16, cols: u16) -> bool {
        let new = size(rows, cols);
        if self.parser.screen().size() == new {
            return false;
        }
        self.parser.set_size(new.0, new.1);
        self.start = self.position();
        self.changes += 1;
        if !self.line.is_empty() {
            self.show(b"\r\n");
            self.start = self.position();
            self.draw_line();
        }
        true
    }
    /// Look `by` rows further back, or forward if negative.
    pub fn scroll(&mut self, by: i32) {
        let screen = self.parser.screen_mut();
        let to = screen.scrollback() as i64 + i64::from(by);
        screen.set_scrollback(usize::try_from(to).unwrap_or(0));
        self.changes += 1;
    }
    pub fn handle(&mut self, input: Input) -> Option<Signal> {
        if self.parser.screen().scrollback() != 0 {
            self.parser.screen_mut().set_scrollback(0);
            self.changes += 1;
        }
        if let Input::Key {
            name,
            ctrl: true,
            alt,
            ..
        } = &input
            && name == "C"
        {
            if *alt {
                self.reset();
                self.show(b"^C\r\n");
                return Some(Signal::Kill);
            }
            if self.mode & SIGNALS != 0 {
                if self.mode & ECHOES != 0 {
                    self.move_to(self.line.len());
                    self.show(b"^C\r\n");
                }
                return Some(Signal::Interrupt);
            }
        }
        if self.mode & LINES == 0 {
            let bytes = self.encode(input);
            self.take_in(bytes);
        } else {
            self.enqueue(input);
            self.type_on();
        }
        None
    }
    fn enqueue(&mut self, input: Input) {
        let size = |i: &Input| match i {
            Input::Text(t) | Input::Paste(t) => t.len(),
            Input::Key { .. } => 8,
        };
        let waiting: usize = self.typed.iter().map(size).sum();
        if waiting + size(&input) > TYPED_BYTES {
            self.print(b"\n[too much input waiting: the last was dropped]\n");
            return;
        }
        match input {
            Input::Text(text) | Input::Paste(text) => {
                let text = text.replace("\r\n", "\n");
                let lines = text.split_inclusive(['\n', '\r']);
                self.typed.extend(lines.map(|l| Input::Text(l.into())));
            }
            key => self.typed.push_back(key),
        }
    }
    /// Keys wait for the line editor.
    pub fn typing(&self) -> bool {
        !self.typed.is_empty()
    }
    /// Enter some of what waits, if programs keep up. True if there was something.
    pub fn type_on(&mut self) -> bool {
        let mut any = false;
        for _ in 0..AT_ONCE {
            // Room for the longest line.
            if self.input.len() + 4 * LINE_CHARS >= INPUT_BYTES {
                break;
            }
            let Some(input) = self.typed.pop_front() else {
                break;
            };
            self.edit(input);
            any = true;
        }
        any
    }
    /// The bytes a terminal sends for a key.
    fn encode(&self, input: Input) -> Vec<u8> {
        let screen = self.parser.screen();
        let (name, ctrl, shift, alt) = match input {
            Input::Text(text) => return text.replace('\n', "\r").into_bytes(),
            Input::Paste(text) => {
                // The end mark must not come from the text itself.
                let text = text.replace('\x1b', "").replace("\r\n", "\r");
                let text = text.replace('\n', "\r");
                return if screen.bracketed_paste() {
                    format!("\x1b[200~{text}\x1b[201~").into_bytes()
                } else {
                    text.into_bytes()
                };
            }
            Input::Key {
                name,
                ctrl,
                shift,
                alt,
            } => (name, ctrl, shift, alt),
        };
        let modifier = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(ctrl);
        let arrow = |letter: char| match (modifier, screen.application_cursor()) {
            (1, true) => format!("\x1bO{letter}"),
            (1, false) => format!("\x1b[{letter}"),
            _ => format!("\x1b[1;{modifier}{letter}"),
        };
        let numbered = |n: u8| match modifier {
            1 => format!("\x1b[{n}~"),
            _ => format!("\x1b[{n};{modifier}~"),
        };
        let text = match name.as_str() {
            "Up" => arrow('A'),
            "Down" => arrow('B'),
            "Right" => arrow('C'),
            "Left" => arrow('D'),
            "Home" => arrow('H'),
            "End" => arrow('F'),
            "Insert" => numbered(2),
            "Delete" => numbered(3),
            "PageUp" => numbered(5),
            "PageDown" => numbered(6),
            "F1" => "\x1bOP".into(),
            "F2" => "\x1bOQ".into(),
            "F3" => "\x1bOR".into(),
            "F4" => "\x1bOS".into(),
            "F5" => numbered(15),
            "F6" => numbered(17),
            "F7" => numbered(18),
            "F8" => numbered(19),
            "F9" => numbered(20),
            "F10" => numbered(21),
            "F11" => numbered(23),
            "F12" => numbered(24),
            _ => {
                let plain = match name.as_str() {
                    "Escape" => "\x1b",
                    "Enter" => "\r",
                    "Tab" if shift => "\x1b[Z",
                    "Tab" => "\t",
                    "Backspace" => "\x7f",
                    _ => return control(&name, ctrl, alt),
                };
                if alt {
                    format!("\x1b{plain}")
                } else {
                    plain.into()
                }
            }
        };
        text.into_bytes()
    }

    // The line editor.

    fn edit(&mut self, input: Input) {
        let (name, ctrl) = match input {
            Input::Text(text) | Input::Paste(text) => {
                let line = text.trim_end_matches(['\n', '\r']);
                self.insert(line);
                if line.len() < text.len() {
                    self.enter();
                }
                return;
            }
            Input::Key { name, ctrl, .. } => (name, ctrl),
        };
        let (at, len) = (self.cursor, self.line.len());
        match (name.as_str(), ctrl) {
            ("Enter", _) => self.enter(),
            ("Tab", false) => self.insert("  "),
            ("Backspace", false) if at > 0 => self.cut(at - 1, at),
            ("Delete", _) if at < len => self.cut(at, at + 1),
            ("Left", true) => self.move_to(self.word_start()),
            ("Right", true) => self.move_to(self.word_end()),
            ("Left", _) | ("B", true) => self.move_to(at.saturating_sub(1)),
            ("Right", _) | ("F", true) => self.move_to((at + 1).min(len)),
            ("Home", _) | ("A", true) => self.move_to(0),
            ("End", _) | ("E", true) => self.move_to(len),
            ("Up", _) | ("P", true) => self.recall(self.back + 1),
            ("Down", _) | ("N", true) if self.back > 0 => self.recall(self.back - 1),
            ("U", true) => self.cut(0, at),
            ("K", true) => self.cut(at, len),
            ("W" | "Backspace", true) => self.cut(self.word_start(), at),
            ("D", true) if len == 0 => self.eof = true,
            ("D", true) if at < len => self.cut(at, at + 1),
            ("L", true) => {
                // Keep the prompt.
                self.begin_line();
                let row = self.start.0;
                if row > 0 {
                    self.show(format!("\x1b[{row}S").as_bytes());
                }
                self.start.0 = 0;
                self.draw_line();
            }
            _ => {}
        }
    }
    fn word_start(&self) -> usize {
        let before = &self.line[..self.cursor];
        let word = before.iter().rposition(|c| !c.is_whitespace());
        let space = |end| before[..end].iter().rposition(|c| c.is_whitespace());
        word.and_then(space).map_or(0, |at| at + 1)
    }
    fn word_end(&self) -> usize {
        let after = &self.line[self.cursor..];
        let word = after.iter().position(|c| !c.is_whitespace());
        let end = word.and_then(|at| {
            after[at..]
                .iter()
                .position(|c| c.is_whitespace())
                .map(|n| at + n)
        });
        self.cursor + end.unwrap_or(after.len())
    }
    fn begin_line(&mut self) {
        if self.line.is_empty() {
            self.start = self.position();
        }
    }
    fn insert(&mut self, text: &str) {
        let text = text.replace('\t', "  ");
        let new: Vec<char> = text.chars().filter(|c| !c.is_control()).collect();
        if new.len() > LINE_CHARS - self.line.len() {
            // Half a line could mean something else entirely.
            self.too_long = true;
            return;
        }
        if new.is_empty() {
            return;
        }
        self.begin_line();
        let count = new.len();
        self.line.splice(self.cursor..self.cursor, new);
        self.cursor += count;
        self.draw_line();
    }
    fn cut(&mut self, from: usize, to: usize) {
        self.begin_line();
        self.line.drain(from..to);
        self.cursor = from;
        self.draw_line();
    }
    fn move_to(&mut self, to: usize) {
        self.begin_line();
        self.cursor = to;
        self.draw_line();
    }
    fn recall(&mut self, back: usize) {
        if back > self.history.len() {
            return;
        }
        self.begin_line();
        if self.back == 0 {
            self.draft.clone_from(&self.line);
        }
        self.back = back;
        self.line = match back {
            0 => std::mem::take(&mut self.draft),
            _ => self.history[self.history.len() - back].chars().collect(),
        };
        self.cursor = self.line.len();
        self.draw_line();
    }
    fn enter(&mut self) {
        self.move_to(self.line.len());
        let line: String = self.line.drain(..).collect();
        (self.cursor, self.back) = (0, 0);
        if self.mode & ECHOES != 0 {
            self.show(b"\r\n");
        }
        if std::mem::take(&mut self.too_long) {
            self.show(b"[line too long: ignored]\r\n");
            return;
        }
        if !line.trim().is_empty() && self.history.last() != Some(&line) {
            self.history.push(line.clone());
            if self.history.len() > HISTORY {
                self.history.remove(0);
            }
        }
        if !self.feed(&format!("{line}\n")) {
            self.show(b"[too much input waiting: this line was dropped]\r\n");
        }
    }
    fn position(&self) -> (u16, u16) {
        self.parser.screen().cursor_position()
    }
    /// Cells after the first `count` characters of the line, from the first column on.
    fn cells(&self, count: usize) -> usize {
        let cols = usize::from(self.size().1);
        let mut at = usize::from(self.start.1);
        for c in &self.line[..count] {
            let width = c.width().unwrap_or(0);
            // A wide character does not fit in the last column.
            if width == 2 && at % cols == cols - 1 {
                at += 1;
            }
            at += width;
        }
        at
    }
    fn draw_line(&mut self) {
        if self.mode & ECHOES == 0 {
            return;
        }
        let (rows, cols) = self.size();
        let (end, cursor) = (self.cells(self.line.len()), self.cells(self.cursor));
        let cols = usize::from(cols);
        let text: String = self.line.iter().collect();
        // A full last column leaves the cursor in between rows: go to the next one.
        let wrap = if end % cols == 0 && end > 0 {
            " \r"
        } else {
            ""
        };
        let (row, col) = (self.start.0 + 1, self.start.1 + 1);
        self.show(format!("\x1b[{row};{col}H\x1b[J{text}{wrap}").as_bytes());
        // Long lines scroll the screen.
        let last = usize::from(self.start.0) + end / cols;
        let scrolled = (last + 1).saturating_sub(usize::from(rows));
        self.start.0 = self.start.0.saturating_sub(scrolled as u16);
        let row = usize::from(self.start.0) + cursor / cols + 1;
        self.show(format!("\x1b[{row};{}H", cursor % cols + 1).as_bytes());
    }

    /// The screen is up to date again: programs may print more.
    pub fn seen(&mut self) {
        self.unseen = 0;
    }
    /// The visible screen.
    pub fn screen(&self) -> Screen {
        let screen = self.parser.screen();
        let (rows, cols) = self.size();
        let mut out = Screen {
            rows: Vec::new(),
            cursor: (!screen.hide_cursor() && screen.scrollback() == 0).then(|| {
                let (row, col) = screen.cursor_position();
                (row, col.min(cols - 1))
            }),
        };
        let mut pieces = 0;
        for row in 0..rows {
            let plain = pieces > PIECES;
            let mut spans: Vec<Span> = Vec::new();
            for col in 0..cols {
                let Some(cell) = screen.cell(row, col) else {
                    continue;
                };
                if cell.is_wide_continuation() {
                    continue;
                }
                let mut color = rgb(cell.fgcolor(), cell.bold());
                let mut background = rgb(cell.bgcolor(), false);
                if cell.inverse() {
                    let front = background.unwrap_or([11, 15, 12]);
                    background = Some(color.unwrap_or([184, 245, 201]));
                    color = Some(front);
                }
                if plain {
                    (color, background) = (None, None);
                }
                let text = if cell.has_contents() {
                    cell.contents()
                } else {
                    " "
                };
                let width = if cell.is_wide() { 2 } else { 1 };
                match spans.last_mut() {
                    Some(last)
                        if last.color == color
                            && last.background == background
                            // Wide characters stand alone: fonts disagree on their width.
                            && width == 1
                            && usize::from(last.width) == last.text.chars().count() =>
                    {
                        last.text.push_str(text);
                        last.width += width;
                    }
                    _ => spans.push(Span {
                        text: text.into(),
                        at: col,
                        width,
                        color,
                        background,
                    }),
                }
            }
            // Nothing to draw.
            while let Some(last) = spans.last_mut() {
                if last.background.is_none() {
                    let kept = last.text.trim_end_matches(' ').len();
                    last.width -= (last.text.len() - kept) as u16;
                    last.text.truncate(kept);
                }
                if last.text.is_empty() {
                    spans.pop();
                } else {
                    break;
                }
            }
            pieces += spans.len();
            out.rows.push(spans);
        }
        out
    }
}
/// Ctrl and Alt with a letter or sign.
fn control(name: &str, ctrl: bool, alt: bool) -> Vec<u8> {
    let sign = match name {
        "Space" => b'@',
        "OpenBracket" => b'[',
        "Backslash" => b'\\',
        "CloseBracket" => b']',
        "Minus" | "Slash" => b'_',
        "6" => b'^',
        _ => match name.as_bytes() {
            [c @ b'A'..=b'Z'] => *c,
            _ => return Vec::new(),
        },
    };
    match (ctrl, alt) {
        (true, true) => vec![0x1b, sign & 0x1f],
        (true, false) => vec![sign & 0x1f],
        // Arrives as text, with Alt as well.
        _ => Vec::new(),
    }
}
fn rgb(color: Color, bold: bool) -> Option<[u8; 3]> {
    const BASIC: [[u8; 3]; 16] = [
        [30, 34, 31],
        [224, 108, 117],
        [120, 200, 120],
        [229, 192, 123],
        [97, 175, 239],
        [198, 120, 221],
        [86, 182, 194],
        [200, 208, 202],
        [110, 120, 113],
        [255, 135, 142],
        [150, 235, 150],
        [255, 220, 150],
        [135, 200, 255],
        [225, 155, 245],
        [120, 220, 230],
        [255, 255, 255],
    ];
    match color {
        Color::Default => bold.then_some([255, 255, 255]),
        Color::Idx(i @ 0..=7) if bold => Some(BASIC[usize::from(i) + 8]),
        Color::Idx(i @ 0..=15) => Some(BASIC[usize::from(i)]),
        Color::Idx(i @ 16..=231) => {
            let level = |n: u8| if n == 0 { 0 } else { 55 + 40 * n };
            let i = i - 16;
            Some([level(i / 36), level(i / 6 % 6), level(i % 6)])
        }
        Color::Idx(i) => Some([8 + 10 * (i - 232); 3]),
        Color::Rgb(r, g, b) => Some([r, g, b]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(t: &Terminal) -> Vec<String> {
        let rows = t.screen().rows;
        let line = |spans: Vec<Span>| {
            let mut line = String::new();
            for s in spans {
                while line.chars().count() < usize::from(s.at) {
                    line.push(' ');
                }
                line += &s.text;
            }
            line
        };
        let mut lines: Vec<String> = rows.into_iter().map(line).collect();
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        lines
    }
    fn key(t: &mut Terminal, name: &str) {
        let (ctrl, name) = match name.strip_prefix("C-") {
            Some(name) => (true, name),
            None => (false, name),
        };
        t.handle(Input::Key {
            name: name.into(),
            ctrl,
            shift: false,
            alt: false,
        });
    }
    /// What a program can make fail it can make fail for ever, and each time is written to the server's log.
    #[test]
    fn a_screen_only_breaks_down_a_few_times() {
        let breaking = "\x1b[24;80H\u{2764}\u{fe0f}\x1b[23;80Hx".as_bytes();
        let mut t = Terminal::new();
        t.show(breaking);
        assert_eq!(t.breaks, 1, "vt100 no longer fails on this: try without the detour");
        let mut t = Terminal::new();
        for _ in 0..20 {
            t.write(&breaking.repeat(100));
            assert!(t.write(b"x") == 0 || t.breaks == BREAKS_PLAIN, "it waits until the screen was seen");
            t.unseen = 0;
        }
        assert_eq!(t.breaks, BREAKS_PLAIN);
        t.show("\x1b[2J\x1b[Hstill h\u{e9}re \u{2764}".as_bytes());
        assert_eq!(text(&t), ["still h?re ?"]);
        assert_eq!(ascii(&"\u{2764}a".as_bytes()[1..]), b"a");
    }

    #[test]
    fn what_waits_to_be_read_has_a_limit_however_it_came() {
        let mut t = Terminal::new();
        let paste = "a line of text\n".repeat(1000);
        for _ in 0..50 {
            t.set_mode(COOKED, 1);
            for _ in 0..4 {
                t.handle(Input::Paste(paste.clone()));
            }
            t.set_mode(0, 1);
            assert!(t.input.len() <= INPUT_BYTES, "{}", t.input.len());
        }
        assert!(!take(&mut t).is_empty());
    }

    fn typed(t: &mut Terminal, text: &str) {
        t.handle(Input::Text(text.into()));
    }
    fn take(t: &mut Terminal) -> String {
        let mut out = Vec::new();
        while t.read(1000, false, &mut out).is_some_and(|n| n > 0) {}
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn keys_on_an_empty_line_erase_nothing() {
        for (name, ctrl) in [
            ("C", true),
            ("U", true),
            ("K", true),
            ("Home", false),
            ("Enter", false),
        ] {
            let mut t = Terminal::new();
            t.print(b"$ ");
            t.handle(Input::Text("first\n".into()));
            t.print(b"output\n$ ");
            let key = Input::Key {
                name: name.into(),
                ctrl,
                shift: false,
                alt: false,
            };
            t.handle(key);
            let rows = t.screen().rows;
            let rows: Vec<&str> = rows.iter().flatten().map(|s| s.text.trim_end()).collect();
            assert_eq!(rows[..2], ["$ first", "output"], "{name}");
            assert!(rows[2].starts_with('$'), "{name}");
        }
    }

    #[test]
    fn lines_can_be_edited() {
        let mut t = Terminal::new();
        t.write(b"$ ");
        typed(&mut t, "echo worl");
        for k in ["C-A", "Right", "Right", "C-K"] {
            key(&mut t, k);
        }
        typed(&mut t, "ho hallo");
        key(&mut t, "Left");
        key(&mut t, "Backspace");
        typed(&mut t, "o!");
        assert_eq!(text(&t), ["$ echo halo!o"]);
        assert_eq!(t.screen().cursor, Some((0, 12)));
        assert!(!t.ready());
        key(&mut t, "Enter");
        assert_eq!(take(&mut t), "echo halo!o\n");
        t.write(b"out\n$ ");
        key(&mut t, "Up");
        key(&mut t, "C-W");
        assert_eq!(text(&t), ["$ echo halo!o", "out", "$ echo"]);
        key(&mut t, "Down");
        assert_eq!(text(&t), ["$ echo halo!o", "out", "$"]);
    }

    #[test]
    fn long_lines_wrap_and_scroll() {
        let mut t = Terminal::new();
        t.resize(4, 20);
        t.write(b"a\nb\n$ ");
        typed(&mut t, &"x".repeat(18));
        assert_eq!(t.screen().cursor, Some((3, 0)));
        typed(&mut t, &"y".repeat(20));
        assert_eq!(
            text(&t),
            ["b", &format!("$ {}", "x".repeat(18)), &"y".repeat(20)]
        );
        key(&mut t, "Home");
        assert_eq!(t.screen().cursor, Some((1, 2)));
        for _ in 0..20 {
            key(&mut t, "Delete");
        }
        assert_eq!(text(&t), ["b", &format!("$ {}", "y".repeat(18))]);
        // Longer than the screen: still nothing to trip over.
        typed(&mut t, &"漢z".repeat(200));
        key(&mut t, "Home");
        key(&mut t, "End");
        t.resize(10, 40);
        t.resize(4, 20);
        key(&mut t, "C-U");
    }

    #[test]
    fn output_does_not_mix_with_typing() {
        let mut t = Terminal::new();
        t.write(b"$ ");
        typed(&mut t, "abc");
        t.write(b"\nnews\n");
        typed(&mut t, "d");
        assert_eq!(text(&t), ["$", "news", "abcd"]);
    }

    #[test]
    fn full_screen_programs_get_keys_and_leave_no_trace() {
        let mut t = Terminal::new();
        t.write(b"$ vim\n");
        t.set_mode(0, 7);
        t.write(b"\x1b[?1049h\x1b[?1h\x1b[?2004h\x1b[?25l\x1b[2;3H\x1b[31;44mred\x1b[7mswap");
        for k in ["Up", "Escape", "C-C", "C-OpenBracket", "Enter", "Backspace"] {
            key(&mut t, k);
        }
        t.handle(Input::Paste("a\nb\x1b[201~c".into()));
        assert_eq!(
            take(&mut t),
            "\x1bOA\x1b\x03\x1b\r\x7f\x1b[200~a\rb[201~c\x1b[201~"
        );
        let screen = t.screen();
        assert_eq!(screen.cursor, None);
        let row = &screen.rows[1];
        assert_eq!((row[1].at, row[1].text.as_str()), (2, "red"));
        assert_eq!(
            (row[2].color, row[2].background),
            (row[1].background, row[1].color)
        );
        t.ended(8);
        assert_eq!(t.mode(), 0);
        t.ended(7);
        assert_eq!(text(&t), ["$ vim"]);
        assert_eq!(t.screen().cursor, Some((1, 0)));
    }

    #[test]
    fn any_output_is_survived() {
        let mut t = Terminal::new();
        let mut seed = 1u32;
        for round in 0..300u32 {
            let bytes: Vec<u8> = (0..400)
                .map(|_| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let signs = b"\x1b[;?0123456789HJKLMPSTXhlmrABCD\n\r\x08\t\xe6\xbc\xa2 x";
                    signs[(seed >> 16) as usize % signs.len()]
                })
                .collect();
            t.write(&bytes);
            t.resize((round % 120) as u16, (round * 7 % 300) as u16);
            typed(&mut t, "漢 word");
            key(
                &mut t,
                ["Up", "C-L", "Left", "C-W", "Enter", "Home"][round as usize % 6],
            );
            t.scroll(round as i32 % 9 - 4);
            t.screen();
        }
    }
}
