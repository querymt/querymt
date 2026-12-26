//! Cards for tool arguments and results, and for `/worktree` replies
//! (`gpui-tool-cards`, design D2 to D8).
//!
//! Rendering only: every shape decision and parse was made once, in the
//! session layer, when the result arrived (`ToolCall::set_output`,
//! `ToolCall::set_input`, `WorktreeReply::decode`). What is drawn here comes
//! from `ToolCall::view()` and `ToolCall::args()`.

use gpui_kit::component::description_list::{DescriptionItem, DescriptionList};
use gpui_kit::component::table::{Table, TableBody, TableCell, TableHead, TableHeader, TableRow};

use super::*;
use crate::session::accept::{AcceptView, Outcome};
use crate::session::ansi::{AnsiColor, AnsiStyle, StyledText};
use crate::session::fit::Fitted;
use crate::session::question::{self, AnswersView, Choice};
use crate::session::result_view::{
    HitKind, OutlineView, PathsView, ResultView, SearchView, ShellView, TextView,
};
use crate::session::worktree_reply::{
    ChangedPath, FollowUp, MergeReply, ResultEntry, ResultReply, Status, SummaryValue, Workspace,
    WorktreeReply, short_sha, tidy_workspace_error,
};
use crate::ui::code::{HighlightedLines, language_for_path, runs_within};
use crate::ui::selectable;

mod worktree_gc;

// ---------------------------------------------------------------- terminal

/// The theme's colour for a terminal colour (design D4): the 16 base colours
/// are semantic palette entries, 256-colour and RGB values are used as given.
pub(super) fn ansi_color(color: AnsiColor, p: &Palette) -> Hsla {
    let rgb = |r: u8, g: u8, b: u8| -> Hsla {
        gpui_kit::Rgba {
            r: f32::from(r) / 255.,
            g: f32::from(g) / 255.,
            b: f32::from(b) / 255.,
            a: 1.,
        }
        .into()
    };
    // Magenta and cyan have no semantic colour: the accent turned to their hue.
    let hue = |h: f32| Hsla { h, ..p.accent };
    match color {
        AnsiColor::Rgb(r, g, b) => rgb(r, g, b),
        AnsiColor::Palette(n) => match n {
            0 | 8 => p.dim,
            1 | 9 => p.danger,
            2 | 10 => p.success,
            3 | 11 => p.warn,
            4 | 12 => p.accent,
            5 | 13 => hue(0.83),
            6 | 14 => hue(0.5),
            7 => p.muted,
            15 => p.text,
            16..=231 => {
                let n = n - 16;
                let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
                rgb(level(n / 36), level(n / 6 % 6), level(n % 6))
            }
            _ => {
                let v = 8 + (n - 232) * 10;
                rgb(v, v, v)
            }
        },
    }
}

fn ansi_highlight(style: &AnsiStyle, p: &Palette) -> HighlightStyle {
    let (mut fg, mut bg) = (style.fg, style.bg);
    if style.inverse {
        std::mem::swap(&mut fg, &mut bg);
    }
    let mut color = fg.map(|c| ansi_color(c, p));
    let mut background = bg.map(|c| ansi_color(c, p));
    if style.inverse {
        color = color.or(Some(p.bg));
        background = background.or(Some(p.text));
    }
    if style.dim {
        color = Some(color.unwrap_or(p.text).opacity(0.6));
    }
    HighlightStyle {
        color,
        background_color: background,
        font_weight: style.bold.then_some(FontWeight::BOLD),
        font_style: style.italic.then_some(FontStyle::Italic),
        underline: style.underline.then(|| UnderlineStyle {
            thickness: px(1.),
            color,
            wavy: false,
        }),
        ..HighlightStyle::default()
    }
}

/// Line `ix` of `text` with its colours and styles.
pub(super) fn ansi_line(text: &StyledText, ix: usize, p: &Palette) -> AnyElement {
    let runs = text
        .line_runs(ix)
        .into_iter()
        .map(|(range, style)| (range, ansi_highlight(&style, p)));
    selectable::styled(text.line(ix).to_string(), runs).into_any_element()
}

/// Line `ix` of `text` cut at byte `at` into the part before it and the part
/// from it, each in its colours and styles: a line whose wrapped rows
/// continue under `at`. `None` when `at` is not inside the line.
fn ansi_line_parts(
    text: &StyledText,
    ix: usize,
    at: usize,
    p: &Palette,
) -> Option<(AnyElement, AnyElement)> {
    let line = text.line(ix);
    if at == 0 || at >= line.len() || !line.is_char_boundary(at) {
        return None;
    }
    let runs = text.line_runs(ix);
    let part = |range: Range<usize>| {
        let styles = runs_within(&runs, range.clone())
            .into_iter()
            .map(|(r, style)| (r, ansi_highlight(&style, p)));
        selectable::styled(line[range].to_string(), styles).into_any_element()
    };
    Some((part(0..at), part(at..line.len())))
}

// ------------------------------------------------------------------ blocks

/// A framed block of text lines in the code face.
fn framed(p: &Palette, rc: &RenderCtx) -> Div {
    code_block(String::new(), p, &rc.mono, rc.mono_scale)
}

/// `lines` of `text` coloured as `lang`, the first `max` of them (all once
/// the rest is shown), with "Show N more lines".
fn highlighted(
    key: &str,
    text: &str,
    lang: Option<&str>,
    max: usize,
    rc: &RenderCtx,
) -> (Div, Option<AnyElement>) {
    let lines = HighlightedLines::new(text.trim_end(), lang, &rc.syntax);
    let cap = line_cap(key, max, rc);
    let body = v_flex()
        .w_full()
        .text_color(rc.p.text)
        .children((0..lines.len().min(cap)).map(|ix| lines.line(ix)));
    (body, more_lines(key, lines.len(), max, rc))
}

/// A table cell with the kit's padding and least width, which are fixed
/// pixels there, in the interface's unit.
fn padded<E: Styled>(cell: E) -> E {
    cell.px(kit::rpx(8.)).py(kit::rpx(4.)).min_w(kit::rpx(100.))
}

/// A description list with one row per `(label, value)`.
fn labelled(rows: Vec<(SharedString, AnyElement)>) -> DescriptionList {
    DescriptionList::horizontal()
        .label_width(rems(7.))
        .children(
            rows.into_iter()
                .map(|(label, value)| DescriptionItem::new(label).value(value)),
        )
}

fn mono_text(text: impl Into<SharedString>, rc: &RenderCtx) -> Div {
    div()
        .min_w_0()
        .font_family(rc.mono.clone())
        .text_size(rc.mono_px(CODE_PX))
        .text_color(rc.p.text)
        .child(selectable::text(text))
}

// ----------------------------------------------------------------- generic

/// Key of the wrap toggle of a generic card: present means its lines do not
/// wrap. They wrap by default, each under its hang.
pub(super) fn nowrap_key(id: &str) -> String {
    format!("nowrap:{id}")
}

/// What a generic card shows of a result: JSON laid out to fit, or text.
enum Shown<'a> {
    Json(&'a Fitted),
    Text(&'a TextView),
}

impl<'a> Shown<'a> {
    /// `None` for a shape that has a card of its own (search hits, paths, an
    /// outline, a patch, the shell's own envelope).
    fn of(call: &'a ToolCall) -> Option<Self> {
        match call.view() {
            ResultView::Json(json) => Some(Shown::Json(&json.layout)),
            ResultView::Shell(shell) => shell.json.as_ref().map(Shown::Json),
            ResultView::Text(text) => Some(Shown::Text(text)),
            _ => None,
        }
    }

    fn line_count(&self) -> usize {
        match self {
            Shown::Json(fitted) => fitted.line_count(),
            Shown::Text(text) => text.styled.line_count(),
        }
    }
}

/// Expanded card of a tool call without a card of its own (MCP and other
/// generic tools), attached to its row like the shell card: the arguments
/// head it after `›`, as a shell card's command after `$`, laid out as JSON;
/// then the result as it came (JSON laid out to fit, text with its tab
/// columns aligned and terminal colours); then the footer with the line
/// count and size, wrap and "Copy result". Wrapped lines continue under
/// their hang. A failed call keeps this order; its lines carry the shell
/// card's stderr gutter.
pub(super) fn tool_card(call: &ToolCall, rc: &RenderCtx) -> Div {
    let body = v_flex().w_full().children(args_heading(call, rc));
    if call.output().trim().is_empty() {
        return body.child(flat_note(
            if call.running() {
                "Running…"
            } else {
                "No output."
            },
            &rc.p,
        ));
    }
    body.child(result_block(call, rc))
}

/// The heading of a generic card: `›`, the input laid out as JSON (cut at
/// the density's argument lines) and "Copy parameters", which copies all of
/// it. `None` without arguments.
fn args_heading(call: &ToolCall, rc: &RenderCtx) -> Option<Div> {
    let fitted = &call.args().fitted;
    if fitted.is_empty() {
        return None;
    }
    let p = &rc.p;
    let id = &call.id;
    let key = format!("{id}:args");
    let max = rc.density.args_lines();
    let lines = HighlightedLines::new(&fitted.text, Some("json"), &rc.syntax);
    let shown = line_cap(&key, max, rc).min(lines.len());
    let copy = call
        .input
        .as_ref()
        .and_then(|input| serde_json::to_string_pretty(input).ok())
        .unwrap_or_default();
    Some(card_heading(
        "›",
        h_flex()
            .items_start()
            .gap_2()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    // Punctuation the theme leaves uncoloured stays quiet.
                    .text_color(p.muted)
                    .debug_selector(|| "tool-args".into())
                    .children((0..shown).map(|ix| {
                        let hang = fitted.hangs.get(ix).copied().unwrap_or(0);
                        hung_line(lines.line_parts(ix, hang), || lines.line(ix))
                    }))
                    .children(args_more(&key, lines.len(), max, rc)),
            )
            .child(
                kit::icon_button(
                    SharedString::from(format!("args-copy-{id}")),
                    IconName::Copy,
                    "Copy parameters",
                )
                .xsmall()
                .debug_selector(|| "tool-args-copy".into())
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                }),
            ),
        p,
        &rc.mono,
        rc.mono_scale,
    ))
}

/// "… N more lines" after arguments cut at `max` lines, as one more line of
/// them; "Show fewer lines" once they are all shown.
fn args_more(key: &str, total: usize, max: usize, rc: &RenderCtx) -> Option<AnyElement> {
    if total <= max {
        return None;
    }
    let more = more_key(key);
    let open = rc.expanded.contains(&more);
    let weak = rc.weak.clone();
    let hidden = total - max;
    Some(
        div()
            .id(SharedString::from(format!("more-{key}")))
            .debug_selector(|| "tool-args-more".into())
            .cursor_pointer()
            .font_weight(FontWeight::NORMAL)
            .text_color(rc.p.dim)
            .hover(|s| s.underline())
            .child(if open {
                "Show fewer lines".to_string()
            } else {
                format!("… {hidden} more {}", plural_lines(hidden))
            })
            .on_click(move |_, _, cx| toggle_expanded(&weak, more.clone(), cx))
            .into_any_element(),
    )
}

/// A line whose wrapped rows continue under its hang: `parts` is the line
/// cut there. Without parts, `whole` (the line as one text).
fn hung_line(
    parts: Option<(AnyElement, AnyElement)>,
    whole: impl FnOnce() -> AnyElement,
) -> AnyElement {
    match parts {
        Some((head, rest)) => h_flex()
            .w_full()
            .items_start()
            .child(div().flex_none().child(head))
            .child(div().flex_1().min_w_0().child(rest))
            .into_any_element(),
        None => whole(),
    }
}

/// The result of a generic card: its lines in a block as tall as the shell
/// card's, "Show N more lines" past the density's limit, then the footer.
fn result_block(call: &ToolCall, rc: &RenderCtx) -> AnyElement {
    let p = &rc.p;
    let id = &call.id;
    let wrapped = !rc.expanded.contains(&nowrap_key(id));
    let max = rc.density.output_lines();
    let shown = Shown::of(call);
    let total = shown
        .as_ref()
        .map_or_else(|| call.output().lines().count(), Shown::line_count);
    let cap = line_cap(id, max, rc).min(total);
    let lines: Vec<AnyElement> = match &shown {
        Some(Shown::Json(fitted)) => {
            let lines = HighlightedLines::new(&fitted.text, Some("json"), &rc.syntax);
            (0..cap)
                .map(|ix| {
                    let hang = fitted.hangs.get(ix).copied().unwrap_or(0);
                    let parts = wrapped.then(|| lines.line_parts(ix, hang)).flatten();
                    hung_line(parts, || lines.line(ix))
                })
                .collect()
        }
        Some(Shown::Text(text)) => (0..cap)
            .map(|ix| {
                let hang = text.hangs.get(ix).copied().unwrap_or(0);
                let parts = wrapped
                    .then(|| ansi_line_parts(&text.styled, ix, hang, p))
                    .flatten();
                hung_line(parts, || ansi_line(&text.styled, ix, p))
            })
            .collect(),
        None => call
            .output()
            .lines()
            .take(cap)
            .map(|line| selectable::text(line.to_owned()).into_any_element())
            .collect(),
    };
    let gutter = call.failed().then(|| p.danger.opacity(0.55));
    let rows = lines.into_iter().map(|line| {
        h_flex()
            .items_stretch()
            .gap_2()
            .child(
                div()
                    .flex_none()
                    .w(kit::rpx(2.))
                    .when_some(gutter, |el, color| {
                        el.bg(color).debug_selector(|| "tool-error-gutter".into())
                    }),
            )
            .child(
                div()
                    .when(wrapped, |el| el.flex_1().min_w_0())
                    .when(!wrapped, |el| el.flex_none().whitespace_nowrap())
                    .child(line),
            )
    });
    let json = matches!(shown, Some(Shown::Json(_)));
    let block = flat_frame(p, &rc.mono, rc.mono_scale)
        .debug_selector(|| "tool-result".into())
        // JSON keeps the frame's muted base, so punctuation the theme leaves
        // uncoloured stays quiet; text reads like a terminal's.
        .when(!json, |el| el.text_color(p.text))
        .children(rows);
    v_flex()
        .w_full()
        .child(scroll_area(
            format!("tool-out-{id}"),
            rc.density.terminal_block_h(),
            if wrapped {
                ScrollbarAxis::Vertical
            } else {
                ScrollbarAxis::Both
            },
            block,
            rc,
        ))
        .children(more_lines(id, total, max, rc))
        .child(card_footer(call, total, wrapped, rc))
        .into_any_element()
}

/// The footer of a generic card, over a rule like the shell card's: the
/// line count and size, wrap, and "Copy result", the result exactly as it
/// came.
fn card_footer(call: &ToolCall, lines: usize, wrapped: bool, rc: &RenderCtx) -> Div {
    let p = &rc.p;
    let id = &call.id;
    let (weak, key) = (rc.weak.clone(), nowrap_key(id));
    let copy = call.output().to_owned();
    h_flex()
        .debug_selector(|| "tool-footer".into())
        .w_full()
        .gap_2()
        .px_3()
        .py_0p5()
        .border_t_1()
        .border_color(p.border)
        .text_xs()
        .text_color(p.dim)
        .child(format!(
            "{lines} {} · {}",
            plural_lines(lines),
            crate::util::human_size(call.output().len() as u64)
        ))
        .child(div().flex_1())
        .child(
            kit::icon_button(
                SharedString::from(format!("tool-wrap-{id}")),
                IconName::TextWrap,
                if wrapped {
                    "Do not wrap lines"
                } else {
                    "Wrap lines"
                },
            )
            .xsmall()
            .selected(wrapped)
            .on_click(move |_, _, cx| toggle_expanded(&weak, key.clone(), cx)),
        )
        .child(
            kit::icon_button(
                SharedString::from(format!("result-copy-{id}")),
                IconName::Copy,
                "Copy result",
            )
            .xsmall()
            .debug_selector(|| "tool-copy".into())
            .on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
            }),
        )
}

/// How many lines a generic call's card shows of its result, for its row.
/// `None` while the call runs or without a result.
pub(super) fn result_meta(call: &ToolCall) -> Option<String> {
    if call.running() || call.output().trim().is_empty() {
        return None;
    }
    let n = Shown::of(call).map_or_else(|| call.output().lines().count(), |s| s.line_count());
    Some(format!("{n} {}", plural_lines(n)))
}

/// The first line of a failed generic call's error, under its collapsed row
/// (where a failed shell call shows its last stderr line).
pub(super) fn error_preview(call: &ToolCall, rc: &RenderCtx) -> Option<AnyElement> {
    if !call.failed() {
        return None;
    }
    let ResultView::Text(text) = call.view() else {
        return None;
    };
    let line = (0..text.styled.line_count())
        .map(|ix| text.styled.line(ix).trim())
        .find(|line| !line.is_empty())?;
    Some(preview_row(&call.id, line.to_owned(), rc))
}

/// One line under a collapsed row, in the error colour.
fn preview_row(id: &str, text: String, rc: &RenderCtx) -> AnyElement {
    let id = id.to_owned();
    div()
        .debug_selector(move || format!("tool-preview-{id}"))
        .pl(kit::rpx(36.))
        .pr_2()
        .truncate()
        .text_xs()
        .font_family(rc.mono.clone())
        .text_color(rc.p.danger.opacity(0.85))
        .child(text)
        .into_any_element()
}

// ------------------------------------------------------------------ search

/// Where `needle` occurs in `text`, as byte ranges; `insensitive` ignores
/// ASCII case, which keeps byte offsets.
pub(super) fn occurrences(text: &str, needle: &str, insensitive: bool) -> Vec<Range<usize>> {
    if needle.is_empty() {
        return Vec::new();
    }
    if !insensitive {
        return text
            .match_indices(needle)
            .map(|(at, found)| at..at + found.len())
            .collect();
    }
    let (hay, needle) = (text.to_ascii_lowercase(), needle.to_ascii_lowercase());
    hay.match_indices(&needle)
        .map(|(at, found)| at..at + found.len())
        .collect()
}

/// A literal search pattern and whether the search ignored case.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct LiteralQuery {
    pub text: String,
    pub insensitive: bool,
}

/// The search pattern of `call` when it is a literal: `fixed_strings` is set,
/// or it holds no regex metacharacter (design D6).
pub(super) fn literal_query(call: &ToolCall) -> Option<LiteralQuery> {
    let input = call.input.as_ref()?;
    let pattern = input
        .get("pattern")
        .or_else(|| input.get("query"))?
        .as_str()?;
    let fixed = input
        .get("fixed_strings")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let insensitive = input
        .get("case_insensitive")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let literal = fixed
        || !pattern.contains([
            '.', '*', '+', '?', '(', ')', '[', ']', '{', '}', '|', '^', '$', '\\',
        ]);
    (literal && !pattern.is_empty()).then(|| LiteralQuery {
        text: pattern.to_owned(),
        insensitive,
    })
}

/// What marks a hit: the literal, or the regex the tool searched with.
pub(super) enum HitMarker {
    Literal(LiteralQuery),
    Regex(regex::Regex),
}

impl HitMarker {
    /// The marker of `call`'s search: its literal (design D6), else its
    /// pattern compiled as the tool did (`case_insensitive`, `word_match`).
    /// `None` without a pattern or when it does not compile here.
    pub(super) fn of(call: &ToolCall) -> Option<Self> {
        if let Some(literal) = literal_query(call) {
            return Some(Self::Literal(literal));
        }
        let input = call.input.as_ref()?;
        let pattern = input.get("pattern")?.as_str().filter(|p| !p.is_empty())?;
        let flag = |name: &str| {
            input
                .get(name)
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
        };
        let source = if flag("word_match") {
            format!(r"\b(?:{pattern})\b")
        } else {
            pattern.to_owned()
        };
        regex::RegexBuilder::new(&source)
            .case_insensitive(flag("case_insensitive"))
            .size_limit(1 << 20)
            .build()
            .ok()
            .map(Self::Regex)
    }

    /// Byte ranges of the matches in `line`; empty matches are skipped.
    pub(super) fn ranges(&self, line: &str) -> Vec<Range<usize>> {
        match self {
            Self::Literal(q) => occurrences(line, &q.text, q.insensitive),
            Self::Regex(re) => re
                .find_iter(line)
                .map(|m| m.range())
                .filter(|r| !r.is_empty())
                .collect(),
        }
    }
}

/// What a search asked for besides what its row shows (the pattern and the
/// searched path): the pattern (or symbols) for "Copy pattern", and the
/// options as words for the footer (include glob, file type, literal, ignore
/// case, word, context lines, `max N`).
pub(super) fn search_options(call: &ToolCall) -> (Option<String>, Vec<String>) {
    let Some(input) = call.input.as_ref() else {
        return (None, Vec::new());
    };
    let s = |key: &str| {
        input
            .get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let query = s("pattern")
        .or_else(|| s("query"))
        .map(str::to_owned)
        .or_else(|| {
            let symbols: Vec<&str> = input
                .get("symbols")?
                .as_array()?
                .iter()
                .filter_map(serde_json::Value::as_str)
                .collect();
            (!symbols.is_empty()).then(|| symbols.join(", "))
        });
    let flag = |key: &str| {
        input
            .get(key)
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
    };
    let count = |key: &str| {
        input
            .get(key)
            .and_then(serde_json::Value::as_u64)
            .filter(|n| *n > 0)
    };
    let mut options: Vec<String> = Vec::new();
    options.extend(s("include").map(str::to_owned));
    options.extend(s("file_type").map(str::to_owned));
    for (key, label) in [
        ("fixed_strings", "literal"),
        ("case_insensitive", "ignore case"),
        ("word_match", "word"),
    ] {
        if flag(key) {
            options.push(label.to_owned());
        }
    }
    let lines = |n: u64| if n == 1 { "line" } else { "lines" };
    match (count("before_context"), count("after_context")) {
        (Some(b), Some(a)) if a == b => options.push(format!("±{a} {}", lines(a))),
        (b, a) => {
            options.extend(b.map(|n| format!("−{n} {}", lines(n))));
            options.extend(a.map(|n| format!("+{n} {}", lines(n))));
        }
    }
    options.extend(count("max_results").map(|max| format!("max {max}")));
    (query, options)
}

/// `file` as the workspace shows it: the tool prints paths under the searched
/// directory, so that directory is put back in front (a searched file is
/// printed from the working directory and left alone).
pub(super) fn hit_path(file: &str, call: &ToolCall, cwd: &str) -> String {
    let root = call
        .input
        .as_ref()
        .and_then(|i| i.get("path"))
        .and_then(serde_json::Value::as_str)
        .map(|r| r.trim().trim_end_matches('/'))
        .filter(|r| !r.is_empty() && *r != ".");
    let joined = match root {
        Some(root)
            if !file.starts_with('/')
                && !root.ends_with(file)
                && !file.starts_with(&format!("{root}/")) =>
        {
            format!("{root}/{file}")
        }
        _ => file.to_owned(),
    };
    workspace_relative(&joined, cwd)
}

/// The whitespace every non-empty line of `texts` starts with, in bytes.
pub(super) fn common_indent(texts: &[&str]) -> usize {
    let mut lines = texts.iter().filter(|t| !t.trim().is_empty());
    let Some(first) = lines.next() else {
        return 0;
    };
    let indent = &first[..first.len() - first.trim_start().len()];
    lines.fold(indent.len(), |n, line| {
        line.bytes()
            .zip(indent.bytes())
            .take(n)
            .take_while(|(a, b)| a == b)
            .count()
    })
}

/// Expanded search card, attached to its row like a shell card: one frame
/// of hits grouped by file (shared indent removed, jumps between line
/// numbers marked), then the tool's summary and the options. No heading: the
/// row already names the pattern and the searched path.
pub(super) fn search_attached(call: &ToolCall, search: &SearchView, rc: &RenderCtx) -> Div {
    let p = &rc.p;
    let marker = HitMarker::of(call);
    let mark_bg = p.warn.opacity(0.3);
    let budget = line_cap(&call.id, rc.density.read_lines(), rc);
    let total: usize = search.files.iter().map(|f| f.hits.len()).sum();
    let mut left = budget;
    let skip = |p: &Palette| {
        div()
            .w_full()
            .pl(rems(0.4))
            .text_color(p.dim.opacity(0.7))
            .child("⋯")
    };
    let mut files = v_flex()
        .w_full()
        .gap_2()
        .debug_selector(|| "search-hits".into());
    for (fi, file) in search.files.iter().enumerate() {
        if left == 0 {
            break;
        }
        let shown = &file.hits[..file.hits.len().min(left)];
        left -= shown.len();
        let texts: Vec<&str> = shown
            .iter()
            .filter(|h| h.kind != HitKind::Gap)
            .map(|h| h.text.as_str())
            .collect();
        // With context the lines are a snippet: keep their relative indent.
        // Matches alone are scattered lines: each loses its own indent.
        let context = shown.iter().any(|h| h.kind != HitKind::Match);
        let indent = common_indent(&texts);
        let dedented: Vec<&str> = texts
            .iter()
            .map(|t| {
                if context {
                    t.get(indent..).unwrap_or("")
                } else {
                    t.trim_start()
                }
            })
            .collect();
        let lines = HighlightedLines::new(
            &dedented.join("\n"),
            language_for_path(&file.path).as_deref(),
            &rc.syntax,
        );
        let digits = shown
            .iter()
            .filter_map(|h| h.line)
            .max()
            .map_or(1, |n| n.to_string().len());
        let mut next = 0;
        let mut previous: Option<u64> = None;
        let mut rows = v_flex().w_full();
        for hit in shown {
            if hit.kind == HitKind::Gap {
                rows = rows.child(skip(p));
                previous = None;
                continue;
            }
            // Line numbers tell the jumps between bare matches.
            if context
                && let (Some(before), Some(line)) = (previous, hit.line)
                && line > before + 1
            {
                rows = rows.child(skip(p));
            }
            previous = hit.line.or(previous);
            let marks = match (&marker, hit.kind == HitKind::Match) {
                (Some(m), true) => m.ranges(lines.line_text(next)),
                _ => Vec::new(),
            };
            let line = lines.line_marked(next, &marks, Some(mark_bg));
            next += 1;
            let matched = hit.kind == HitKind::Match;
            rows = rows.child(
                h_flex()
                    .w_full()
                    .items_start()
                    .gap_3()
                    .child(
                        div()
                            .flex_none()
                            .min_w(rems(0.65 * digits as f32))
                            .text_right()
                            .text_color(if matched { p.muted } else { p.dim })
                            .child(hit.line.map(|n| n.to_string()).unwrap_or_default()),
                    )
                    .when_some(hit.label.clone(), |el, label| {
                        el.child(div().flex_none().text_color(p.dim).child(label))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_color(if matched { p.text } else { p.muted })
                            .when(!matched, |el| el.opacity(0.75))
                            .child(line),
                    ),
            );
        }
        let path = hit_path(&file.path, call, &rc.cwd);
        let (dir, name) = match path.rsplit_once('/') {
            Some((dir, name)) => (format!("{dir}/"), name.to_owned()),
            None => (String::new(), path.clone()),
        };
        let count = file.matches();
        files = files.child(
            v_flex()
                .w_full()
                .gap_0p5()
                .debug_selector(move || format!("search-file-{fi}"))
                .when(fi > 0, |el| {
                    el.pt_2().border_t_1().border_color(p.border.opacity(0.6))
                })
                .child(
                    h_flex()
                        .w_full()
                        .gap_1p5()
                        .child(kit::icon(file_icon(&name, false), 12., p.dim))
                        .child(
                            // The path as one run: the folder quiet, the name bold.
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_color(p.dim)
                                .child(selectable::styled(
                                    format!("{dir}{name}"),
                                    [(
                                        dir.len()..dir.len() + name.len(),
                                        HighlightStyle {
                                            color: Some(p.text.opacity(0.88)),
                                            font_weight: Some(FontWeight::SEMIBOLD),
                                            ..HighlightStyle::default()
                                        },
                                    )],
                                )),
                        )
                        .child(div().flex_none().text_color(p.dim).child(format!(
                            "{count} {}",
                            if count == 1 { "match" } else { "matches" }
                        ))),
                )
                .child(rows),
        );
    }
    let block = if search.files.is_empty() {
        empty_state(IconName::SearchX, "No results found", rc)
    } else {
        flat_frame(p, &rc.mono, rc.mono_scale).child(files)
    };
    let (query, options) = search_options(call);
    let said = search_said(search, &options, rc.developer);
    let summary = div()
        .debug_selector(|| "search-summary".into())
        .truncate()
        .child(said);
    let copy_pattern = query.map(|query| {
        kit::icon_button(
            SharedString::from(format!("search-copy-pattern-{}", call.id)),
            IconName::Search,
            "Copy pattern",
        )
        .xsmall()
        .debug_selector(|| "search-copy-pattern".into())
        .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(query.clone())))
        .into_any_element()
    });
    v_flex()
        .w_full()
        .child(block)
        // The density's limit, expanded or not: `budget` only sets how many
        // hits are drawn, so "Show fewer lines" stays once open.
        .children(more_lines(&call.id, total, rc.density.read_lines(), rc))
        .child(attached_footer(call, summary, copy_pattern, rc))
}

/// The search footer's text: the tool's summary (else the file count),
/// "truncated" for developers only (a cut is not a problem), then the
/// options, joined by ` · `.
pub(super) fn search_said(search: &SearchView, options: &[String], developer: bool) -> String {
    let mut said = search.summary.clone().unwrap_or_else(|| {
        let n = search.files.len();
        format!("{n} {}", if n == 1 { "file" } else { "files" })
    });
    if search.truncated && developer {
        said.push_str(" · truncated");
    }
    for option in options {
        said.push_str(" · ");
        said.push_str(option);
    }
    said
}

/// The body of a result card with nothing in it: a dim icon and a line,
/// centred where the results would be.
fn empty_state(icon: IconName, text: &'static str, rc: &RenderCtx) -> Div {
    let p = &rc.p;
    h_flex()
        .debug_selector(|| "empty-state".into())
        .w_full()
        .justify_center()
        .gap_2()
        .py_4()
        .text_sm()
        .text_color(p.dim)
        .child(kit::icon(icon, 16., p.dim))
        .child(text)
}

/// The last line of an attached result card (search, outline): the summary,
/// any button of the card's own (`extra`), and "Copy result", over a rule
/// like the shell card's footer.
fn attached_footer(
    call: &ToolCall,
    summary: impl IntoElement,
    extra: Option<AnyElement>,
    rc: &RenderCtx,
) -> Div {
    let p = &rc.p;
    let copy = call.output().to_owned();
    h_flex()
        .w_full()
        .gap_2()
        .px_3()
        .py_0p5()
        .border_t_1()
        .border_color(p.border)
        .text_xs()
        .text_color(p.dim)
        .child(div().flex_1().min_w_0().child(summary))
        .children(extra)
        .child(
            kit::icon_button(
                SharedString::from(format!("result-copy-{}", call.id)),
                IconName::Copy,
                "Copy result",
            )
            .xsmall()
            .on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
            }),
        )
}

// ----------------------------------------------------------------- outline

/// Sections shown folded until opened: the least useful when scanning a file.
const FOLDED_SECTIONS: [&str; 2] = ["imports", "tests"];

/// `expanded` key of an outline section: set when it differs from its
/// default (folded or open).
fn outline_section_key(id: &str, section: &str) -> String {
    format!("outline:{id}:{section}")
}

/// Expanded `index` card, attached to its row: the file with its language and
/// length, then the sections, items coloured as code with their line ranges,
/// children under a guide; imports and tests folded until opened.
pub(super) fn outline_attached(call: &ToolCall, outline: &OutlineView, rc: &RenderCtx) -> Div {
    let p = &rc.p;
    let lang = language_for_path(&outline.path)
        .or_else(|| Some(outline.language.clone()).filter(|l| !l.is_empty()));
    let budget = line_cap(&call.id, rc.density.read_lines(), rc);
    let mut left = budget;
    let mut total = 0;
    // Every label coloured on its own (they are fragments that do not parse
    // as one text), cached together. A trailing `{` says nothing in an
    // outline and is dropped.
    let labels: Vec<&str> = outline
        .sections
        .iter()
        .flat_map(|s| &s.entries)
        .map(|e| outline_label(&e.label))
        .collect();
    let lines = HighlightedLines::each_line(&labels, lang.as_deref(), &rc.syntax);
    let mut first = 0;
    let mut sections = v_flex()
        .w_full()
        .gap_1()
        .debug_selector(|| "outline-sections".into());
    for section in &outline.sections {
        let key = outline_section_key(&call.id, &section.name);
        let folded_by_default = FOLDED_SECTIONS.contains(&section.name.as_str());
        let open = folded_by_default == rc.expanded.contains(&key);
        let (weak, toggle) = (rc.weak.clone(), key.clone());
        let name = section.name.clone();
        let header = h_flex()
            .id(SharedString::from(format!(
                "outline-head-{}-{}",
                call.id, section.name
            )))
            .debug_selector(move || format!("outline-section-{name}"))
            .w_full()
            .gap_1()
            .cursor_pointer()
            .text_color(p.dim)
            .hover(|s| s.opacity(0.85))
            .child(kit::icon(
                if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                },
                12.,
                p.dim,
            ))
            .child(
                div()
                    .text_xs()
                    .font_semibold()
                    .child(section.name.to_uppercase()),
            )
            .child(
                div().text_xs().opacity(0.7).child(
                    section
                        .entries
                        .iter()
                        .filter(|e| e.depth == 1)
                        .count()
                        .to_string(),
                ),
            )
            .on_click(move |_, _, cx| toggle_expanded(&weak, toggle.clone(), cx));
        let mut block = v_flex().w_full().child(header);
        let offset = first;
        first += section.entries.len();
        if open {
            total += section.entries.len();
            let shown = &section.entries[..section.entries.len().min(left)];
            left -= shown.len();
            let mut rows = v_flex().w_full().debug_selector({
                let name = section.name.clone();
                move || format!("outline-items-{name}")
            });
            for (ix, entry) in shown.iter().enumerate() {
                let nested = entry.depth > 1;
                let range = if entry.start == entry.end {
                    entry.start.to_string()
                } else {
                    format!("{}–{}", entry.start, entry.end)
                };
                rows = rows.child(
                    h_flex()
                        .w_full()
                        .gap_3()
                        .pl(rems(1.0))
                        .children((1..entry.depth).map(|_| {
                            div()
                                .flex_none()
                                .self_stretch()
                                .w(rems(1.0))
                                .border_l_1()
                                .border_color(p.border)
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_color(p.text)
                                .when(nested, |el| el.opacity(0.8))
                                .child(lines.line(offset + ix)),
                        )
                        .child(div().flex_none().text_color(p.dim).child(range)),
                );
            }
            block = block.child(rows);
        }
        sections = sections.child(block);
    }
    let items = outline.items();
    let summary = div()
        .debug_selector(|| "outline-summary".into())
        .child(outline_summary(call, outline));
    let body: AnyElement = if items == 0 {
        flat_note("No items.", p).into_any_element()
    } else {
        flat_frame(p, &rc.mono, rc.mono_scale)
            .child(sections)
            .into_any_element()
    };
    v_flex()
        .w_full()
        .child(body)
        // The density's limit over the items of the open sections.
        .children(more_lines(&call.id, total, rc.density.read_lines(), rc))
        .child(attached_footer(call, summary, None, rc))
}

/// An outline label as shown: without a trailing `{`.
fn outline_label(label: &str) -> &str {
    label.strip_suffix('{').map_or(label, str::trim_end)
}

/// The outline footer's text: counts, then the language, the file's length
/// and a `max_children_per_item` limit (the row already names the file).
fn outline_summary(call: &ToolCall, outline: &OutlineView) -> String {
    let count =
        |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let mut parts = vec![
        count(outline.sections.len(), "section", "sections"),
        count(outline.items(), "item", "items"),
    ];
    if !outline.language.is_empty() {
        parts.push(outline.language.clone());
    }
    let last = outline.last_line();
    if last > 0 {
        parts.push(format!("{last} lines"));
    }
    if let Some(max) = call
        .input
        .as_ref()
        .and_then(|i| i.get("max_children_per_item"))
        .and_then(serde_json::Value::as_u64)
    {
        parts.push(format!("max {max} children"));
    }
    parts.join(" · ")
}

// ------------------------------------------------------------------- paths

/// The icon of a file by its extension.
pub(super) fn file_icon(path: &str, dir: bool) -> IconName {
    if dir {
        return IconName::Folder;
    }
    match language_for_path(path).as_deref() {
        Some("md" | "txt" | "rst" | "log" | "csv") => IconName::FileText,
        Some("json" | "toml" | "yaml" | "yml" | "lock" | "ini" | "env") => IconName::FileCog,
        Some("png" | "jpg" | "jpeg" | "gif" | "svg" | "webp" | "ico") => IconName::Image,
        _ => IconName::FileCode,
    }
}

/// A folder of a file list and the names under it, relative to the list's
/// base (`dir` empty: the base itself).
#[derive(Debug, PartialEq, Eq)]
pub(super) struct PathGroup {
    pub dir: String,
    /// Name, whether it is a folder, and the path as the tool printed it.
    pub names: Vec<(String, bool, String)>,
}

/// The fixed folder a glob pattern starts with: everything before its first
/// wildcard, up to the last `/` (`src/ui/**/*.rs` → `src/ui/`).
fn pattern_base(pattern: &str) -> &str {
    let fixed = pattern
        .find(['*', '?', '[', '{'])
        .map_or(pattern, |at| &pattern[..at]);
    fixed.rfind('/').map_or("", |at| &fixed[..=at])
}

/// The folder every path is in, with its trailing `/`.
fn common_dir<'a>(paths: impl IntoIterator<Item = &'a str>) -> String {
    let mut paths = paths.into_iter();
    let Some(first) = paths.next() else {
        return String::new();
    };
    let mut common = first.rfind('/').map_or("", |at| &first[..=at]);
    for path in paths {
        while !path.starts_with(common) {
            common = common[..common.len() - 1]
                .rfind('/')
                .map_or("", |at| &common[..=at]);
        }
    }
    common.to_owned()
}

/// A flat file list as a base folder (dropped from every path: the row shows
/// it) and groups by folder, the base's own files first, then each folder by
/// name; names sorted within a group.
pub(super) fn group_paths(paths: &PathsView, pattern: Option<&str>) -> (String, Vec<PathGroup>) {
    let from_pattern = pattern.map(pattern_base).unwrap_or("");
    let base = if !from_pattern.is_empty()
        && paths
            .entries
            .iter()
            .all(|e| e.path.starts_with(from_pattern))
    {
        from_pattern.to_owned()
    } else {
        common_dir(paths.entries.iter().map(|e| e.path.as_str()))
    };
    let mut groups: std::collections::BTreeMap<String, Vec<(String, bool, String)>> =
        std::collections::BTreeMap::new();
    for entry in &paths.entries {
        let rest = &entry.path[base.len()..];
        let (dir, name) = rest.rsplit_once('/').unwrap_or(("", rest));
        groups.entry(dir.to_owned()).or_default().push((
            name.to_owned(),
            entry.dir,
            entry.path.clone(),
        ));
    }
    let groups = groups
        .into_iter()
        .map(|(dir, mut names)| {
            names.sort_by_cached_key(|(name, _, _)| name.to_lowercase());
            PathGroup { dir, names }
        })
        .collect();
    (base, groups)
}

/// `n` with its noun, `one` or `many`.
fn counted_noun(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Expanded file-list card (`glob`, `ls`), attached to its row. A flat list
/// drops the folder the row already shows and groups the rest by folder, the
/// names in columns; an `ls` tree keeps its nesting. The count is in the
/// footer.
pub(super) fn paths_attached(call: &ToolCall, paths: &PathsView, rc: &RenderCtx) -> Div {
    let p = &rc.p;
    let tree = paths.root.is_some();
    // A row of a flat list holds about three names. A tree has no line
    // limit: its folds keep it short.
    let max = rc.density.output_lines() * 3;
    let mut left = line_cap(&call.id, max, rc);
    let total = paths.entries.len();
    let mut list = v_flex()
        .w_full()
        .gap_1()
        .debug_selector(|| "path-list".into());
    let mut folders = 0;
    if tree {
        let rows = visible_tree(paths, |key| {
            rc.expanded.contains(&ls_open_key(&call.id, key))
        });
        for row in rows {
            let entry = &paths.entries[row.ix];
            let chevron: AnyElement = if entry.dir {
                kit::icon(
                    if row.open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    },
                    12.,
                    p.dim,
                )
                .into_any_element()
            } else {
                div().flex_none().w(kit::rpx(12.)).into_any_element()
            };
            let key = row.key.clone();
            list = list.child(
                h_flex()
                    .id(SharedString::from(format!("path-{}-{}", call.id, row.ix)))
                    .debug_selector({
                        let key = row.key.clone();
                        move || format!("ls-{key}")
                    })
                    .gap_1()
                    .pl(rems(1.0 * entry.depth as f32))
                    .child(chevron)
                    .child(kit::icon(file_icon(&entry.path, entry.dir), 13., p.dim))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .pl_0p5()
                            .text_color(if entry.dir { p.muted } else { p.text })
                            // A folder's row opens it on a click: only the
                            // files' names select.
                            .child(if entry.dir {
                                entry.path.clone().into_any_element()
                            } else {
                                selectable::text(entry.path.clone()).into_any_element()
                            }),
                    )
                    .when(entry.dir, |el| {
                        let weak = rc.weak.clone();
                        let toggle = ls_open_key(&call.id, &key);
                        el.cursor_pointer()
                            .hover(|s| s.opacity(0.85))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(p.dim)
                                    .opacity(0.7)
                                    .child(row.children.to_string()),
                            )
                            .on_click(move |_, _, cx| toggle_expanded(&weak, toggle.clone(), cx))
                    }),
            );
        }
        folders = paths.entries.iter().filter(|e| e.dir).count();
    } else {
        let pattern = call
            .input
            .as_ref()
            .and_then(|i| i.get("pattern"))
            .and_then(serde_json::Value::as_str);
        let (_, groups) = group_paths(paths, pattern);
        // One width for every name, so the names line up in columns.
        let widest = groups
            .iter()
            .flat_map(|g| &g.names)
            .map(|(name, _, _)| name.chars().count())
            .max()
            .unwrap_or(0)
            .clamp(8, 40);
        let char_w = f32::from(rc.mono_px(CODE_PX)) * 0.62;
        let cell_w =
            px(char_w * widest as f32 + f32::from(rc.mono_px(13.)) + f32::from(rc.rem) * 1.125);
        let mut ix = 0;
        for group in &groups {
            if left == 0 {
                break;
            }
            let shown = &group.names[..group.names.len().min(left)];
            left -= shown.len();
            let nested = !group.dir.is_empty();
            folders += usize::from(nested);
            let mut names = h_flex()
                .w_full()
                .flex_wrap()
                .when(nested, |el| el.pl(rems(1.25)));
            for (name, dir, path) in shown {
                let tip = hit_path(path, call, &rc.cwd);
                names = names.child(
                    h_flex()
                        .id(SharedString::from(format!("path-{}-{ix}", call.id)))
                        .flex_none()
                        .w(cell_w)
                        .gap_1p5()
                        .pr_2()
                        .child(kit::icon(file_icon(name, *dir), 13., p.dim))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_color(p.text)
                                .child(selectable::text(name.clone())),
                        )
                        .tooltip(move |window, cx| kit::wrap_tip(tip.clone()).build(window, cx)),
                );
                ix += 1;
            }
            let dir = group.dir.clone();
            list = list.child(
                v_flex()
                    .w_full()
                    .debug_selector(move || format!("path-group-{dir}"))
                    .when(nested, |el| {
                        el.child(
                            h_flex()
                                .gap_1p5()
                                .text_color(p.dim)
                                .child(kit::icon(IconName::Folder, 13., p.dim))
                                .child(selectable::text(format!("{}/", group.dir)))
                                .child(
                                    div()
                                        .text_xs()
                                        .opacity(0.7)
                                        .child(group.names.len().to_string()),
                                ),
                        )
                    })
                    .child(names),
            );
        }
    }
    // A tree lists its folders as entries; a flat list's folders are groups.
    let files = if tree { total - folders } else { total };
    let mut parts = vec![counted_noun(files, "file", "files")];
    if folders > 0 {
        parts.push(counted_noun(folders, "folder", "folders"));
    }
    // A tree stops at the tool's entry limit, which says nothing the user can
    // act on; a cut glob list means a narrower pattern would show more.
    // Not a problem either way: said only to developers, in the footer's
    // colour.
    if paths.truncated && !tree && rc.developer {
        parts.push("truncated".into());
    }
    let summary = div()
        .debug_selector(|| "path-summary".into())
        .child(parts.join(" · "));
    let body: AnyElement = if total == 0 {
        empty_state(IconName::FolderSearch, "No files found", rc).into_any_element()
    } else {
        flat_frame(p, &rc.mono, rc.mono_scale)
            .text_size(rc.mono_px(CODE_PX))
            .child(list)
            .into_any_element()
    };
    v_flex()
        .w_full()
        .child(body)
        .children(
            (!tree)
                .then(|| more_lines(&call.id, total, max, rc))
                .flatten(),
        )
        .child(attached_footer(call, summary, None, rc))
}

/// `expanded` key of an opened `ls` folder (folders start folded).
fn ls_open_key(id: &str, folder: &str) -> String {
    format!("ls:{id}:{folder}")
}

/// A row of an `ls` tree left visible by the folds.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct TreeRow {
    /// The entry's index in the listing.
    pub ix: usize,
    /// Its path from the listed folder (`assets/themes`): names repeat across
    /// folders, this does not.
    pub key: String,
    /// Entries directly in it (a folder).
    pub children: usize,
    /// A folder that shows what is in it.
    pub open: bool,
}

/// The rows of an `ls` tree that show, given which folders are `opened` (by
/// key): folders start folded, and everything under a folded one is hidden.
pub(super) fn visible_tree(paths: &PathsView, opened: impl Fn(&str) -> bool) -> Vec<TreeRow> {
    let entries = &paths.entries;
    let mut rows = Vec::new();
    let mut stack: Vec<&str> = Vec::new();
    let mut hide_below: Option<usize> = None;
    for (ix, entry) in entries.iter().enumerate() {
        stack.truncate(entry.depth);
        stack.push(&entry.path);
        if hide_below.is_some_and(|d| entry.depth > d) {
            continue;
        }
        hide_below = None;
        let key = stack.join("/");
        let children = if entry.dir {
            entries[ix + 1..]
                .iter()
                .take_while(|e| e.depth > entry.depth)
                .filter(|e| e.depth == entry.depth + 1)
                .count()
        } else {
            0
        };
        let open = entry.dir && opened(&key);
        if entry.dir && !open {
            hide_below = Some(entry.depth);
        }
        rows.push(TreeRow {
            ix,
            key,
            children,
            open,
        });
    }
    rows
}

// ------------------------------------------------------------------- shell

/// "N earlier lines" over output cut from its start: the lines before the
/// last `max` of `total`. Clicking shows all.
fn earlier_lines(key: &str, total: usize, max: usize, rc: &RenderCtx) -> Option<AnyElement> {
    if total <= max {
        return None;
    }
    let p = &rc.p;
    let more = more_key(key);
    let open = rc.expanded.contains(&more);
    let hover = p.card_hover.opacity(0.55);
    let weak = rc.weak.clone();
    let hidden = total - max;
    Some(
        h_flex()
            .id(SharedString::from(format!("earlier-{key}")))
            .debug_selector(|| "shell-earlier".into())
            .gap_1p5()
            .px_3()
            .py_1()
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .text_xs()
            .text_color(p.dim)
            .child(kit::icon(
                if open {
                    IconName::ChevronsDown
                } else {
                    IconName::ChevronsUp
                },
                12.,
                p.dim,
            ))
            .child(if open {
                "Show fewer lines".to_string()
            } else {
                format!(
                    "{hidden} earlier {}",
                    if hidden == 1 { "line" } else { "lines" }
                )
            })
            .on_click(move |_, _, cx| toggle_expanded(&weak, more.clone(), cx))
            .into_any_element(),
    )
}

/// Key of the wrap toggle of a shell card's output.
pub(super) fn wrap_key(id: &str) -> String {
    format!("wrap:{id}")
}

/// The working directory of a shell call when it is not the session's.
fn other_workdir(call: &ToolCall, cwd: &str) -> Option<String> {
    let dir = call.input.as_ref()?.get("workdir")?.as_str()?.trim();
    if dir.is_empty() {
        return None;
    }
    let relative = workspace_relative(dir, cwd);
    (relative != "." && relative != "./").then_some(relative)
}

/// Body of an expanded shell card (design D5): the command, then the output
/// from its end, then the footer.
pub(super) fn shell_card(call: &ToolCall, shell: &ShellView, rc: &RenderCtx) -> Div {
    let p = &rc.p;
    let body = v_flex().w_full();
    let heading = shell_heading(call, rc);
    let output = if !shell.has_output() {
        flat_note(
            if call.running() {
                "Waiting for output…"
            } else {
                "No output."
            },
            p,
        )
        .into_any_element()
    } else {
        shell_output(call, shell, rc)
    };
    body.children(heading)
        .child(output)
        .children(shell_notes(shell, p))
}

/// The result's notes below the output: a timeout, and the agent's
/// truncation notice with the full output's file or the error saving it.
fn shell_notes(shell: &ShellView, p: &Palette) -> Option<Div> {
    (!shell.notes.is_empty()).then(|| {
        v_flex()
            .debug_selector(|| "shell-notes".into())
            .w_full()
            .gap_1()
            .px_3()
            .py_1p5()
            .text_xs()
            .text_color(p.dim)
            .children(
                shell
                    .notes
                    .iter()
                    .map(|note| div().w_full().child(note.clone())),
            )
    })
}

/// The command heading of an expanded shell card: the full command in shell
/// colours, its working directory when it differs, and "Copy command".
/// Shown with the envelope and without it (an error before the command
/// ran). `None` without a command.
pub(super) fn shell_heading(call: &ToolCall, rc: &RenderCtx) -> Option<Div> {
    let p = &rc.p;
    let id = &call.id;
    let cmd = call.command().unwrap_or_default();
    (!cmd.is_empty()).then(|| {
        let lines = HighlightedLines::new(&cmd, Some("bash"), &rc.syntax);
        let copy = cmd.clone();
        let workdir = other_workdir(call, &rc.cwd);
        card_heading(
            "$",
            h_flex()
                .items_start()
                .gap_2()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .debug_selector(|| "shell-command".into())
                        .children((0..lines.len()).map(|ix| lines.line(ix))),
                )
                .children(workdir.map(|dir| {
                    div()
                        .debug_selector(|| "shell-workdir".into())
                        .flex_none()
                        .child(kit::icon_chip(IconName::Folder, dir, p))
                }))
                .child(
                    kit::icon_button(
                        SharedString::from(format!("shell-cmd-copy-{id}")),
                        IconName::Copy,
                        "Copy command",
                    )
                    .xsmall()
                    .debug_selector(|| "shell-command-copy".into())
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                    }),
                ),
            p,
            &rc.mono,
            rc.mono_scale,
        )
    })
}

fn shell_output(call: &ToolCall, shell: &ShellView, rc: &RenderCtx) -> AnyElement {
    let p = &rc.p;
    let id = &call.id;
    let (out_n, err_n) = (shell.stdout.line_count(), shell.stderr.line_count());
    let total = out_n + err_n;
    let max = rc.density.output_lines();
    let first = total.saturating_sub(line_cap(id, max, rc));
    let wrapped = rc.expanded.contains(&wrap_key(id));
    let gutter = p.danger.opacity(0.55);
    let rows = (first..total).map(|i| {
        let (text, ix, stderr) = if i < out_n {
            (&shell.stdout, i, false)
        } else {
            (&shell.stderr, i - out_n, true)
        };
        h_flex()
            .items_stretch()
            .gap_2()
            .child(div().flex_none().w(kit::rpx(2.)).when(stderr, |el| {
                el.bg(gutter).debug_selector(|| "stderr-gutter".into())
            }))
            .child(
                div()
                    .when(wrapped, |el| el.flex_1().min_w_0())
                    .when(!wrapped, |el| el.flex_none().whitespace_nowrap())
                    .debug_selector(move || {
                        if stderr {
                            "shell-line-stderr".into()
                        } else {
                            "shell-line-stdout".into()
                        }
                    })
                    .child(ansi_line(text, ix, p)),
            )
    });
    let block = flat_frame(p, &rc.mono, rc.mono_scale)
        .text_color(p.text)
        .children(rows);
    let (weak, wrap_id) = (rc.weak.clone(), wrap_key(id));
    let copy = shell.copy_text();
    let footer = h_flex()
        .debug_selector(|| "shell-footer".into())
        .w_full()
        .gap_2()
        .px_3()
        .py_0p5()
        .border_t_1()
        .border_color(p.border)
        .text_xs()
        .text_color(p.dim)
        .child(format!("{out_n} stdout {}", plural_lines(out_n)))
        .child(format!("{err_n} stderr {}", plural_lines(err_n)))
        .child(div().flex_1())
        .child(
            kit::icon_button(
                SharedString::from(format!("shell-wrap-{id}")),
                IconName::TextWrap,
                if wrapped {
                    "Do not wrap lines"
                } else {
                    "Wrap lines"
                },
            )
            .xsmall()
            .selected(wrapped)
            .on_click(move |_, _, cx| toggle_expanded(&weak, wrap_id.clone(), cx)),
        )
        .child(
            kit::icon_button(
                SharedString::from(format!("shell-copy-{id}")),
                IconName::Copy,
                "Copy output",
            )
            .xsmall()
            .debug_selector(|| "shell-copy".into())
            .on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
            }),
        );
    v_flex()
        .w_full()
        .children(earlier_lines(id, total, max, rc))
        .child(scroll_area(
            format!("term-{id}"),
            rc.density.terminal_block_h(),
            if wrapped {
                ScrollbarAxis::Vertical
            } else {
                ScrollbarAxis::Both
            },
            block,
            rc,
        ))
        .child(footer)
        .into_any_element()
}

fn plural_lines(n: usize) -> &'static str {
    if n == 1 { "line" } else { "lines" }
}

/// The last stderr (else stdout) line of a failed shell call, under its
/// collapsed header.
pub(super) fn shell_preview(call: &ToolCall, rc: &RenderCtx) -> Option<AnyElement> {
    let ResultView::Shell(shell) = call.view() else {
        return None;
    };
    let failed = call.failed() || shell.exit.is_some_and(|c| c != 0);
    let preview = shell.preview.clone().filter(|_| failed)?;
    Some(preview_row(&call.id, preview, rc))
}

// ---------------------------------------------------------------- worktree

fn file_row(path: &str, rc: &RenderCtx) -> Div {
    h_flex()
        .gap_1p5()
        .text_size(rc.mono_px(CODE_PX))
        .font_family(rc.mono.clone())
        .child(kit::icon(file_icon(path, false), 13., rc.p.dim))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_color(rc.p.text)
                .child(selectable::text(path.to_owned())),
        )
}

fn file_list(title: &'static str, files: &[String], rc: &RenderCtx) -> Option<Div> {
    if files.is_empty() {
        return None;
    }
    Some(
        v_flex()
            .debug_selector(move || format!("worktree-{}", title.to_lowercase()))
            .gap_0p5()
            .child(
                div()
                    .text_xs()
                    .font_semibold()
                    .text_color(rc.p.dim)
                    .child(format!("{title} ({})", files.len())),
            )
            .children(files.iter().map(|f| file_row(f, rc))),
    )
}

fn changed_paths(paths: &[ChangedPath], rc: &RenderCtx) -> Option<Div> {
    if paths.is_empty() {
        return None;
    }
    Some(
        v_flex()
            .debug_selector(|| "changed-paths".into())
            .gap_0p5()
            .children(paths.iter().map(|c| change_row(c, rc))),
    )
}

/// A changed file as source control panels list it: its icon, the folder
/// dim (cut first when the row is narrow) and the name bright, then the
/// change as a letter in its colour (`A`, `M`, `D`).
fn change_row(c: &ChangedPath, rc: &RenderCtx) -> Div {
    let p = &rc.p;
    let (dir, name) = kit::split_path(&c.path);
    let (mark, tone) = kit::change_mark(&c.kind, p);
    h_flex()
        .gap_1p5()
        .text_size(rc.mono_px(CODE_PX))
        .font_family(rc.mono.clone())
        .child(kit::icon(file_icon(&c.path, false), 13., p.dim))
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .when(!dir.is_empty(), |el| {
                    el.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(p.dim)
                            .child(selectable::text(dir.to_owned())),
                    )
                })
                .child(
                    div()
                        .flex_none()
                        .text_color(p.text)
                        .child(selectable::text(name.to_owned())),
                ),
        )
        .child(
            div()
                .flex_none()
                .w(rc.mono_px(CODE_PX))
                .font_semibold()
                .text_color(tone)
                .child(mark),
        )
}

fn warnings(key: &str, warnings: &[String], rc: &RenderCtx) -> Vec<AnyElement> {
    warnings
        .iter()
        .enumerate()
        .map(|(ix, w)| note(format!("{key}:warn{ix}"), None, w.clone(), rc))
        .collect()
}

/// A warning inside a card, quiet so the result stays readable: a small
/// triangle, the headline in the warning colour and the detail dim, on one
/// line until clicked open (`toggle` in `expanded`; it must name the row, so
/// the row's signature sees it).
fn note(toggle: String, head: Option<&str>, detail: String, rc: &RenderCtx) -> AnyElement {
    let mark = (IconName::TriangleAlert, rc.p.warn);
    note_line(toggle, mark, head, detail, rc)
}

/// A [`note`] that asks for nothing, such as the caveat of a report: the
/// same line with a dim info icon.
fn neutral_note(toggle: String, detail: String, rc: &RenderCtx) -> AnyElement {
    let mark = (IconName::Info, rc.p.dim);
    note_line(toggle, mark, None, detail, rc)
}

fn note_line(
    toggle: String,
    (icon, tone): (IconName, Hsla),
    head: Option<&str>,
    detail: String,
    rc: &RenderCtx,
) -> AnyElement {
    let p = &rc.p;
    let open = rc.expanded.contains(&toggle);
    let head = head.map(|h| format!("{h} ")).unwrap_or_default();
    let text = format!("{head}{detail}");
    let styles = (!head.is_empty()).then(|| {
        (
            0..head.len(),
            HighlightStyle {
                color: Some(p.warn),
                ..Default::default()
            },
        )
    });
    // The copy button flashes a check, keyed off the note (and so the row).
    let copy_key = format!("{toggle}#copy");
    let copied = rc.copied.as_deref() == Some(copy_key.as_str());
    let group = SharedString::from(format!("note-group-{toggle}"));
    let (weak, copy_weak, copy_text) = (rc.weak.clone(), rc.weak.clone(), text.clone());
    h_flex()
        .group(group.clone())
        .debug_selector(|| "card-note".into())
        .w_full()
        .items_start()
        .gap_1()
        .text_xs()
        .text_color(p.muted)
        .child(
            h_flex()
                .id(SharedString::from(format!("note-{toggle}")))
                .flex_1()
                .min_w_0()
                .items_start()
                .gap_1p5()
                .cursor_pointer()
                .child(
                    div()
                        .flex_none()
                        .pt(kit::rpx(2.))
                        .child(kit::icon(icon, 12., tone)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .when(!open, |el| el.truncate())
                        .child(gpui_kit::StyledText::new(text).with_highlights(styles)),
                )
                .child(div().flex_none().pt(kit::rpx(2.)).child(kit::icon(
                    if open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    },
                    12.,
                    p.dim,
                )))
                .on_click(move |_, _, cx| toggle_expanded(&weak, toggle.clone(), cx)),
        )
        .child(
            div()
                .flex_none()
                .invisible()
                .group_hover(group, |s| s.visible())
                .when(copied, |el| el.visible())
                .child(
                    kit::icon_button(
                        SharedString::from(format!("note-copy-{copy_key}")),
                        if copied {
                            IconName::Check
                        } else {
                            IconName::Copy
                        },
                        if copied { "Copied" } else { "Copy message" },
                    )
                    .xsmall()
                    .debug_selector(|| "card-note-copy".into())
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
                        let key = copy_key.clone();
                        let _ = copy_weak.update(cx, |this, cx| this.flash_copied(key, cx));
                    }),
                ),
        )
        .into_any_element()
}

fn entry_card(entry: &ResultEntry, rc: &RenderCtx) -> Div {
    let p = &rc.p;
    v_flex()
        .gap_1()
        .child(
            h_flex()
                .gap_2()
                .text_xs()
                // The baseline shows also without a result commit.
                .when_some(entry.baseline.as_deref(), |el, sha| {
                    el.child(div().text_color(p.dim).child("baseline")).child(
                        mono_text(short_sha(sha), rc).debug_selector(|| "worktree-baseline".into()),
                    )
                })
                .child(match &entry.commit {
                    Some(sha) => h_flex()
                        .gap_2()
                        .when(entry.baseline.is_some(), |el| {
                            el.child(div().text_color(p.dim).child("result"))
                        })
                        .child(mono_text(short_sha(sha), rc))
                        .into_any_element(),
                    None => div()
                        .text_color(p.dim)
                        .child("no result commit")
                        .into_any_element(),
                })
                .child(div().text_color(p.dim).child(entry.captured_at.clone())),
        )
        .children(changed_paths(&entry.changed_paths, rc))
}

fn short_owner(id: &str) -> String {
    id.chars().take(8).collect()
}

fn workspaces_table(all: &[Workspace], rc: &RenderCtx) -> AnyElement {
    let rows = all.iter().map(|w| {
        let owner = w.owner_session_id.clone();
        TableRow::new()
            .child(padded(TableCell::new()).child(mono_text(w.branch.clone(), rc)))
            .child(padded(TableCell::new()).child(selectable::text(w.lifecycle.clone())))
            .child(padded(TableCell::new()).child(selectable::text(w.project.clone())))
            .child(padded(TableCell::new()).child(match owner {
                Some(id) => {
                    let tip = id.clone();
                    div()
                        .id(SharedString::from(format!("wt-owner-{}", w.id)))
                        .tooltip(move |window, cx| kit::wrap_tip(tip.clone()).build(window, cx))
                        .child(mono_text(short_owner(&id), rc))
                        .into_any_element()
                }
                None => div().text_color(rc.p.dim).child("none").into_any_element(),
            }))
    });
    div()
        .debug_selector(|| "worktree-table".into())
        .w_full()
        .child(
            Table::new()
                .child(
                    TableHeader::new().child(
                        TableRow::new()
                            .child(padded(TableHead::new()).child("Branch"))
                            .child(padded(TableHead::new()).child("Lifecycle"))
                            .child(padded(TableHead::new()).child("Project"))
                            .child(padded(TableHead::new()).child("Owner")),
                    ),
                )
                .child(TableBody::new().children(rows)),
        )
        .into_any_element()
}

fn status_card(s: &Status, rc: &RenderCtx) -> AnyElement {
    let p = &rc.p;
    let badge = |text: &'static str, tone: Hsla| kit::tone_chip(text, tone);
    v_flex()
        .debug_selector(|| "worktree-status".into())
        .gap_2()
        .child(
            h_flex()
                .gap_2()
                .flex_wrap()
                .child(mono_text(s.workspace.branch.clone(), rc).font_semibold())
                .child(kit::chip(s.workspace.lifecycle.clone(), p))
                .child(if s.dirty {
                    badge("dirty", p.warn)
                } else {
                    badge("clean", p.success)
                })
                .child(if s.registered {
                    badge("registered", p.muted)
                } else {
                    badge("not registered", p.warn)
                })
                .when(!s.checkout_exists, |el| {
                    el.child(badge("checkout missing", p.danger))
                }),
        )
        .child(
            h_flex()
                .gap_2()
                .text_xs()
                .text_color(p.dim)
                .child(kit::icon(IconName::GitBranch, 12., p.dim))
                .child(match &s.branch_head {
                    Some(head) => mono_text(short_sha(head), rc).into_any_element(),
                    None => div().child("no head").into_any_element(),
                })
                .child(format!(
                    "{} unique {}",
                    s.unique_commits,
                    if s.unique_commits == 1 {
                        "commit"
                    } else {
                        "commits"
                    }
                )),
        )
        .when(!s.workspace.checkout_path.is_empty(), |el| {
            el.child(
                div()
                    .text_xs()
                    .text_color(p.dim)
                    .child(mono_text(s.workspace.checkout_path.clone(), rc)),
            )
        })
        .children(file_list("Uncommitted", &s.uncommitted, rc))
        .children(file_list("Untracked", &s.untracked, rc))
        .into_any_element()
}

fn results_card(key: &str, r: &ResultReply, rc: &RenderCtx) -> AnyElement {
    v_flex()
        .debug_selector(|| "worktree-result".into())
        .gap_2()
        .children(warnings(key, &r.warnings, rc))
        .child(mono_text(r.branch.clone(), rc).font_semibold())
        .children(r.results.iter().map(|e| entry_card(e, rc)))
        .into_any_element()
}

fn merge_card(key: &str, m: &MergeReply, rc: &RenderCtx) -> AnyElement {
    let p = &rc.p;
    let merged = m.outcome == "merged";
    let outcome = h_flex()
        .flex_1()
        .min_w_0()
        .flex_wrap()
        .gap_2()
        .text_xs()
        .child(outcome_icon(
            if merged {
                IconName::GitCommitHorizontal
            } else {
                IconName::CircleCheck
            },
            if merged { p.success } else { p.dim },
        ))
        .when(!merged, |el| {
            el.child(div().text_color(p.dim).child(m.outcome.replace('_', " ")))
        })
        .when_some(m.commit.clone(), |el, sha| {
            el.child(mono_text(short_sha(&sha), rc))
        })
        .when_some(m.branch.clone(), |el, b| {
            el.child(div().text_color(p.dim).child("into"))
                .child(mono_text(b, rc))
        })
        .child(div().text_color(p.dim).child(m.workspace_branch.clone()));
    v_flex()
        .debug_selector(|| "worktree-merge".into())
        .gap_2()
        .child(
            h_flex()
                .items_start()
                .gap_3()
                .child(outcome)
                .children(m.follow_up.as_ref().and_then(|f| follow_up_status(f, rc))),
        )
        .children(
            m.follow_up
                .as_ref()
                .and_then(|f| follow_up_note(key, f, rc)),
        )
        .children(warnings(key, &m.warnings, rc))
        .children(m.collection.as_ref().map(|line| {
            div()
                .debug_selector(|| "worktree-collection".into())
                .text_xs()
                .text_color(p.dim)
                .child(selectable::text(line.clone()))
        }))
        .child(entry_card(&m.result, rc))
        .children(changed_paths(&m.changed_paths, rc).filter(|_| m.result.changed_paths.is_empty()))
        .into_any_element()
}

/// The icon that opens an outcome line, where a chip said it before.
fn outcome_icon(icon: IconName, tone: Hsla) -> Div {
    div()
        .flex_none()
        .pt(kit::rpx(1.))
        .child(kit::icon(icon, 13., tone))
}

/// What became of the worktree after a merge or an acceptance, at the end
/// of its outcome line: each step taken as a dim icon and word, a step that
/// failed in the warning colour. `None` when nothing was done.
fn follow_up_status(f: &FollowUp, rc: &RenderCtx) -> Option<Div> {
    let p = &rc.p;
    let failed = f.error.is_some();
    if !f.archived && !f.removed && !failed {
        return None;
    }
    let step = |icon: IconName, word: &'static str, tone: Hsla| {
        h_flex()
            .gap_1()
            .text_color(tone)
            .child(kit::icon(icon, 12., tone))
            .child(word)
    };
    Some(
        h_flex()
            .debug_selector(|| "worktree-follow-up".into())
            .flex_none()
            .gap_3()
            .text_xs()
            .text_color(p.dim)
            .child("worktree")
            .when(f.archived, |el| {
                el.child(step(IconName::Archive, "archived", p.dim))
            })
            .when(f.removed, |el| {
                el.child(step(IconName::Trash, "removed", p.dim))
            })
            .when(failed && f.archived && !f.removed, |el| {
                el.child(step(IconName::TriangleAlert, "not removed", p.warn))
            })
            .when(failed && !f.archived, |el| {
                el.child(step(IconName::TriangleAlert, "kept", p.warn))
            }),
    )
}

/// Why a step after the merge failed, as a [`note`] under the outcome.
fn follow_up_note(key: &str, f: &FollowUp, rc: &RenderCtx) -> Option<AnyElement> {
    let err = f.error.as_deref()?;
    let head = if f.archived && !f.removed {
        "Not removed:"
    } else {
        "Worktree kept:"
    };
    Some(note(
        format!("{key}:follow-up"),
        Some(head),
        tidy_workspace_error(err),
        rc,
    ))
}

fn summary_card(rows: &[crate::session::worktree_reply::SummaryRow], rc: &RenderCtx) -> AnyElement {
    div()
        .debug_selector(|| "worktree-summary".into())
        .child(labelled(
            rows.iter()
                .map(|row| {
                    let value = match &row.value {
                        SummaryValue::Text(t) => div()
                            .text_size(rc.mono_px(CODE_PX))
                            .text_color(rc.p.text)
                            .child(selectable::text(t.clone()))
                            .into_any_element(),
                        SummaryValue::Code(t) => mono_text(t.clone(), rc).into_any_element(),
                        SummaryValue::List(items) => v_flex()
                            .children(items.iter().map(|i| mono_text(i.clone(), rc)))
                            .into_any_element(),
                    };
                    (SharedString::from(row.label.clone()), value)
                })
                .collect(),
        ))
        .into_any_element()
}

// ------------------------------------------------------------------ accept

/// Files of an acceptance listed before "N more files".
const ACCEPT_FILES: usize = 8;

/// Expanded card of `accept_delegation_result`: the outcome (the new commit
/// on its branch, or why nothing was integrated), what became of the
/// delegate's worktree, the files the commit changed (or the ones that
/// blocked it), then a footer with their counts and "Copy result". The
/// arguments are not repeated: the row names the delegation and the result.
pub(super) fn accept_card(call: &ToolCall, view: &AcceptView, rc: &RenderCtx) -> Div {
    let p = &rc.p;
    let key = call.id.as_str();
    let dim = |text: &'static str| div().text_color(p.dim).child(text);
    let said = |text: &'static str, tone: Hsla| div().text_color(tone).child(text);
    let head = h_flex()
        .debug_selector(|| "accept-outcome".into())
        .flex_1()
        .min_w_0()
        .flex_wrap()
        .gap_2()
        .text_xs();
    let head = match &view.outcome {
        Outcome::Integrated {
            commit,
            branch,
            parent,
        } => head
            .child(outcome_icon(IconName::GitCommitHorizontal, p.success))
            .child(mono_text(short_sha(commit), rc))
            .child(dim("on"))
            .child(mono_text(branch.clone(), rc))
            .child(dim("parent"))
            .child(mono_text(short_sha(parent), rc).text_color(p.muted)),
        Outcome::AlreadyIntegrated { commit } => head
            .child(outcome_icon(IconName::CircleCheck, p.dim))
            .child(dim("already integrated as"))
            .child(mono_text(short_sha(commit), rc)),
        Outcome::NoChanges => head
            .child(outcome_icon(IconName::CircleDashed, p.running))
            .child(said("Nothing to accept", p.running))
            .child(dim(
                "The branch already has this change, or the delegate changed nothing.",
            )),
        Outcome::Conflicted { .. } => head
            .child(outcome_icon(IconName::TriangleAlert, p.running))
            .child(said("Conflict", p.running))
            .child(dim(
                "Earlier integrated work overlaps these files; nothing changed.",
            )),
        Outcome::Refused { code, message, .. } => head
            .child(outcome_icon(IconName::TriangleAlert, p.running))
            .child(said("Refused", p.running))
            .child(mono_text(code.clone(), rc).text_color(p.dim))
            .child(
                div()
                    .min_w_0()
                    .text_color(p.text)
                    .child(selectable::text(message.clone())),
            ),
    };
    // The worktree's fate ends the outcome line; a failed step's reason
    // follows it as a note.
    let head = h_flex()
        .w_full()
        .items_start()
        .gap_3()
        .child(head)
        .children(view.worktree.as_ref().and_then(|f| follow_up_status(f, rc)));
    let blocked: &[String] = match &view.outcome {
        Outcome::Conflicted { paths } | Outcome::Refused { paths, .. } => paths,
        _ => &[],
    };
    let cap = line_cap(key, ACCEPT_FILES, rc);
    let changed = &view.changed[..view.changed.len().min(cap)];
    let blocked_shown = &blocked[..blocked.len().min(cap)];
    let total = view.changed.len().max(blocked.len());
    v_flex()
        .w_full()
        .child(
            v_flex()
                .debug_selector(|| "accept-card".into())
                .gap_2()
                .px_3()
                .py_2()
                .child(head)
                .children(
                    view.worktree
                        .as_ref()
                        .and_then(|f| follow_up_note(key, f, rc)),
                )
                .children(changed_paths(changed, rc))
                .when(!blocked_shown.is_empty(), |el| {
                    el.child(
                        v_flex()
                            .gap_0p5()
                            .children(blocked_shown.iter().map(|path| file_row(path, rc))),
                    )
                })
                .children(more_files(key, total, ACCEPT_FILES, "file", rc)),
        )
        .child(accept_footer(call, view, rc))
}

/// "… N more files" after a list cut at `max`; "Show fewer files" once it
/// is all shown. `noun` is the singular ("file", "worktree").
fn more_files(
    key: &str,
    total: usize,
    max: usize,
    noun: &str,
    rc: &RenderCtx,
) -> Option<AnyElement> {
    if total <= max {
        return None;
    }
    let more = more_key(key);
    let open = rc.expanded.contains(&more);
    let weak = rc.weak.clone();
    let hidden = total - max;
    Some(
        div()
            .id(SharedString::from(format!("more-{key}")))
            .debug_selector(|| "accept-more".into())
            .cursor_pointer()
            .text_xs()
            .text_color(rc.p.dim)
            .hover(|s| s.underline())
            .child(if open {
                format!("Show fewer {noun}s")
            } else {
                format!(
                    "… {hidden} more {noun}{}",
                    if hidden == 1 { "" } else { "s" }
                )
            })
            .on_click(move |_, _, cx| toggle_expanded(&weak, more.clone(), cx))
            .into_any_element(),
    )
}

/// The footer of an acceptance: how many files and how they changed, and
/// "Copy result" (the text as the agent wrote it).
fn accept_footer(call: &ToolCall, view: &AcceptView, rc: &RenderCtx) -> Div {
    let p = &rc.p;
    let count = |kind: &str| view.changed.iter().filter(|c| c.kind == kind).count();
    let n = view.changed.len();
    let mut parts = vec![format!("{n} {}", if n == 1 { "file" } else { "files" })];
    for kind in ["added", "modified", "deleted"] {
        let k = count(kind);
        if k > 0 {
            parts.push(format!("{k} {kind}"));
        }
    }
    let copy = call.output().to_owned();
    h_flex()
        .debug_selector(|| "accept-footer".into())
        .w_full()
        .gap_2()
        .px_3()
        .py_0p5()
        .border_t_1()
        .border_color(p.border)
        .text_xs()
        .text_color(p.dim)
        .when(n > 0, |el| el.child(parts.join(" · ")))
        .child(div().flex_1())
        .child(
            kit::icon_button(
                SharedString::from(format!("result-copy-{}", call.id)),
                IconName::Copy,
                "Copy result",
            )
            .xsmall()
            .on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
            }),
        )
}

/// Under the collapsed row of an acceptance that integrated nothing: why
/// (the overlapping files, the refusal).
pub(super) fn accept_preview(call: &ToolCall, rc: &RenderCtx) -> Option<AnyElement> {
    let ResultView::Accept(view) = call.view() else {
        return None;
    };
    Some(preview_row(&call.id, view.reason()?, rc))
}

// ---------------------------------------------------------------- question

/// Expanded card of a `question` call, like the Inbox's submitted card: for
/// each question its header and text, then only the chosen answers as
/// checked rows with their descriptions (a typed answer quoted and marked
/// "typed"); "Show all options" adds the others, dimmed. Declined, cancelled
/// or still waiting, the questions show without answers and the footer says
/// so.
pub(super) fn question_card(call: &ToolCall, rc: &RenderCtx) -> Div {
    let p = &rc.p;
    let questions = &call.args().questions;
    let answers = match call.view() {
        ResultView::Answers(view) => Some(view),
        _ => None,
    };
    let per = answers.map_or_else(
        || vec![Vec::new(); questions.len()],
        |a| a.per_question(questions),
    );
    let body = v_flex()
        .debug_selector(|| "question-card".into())
        .gap_4()
        .px_3()
        .py_2()
        .children(questions.iter().enumerate().map(|(ix, q)| {
            let picked = &per[ix];
            let all_key = format!("{}:q{ix}:all", call.id);
            let all = rc.expanded.contains(&all_key);
            let others: Vec<&Choice> = q
                .options
                .iter()
                .filter(|o| !picked.contains(&o.label))
                .collect();
            let chosen = picked.iter().map(|answer| {
                let typed = question::is_typed(q, answer);
                let description = q
                    .options
                    .iter()
                    .find(|o| &o.label == answer)
                    .and_then(|o| o.description.clone());
                answer_row(
                    q.multiple,
                    true,
                    if typed {
                        format!("\u{201c}{answer}\u{201d}")
                    } else {
                        answer.clone()
                    },
                    description,
                    typed,
                    rc,
                )
            });
            let weak = rc.weak.clone();
            let toggle = (!picked.is_empty() && !others.is_empty()).then(|| {
                div()
                    .id(SharedString::from(format!("q-all-{all_key}")))
                    .debug_selector(|| "question-all".into())
                    .pl(kit::rpx(2.))
                    .cursor_pointer()
                    .text_xs()
                    .text_color(p.dim)
                    .hover(|s| s.underline())
                    .child(if all {
                        "Hide other options".to_owned()
                    } else {
                        format!("Show other options ({})", others.len())
                    })
                    .on_click(move |_, _, cx| toggle_expanded(&weak, all_key.clone(), cx))
            });
            // Without answers (declined, cancelled, waiting) every option
            // shows, none checked.
            let unpicked = (picked.is_empty() || all).then(|| {
                others
                    .iter()
                    .map(|o| {
                        answer_row(
                            q.multiple,
                            false,
                            o.label.clone(),
                            o.description.clone(),
                            false,
                            rc,
                        )
                    })
                    .collect::<Vec<_>>()
            });
            v_flex()
                .gap_1()
                .debug_selector(move || format!("question-{ix}"))
                .when(!q.header.is_empty(), |el| {
                    el.child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(p.dim)
                            .child(q.header.to_uppercase()),
                    )
                })
                .child(
                    div()
                        .text_sm()
                        .text_color(p.text)
                        .child(selectable::text(q.text.clone())),
                )
                .child(
                    v_flex()
                        .pt_1()
                        .gap_0p5()
                        .children(chosen)
                        .children(unpicked.into_iter().flatten())
                        .children(toggle),
                )
        }));
    let n = questions.len();
    let mut said = format!("{n} {}", if n == 1 { "question" } else { "questions" });
    match answers {
        _ if call.running() => said.push_str(" · waiting for your answer"),
        Some(AnswersView::Declined) => said.push_str(" · declined"),
        Some(AnswersView::Cancelled) => said.push_str(" · cancelled"),
        _ => {}
    }
    let summary = div()
        .debug_selector(|| "question-summary".into())
        .child(said);
    v_flex()
        .w_full()
        .child(body)
        .child(attached_footer(call, summary, None, rc))
}

/// One option of an answered question: a radio (single choice) or checkbox,
/// filled when chosen, the label and its description dim under it. An
/// option not chosen is dimmed as a whole; a typed answer is marked.
fn answer_row(
    multi: bool,
    chosen: bool,
    label: String,
    description: Option<String>,
    typed: bool,
    rc: &RenderCtx,
) -> Div {
    let p = &rc.p;
    let tone = if chosen { p.accent } else { p.border_strong };
    let indicator = div()
        .flex_none()
        .mt(kit::rpx(2.))
        .size(kit::rpx(14.))
        .flex()
        .items_center()
        .justify_center()
        .border_1()
        .border_color(tone)
        .map(|el| {
            if multi {
                el.rounded(kit::rpx(4.)).when(chosen, |el| {
                    el.bg(p.accent)
                        .child(kit::icon(IconName::Check, 10., white()))
                })
            } else {
                el.rounded_full().when(chosen, |el| {
                    el.child(div().size(kit::rpx(6.)).rounded_full().bg(p.accent))
                })
            }
        });
    h_flex()
        .debug_selector(move || {
            if chosen {
                "question-answer".into()
            } else {
                "question-option".into()
            }
        })
        .w_full()
        .min_w_0()
        .items_start()
        .gap_2()
        .px_1()
        .py(kit::rpx(3.))
        .when(!chosen, |el| el.opacity(0.6))
        .child(indicator)
        .child(
            v_flex()
                .min_w_0()
                .gap(kit::rpx(1.))
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(if chosen {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(p.text)
                                .child(selectable::text(label)),
                        )
                        .when(typed, |el| {
                            el.child(div().text_xs().text_color(p.dim).child("typed"))
                        }),
                )
                .when_some(description, |el, d| {
                    el.child(div().text_xs().text_color(p.dim).child(selectable::text(d)))
                }),
        )
}

/// The reply of a command as a card; `output` is its indented text (the
/// fallback and what Copy copies).
pub(super) fn reply_card(
    key: &str,
    reply: &WorktreeReply,
    output: &str,
    rc: &RenderCtx,
) -> AnyElement {
    let p = &rc.p;
    let frame = |body: AnyElement| {
        div()
            .w_full()
            .debug_selector(|| "command-output".into())
            .px_3()
            .py_2()
            .rounded(kit::rpx(8.))
            .border_1()
            .border_color(p.border)
            .child(body)
            .into_any_element()
    };
    match reply {
        WorktreeReply::List(all) if all.is_empty() => frame(
            div()
                .text_xs()
                .text_color(p.dim)
                .child("No worktrees")
                .into_any_element(),
        ),
        WorktreeReply::List(all) => frame(workspaces_table(all, rc)),
        WorktreeReply::Status(s) => frame(status_card(s, rc)),
        WorktreeReply::Result(r) | WorktreeReply::Publish(r) => frame(results_card(key, r, rc)),
        WorktreeReply::Merge(m) => frame(merge_card(key, m, rc)),
        WorktreeReply::Summary(rows) => frame(summary_card(rows, rc)),
        WorktreeReply::Gc(gc) => frame(worktree_gc::gc_card(key, gc, rc)),
        WorktreeReply::Json(_) => {
            let (body, more) =
                highlighted(key, output, Some("json"), rc.density.output_lines(), rc);
            v_flex()
                .w_full()
                .child(
                    framed(p, rc)
                        .debug_selector(|| "command-output".into())
                        .child(body),
                )
                .children(more.map(|m| div().debug_selector(|| "command-more".into()).child(m)))
                .into_any_element()
        }
    }
}
