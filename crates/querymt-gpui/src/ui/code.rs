//! Syntax-highlighted code for tool output (reads, symbol lookups, diffs).
//!
//! Highlighting uses the app's syntect adapter, colored by the component
//! `HighlightTheme`, so it follows dark/light mode.
//! Results are cached by (language, text, theme): transcript rows re-render
//! every frame while visible, and syntect is too slow to rerun each time.

use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::highlighter::HighlightTheme;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::kit;
use crate::highlight::highlight_code;
use crate::theme::Palette;

type Spans = Rc<Vec<(Range<usize>, HighlightStyle)>>;

const CACHE_LIMIT: usize = 256;

thread_local! {
    static CACHE: RefCell<HashMap<u64, Spans>> = RefCell::new(HashMap::new());
}

/// Highlighter input language for a file path: its extension (syntect matches
/// extensions and names), or the file name for extensionless files (`Makefile`).
pub fn language_for_path(path: &str) -> Option<String> {
    let name = path.trim().rsplit(['/', '\\']).next()?;
    if name.is_empty() {
        return None;
    }
    Some(match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => ext.to_lowercase(),
        _ => name.to_string(),
    })
}

/// Byte-range styles for `code`, cached; empty when the language is unknown.
/// `per_line`: each line is coloured on its own (fragments such as outline
/// items, which as one text would not parse), still one cache entry.
fn spans(lang: &str, code: &str, theme: &Arc<HighlightTheme>, per_line: bool) -> Spans {
    let mut h = DefaultHasher::new();
    lang.hash(&mut h);
    code.hash(&mut h);
    per_line.hash(&mut h);
    (Arc::as_ptr(theme) as usize).hash(&mut h);
    let key = h.finish();
    if let Some(hit) = CACHE.with(|c| c.borrow().get(&key).cloned()) {
        return hit;
    }
    let styles: Spans = Rc::new(if per_line {
        let mut out = Vec::new();
        let mut at = 0;
        for line in code.split('\n') {
            if !line.trim().is_empty() {
                out.extend(
                    highlight_code(lang, line, theme.as_ref())
                        .into_iter()
                        .map(|(r, style)| (r.start + at..r.end + at, style)),
                );
            }
            at += line.len() + 1;
        }
        out
    } else {
        highlight_code(lang, code, theme.as_ref())
    });
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() >= CACHE_LIMIT {
            c.clear();
        }
        c.insert(key, styles.clone());
    });
    styles
}

/// Text split into lines with the highlight runs of each line, relative to it.
pub struct HighlightedLines {
    text: String,
    lines: Vec<Range<usize>>,
    spans: Spans,
}

impl HighlightedLines {
    pub fn new(text: &str, lang: Option<&str>, theme: &Arc<HighlightTheme>) -> Self {
        Self::build(text, lang, theme, false)
    }

    /// Lines that are each a fragment of code on their own (outline items):
    /// every line coloured alone.
    pub fn each_line(lines: &[&str], lang: Option<&str>, theme: &Arc<HighlightTheme>) -> Self {
        Self::build(&lines.join("\n"), lang, theme, true)
    }

    fn build(text: &str, lang: Option<&str>, theme: &Arc<HighlightTheme>, per_line: bool) -> Self {
        let text = text.to_string();
        let mut lines = Vec::new();
        let mut start = 0;
        for (ix, _) in text.match_indices('\n') {
            lines.push(start..ix);
            start = ix + 1;
        }
        if start < text.len() {
            lines.push(start..text.len());
        }
        let spans = match lang {
            Some(lang) if !text.is_empty() => spans(lang, &text, theme, per_line),
            _ => Rc::default(),
        };
        Self { text, lines, spans }
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    /// Line `ix` (tabs expanded) as styled text.
    pub fn line(&self, ix: usize) -> AnyElement {
        self.line_marked(ix, &[], None)
    }

    /// The lines of this text.
    pub fn line_text(&self, ix: usize) -> &str {
        self.lines
            .get(ix)
            .map_or("", |range| &self.text[range.clone()])
    }

    /// Line `ix` with `marks` (byte ranges of the line) drawn on `mark_bg`
    /// over the syntax colours: the matches of a search.
    pub fn line_marked(
        &self,
        ix: usize,
        marks: &[Range<usize>],
        mark_bg: Option<Hsla>,
    ) -> AnyElement {
        let Some(range) = self.lines.get(ix).cloned() else {
            return div().into_any_element();
        };
        let raw = &self.text[range.clone()];
        let mut runs = self.runs_of(&range);
        if let (Some(bg), false) = (mark_bg, marks.is_empty()) {
            runs = overlay(runs, marks, bg, raw.len());
        }
        styled(raw, runs)
    }

    /// Line `ix` cut at byte `at` into the part before it and the part from
    /// it, each in its colours: a line whose wrapped rows continue under `at`
    /// (a hanging indent). `None` when `at` is not inside the line.
    pub fn line_parts(&self, ix: usize, at: usize) -> Option<(AnyElement, AnyElement)> {
        let range = self.lines.get(ix)?.clone();
        let raw = &self.text[range.clone()];
        if at == 0 || at >= raw.len() || !raw.is_char_boundary(at) {
            return None;
        }
        let runs = self.runs_of(&range);
        Some((
            styled(&raw[..at], runs_within(&runs, 0..at)),
            styled(&raw[at..], runs_within(&runs, at..raw.len())),
        ))
    }

    /// The coloured runs of the line at `range`, relative to its start.
    fn runs_of(&self, range: &Range<usize>) -> Vec<(Range<usize>, HighlightStyle)> {
        let first = self.spans.partition_point(|(r, _)| r.end <= range.start);
        let mut runs: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
        for (r, style) in &self.spans[first..] {
            if r.start >= range.end {
                break;
            }
            let (s, e) = (
                r.start.max(range.start) - range.start,
                r.end.min(range.end) - range.start,
            );
            if s < e && style.color.is_some() {
                runs.push((s..e, *style));
            }
        }
        runs
    }
}

/// The parts of `runs` (ranges of a line) inside `within`, relative to its
/// start: the runs of one piece of a line cut in two.
pub(crate) fn runs_within<T: Clone>(
    runs: &[(Range<usize>, T)],
    within: Range<usize>,
) -> Vec<(Range<usize>, T)> {
    runs.iter()
        .filter_map(|(r, style)| {
            let (s, e) = (r.start.max(within.start), r.end.min(within.end));
            (s < e).then(|| (s - within.start..e - within.start, style.clone()))
        })
        .collect()
}

/// `raw`, one line, as text in the colours of `runs`, its tabs expanded:
/// selectable inside a tool card ([`super::selectable`]).
fn styled(raw: &str, runs: Vec<(Range<usize>, HighlightStyle)>) -> AnyElement {
    let (text, runs) = expanded(raw, runs);
    super::selectable::styled(text, runs).into_any_element()
}

/// `raw` with its tabs expanded, and `runs` moved to the new offsets.
fn expanded(
    raw: &str,
    runs: Vec<(Range<usize>, HighlightStyle)>,
) -> (String, Vec<(Range<usize>, HighlightStyle)>) {
    if !raw.contains('\t') {
        return (raw.to_string(), runs);
    }
    // Expanding tabs shifts byte offsets: rebuild runs against the new text.
    let mut out = String::with_capacity(raw.len() + 16);
    let mut map = Vec::with_capacity(raw.len() + 1);
    for (b, ch) in raw.char_indices() {
        while map.len() < b {
            map.push(out.len());
        }
        map.push(out.len());
        if ch == '\t' {
            out.push_str("    ")
        } else {
            out.push(ch)
        }
    }
    while map.len() <= raw.len() {
        map.push(out.len());
    }
    let runs = runs
        .into_iter()
        .map(|(r, s)| (map[r.start]..map[r.end], s))
        .filter(|(r, _)| !r.is_empty())
        .collect();
    (out, runs)
}

/// `runs` (ascending, disjoint) with `bg` set under every part of them that
/// lies in `marks`, and a run of `bg` alone where a mark has no run.
fn overlay(
    runs: Vec<(Range<usize>, HighlightStyle)>,
    marks: &[Range<usize>],
    bg: Hsla,
    len: usize,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let mut cuts: Vec<usize> = vec![0, len];
    for (r, _) in &runs {
        cuts.extend([r.start, r.end]);
    }
    for m in marks {
        cuts.extend([m.start.min(len), m.end.min(len)]);
    }
    cuts.sort_unstable();
    cuts.dedup();
    // Marks by start; every bound of a run or mark is a cut, so a segment
    // lies wholly inside or outside each. One pass: a cursor into `runs`
    // and one into `marks`, each only moving forward.
    let mut sorted: Vec<Range<usize>> = marks
        .iter()
        .map(|m| m.start.min(len)..m.end.min(len))
        .collect();
    sorted.sort_unstable_by_key(|m| m.start);
    let (mut ri, mut mi, mut marked_to) = (0, 0, 0);
    let mut out = Vec::new();
    for w in cuts.windows(2) {
        let seg = w[0]..w[1];
        while ri < runs.len() && runs[ri].0.end <= seg.start {
            ri += 1;
        }
        let base = runs
            .get(ri)
            .filter(|(r, _)| r.start <= seg.start && seg.end <= r.end)
            .map(|(_, s)| *s);
        // The furthest end of the marks that start by this segment.
        while mi < sorted.len() && sorted[mi].start <= seg.start {
            marked_to = marked_to.max(sorted[mi].end);
            mi += 1;
        }
        let marked = seg.end <= marked_to;
        match (base, marked) {
            (Some(mut style), true) => {
                style.background_color = Some(bg);
                out.push((seg, style));
            }
            (Some(style), false) => out.push((seg, style)),
            (None, true) => out.push((
                seg,
                HighlightStyle {
                    background_color: Some(bg),
                    ..HighlightStyle::default()
                },
            )),
            (None, false) => {}
        }
    }
    out
}

/// One piece of a read result: tool chatter (headers, notes) or numbered code.
enum Segment {
    Meta(String),
    Code {
        numbers: Vec<Option<u64>>,
        text: String,
    },
}

/// `00197| code` → (197, "code").
fn numbered(line: &str) -> Option<(u64, &str)> {
    let (num, rest) = line.split_once('|')?;
    let digits = num.trim_start();
    if digits.len() < 3 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((digits.parse().ok()?, rest.strip_prefix(' ').unwrap_or(rest)))
}

/// Split read/get_function/get_symbol output into headers and numbered code,
/// dropping the `<path>` / `<type>` / `<content>` wrappers of `read_tool`.
fn segments(output: &str) -> Vec<Segment> {
    let mut out: Vec<Segment> = Vec::new();
    let mut any_numbered = false;
    for line in output.lines() {
        let trimmed = line.trim();
        if matches!(trimmed, "<content>" | "</content>")
            || trimmed.starts_with("<type>")
            || trimmed.starts_with("<path>")
        {
            continue;
        }
        if let Some((n, code)) = numbered(line) {
            any_numbered = true;
            match out.last_mut() {
                Some(Segment::Code { numbers, text }) => {
                    numbers.push(Some(n));
                    text.push('\n');
                    text.push_str(code);
                }
                _ => out.push(Segment::Code {
                    numbers: vec![Some(n)],
                    text: code.to_string(),
                }),
            }
        } else if !trimmed.is_empty() {
            out.push(Segment::Meta(trimmed.to_string()));
        }
    }
    if !any_numbered {
        // Unnumbered content (e.g. a raw file dump): the whole thing is code.
        let text = output.trim_end().to_string();
        let numbers = vec![None; text.lines().count()];
        return vec![Segment::Code { numbers, text }];
    }
    out
}

/// Highlighted, line-numbered code card (`clamp` caps the total code lines).
#[expect(
    clippy::too_many_arguments,
    reason = "debt: group the parameters into a view struct (ARGUMENT_DEBT in source_budget_tests.rs)"
)]
fn code_card(
    id: impl Into<ElementId>,
    numbers: &[Option<u64>],
    text: &str,
    lang: Option<&str>,
    clamp: usize,
    flat: bool,
    theme: &Arc<HighlightTheme>,
    p: &Palette,
    mono: &SharedString,
    scale: f32,
) -> (AnyElement, usize) {
    let lines = HighlightedLines::new(text, lang, theme);
    let shown = lines.len().min(clamp);
    let numbered = numbers.iter().any(Option::is_some);
    let width = numbers
        .iter()
        .flatten()
        .max()
        .map_or(1, |n| n.to_string().len())
        .max(2);
    // The digits are as wide as the code size makes them.
    let digits = px(width as f32 * 7.5 * scale);
    let rows = (0..shown).map(|ix| {
        h_flex()
            .w_full()
            .items_start()
            .when(numbered, |el| {
                el.child(
                    div()
                        .flex_none()
                        .pl_1()
                        .pr_3()
                        .text_color(p.dim.opacity(0.7))
                        .child(
                            div().w(digits).text_right().child(
                                numbers
                                    .get(ix)
                                    .copied()
                                    .flatten()
                                    .map(|n| n.to_string())
                                    .unwrap_or_default(),
                            ),
                        ),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .pr_3()
                    .text_color(p.text)
                    .child(lines.line(ix)),
            )
            .into_any_element()
    });
    let card = div()
        .id(id)
        .w_full()
        // Flat: sits inside a tool card that already draws the frame and the
        // fill, so it paints nothing of its own (see `card_fill`).
        .when_some(card_fill(p, flat), |el, bg| el.bg(bg))
        .when(!flat, |el| {
            el.rounded(kit::rpx(8.)).border_1().border_color(p.border)
        })
        // Long lines wrap; no horizontal scrolling.
        .overflow_hidden()
        .child(
            v_flex()
                .w_full()
                .when(!flat, |el| el.py_2())
                // Flat: fixed rows so the attached card's scroll height maps to lines.
                .when(flat, |el| {
                    el.py_1p5().line_height(kit::mono_px_at(scale, 18.))
                })
                .when(!numbered, |el| el.pl_3())
                .font_family(mono.clone())
                .text_size(kit::mono_px_at(scale, super::session_view::CODE_PX))
                .children(rows),
        )
        .into_any_element();
    (card, shown)
}

/// Fill of a code card: `p.bg` for a standalone card, none for a flat one,
/// which lies on the attached tool card's own fill (one fill per card, so a
/// translucent palette is not darkened twice).
pub fn card_fill(p: &Palette, flat: bool) -> Option<Hsla> {
    (!flat).then_some(p.bg)
}

/// Read-tool result: headers as dim labels, code as highlighted cards.
/// Code lines of a read result.
pub fn read_line_count(output: &str) -> usize {
    segments(output)
        .iter()
        .map(|s| match s {
            Segment::Code { numbers, .. } => numbers.len(),
            Segment::Meta(_) => 0,
        })
        .sum()
}

/// `flat` renders only the code, borderless, to fill a card attached to the
/// tool header (the tool's own notes like "(File has more lines…)" are dropped).
#[expect(
    clippy::too_many_arguments,
    reason = "debt: group the parameters into a view struct (ARGUMENT_DEBT in source_budget_tests.rs)"
)]
pub fn read_output(
    id: &str,
    output: &str,
    path: Option<&str>,
    max_lines: usize,
    flat: bool,
    theme: &Arc<HighlightTheme>,
    p: &Palette,
    mono: &SharedString,
    scale: f32,
) -> Div {
    let segments = segments(output);
    // A header naming a file sets the language of the code that follows it.
    let mut lang = path.and_then(language_for_path);
    let total: usize = segments
        .iter()
        .map(|s| {
            if let Segment::Code { numbers, .. } = s {
                numbers.len()
            } else {
                0
            }
        })
        .sum();
    let mut budget = max_lines;
    let mut body = v_flex().w_full().when(!flat, |el| el.gap_1p5());
    let pad = |el: Div| if flat { el.px_3().py_1() } else { el.px_1() };
    let mut code_seen = false;
    for (ix, segment) in segments.iter().enumerate() {
        match segment {
            Segment::Meta(text) => {
                if (text.starts_with('/') || (!text.contains(' ') && text.contains('.')))
                    && let Some(l) = language_for_path(text)
                {
                    lang = Some(l);
                }
                if !flat {
                    body = body.child(
                        pad(div())
                            .text_size(kit::mono_px_at(scale, super::session_view::CODE_PX))
                            .font_family(mono.clone())
                            .text_color(p.dim)
                            .truncate()
                            .child(text.clone()),
                    );
                }
            }
            Segment::Code { numbers, text } if budget > 0 => {
                let (card, shown) = code_card(
                    SharedString::from(format!("{id}-{ix}")),
                    numbers,
                    text,
                    lang.as_deref(),
                    budget,
                    flat,
                    theme,
                    p,
                    mono,
                    scale,
                );
                budget -= shown;
                // Flat: separate the code of several files/ranges with a rule.
                let card = if flat && code_seen {
                    div()
                        .w_full()
                        .border_t_1()
                        .border_color(p.border)
                        .child(card)
                        .into_any_element()
                } else {
                    card
                };
                code_seen = true;
                body = body.child(card);
            }
            Segment::Code { .. } => {}
        }
    }
    if total > max_lines && !flat {
        body = body.child(
            pad(div())
                .text_xs()
                .text_color(p.dim)
                .child(format!("… {} more lines", total - max_lines)),
        );
    }
    body
}

#[cfg(test)]
mod tests {
    // Not `super::*`: that pulls in gpui's `test` attribute and shadows `#[test]`.
    use super::{Segment, language_for_path, segments};

    // Marks over, between and across syntax runs, unsorted and overlapping:
    // the background lands on exactly the marked bytes, keeping each run's
    // own style, and a mark outside any run is a background alone.
    #[test]
    fn overlay_marks_runs_in_one_pass() {
        use gpui_kit::{HighlightStyle, Hsla};
        let bg = Hsla::red();
        let style = |w: u16| HighlightStyle {
            font_weight: Some(gpui_kit::FontWeight(f32::from(w))),
            ..HighlightStyle::default()
        };
        let runs = vec![(0..4, style(100)), (6..10, style(200))];
        let marks = [8..12, 2..7, 3..5, 11..11];
        let out = super::overlay(runs, &marks, bg, 12);
        let got: Vec<_> = out
            .iter()
            .map(|(r, s)| {
                (
                    r.clone(),
                    s.font_weight.map(|w| w.0 as u16),
                    s.background_color.is_some(),
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                (0..2, Some(100), false),
                (2..3, Some(100), true),
                (3..4, Some(100), true),
                (4..5, None, true),
                (5..6, None, true),
                (6..7, Some(200), true),
                (7..8, Some(200), false),
                (8..10, Some(200), true),
                (10..11, None, true),
                (11..12, None, true),
            ]
        );
    }

    #[test]
    fn parses_read_tool_and_get_function_output() {
        let read = "<path>/a/b.rs</path>\n<type>file</type>\n<content>\n00010| fn x() {\n00011| }\n\n(File has more lines.)\n</content>";
        let segs = segments(read);
        assert!(
            matches!(&segs[0], Segment::Code { numbers, text } if numbers == &vec![Some(10), Some(11)] && text == "fn x() {\n}")
        );
        assert!(matches!(&segs[1], Segment::Meta(t) if t.starts_with("(File")));

        let getf = "/a/b.rs\n- f [1-2] hash=x\n00001| fn f() {}\n00002|";
        let segs = segments(getf);
        assert_eq!(segs.len(), 3);
        assert!(matches!(&segs[2], Segment::Code { text, .. } if text == "fn f() {}\n"));
    }

    #[test]
    fn rust_gets_theme_colors() {
        use crate::highlight::highlight_code;
        use gpui_kit::component::highlighter::HighlightTheme;
        let code = "fn main() { let x = \"hi\"; }";
        for theme in [
            HighlightTheme::default_dark(),
            HighlightTheme::default_light(),
        ] {
            let spans = highlight_code("rs", code, theme.as_ref());
            let colored: Vec<&str> = spans
                .iter()
                .filter(|(_, s)| s.color.is_some())
                .map(|(r, _)| &code[r.clone()])
                .collect();
            assert!(colored.contains(&"fn"), "{colored:?}");
            assert!(colored.iter().any(|t| t.contains("hi")), "{colored:?}");
        }
    }

    #[test]
    fn languages_from_paths() {
        assert_eq!(language_for_path("/x/src/main.RS").as_deref(), Some("rs"));
        assert_eq!(language_for_path("Makefile").as_deref(), Some("Makefile"));
        assert_eq!(language_for_path(".bashrc").as_deref(), Some(".bashrc"));
    }
}
