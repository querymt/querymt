//! Terminal output as styled text (design D4).
//!
//! Pure and UI-free. Captured shell and tool output goes in; text without
//! escape sequences comes out, with the colours and styles the sequences set
//! as runs over it. Carriage returns and erase-line sequences are applied to a
//! line of cells, so a progress bar ends up as the last thing it drew. Other
//! escape sequences, cursor movement included, are dropped.
//!
//! Colours are palette indices, not colours: the UI maps the 16 base colours
//! to the theme, so a theme change never touches the session layer.

use std::ops::Range;

use anstyle_parse::{Params, Parser, Perform};

/// A colour an escape sequence set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnsiColor {
    /// 0..=7 the base colours, 8..=15 their bright forms, 16..=255 the
    /// xterm cube and grey ramp.
    Palette(u8),
    Rgb(u8, u8, u8),
}

/// The style of a run of text. The default is the unstyled text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AnsiStyle {
    pub fg: Option<AnsiColor>,
    pub bg: Option<AnsiColor>,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub inverse: bool,
}

/// Text without escape sequences, and the styled ranges of it. Only styled
/// ranges are listed: text outside every run is unstyled.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StyledText {
    pub text: String,
    /// Byte ranges of `text`, ascending and disjoint.
    pub runs: Vec<(Range<usize>, AnsiStyle)>,
    /// Byte range of every line of `text`, without its newline.
    lines: Vec<Range<usize>>,
}

impl StyledText {
    /// Interprets `input` as a terminal would show it once it has been
    /// written. Trailing empty lines are dropped.
    pub fn parse(input: &str) -> Self {
        let mut term = Term::default();
        let mut parser: Parser = Parser::default();
        for &byte in input.as_bytes() {
            parser.advance(&mut term, byte);
        }
        term.finish()
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    /// The text of line `ix`.
    pub fn line(&self, ix: usize) -> &str {
        &self.text[self.lines[ix].clone()]
    }

    /// The last line that is not blank.
    pub fn last_non_empty_line(&self) -> Option<&str> {
        (0..self.line_count())
            .rev()
            .map(|ix| self.line(ix))
            .find(|line| !line.trim().is_empty())
    }

    /// The styled ranges of line `ix`, relative to the start of the line.
    pub fn line_runs(&self, ix: usize) -> Vec<(Range<usize>, AnsiStyle)> {
        let line = self.lines[ix].clone();
        let first = self.runs.partition_point(|(r, _)| r.end <= line.start);
        self.runs[first..]
            .iter()
            .take_while(|(r, _)| r.start < line.end)
            .map(|(r, style)| {
                (
                    r.start.max(line.start) - line.start..r.end.min(line.end) - line.start,
                    *style,
                )
            })
            .collect()
    }
}

type Cell = (char, AnsiStyle);

#[derive(Default)]
struct Term {
    lines: Vec<Vec<Cell>>,
    col: usize,
    style: AnsiStyle,
}

const TAB: usize = 8;

impl Term {
    fn line(&mut self) -> &mut Vec<Cell> {
        if self.lines.is_empty() {
            self.lines.push(Vec::new());
        }
        self.lines.last_mut().expect("a line was just pushed")
    }

    fn put(&mut self, c: char) {
        let (col, style) = (self.col, self.style);
        let line = self.line();
        if col < line.len() {
            line[col] = (c, style);
        } else {
            line.push((c, style));
        }
        self.col += 1;
    }

    fn erase_line(&mut self, mode: u16) {
        let col = self.col;
        let line = self.line();
        match mode {
            0 => line.truncate(col),
            1 => {
                let end = (col + 1).min(line.len());
                for cell in &mut line[..end] {
                    *cell = (' ', AnsiStyle::default());
                }
            }
            2 => line.clear(),
            _ => {}
        }
        if mode == 2 {
            self.col = 0;
        }
    }

    fn sgr(&mut self, params: &Params) {
        let items: Vec<&[u16]> = params.iter().collect();
        if items.is_empty() {
            self.style = AnsiStyle::default();
            return;
        }
        let mut i = 0;
        while i < items.len() {
            let item = items[i];
            i += 1;
            let code = item.first().copied().unwrap_or(0);
            match code {
                0 => self.style = AnsiStyle::default(),
                1 => self.style.bold = true,
                2 => self.style.dim = true,
                3 => self.style.italic = true,
                4 => self.style.underline = true,
                7 => self.style.inverse = true,
                22 => {
                    self.style.bold = false;
                    self.style.dim = false;
                }
                23 => self.style.italic = false,
                24 => self.style.underline = false,
                27 => self.style.inverse = false,
                30..=37 => self.style.fg = Some(AnsiColor::Palette((code - 30) as u8)),
                39 => self.style.fg = None,
                40..=47 => self.style.bg = Some(AnsiColor::Palette((code - 40) as u8)),
                49 => self.style.bg = None,
                90..=97 => self.style.fg = Some(AnsiColor::Palette((code - 90 + 8) as u8)),
                100..=107 => self.style.bg = Some(AnsiColor::Palette((code - 100 + 8) as u8)),
                38 | 48 => {
                    let (color, used) = extended_color(item, &items[i..]);
                    i += used;
                    if let Some(color) = color {
                        if code == 38 {
                            self.style.fg = Some(color);
                        } else {
                            self.style.bg = Some(color);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn finish(mut self) -> StyledText {
        while self.lines.last().is_some_and(Vec::is_empty) {
            self.lines.pop();
        }
        let mut out = StyledText::default();
        for (ix, line) in self.lines.iter().enumerate() {
            if ix > 0 {
                out.text.push('\n');
            }
            let start = out.text.len();
            for &(c, style) in line {
                let at = out.text.len();
                out.text.push(c);
                if style == AnsiStyle::default() {
                    continue;
                }
                match out.runs.last_mut() {
                    Some((range, last)) if range.end == at && *last == style => {
                        range.end = at + c.len_utf8();
                    }
                    _ => out.runs.push((at..at + c.len_utf8(), style)),
                }
            }
            out.lines.push(start..out.text.len());
        }
        out
    }
}

/// The colour of a `38`/`48` sequence: `38;5;n` and `38;2;r;g;b` with
/// semicolons (the following items), or with colons (the item's own
/// sub-parameters). Returns it with how many following items it used.
fn extended_color(item: &[u16], rest: &[&[u16]]) -> (Option<AnsiColor>, usize) {
    let byte = |v: u16| v.min(255) as u8;
    if item.len() > 1 {
        return match item[1] {
            5 => (item.get(2).map(|n| AnsiColor::Palette(byte(*n))), 0),
            2 if item.len() >= 5 => {
                let n = item.len();
                (
                    Some(AnsiColor::Rgb(
                        byte(item[n - 3]),
                        byte(item[n - 2]),
                        byte(item[n - 1]),
                    )),
                    0,
                )
            }
            _ => (None, 0),
        };
    }
    let next = |ix: usize| rest.get(ix).and_then(|p| p.first().copied());
    match next(0) {
        Some(5) => (next(1).map(|n| AnsiColor::Palette(byte(n))), 2),
        Some(2) => match (next(1), next(2), next(3)) {
            (Some(r), Some(g), Some(b)) => (Some(AnsiColor::Rgb(byte(r), byte(g), byte(b))), 4),
            _ => (None, rest.len().min(4)),
        },
        _ => (None, 0),
    }
}

impl Perform for Term {
    fn print(&mut self, c: char) {
        self.put(c);
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            b'\n' => {
                self.line();
                self.lines.push(Vec::new());
                self.col = 0;
            }
            b'\r' => self.col = 0,
            b'\t' => {
                let to = (self.col / TAB + 1) * TAB;
                while self.col < to {
                    self.put(' ');
                }
            }
            _ => {}
        }
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: u8) {
        if ignore || !intermediates.is_empty() {
            return;
        }
        match action {
            b'm' => self.sgr(params),
            b'K' => {
                let mode = params.iter().next().and_then(|p| p.first().copied());
                self.erase_line(mode.unwrap_or(0));
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: AnsiStyle = AnsiStyle {
        fg: Some(AnsiColor::Palette(1)),
        bg: None,
        bold: false,
        dim: false,
        italic: false,
        underline: false,
        inverse: false,
    };

    #[test]
    fn coloured_error_word() {
        let out = StyledText::parse("\x1b[31merror\x1b[0m: failed");
        assert_eq!(out.text, "error: failed");
        assert_eq!(out.runs, vec![(0..5, RED)]);
        assert!(!out.text.contains('\x1b'));
    }

    #[test]
    fn progress_line_collapses() {
        let out = StyledText::parse("progress 10%\rprogress 50%\rprogress 100%\ndone");
        assert_eq!(out.text, "progress 100%\ndone");
        assert_eq!(out.line_count(), 2);
        // A shorter rewrite leaves the rest of the longer text, as a terminal does.
        assert_eq!(StyledText::parse("abcdef\rxy").text, "xycdef");
        assert_eq!(
            StyledText::parse("downloading 100%\rdone").text,
            "doneloading 100%"
        );
        // A carriage return with nothing after it on its line changes nothing.
        assert_eq!(
            StyledText::parse("line one\r\nline two").text,
            "line one\nline two"
        );
        assert_eq!(StyledText::parse("tail\r").text, "tail");
        // An erase-line clears what was there.
        assert_eq!(StyledText::parse("abcdef\r\x1b[Kxy").text, "xy");
        assert_eq!(StyledText::parse("abc\x1b[2Kxyz").text, "xyz");
    }

    #[test]
    fn cursor_sequences_are_dropped() {
        let out = StyledText::parse("\x1b[?25lworking\x1b[?25h");
        assert_eq!(out.text, "working");
        assert!(out.runs.is_empty());
        let out = StyledText::parse("a\x1b[2Ab\x1b]0;title\x07c\x1b(Bd");
        assert_eq!(out.text, "abcd");
    }

    #[test]
    fn extended_colours_and_styles() {
        let out = StyledText::parse("\x1b[1;38;5;208mA\x1b[0m\x1b[38;2;1;2;3mB\x1b[mC");
        assert_eq!(out.text, "ABC");
        assert_eq!(out.runs.len(), 2);
        assert_eq!(out.runs[0].1.fg, Some(AnsiColor::Palette(208)));
        assert!(out.runs[0].1.bold);
        assert_eq!(out.runs[1].1.fg, Some(AnsiColor::Rgb(1, 2, 3)));
    }

    #[test]
    fn lines_and_runs_per_line() {
        let out = StyledText::parse("a\n\x1b[31mb\x1b[0mc\n\n");
        assert_eq!(out.line_count(), 2);
        assert_eq!(out.line(1), "bc");
        assert_eq!(out.line_runs(0), vec![]);
        assert_eq!(out.line_runs(1), vec![(0..1, RED)]);
        assert_eq!(out.last_non_empty_line(), Some("bc"));
    }

    #[test]
    fn tabs_expand_to_the_next_stop() {
        assert_eq!(StyledText::parse("a\tb").text, "a       b");
    }
}
