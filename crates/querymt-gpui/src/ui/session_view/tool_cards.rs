//! Cards for tool arguments and results, and for `/worktree` replies
//! (`gpui-tool-cards`, design D2 to D8).
//!
//! Rendering only: every shape decision and parse was made once, in the
//! session layer, when the result arrived (`ToolCall::set_output`,
//! `ToolCall::set_input`, `WorktreeReply::decode`). What is drawn here comes
//! from `ToolCall::view()` and `ToolCall::args()`.

use gpui_kit::component::alert::Alert;
use gpui_kit::component::description_list::{DescriptionItem, DescriptionList};
use gpui_kit::component::list::ListItem;
use gpui_kit::component::table::{Table, TableBody, TableCell, TableHead, TableHeader, TableRow};
use gpui_kit::component::tree::{TreeItem, TreeState, tree};

use super::*;
use crate::session::ansi::{AnsiColor, AnsiStyle, StyledText};
use crate::session::result_view::{
    ArgValue, HitKind, JsonShape, JsonView, OutlineView, PathsView, ResultView, SearchView,
    ShellView, humanize,
};
use crate::session::worktree_reply::{
    ChangedPath, FollowUp, MergeReply, ResultEntry, ResultReply, Status, SummaryValue, Workspace,
    WorktreeReply, short_sha,
};
use crate::ui::code::{HighlightedLines, language_for_path};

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
    let line = text.line(ix);
    if line.is_empty() {
        return div().child(" ").into_any_element();
    }
    let runs = text
        .line_runs(ix)
        .into_iter()
        .map(|(range, style)| (range, ansi_highlight(&style, p)));
    gpui_kit::StyledText::new(line.to_string())
        .with_highlights(runs)
        .into_any_element()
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

/// `Parameters` / `Result` style header with a copy button.
fn titled(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    copy: String,
    body: impl IntoElement,
    p: &Palette,
) -> Div {
    v_flex()
        .gap_1()
        .child(
            h_flex()
                .justify_between()
                .text_xs()
                .font_semibold()
                .text_color(p.dim)
                .child(title.into())
                .child(
                    kit::icon_button(id, IconName::Copy, "Copy")
                        .xsmall()
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                        }),
                ),
        )
        .child(body)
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
        .text_size(rc.mono_px(12.))
        .text_color(rc.p.text)
        .child(text.into())
}

// ---------------------------------------------------------------- dispatch

/// Expanded content of a tool call without a dedicated card (design D2):
/// the error first when it failed, the arguments, then the result in the
/// view its shape got.
pub(super) fn tool_card(call: &ToolCall, rc: &RenderCtx) -> Div {
    let p = &rc.p;
    let args = args_rows(call, rc);
    let result = if call.failed() {
        error_block(call, rc)
    } else {
        result_card(call, rc)
    };
    let empty = args.is_none() && result.is_none();
    // The error leads; a result follows the arguments.
    let (first, last) = if call.failed() {
        (result, args)
    } else {
        (args, result)
    };
    v_flex()
        .gap_2()
        .children(first)
        .children(last)
        .when(empty, |el| {
            el.child(div().text_xs().text_color(p.dim).child(if call.running() {
                "Running…"
            } else {
                "No output."
            }))
        })
}

/// The arguments as labelled values; `None` without any.
fn args_rows(call: &ToolCall, rc: &RenderCtx) -> Option<AnyElement> {
    let args = call.args();
    if args.rows.is_empty() {
        return None;
    }
    let rows = args
        .rows
        .iter()
        .map(|row| {
            let key = format!("{}:arg:{}", call.id, row.label);
            let value = match &row.value {
                ArgValue::Inline(text) => mono_text(text.clone(), rc).into_any_element(),
                ArgValue::Block { text, path } => {
                    let lang = path.as_deref().and_then(language_for_path);
                    let (body, more) =
                        highlighted(&key, text, lang.as_deref(), rc.density.output_lines(), rc);
                    v_flex()
                        .child(framed(&rc.p, rc).child(body))
                        .children(more)
                        .into_any_element()
                }
                ArgValue::Json(text) => {
                    let (body, more) =
                        highlighted(&key, text, Some("json"), rc.density.output_lines(), rc);
                    v_flex()
                        .child(framed(&rc.p, rc).child(body))
                        .children(more)
                        .into_any_element()
                }
            };
            (SharedString::from(row.label.clone()), value)
        })
        .collect();
    // Copy puts the whole input on the clipboard, also what the line limits
    // of the rows hide.
    let copy = call
        .input
        .as_ref()
        .and_then(|input| serde_json::to_string_pretty(input).ok())
        .unwrap_or_default();
    Some(
        v_flex()
            .gap_1()
            .debug_selector(|| "tool-args".into())
            .child(
                h_flex()
                    .justify_between()
                    .text_xs()
                    .font_semibold()
                    .text_color(rc.p.dim)
                    .child("Parameters")
                    .child(
                        kit::icon_button(
                            SharedString::from(format!("args-copy-{}", call.id)),
                            IconName::Copy,
                            "Copy parameters",
                        )
                        .xsmall()
                        .debug_selector(|| "tool-args-copy".into())
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                        }),
                    ),
            )
            .child(labelled(rows))
            .into_any_element(),
    )
}

/// The error of a failed call, in an error block. The error is its text, or
/// the stdout then stderr of a shell envelope.
fn error_block(call: &ToolCall, rc: &RenderCtx) -> Option<AnyElement> {
    let (parts, copy): (Vec<&StyledText>, String) = match call.view() {
        ResultView::Text(text) => (vec![text], text.text.clone()),
        ResultView::Shell(shell) => (vec![&shell.stdout, &shell.stderr], shell.copy_text()),
        _ => return None,
    };
    let lines: Vec<(&StyledText, usize)> = parts
        .into_iter()
        .filter(|text| !text.is_empty())
        .flat_map(|text| (0..text.line_count()).map(move |ix| (text, ix)))
        .collect();
    if lines.is_empty() {
        return None;
    }
    let p = &rc.p;
    let key = format!("{}:error", call.id);
    let max = rc.density.output_lines();
    let cap = line_cap(&key, max, rc);
    let body = v_flex().w_full().text_color(p.danger).children(
        lines
            .iter()
            .take(cap)
            .map(|(text, ix)| ansi_line(text, *ix, p)),
    );
    Some(
        titled(
            SharedString::from(format!("cp-out-{}", call.id)),
            "Error",
            copy,
            v_flex()
                .child(
                    framed(p, rc)
                        .debug_selector(|| "tool-error".into())
                        .border_color(p.danger.opacity(0.5))
                        .child(body),
                )
                .children(more_lines(&key, lines.len(), max, rc)),
            p,
        )
        .into_any_element(),
    )
}

/// The result in the card of its shape.
fn result_card(call: &ToolCall, rc: &RenderCtx) -> Option<AnyElement> {
    let p = &rc.p;
    let id = &call.id;
    let copy_id = SharedString::from(format!("cp-out-{id}"));
    match call.view() {
        ResultView::Text(text) => {
            if text.is_empty() {
                return None;
            }
            let max = rc.density.output_lines();
            let cap = line_cap(id, max, rc);
            let body = v_flex()
                .w_full()
                .children((0..text.line_count().min(cap)).map(|ix| ansi_line(text, ix, p)));
            Some(
                titled(
                    copy_id,
                    "Result",
                    text.text.clone(),
                    v_flex()
                        .child(
                            framed(p, rc)
                                .debug_selector(|| "tool-text".into())
                                .child(body),
                        )
                        .children(more_lines(id, text.line_count(), max, rc)),
                    p,
                )
                .into_any_element(),
            )
        }
        ResultView::Json(json) => Some(json_card(call, json, copy_id, rc)),
        // Attached to the row (`attaches_to_header`); kept for completeness.
        ResultView::Search(search) => Some(search_attached(call, search, rc).into_any_element()),
        // Attached to the row (`attaches_to_header`); kept for completeness.
        ResultView::Paths(paths) => Some(paths_attached(call, paths, rc).into_any_element()),
        // Attached to the row (`attaches_to_header`); kept for completeness.
        ResultView::Outline(outline) => {
            Some(outline_attached(call, outline, rc).into_any_element())
        }
        // The shell's envelope from a tool that is not the shell (an MCP
        // tool, or kind `execute` under another name): the shell card's
        // output, after the arguments.
        ResultView::Shell(shell) => Some(shell_card(call, shell, rc).into_any_element()),
        // A patch is attached to the header (`attaches_to_header`).
        ResultView::Patch(_) => None,
    }
}

// -------------------------------------------------------------------- JSON

fn json_card(
    call: &ToolCall,
    json: &JsonView,
    copy_id: SharedString,
    rc: &RenderCtx,
) -> AnyElement {
    let p = &rc.p;
    let body = match &json.shape {
        JsonShape::Flat(pairs) => div()
            .debug_selector(|| "json-flat".into())
            .child(labelled(
                pairs
                    .iter()
                    .map(|(k, v)| {
                        (
                            SharedString::from(humanize(k)),
                            mono_text(v.clone(), rc).into_any_element(),
                        )
                    })
                    .collect(),
            ))
            .into_any_element(),
        JsonShape::Plain => {
            let (body, more) = highlighted(
                &call.id,
                &json.pretty,
                Some("json"),
                rc.density.output_lines(),
                rc,
            );
            v_flex()
                .child(
                    framed(p, rc)
                        .debug_selector(|| "json-text".into())
                        .child(body),
                )
                .children(more)
                .into_any_element()
        }
        JsonShape::Tree(_) => {
            let height = rc.mono_px(rc.density.read_block_h());
            match rc.result_trees.get(&call.id) {
                Some(state) => {
                    let mono = rc.mono.clone();
                    let size = rc.mono_px(12.);
                    let text = p.text;
                    let tree = tree(state, move |ix, entry, _, _, _| {
                        ListItem::new(ix)
                            .pl(rems(0.75 * entry.depth() as f32))
                            .child(
                                div()
                                    .font_family(mono.clone())
                                    .text_size(size)
                                    .text_color(text)
                                    .child(entry.item().label.clone()),
                            )
                    });
                    div()
                        .debug_selector(|| "json-tree".into())
                        .w_full()
                        .h(height)
                        .child(tree)
                        .into_any_element()
                }
                // The tree is made when the card expands; this frame has none.
                None => div().w_full().h(height).into_any_element(),
            }
        }
    };
    titled(copy_id, "Result", json.pretty.clone(), body, p).into_any_element()
}

/// The tree items of a JSON value: top-level entries listed, nested ones
/// collapsed. A container shows at most [`TREE_CHILDREN`] children.
pub(super) fn tree_items(value: &serde_json::Value) -> Vec<TreeItem> {
    use serde_json::Value;

    const TREE_CHILDREN: usize = 1000;

    fn node(id: String, key: &str, value: &Value) -> TreeItem {
        match value {
            Value::Object(map) => TreeItem::new(id.clone(), format!("{key} {{{}}}", map.len()))
                .children(children(
                    &id,
                    map.iter().map(|(k, v)| (k.clone(), v)),
                    map.len(),
                ))
                .expanded(false),
            Value::Array(items) => TreeItem::new(id.clone(), format!("{key} [{}]", items.len()))
                .children(children(
                    &id,
                    items.iter().enumerate().map(|(i, v)| (i.to_string(), v)),
                    items.len(),
                ))
                .expanded(false),
            leaf => TreeItem::new(
                id,
                format!("{key}: {}", crate::session::result_view::scalar_text(leaf)),
            ),
        }
    }

    fn children<'a>(
        parent: &str,
        entries: impl Iterator<Item = (String, &'a Value)>,
        total: usize,
    ) -> Vec<TreeItem> {
        let mut out: Vec<TreeItem> = entries
            .take(TREE_CHILDREN)
            .map(|(k, v)| node(format!("{parent}/{k}"), &k, v))
            .collect();
        if total > TREE_CHILDREN {
            out.push(TreeItem::new(
                format!("{parent}/…"),
                format!("… {} more", total - TREE_CHILDREN),
            ));
        }
        out
    }

    match value {
        Value::Object(map) => children("", map.iter().map(|(k, v)| (k.clone(), v)), map.len()),
        Value::Array(items) => children(
            "",
            items.iter().enumerate().map(|(i, v)| (i.to_string(), v)),
            items.len(),
        ),
        _ => Vec::new(),
    }
}

impl SessionPane {
    /// Keep a tree for every expanded call of the open session whose result
    /// is large JSON, and drop the others: made on expand, dropped on
    /// collapse or when the session changes (design D7).
    pub(super) fn sync_result_trees(&mut self, cx: &mut Context<Self>) {
        let session_key = self
            .view(cx)
            .map(|v| format!("{}/{}", v.agent_id, v.session_id))
            .unwrap_or_default();
        if self.result_trees_session != session_key {
            self.result_trees_session = session_key;
            self.result_trees.clear();
            self.result_trees_from.clear();
        }
        let calls = match (&self.session, self.expanded.is_empty()) {
            (Some(session), false) => session.read(cx).view.calls_with_trees(&self.expanded),
            _ => Vec::new(),
        };
        // The tree of each expanded call, from the call as it is now: a
        // changed call is built again with a new `uid`.
        let sources: Vec<(String, u64, std::sync::Arc<serde_json::Value>)> = calls
            .iter()
            .filter_map(|call| match call.view() {
                ResultView::Json(JsonView {
                    shape: JsonShape::Tree(value),
                    ..
                }) => Some((call.id.clone(), call.uid, std::sync::Arc::clone(value))),
                _ => None,
            })
            .collect();
        // Drop collapsed calls, and calls rebuilt since.
        self.result_trees_from.retain(|id, uid| {
            sources
                .iter()
                .any(|(sid, suid, _)| sid == id && suid == uid)
        });
        let kept = &self.result_trees_from;
        self.result_trees.retain(|id, _| kept.contains_key(id));
        for (id, uid, value) in sources {
            if self.result_trees.contains_key(&id) {
                continue;
            }
            let items = tree_items(&value);
            let state = cx.new(|cx| TreeState::new(cx).items(items));
            self.result_trees.insert(id.clone(), state);
            self.result_trees_from.insert(id, uid);
        }
    }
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

/// The search heading: the pattern (or symbols), the options the row does not
/// show as chips, and "Copy pattern". `None` without a pattern.
fn search_heading(call: &ToolCall, rc: &RenderCtx) -> Option<Div> {
    let p = &rc.p;
    let input = call.input.as_ref()?;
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
        })?;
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
    let mut chips: Vec<Div> = Vec::new();
    if let Some(path) = s("path") {
        let path = workspace_relative(path, &rc.cwd);
        if path != "." && path != "./" {
            chips.push(kit::icon_chip(IconName::Folder, path, p));
        }
    }
    if let Some(include) = s("include") {
        chips.push(kit::icon_chip(IconName::FileCode, include.to_owned(), p));
    }
    if let Some(kind) = s("file_type") {
        chips.push(kit::chip(kind.to_owned(), p));
    }
    for (key, label) in [
        ("fixed_strings", "literal"),
        ("case_insensitive", "ignore case"),
        ("word_match", "word"),
    ] {
        if flag(key) {
            chips.push(kit::chip(label, p));
        }
    }
    match (count("before_context"), count("after_context")) {
        (Some(b), Some(a)) if a == b => chips.push(kit::chip(format!("±{a} lines"), p)),
        (b, a) => {
            chips.extend(b.map(|n| kit::chip(format!("−{n} lines"), p)));
            chips.extend(a.map(|n| kit::chip(format!("+{n} lines"), p)));
        }
    }
    if let Some(max) = count("max_results") {
        chips.push(kit::chip(format!("max {max}"), p));
    }
    let copy = query.clone();
    Some(card_heading(
        "/",
        h_flex()
            .items_start()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .debug_selector(|| "search-pattern".into())
                    .child(query),
            )
            .child(
                h_flex()
                    .flex_none()
                    .flex_wrap()
                    .justify_end()
                    .gap_1()
                    .font_weight(FontWeight::NORMAL)
                    .debug_selector(|| "search-options".into())
                    .children(chips),
            )
            .child(
                kit::icon_button(
                    SharedString::from(format!("search-copy-pattern-{}", call.id)),
                    IconName::Copy,
                    "Copy pattern",
                )
                .xsmall()
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                }),
            ),
        p,
        &rc.mono,
        rc.mono_scale,
    ))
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

/// Expanded search card, attached to its row like a shell card: the pattern
/// and options, then one frame of hits grouped by file (shared indent
/// removed, jumps between line numbers marked), then the tool's summary.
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
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .child(div().min_w_0().truncate().text_color(p.dim).child(dir))
                                .child(
                                    div()
                                        .flex_none()
                                        .font_semibold()
                                        .text_color(p.text.opacity(0.88))
                                        .child(name),
                                ),
                        )
                        .child(div().flex_none().text_color(p.dim).child(format!(
                            "{count} {}",
                            if count == 1 { "match" } else { "matches" }
                        ))),
                )
                .child(rows),
        );
    }
    let block = flat_frame(p, &rc.mono, rc.mono_scale).child(files);
    let summary = div()
        .debug_selector(|| "search-summary".into())
        .when(search.truncated, |el| el.text_color(p.warn))
        .child(search.summary.clone().unwrap_or_else(|| {
            let n = search.files.len();
            format!("{n} {}", if n == 1 { "file" } else { "files" })
        }));
    v_flex()
        .w_full()
        .children(search_heading(call, rc))
        .child(block)
        // The density's limit, expanded or not: `budget` only sets how many
        // hits are drawn, so "Show fewer lines" stays once open.
        .children(more_lines(&call.id, total, rc.density.read_lines(), rc))
        .child(attached_footer(call, summary, rc))
}

/// The last line of an attached result card (search, outline): the summary
/// and "Copy result", over a rule like the shell card's footer.
fn attached_footer(call: &ToolCall, summary: impl IntoElement, rc: &RenderCtx) -> Div {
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
        .child(attached_footer(call, summary, rc))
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
                div().flex_none().w(px(12.)).into_any_element()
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
                            .child(entry.path.clone()),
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
        let char_w = f32::from(rc.mono_px(12.)) * 0.62;
        let cell_w = px(char_w * widest as f32 + f32::from(rc.mono_px(13.)) + 18.);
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
                                .child(name.clone()),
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
                                .child(format!("{}/", group.dir))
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
    let cut = paths.truncated && !tree;
    if cut {
        parts.push("truncated".into());
    }
    let summary = div()
        .debug_selector(|| "path-summary".into())
        .when(cut, |el| el.text_color(p.warn))
        .child(parts.join(" · "));
    let body: AnyElement = if total == 0 {
        flat_note("No files.", p).into_any_element()
    } else {
        flat_frame(p, &rc.mono, rc.mono_scale)
            .text_size(rc.mono_px(12.))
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
        .child(attached_footer(call, summary, rc))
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
            .child(div().flex_none().w(px(2.)).when(stderr, |el| {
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
    let id = call.id.clone();
    Some(
        div()
            .debug_selector(move || format!("tool-preview-{id}"))
            .pl(px(36.))
            .pr_2()
            .truncate()
            .text_xs()
            .font_family(rc.mono.clone())
            .text_color(rc.p.danger.opacity(0.85))
            .child(preview)
            .into_any_element(),
    )
}

// ---------------------------------------------------------------- worktree

fn file_row(path: &str, rc: &RenderCtx) -> Div {
    h_flex()
        .gap_1p5()
        .text_size(rc.mono_px(12.))
        .font_family(rc.mono.clone())
        .child(kit::icon(file_icon(path, false), 13., rc.p.dim))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_color(rc.p.text)
                .child(path.to_owned()),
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
    let p = &rc.p;
    Some(v_flex().gap_0p5().children(paths.iter().map(|c| {
        let tone = match c.kind.as_str() {
            "added" => p.success,
            "deleted" | "removed" => p.danger,
            _ => p.muted,
        };
        h_flex()
            .gap_2()
            .child(file_row(&c.path, rc).flex_1())
            .child(kit::tone_chip(c.kind.clone(), tone))
    })))
}

fn warnings(key: &str, warnings: &[String]) -> Vec<AnyElement> {
    warnings
        .iter()
        .enumerate()
        .map(|(ix, w)| {
            Alert::warning(SharedString::from(format!("wt-warn-{key}-{ix}")), w.clone())
                .into_any_element()
        })
        .collect()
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
            .child(TableCell::new().child(mono_text(w.branch.clone(), rc)))
            .child(TableCell::new().child(w.lifecycle.clone()))
            .child(TableCell::new().child(w.project.clone()))
            .child(TableCell::new().child(match owner {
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
                            .child(TableHead::new().child("Branch"))
                            .child(TableHead::new().child("Lifecycle"))
                            .child(TableHead::new().child("Project"))
                            .child(TableHead::new().child("Owner")),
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
        .children(warnings(key, &r.warnings))
        .child(mono_text(r.branch.clone(), rc).font_semibold())
        .children(r.results.iter().map(|e| entry_card(e, rc)))
        .into_any_element()
}

fn merge_card(key: &str, m: &MergeReply, rc: &RenderCtx) -> AnyElement {
    let p = &rc.p;
    v_flex()
        .debug_selector(|| "worktree-merge".into())
        .gap_2()
        .children(warnings(key, &m.warnings))
        .child(
            h_flex()
                .gap_2()
                .child(kit::tone_chip(
                    m.outcome.clone(),
                    if m.outcome == "merged" {
                        p.success
                    } else {
                        p.muted
                    },
                ))
                .when_some(m.commit.clone(), |el, sha| {
                    el.child(mono_text(short_sha(&sha), rc))
                })
                .when_some(m.branch.clone(), |el, b| {
                    el.child(div().text_xs().text_color(p.dim).child("into"))
                        .child(mono_text(b, rc))
                })
                .child(
                    div()
                        .text_xs()
                        .text_color(p.dim)
                        .child(m.workspace_branch.clone()),
                ),
        )
        .children(m.follow_up.as_ref().map(|f| follow_up_row(key, f, rc)))
        .child(entry_card(&m.result, rc))
        .children(changed_paths(&m.changed_paths, rc).filter(|_| m.result.changed_paths.is_empty()))
        .into_any_element()
}

/// What became of the workspace after the merge, apart from the merge's
/// outcome: archived and removed, each as it went, and why a step failed
/// (for example removal after the archive).
fn follow_up_row(key: &str, f: &FollowUp, rc: &RenderCtx) -> Div {
    let p = &rc.p;
    let step = |done: bool, yes: &'static str, no: &'static str, tone: Hsla| {
        if done {
            kit::tone_chip(yes, tone)
        } else {
            kit::tone_chip(no, p.muted)
        }
    };
    v_flex()
        .gap_1()
        .debug_selector(|| "worktree-follow-up".into())
        .child(
            h_flex()
                .gap_2()
                .text_xs()
                .child(div().text_color(p.dim).child("Workspace"))
                .child(step(f.archived, "archived", "not archived", p.success))
                .child(step(f.removed, "removed", "not removed", p.success)),
        )
        .children(f.error.clone().map(|err| {
            let what = if f.archived && !f.removed {
                format!("Archived, but removal failed: {err}")
            } else {
                err
            };
            Alert::warning(SharedString::from(format!("wt-follow-{key}")), what)
        }))
}

fn summary_card(rows: &[crate::session::worktree_reply::SummaryRow], rc: &RenderCtx) -> AnyElement {
    div()
        .debug_selector(|| "worktree-summary".into())
        .child(labelled(
            rows.iter()
                .map(|row| {
                    let value = match &row.value {
                        SummaryValue::Text(t) => div()
                            .text_size(rc.mono_px(12.))
                            .text_color(rc.p.text)
                            .child(t.clone())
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
            .rounded(px(8.))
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
