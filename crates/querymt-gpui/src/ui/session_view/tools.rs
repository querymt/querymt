use super::*;
mod delegation;
mod read_image;
mod skill;
pub(super) use delegation::{
    DelegateBrief, accepted_delegation, child_pill, delegate_pill, render_delegate_content,
};
#[cfg(test)]
pub(super) use delegation::{PillState, QUEUED_PILL_TIP};
pub(super) use skill::{SkillContent, is_skill, render_skill_content};

/// Hover group of a tool row (status ↔ chevron swap).
pub(super) const TOOL_ROW_GROUP: &str = "tool-row";

// Tool names, labels and icons follow the desktop's `session-tool-presentation.ts`.
pub(super) const READ_TOOLS: [&str; 6] = [
    "read_tool",
    "get_function",
    "get_symbol",
    "index",
    "ls",
    "read_shared",
];

pub(super) const READ_FILE_TOOLS: [&str; 5] = [
    "read_tool",
    "get_function",
    "get_symbol",
    "read",
    "read_shared",
];

pub(super) const EDIT_TOOLS: [&str; 4] = ["edit", "multiedit", "replace_symbol", "write_file"];

pub(super) const SEARCH_TOOLS: [&str; 6] = [
    "search_text",
    "glob",
    "find_references",
    "find_symbol_references",
    "mdq",
    "language_query",
];

pub(super) const WEB_TOOLS: [&str; 2] = ["browse", "web_fetch"];

pub(super) const TASK_TOOLS: [&str; 3] = ["create_task", "todowrite", "todoread"];

pub(super) fn strip_run(value: &str) -> String {
    // The same rule the result parser uses to tell a shell call.
    crate::session::result_view::strip_run(value)
}

/// Name used for the label and icon: the ACP kind, unless it is `other` or an
/// edit whose title names a concrete edit tool (desktop `normalizeToolName`).
pub(super) fn normalized_tool_name(call: &ToolCall) -> String {
    let (kind, title) = (strip_run(&call.kind), strip_run(&call.title));
    // An acceptance has kind `edit` but is no file edit: it has a row of its
    // own.
    if title == accept::TOOL || (kind == "edit" && EDIT_TOOLS.contains(&title.as_str())) {
        title
    } else if !kind.is_empty() && kind != "other" {
        kind
    } else {
        title
    }
}

/// Concrete tool name, deciding which output view to use (desktop `getSessionToolName`).
pub(super) fn concrete_tool_name(call: &ToolCall) -> String {
    let (kind, title) = (strip_run(&call.kind), strip_run(&call.title));
    if title == accept::TOOL {
        return title;
    }
    if kind == "execute" || kind == "shell" {
        return kind;
    }
    if kind == "read" && !READ_TOOLS.contains(&title.as_str()) {
        return kind;
    }
    if kind == "edit" && !EDIT_TOOLS.contains(&title.as_str()) {
        return kind;
    }
    if !title.is_empty() {
        return title;
    }
    normalized_tool_name(call)
}

pub(super) fn is_delegate(name: &str) -> bool {
    name == "delegate" || name == "route_delegation_to_peer"
}

/// `mcp_foo-bar.baz` → `Foo bar baz`.
pub(super) fn humanize_tool_name(value: &str) -> String {
    crate::session::result_view::humanize(value)
}

pub(super) fn tool_label(call: &ToolCall) -> String {
    let name = normalized_tool_name(call);
    let label = match name.as_str() {
        "shell" | "execute" => "Shell",
        "read_tool" => "Read file",
        "get_function" => "Read function",
        "get_symbol" => "Read symbol",
        "index" => "Inspect file structure",
        "ls" => "List directory",
        "read_shared" => "Read shared context",
        "edit" | "multiedit" => "Edit",
        "replace_symbol" => "Replace symbol",
        "write_file" => "Write file",
        "delete_file" => "Delete file",
        "search_text" => "Search text",
        "glob" => "Find files",
        "find_references" | "find_symbol_references" => "Find references",
        "mdq" => "Search Markdown",
        "language_query" => "Query language server",
        "browse" | "web_fetch" => "Fetch URL",
        "question" => "Ask question",
        n if is_delegate(n) => "Delegate",
        "create_task" => "Create task",
        "todowrite" => "Update tasks",
        "todoread" => "Read tasks",
        "skill" => "Load skill",
        accept::TOOL => "Accept result",
        other => return humanize_tool_name(other),
    };
    label.to_string()
}

pub(super) fn tool_icon(call: &ToolCall) -> IconName {
    let name = normalized_tool_name(call);
    let n = name.as_str();
    if n == "shell" || n == "execute" {
        IconName::SquareTerminal
    } else if n == accept::TOOL {
        IconName::GitCommitHorizontal
    } else if READ_TOOLS.contains(&n) {
        IconName::Eye
    } else if EDIT_TOOLS.contains(&n) {
        IconName::FilePenLine
    } else if n == "delete_file" {
        // Desktop uses Lucide `Trash2`; the bundled set only has `Trash`.
        IconName::Trash
    } else if SEARCH_TOOLS.contains(&n) {
        IconName::Search
    } else if WEB_TOOLS.contains(&n) {
        IconName::Globe
    } else if n == "question" {
        IconName::MessageCircleQuestionMark
    } else if is_delegate(n) {
        IconName::Network
    } else if TASK_TOOLS.contains(&n) {
        IconName::ListTodo
    } else if n == "skill" {
        IconName::Sparkles
    } else {
        IconName::Wrench
    }
}

/// Whitespace collapsed, at most 110 chars (desktop `compact`).
pub(super) fn compact(value: &str) -> String {
    let normalized = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.chars().count() > 110 {
        format!("{}…", normalized.chars().take(109).collect::<String>())
    } else {
        normalized
    }
}

/// First line of a non-JSON result.
pub(super) fn result_preview(output: &str) -> String {
    let t = output.trim();
    if t.starts_with('{') || t.starts_with('[') {
        return String::new();
    }
    compact(t.lines().find(|l| !l.trim().is_empty()).unwrap_or_default())
}

/// Short argument shown after the label (desktop `toolPreview`): never raw JSON.
/// `text` with paths inside the workspace `cwd` made relative (`cwd/src/a.rs`
/// → `src/a.rs`, bare `cwd` → `.`); paths outside it stay absolute.
pub(in super::super) fn workspace_relative(text: &str, cwd: &str) -> String {
    let cwd = cwd.trim_end_matches('/');
    if cwd.len() < 2 || !cwd.starts_with('/') {
        return text.to_string();
    }
    let path_char = |c: char| c.is_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '~');
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(cwd) {
        let (before, tail) = rest.split_at(at);
        let after = &tail[cwd.len()..];
        let starts_path = !before.chars().next_back().is_some_and(path_char);
        out.push_str(before);
        match after.chars().next() {
            // `cwd/…`: drop the prefix (`cwd/` alone is the workspace itself).
            Some('/') if starts_path => {
                let inner = &after[1..];
                if inner.chars().next().is_none_or(|c| !path_char(c)) {
                    out.push('.');
                }
                rest = inner;
            }
            next if starts_path && next.is_none_or(|c| !path_char(c)) => {
                out.push('.');
                rest = after;
            }
            // Another path that merely starts with the same characters.
            _ => {
                out.push_str(cwd);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

pub(super) fn tool_preview(call: &ToolCall, cwd: &str) -> String {
    workspace_relative(&tool_preview_raw(call), cwd)
}

/// The wire shape is shared by the shell heartbeat. Only show it for a tool
/// the agent's inventory identifies as MCP; an unknown source is not enough.
pub(super) fn tool_progress<'a>(
    call: &'a ToolCall,
    inventory: Option<&crate::store::mcp_tools::ToolInventory>,
) -> Option<&'a str> {
    let progress = call.progress_text.as_deref().filter(|_| call.running())?;
    let name = call.title.strip_prefix("Run ").unwrap_or(&call.title);
    inventory?
        .tools
        .iter()
        .any(|tool| {
            tool.name == name && tool.source.kind == crate::store::mcp_tools::SourceKind::Mcp
        })
        .then_some(progress)
}

fn tool_row_preview(progress: Option<&str>, fallback: impl FnOnce() -> String) -> String {
    progress
        .map(compact)
        .unwrap_or_else(|| compact(&fallback()))
}

pub(super) fn tool_preview_raw(call: &ToolCall) -> String {
    let name = concrete_tool_name(call);
    if is_skill(call)
        && let Some(skill) = SkillContent::parse(call.output())
    {
        return skill.name.to_string();
    }
    let Some(args) = call.input.as_ref().filter(|v| v.is_object()) else {
        if let Some(location) = call.locations.first() {
            return location.clone();
        }
        // A call without a card of its own names what it was asked, never
        // its result.
        return if has_own_card(call) {
            result_preview(call.output())
        } else {
            String::new()
        };
    };
    let s = |k: &str| {
        args.get(k)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    };
    let count = |k: &str| {
        args.get(k)
            .and_then(serde_json::Value::as_array)
            .map_or(0, Vec::len)
    };
    let file = || {
        s("path")
            .or_else(|| s("filePath"))
            .or_else(|| s("file_path"))
            .or_else(|| s("file"))
    };
    let plural = |n: usize, w: &str| format!("{n} {w}{}", if n == 1 { "" } else { "s" });
    match name.as_str() {
        "shell" | "execute" => {
            let extra: Vec<String> = args
                .get("args")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect();
            s("command")
                .into_iter()
                .chain(extra)
                .collect::<Vec<_>>()
                .join(" ")
        }
        "search_text" => match (s("pattern"), s("include").or_else(|| s("path"))) {
            (Some(pat), Some(loc)) => format!("\"{pat}\" in {loc}"),
            (Some(pat), None) => format!("\"{pat}\""),
            (None, loc) => loc.unwrap_or_default(),
        },
        "glob" => match (s("pattern"), s("path")) {
            (Some(pat), Some(path)) => format!("{pat} in {path}"),
            (pat, path) => pat.or(path).unwrap_or_default(),
        },
        // The answers once given (`Header: A, B · …`), else the headers.
        "question" if !call.args().questions.is_empty() => question::row_summary(
            &call.args().questions,
            match call.view() {
                ResultView::Answers(answers) => Some(answers),
                _ => None,
            },
        ),
        "question" if count("questions") > 0 => plural(count("questions"), "question"),
        "todowrite" if count("todos") > 0 => plural(count("todos"), "task"),
        "create_task" => s("expected_deliverable")
            .or_else(|| s("kind"))
            .unwrap_or_default(),
        "skill" => s("name").unwrap_or_default(),
        // The row shows the delegation's objective when it knows it.
        accept::TOOL => AcceptArgs::of(args)
            .map(|a| a.short_commit())
            .unwrap_or_default(),
        "browse" | "web_fetch" => s("url").unwrap_or_default(),
        // The target is the pill at the end of the row.
        n if is_delegate(n) => s("objective").unwrap_or_default(),
        "replace_symbol" => {
            let reps = args
                .get("replacements")
                .and_then(serde_json::Value::as_array);
            let first = reps
                .and_then(|r| r.first())
                .and_then(|f| f.get("path"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string();
            match reps.map_or(0, Vec::len) {
                n if n > 1 => format!(
                    "{} +{} more",
                    if first.is_empty() {
                        "symbols".into()
                    } else {
                        first
                    },
                    n - 1
                ),
                _ => first,
            }
        }
        "read_tool" | "read" | "read_shared" => match file().or_else(|| s("root")) {
            Some(path) => {
                let n = |k: &str| args.get(k).and_then(serde_json::Value::as_u64);
                match (
                    n("offset").filter(|o| *o > 0),
                    n("limit").filter(|l| *l > 0),
                ) {
                    (Some(o), Some(l)) => format!("{path} (lines {}-{})", o + 1, o + l),
                    (Some(o), None) => format!("{path} (lines {}+)", o + 1),
                    (None, Some(l)) => format!("{path} (first {l} lines)"),
                    (None, None) => path,
                }
            }
            None => result_preview(call.output()),
        },
        _ => file()
            .or_else(|| s("root"))
            .or_else(|| s("symbol"))
            .or_else(|| s("pattern"))
            .or_else(|| s("action"))
            .or_else(|| {
                let paths: Vec<&str> = args
                    .get("paths")
                    .and_then(serde_json::Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str())
                    .collect();
                (!paths.is_empty()).then(|| paths.join(", "))
            })
            // Never the result: the row names what the call was asked.
            .or_else(|| arg_preview(args))
            .unwrap_or_default(),
    }
}

/// What a row shows of arguments no rule names: the first line of the first
/// text argument, else up to three of its numbers and flags as `key: value`.
pub(super) fn arg_preview(args: &serde_json::Value) -> Option<String> {
    let map = args.as_object()?;
    map.values()
        .filter_map(serde_json::Value::as_str)
        .flat_map(str::lines)
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            let pairs: Vec<String> = map
                .iter()
                .filter(|(_, v)| v.is_number() || v.is_boolean())
                .take(3)
                .map(|(k, v)| format!("{k}: {v}"))
                .collect();
            (!pairs.is_empty()).then(|| pairs.join(" · "))
        })
}

pub(super) fn is_shell(call: &ToolCall) -> bool {
    matches!(
        concrete_tool_name(call).as_str(),
        "shell" | "execute" | "bash"
    )
}

pub(super) fn is_read(call: &ToolCall) -> bool {
    READ_FILE_TOOLS.contains(&concrete_tool_name(call).as_str())
}

/// Nested disclosure inside an open tool card (skill instructions, delegation details).
pub(super) fn tool_details_key(id: &str) -> String {
    format!("tool-details-{id}")
}

/// URL fetches (`browse`, `web_fetch`, or the ACP `fetch` kind).
pub(super) fn is_fetch(call: &ToolCall) -> bool {
    strip_run(&call.kind) == "fetch"
        || WEB_TOOLS.contains(&concrete_tool_name(call).as_str())
        || WEB_TOOLS.contains(&normalized_tool_name(call).as_str())
}

/// The URL a fetch asked for.
pub(super) fn fetch_url(call: &ToolCall) -> Option<String> {
    let url = call.input.as_ref()?.get("url")?.as_str()?.trim();
    (!url.is_empty()).then(|| url.to_string())
}

/// Byte ranges of `http(s)://` links in `text`, without trailing punctuation
/// or the brackets and quotes around them (markdown `[a](url)`, `<url>`).
pub(super) fn link_ranges(text: &str) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(off) = text[at..].find("http") {
        let start = at + off;
        let rest = &text[start..];
        let scheme = ["https://", "http://"]
            .into_iter()
            .find(|s| rest.starts_with(s))
            .map(str::len);
        let glued = text[..start]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric);
        let Some(scheme) = scheme.filter(|_| !glued) else {
            at = start + 4;
            continue;
        };
        let len = rest
            .find(|c: char| {
                c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\'' | '`' | ')' | ']' | '}')
            })
            .unwrap_or(rest.len());
        let mut end = start + len;
        while end > start + scheme && text[..end].ends_with(['.', ',', ';', ':', '!', '?']) {
            end -= 1;
        }
        if end > start + scheme {
            out.push(start..end);
        }
        at = start + len.max(4);
    }
    out
}

/// `text` with its links underlined in the accent color, opening on click.
pub(super) fn linked_text(id: impl Into<ElementId>, text: String, p: &Palette) -> InteractiveText {
    let ranges = link_ranges(&text);
    let urls: Vec<String> = ranges.iter().map(|r| text[r.clone()].to_string()).collect();
    let link = HighlightStyle {
        color: Some(p.accent),
        underline: Some(UnderlineStyle {
            thickness: px(1.),
            color: Some(p.accent.opacity(0.6)),
            ..Default::default()
        }),
        ..Default::default()
    };
    let styled = StyledText::new(text).with_highlights(ranges.iter().map(|r| (r.clone(), link)));
    InteractiveText::new(id, styled).on_click(ranges, move |ix, _, cx| {
        if let Some(url) = urls.get(ix) {
            cx.open_url(url);
        }
    })
}

/// The first `cap` lines of `text` (see [`more_lines`]).
pub(super) fn clipped(text: &str, cap: usize) -> String {
    match text.match_indices('\n').nth(cap.saturating_sub(1)) {
        Some((end, _)) if cap > 0 => text[..end].trim_end().to_string(),
        _ => text.trim_end().to_string(),
    }
}

/// Expanded-state key of a block's "Show N more lines".
pub(super) fn more_key(key: &str) -> String {
    format!("{key}#more")
}

/// Lines block `key` shows: `max`, or all once its rest is shown.
pub(super) fn line_cap(key: &str, max: usize, rc: &RenderCtx) -> usize {
    if rc.expanded.contains(&more_key(key)) {
        usize::MAX
    } else {
        max
    }
}

/// "Show N more lines" under a block cut at `max` of its `total` lines, or
/// "Show fewer lines" once it shows them all (desktop shows results whole).
pub(super) fn more_lines(
    key: &str,
    total: usize,
    max: usize,
    rc: &RenderCtx,
) -> Option<AnyElement> {
    if total <= max {
        return None;
    }
    let p = &rc.p;
    let more = more_key(key);
    let open = rc.expanded.contains(&more);
    let hover = p.card_hover.opacity(0.55);
    let weak = rc.weak.clone();
    let row = h_flex()
        .id(SharedString::from(format!("more-{key}")))
        .gap_1p5()
        .px_3()
        .py_1()
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .text_xs()
        .text_color(p.dim)
        .child(kit::icon(
            if open {
                IconName::ChevronsUp
            } else {
                IconName::ChevronsDown
            },
            12.,
            p.dim,
        ))
        .child(if open {
            "Show fewer lines".to_string()
        } else {
            let hidden = total - max;
            format!(
                "Show {hidden} more {}",
                if hidden == 1 { "line" } else { "lines" }
            )
        })
        .on_click(move |_, _, cx| toggle_expanded(&weak, more.clone(), cx));
    Some(if open {
        row.into_any_element()
    } else {
        ReadingQuip::new(format!("more-{key}"), row, p.dim).into_any_element()
    })
}

/// Fade of the [`ReadingQuip`]: slower than hover chrome, so it drifts in.
pub(super) const QUIP_FADE_IN_MS: f64 = 260.;

pub(super) const QUIP_FADE_OUT_MS: f64 = 200.;

/// A "Show N more lines" row that, while hovered, fades in a small quip on
/// its right asking whether anyone still reads all that code.
#[derive(IntoElement)]
pub(in super::super) struct ReadingQuip {
    key: String,
    row: Stateful<Div>,
    color: Hsla,
}

impl ReadingQuip {
    pub(super) fn new(key: impl Into<String>, row: Stateful<Div>, color: Hsla) -> Self {
        Self {
            key: key.into(),
            row,
            color,
        }
    }
}

impl RenderOnce for ReadingQuip {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let fade = window.use_keyed_state(
            SharedString::from(format!("{}-quip", self.key)),
            cx,
            |_, _| kit::Fade::default(),
        );
        let opacity = kit::fade_opacity_ms(&fade, QUIP_FADE_IN_MS, QUIP_FADE_OUT_MS, window, cx);
        let weak = fade.downgrade();
        let key = self.key.clone();
        self.row
            .debug_selector(move || format!("{key}-row"))
            .on_hover(move |hovered, _, cx| {
                let reduce = cx.reduce_motion();
                let _ = weak.update(cx, |f, cx| {
                    if f.show(*hovered, crate::util::now_ms(), reduce) {
                        cx.notify();
                    }
                });
            })
            .child(div().flex_1())
            .when(opacity > 0., |el| {
                el.child(
                    div()
                        .debug_selector(|| "reading-quip".into())
                        .flex_none()
                        .italic()
                        .text_color(self.color)
                        .opacity(opacity)
                        .child("Are you going to read this?"),
                )
            })
    }
}

/// A text block cut at `max` lines, with its "Show N more lines".
pub(super) fn clipped_with_more(
    key: &str,
    text: &str,
    max: usize,
    rc: &RenderCtx,
) -> (String, Option<AnyElement>) {
    let total = text.trim_end().lines().count();
    (
        clipped(text, line_cap(key, max, rc)),
        more_lines(key, total, max, rc),
    )
}

pub(super) fn code_block(text: String, p: &Palette, mono: &SharedString, scale: f32) -> Div {
    div()
        .w_full()
        .px_3()
        .py_2()
        .rounded(kit::rpx(8.))
        .bg(p.bg)
        .border_1()
        .border_color(p.border)
        .font_family(mono.clone())
        .text_size(kit::mono_px_at(scale, CODE_PX))
        .text_color(p.muted)
        // An empty child would still take a line (an empty first row).
        .when(!text.is_empty(), |el| el.child(text))
}

/// Height of each edit card's viewer: fitted to its diff, at most the
/// density's diff block, which then scrolls.
pub(super) fn diff_card_heights(
    cards: &HashMap<String, diff_view::DiffView>,
    expanded: &HashSet<String>,
    density: Density,
    window: &Window,
    cx: &App,
) -> HashMap<String, Pixels> {
    let max = kit::mono_px_at(kit::mono_scale(cx), density.diff_block_h());
    cards
        .iter()
        .map(|(id, view)| {
            // Wrapped lines take as many rows as they wrap to, which the
            // viewer counts; a card that grows past the block scrolls in it.
            let wrapped = expanded.contains(&tool_cards::wrap_key(id));
            (id.clone(), view.card_height(wrapped, window, cx).min(max))
        })
        .collect()
}

/// The edit card's diff: the shared viewer, as tall as the diff up to the
/// density's diff block, which then scrolls. The tool card attached to the
/// header draws the frame and the one fill, so the viewer paints neither
/// (design D7). Every file shows under its own header;
/// a single file is already named by the tool row.
pub(super) fn render_diff_card(call: &ToolCall, rc: &RenderCtx) -> Div {
    // As tall as the diff, up to the density's block, which scrolls.
    let height = rc
        .diff_cards
        .heights
        .get(&call.id)
        .copied()
        .unwrap_or_else(|| rc.diff_block_h());
    let selector = format!("diff-card-{}", call.id);
    let wrap_id = tool_cards::wrap_key(&call.id);
    let wrapped = rc.expanded.contains(&wrap_id);
    let body = match rc.diff_cards.views.get(&call.id) {
        Some(view) => div()
            .relative()
            .w_full()
            .h(height)
            .debug_selector(move || selector)
            .child(
                view.element(&rc.p, rc.mono.clone(), rc.mono_px(CODE_PX), true, wrapped)
                    .size_full(),
            )
            // Whether the lines scroll sideways follows the card's width.
            .child(view.width_probe(rc.weak.clone()))
            .into_any_element(),
        // The viewer is made when the card expands; this frame has none yet.
        None => div().w_full().h(height).into_any_element(),
    };
    // The shell card's footer, with the wrap toggle alone.
    let weak = rc.weak.clone();
    let footer = h_flex()
        .debug_selector(|| "diff-footer".into())
        .w_full()
        .gap_2()
        .px_3()
        .py_0p5()
        .border_t_1()
        .border_color(rc.p.border)
        .text_xs()
        .text_color(rc.p.dim)
        .child(div().flex_1())
        .child(
            kit::icon_button(
                SharedString::from(format!("diff-wrap-{}", call.id)),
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
        );
    v_flex().w_full().child(body).child(footer)
}

/// The call has a card of its own (diff, shell, read, fetch, search hits,
/// paths, outline, skill, delegate); every other call is drawn by the
/// generic card (`tool_cards::tool_card`), unknown or failed skill results
/// too. Both attach to the tool row when it opens.
pub(super) fn has_own_card(call: &ToolCall) -> bool {
    !call.diffs.is_empty()
        || (matches!(call.view(), ResultView::Patch(_)) && !call.failed())
        || is_shell(call)
        || is_read(call)
        || is_fetch(call)
        || (!call.failed()
            && matches!(
                call.view(),
                ResultView::Search(_) | ResultView::Outline(_) | ResultView::Paths(_)
            ))
        || (is_skill(call) && !call.failed() && SkillContent::parse(call.output()).is_some())
        || (!call.failed() && DelegateBrief::parse(call).is_some())
        || matches!(call.view(), ResultView::Accept(_))
        || is_question(call)
}

/// A `question` call whose questions could be read: it has a card of its
/// own, also while it waits and when it was declined.
pub(super) fn is_question(call: &ToolCall) -> bool {
    !call.args().questions.is_empty()
        && (normalized_tool_name(call) == question::TOOL
            || concrete_tool_name(call) == question::TOOL)
}

/// A `question` call the user declined or cancelled: their choice, not an
/// error.
pub(super) fn questions_declined(call: &ToolCall) -> bool {
    matches!(
        call.view(),
        ResultView::Answers(AnswersView::Declined | AnswersView::Cancelled)
    )
}

/// The call ended without doing what it was asked: it failed, or an
/// acceptance integrated nothing.
pub(super) fn needs_attention(call: &ToolCall) -> bool {
    (call.failed() && !questions_declined(call))
        || matches!(call.view(), ResultView::Accept(view) if view.needs_attention())
}

/// Frame of a borderless output block inside an attached tool card.
pub(super) fn flat_frame(p: &Palette, mono: &SharedString, scale: f32) -> Div {
    div()
        .w_full()
        .px_3()
        .py_2()
        .font_family(mono.clone())
        .text_size(kit::mono_px_at(scale, CODE_PX))
        .line_height(kit::mono_px_at(scale, TOOL_LINE_H))
        .text_color(p.muted)
}

/// Borderless output block inside an attached tool card: `text`, a
/// selectable text per line.
pub(super) fn flat_text(text: &str, p: &Palette, mono: &SharedString, scale: f32) -> Div {
    flat_frame(p, mono, scale).children(text.lines().map(|line| selectable::text(line.to_owned())))
}

/// First line of an attached card (the shell command, the fetched URL):
/// a dim prefix, the full value, and the desktop's thin rule
/// (`.session-tool-terminal-command-line::after`) under it.
pub(super) fn card_heading(
    prefix: &'static str,
    value: impl IntoElement,
    p: &Palette,
    mono: &SharedString,
    scale: f32,
) -> Div {
    v_flex()
        .w_full()
        .child(
            h_flex()
                .items_start()
                .gap_2()
                .px_3()
                .pt_2()
                .font_family(mono.clone())
                .text_size(kit::mono_px_at(scale, CODE_PX))
                .child(div().flex_none().text_color(p.dim).child(prefix))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_semibold()
                        .text_color(p.text.opacity(0.88))
                        .child(value),
                ),
        )
        .child(
            div()
                .w_full()
                .px(kit::rpx(17.6))
                .pt(kit::rpx(6.4))
                .child(div().w_full().h(px(1.)).bg(p.dim.opacity(0.35))),
        )
}

/// Fixed-height scroll block of an attached card, with always-visible
/// scrollbars on the axes that overflow (none when the content fits).
///
/// It also keeps the wheel to itself while it can scroll on that axis (CSS
/// `overscroll-behavior: contain`, as in the desktop): GPUI bubbles the wheel
/// to every scroll container under the pointer, so the transcript would
/// otherwise scroll too. Its own scroll listener is registered after this one
/// and runs first. The overflow comes from the scroll handle, i.e. the real
/// layout, so blocks that fit let the wheel through to the transcript.
pub(super) fn scroll_area(
    key: String,
    max_h: f32,
    axis: ScrollbarAxis,
    child: impl IntoElement,
    rc: &RenderCtx,
) -> FadingScroll {
    let handle = rc.block_scroll(&key);
    let watch = handle.clone();
    let area = div()
        .id(SharedString::from(key.clone()))
        .w_full()
        // The blocks hold code and are so many code lines tall: they follow
        // the code size, like the lines in them.
        .max_h(rc.mono_px(max_h))
        .track_scroll(&handle)
        .map(|el| match axis {
            ScrollbarAxis::Vertical => el.overflow_y_scroll(),
            ScrollbarAxis::Horizontal => el.overflow_x_scroll(),
            ScrollbarAxis::Both => el.overflow_scroll(),
        })
        .on_scroll(move |ev, _, cx| {
            let (d, max) = (ev.delta.pixel_delta(px(16.)), watch.max_offset());
            if (d.y != px(0.) && max.y > px(0.)) || (d.x != px(0.) && max.x > px(0.)) {
                cx.stop_propagation();
            }
        })
        .child(child);
    let area = rc
        .smooth_scroll
        .region(SharedString::from(key.clone()), area)
        .into_any_element();
    let bar = Scrollbar::new(&handle)
        .id(SharedString::from(format!("{key}-bar")))
        .axis(axis)
        .mode(ScrollbarMode::Always)
        .viewport_from_layout();
    FadingScroll {
        key,
        area,
        bar: Some(bar),
    }
}

/// A scroll block whose scrollbars fade in while the pointer is anywhere over
/// it and fade out when it leaves (the library's own Hover mode only reacts
/// to the thin bar itself, and switches without easing).
#[derive(IntoElement)]
pub(super) struct FadingScroll {
    key: String,
    area: AnyElement,
    bar: Option<Scrollbar>,
}

impl RenderOnce for FadingScroll {
    fn render(mut self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let fade = window.use_keyed_state(
            SharedString::from(format!("{}-fade", self.key)),
            cx,
            |_, _| kit::Fade::default(),
        );
        let opacity = kit::fade_opacity(&fade, window, cx);
        let weak = fade.downgrade();
        div()
            .id(SharedString::from(format!("{}-wrap", self.key)))
            .relative()
            .w_full()
            .on_hover(move |hovered, _, cx| {
                let reduce = cx.reduce_motion();
                let _ = weak.update(cx, |f, cx| {
                    if f.show(*hovered, crate::util::now_ms(), reduce) {
                        cx.notify();
                    }
                });
            })
            .child(self.area)
            .children(
                self.bar
                    .take()
                    .map(|bar| div().absolute().inset_0().opacity(opacity).child(bar)),
            )
    }
}

pub(super) fn flat_note(text: &'static str, p: &Palette) -> Div {
    div().px_3().py_2().text_xs().text_color(p.dim).child(text)
}

/// Body of an attached tool card, flush with the header.
pub(super) fn attached_content(call: &ToolCall, rc: &RenderCtx) -> Div {
    let p = &rc.p;
    if !has_own_card(call) {
        return tool_cards::tool_card(call, rc);
    }
    if is_question(call) {
        return tool_cards::question_card(call, rc);
    }
    if is_skill(call)
        && !call.failed()
        && let Some(skill) = SkillContent::parse(call.output())
    {
        return render_skill_content(call, &skill, rc);
    }
    if !call.failed()
        && let Some(brief) = DelegateBrief::parse(call)
    {
        return render_delegate_content(call, &brief, rc);
    }
    let output = call.output();
    let body = v_flex().w_full();
    if matches!(call.view(), ResultView::Patch(_)) && !call.failed() {
        return body.child(render_diff_card(call, rc));
    }
    if !call.diffs.is_empty() {
        return body.child(render_diff_card(call, rc)).when(
            call.failed() && !output.trim().is_empty(),
            |el| {
                let (text, more) =
                    clipped_with_more(&call.id, output, rc.density.output_lines(), rc);
                el.child(
                    flat_text(&text, p, &rc.mono, rc.mono_scale)
                        .border_t_1()
                        .border_color(p.border)
                        .text_color(p.danger),
                )
                .children(more)
            },
        );
    }
    if !call.failed() {
        match call.view() {
            ResultView::Search(search) => return tool_cards::search_attached(call, search, rc),
            ResultView::Outline(outline) => {
                return tool_cards::outline_attached(call, outline, rc);
            }
            ResultView::Paths(paths) => return tool_cards::paths_attached(call, paths, rc),
            ResultView::Accept(view) => return tool_cards::accept_card(call, view, rc),
            _ => {}
        }
    }
    if is_shell(call) {
        // The header shows the command truncated; the full one heads the output.
        return match call.view() {
            ResultView::Shell(shell) => tool_cards::shell_card(call, shell, rc),
            // No envelope: a result that is not the shell's JSON, or an
            // error, as text.
            _ => body
                .children(tool_cards::shell_heading(call, rc))
                .child(shell_plain(call, rc)),
        };
    }
    if is_fetch(call) {
        // The URL is the (clickable) row header; the parameters only repeat
        // it, so the card shows just the page, with clickable links.
        let id = &call.id;
        return body.child(if output.trim().is_empty() {
            flat_note(
                if call.running() {
                    "Fetching…"
                } else {
                    "No content."
                },
                p,
            )
            .into_any_element()
        } else {
            let (text, more) = clipped_with_more(id, output, rc.density.read_lines(), rc);
            let block = flat_frame(p, &rc.mono, rc.mono_scale)
                .when(call.failed(), |el| el.text_color(p.danger))
                // A line with a link keeps the link's click; the others
                // select and copy.
                .children(
                    text.lines()
                        .enumerate()
                        .map(|(ix, line)| {
                            if link_ranges(line).is_empty() {
                                selectable::text(line.to_owned()).into_any_element()
                            } else {
                                linked_text(
                                    SharedString::from(format!("fetch-out-{id}-{ix}")),
                                    line.to_owned(),
                                    p,
                                )
                                .into_any_element()
                            }
                        })
                        .collect::<Vec<_>>(),
                );
            v_flex()
                .w_full()
                .child(scroll_area(
                    format!("fetch-scroll-{id}"),
                    rc.density.read_block_h(),
                    ScrollbarAxis::Vertical,
                    block,
                    rc,
                ))
                .children(more)
                .into_any_element()
        });
    }
    if is_read(call)
        && let Some(image) = read_image::read_image_card(call, rc)
    {
        return body.child(image);
    }
    if output.trim().is_empty() {
        return body.child(flat_note(
            if call.running() {
                "Waiting for read output…"
            } else {
                "No read output available."
            },
            p,
        ));
    }
    if call.failed() {
        let (text, more) = clipped_with_more(&call.id, output, rc.density.output_lines(), rc);
        return body
            .child(flat_text(&text, p, &rc.mono, rc.mono_scale).text_color(p.danger))
            .children(more);
    }
    let path = call.summary();
    let code = code::read_output(
        &format!("read-{}", call.id),
        output,
        Some(path.as_str()).filter(|s| !s.is_empty()),
        line_cap(&call.id, rc.density.read_lines(), rc),
        true,
        &rc.syntax,
        p,
        &rc.mono,
        rc.mono_scale,
    );
    body.child(scroll_area(
        format!("read-scroll-{}", call.id),
        rc.density.read_block_h(),
        ScrollbarAxis::Vertical,
        code,
        rc,
    ))
    .children(more_lines(
        &call.id,
        code::read_line_count(output),
        rc.density.read_lines(),
        rc,
    ))
}

/// A shell call's result that is not the JSON envelope (an error, or a
/// result of an older agent): its text, coloured by the terminal sequences.
pub(super) fn shell_plain(call: &ToolCall, rc: &RenderCtx) -> AnyElement {
    let p = &rc.p;
    // A view other than text (a result the parser shaped before the call
    // was known as a shell call) still shows its output, as text.
    let parsed;
    let text = match call.view() {
        ResultView::Text(text) => &text.styled,
        _ => {
            parsed = crate::session::ansi::StyledText::parse(call.output());
            &parsed
        }
    };
    if text.is_empty() {
        return flat_note(
            if call.running() {
                "Waiting for output…"
            } else {
                "No output."
            },
            p,
        )
        .into_any_element();
    }
    let max = rc.density.output_lines();
    let cap = line_cap(&call.id, max, rc);
    let block = flat_frame(p, &rc.mono, rc.mono_scale)
        .when(call.failed(), |el| el.text_color(p.danger))
        .children((0..text.line_count().min(cap)).map(|ix| tool_cards::ansi_line(text, ix, p)));
    v_flex()
        .w_full()
        .child(scroll_area(
            format!("term-{}", call.id),
            rc.density.terminal_block_h(),
            ScrollbarAxis::Vertical,
            block,
            rc,
        ))
        .children(more_lines(&call.id, text.line_count(), max, rc))
        .into_any_element()
}

/// Left-bordered, indented detail area under a reasoning row (desktop
/// `.session-tool-content`).
pub(super) fn detail_well(p: &Palette) -> Div {
    div()
        .ml(kit::rpx(28.))
        .mt_1()
        .mb_2()
        .pl_3()
        .border_l_1()
        .border_color(p.border.opacity(0.8))
}

/// Fill and border of the pills of the activity dock (the activity bar, the
/// waiting-messages bubble, the scroll-to-latest button). Over a material they
/// are faint pills like the composer under them: `chip` with a `border`
/// hairline, and no glow (there is no page colour to glow with). Otherwise
/// they are `bg` with the halo shadows, which the caller adds, so the border
/// is `None`.
pub(super) fn dock_fill(p: &Palette, glass: bool) -> (Hsla, Option<Hsla>) {
    if glass {
        (p.chip, Some(p.border))
    } else {
        (p.bg, None)
    }
}

/// Frame of an attached tool card, and the card's **only fill**.
///
/// Over a translucent palette (the quick panel over a material) every layer
/// that paints `p.bg` darkens the material again, so the blocks inside the
/// card (`FadingScroll`, `flat_frame`, `flat_note`, `card_heading`, the flat
/// code card) paint nothing and let this fill show through. Do not add a
/// background to them.
pub(super) fn tool_card_frame(p: &Palette) -> Div {
    v_flex()
        .mt_1()
        .mb_2()
        .rounded(kit::rpx(8.))
        .border_1()
        .border_color(p.border.opacity(0.8))
        .overflow_hidden()
        .bg(p.bg)
}

/// The status mark at the end of a tool row: a spinner while it runs, a warning
/// when it needs attention, a quiet mark for declined questions, else a check.
fn tool_status(call: &ToolCall, rc: &RenderCtx) -> AnyElement {
    let p = &rc.p;
    if call.running() {
        kit::spinner(
            SharedString::from(format!("tspin-{}", call.id)),
            13.,
            p.running,
        )
        .into_any_element()
    } else if needs_attention(call) {
        // Yellow like the desktop's `.session-tool-status-failed` and the
        // group's failed count; an acceptance that integrated nothing too.
        kit::icon(IconName::TriangleAlert, 13., p.running).into_any_element()
    } else if questions_declined(call) {
        // Declined questions: a quiet mark, not a failure.
        kit::icon(IconName::CircleOff, 13., p.dim).into_any_element()
    } else {
        kit::icon(IconName::Check, 13., p.success).into_any_element()
    }
}

/// The notes after a tool row's subtitle: an acceptance's delegate and commit,
/// a question's state, the line counts, a generic call's result size, the exit
/// code and the delegate pill.
fn tool_row_meta(el: Stateful<Div>, call: &ToolCall, rc: &RenderCtx) -> Stateful<Div> {
    let p = &rc.p;
    let accepted = accepted_delegation(call, rc);
    let generic = !has_own_card(call);
    // A clean exit is noise except to developers (desktop `terminalExitCode`).
    let exit = call.exit_code().filter(|c| *c != 0 || rc.developer);
    let (adds, dels) = call.stats;
    el
        // An acceptance's delegate (the pill opens its session), the result
        // it merges when the subtitle is the objective, and its outcome.
        .when_some(
            accepted.and_then(|d| Some((d, d.agent.clone()?))),
            |el, (d, agent)| {
                el.child(child_pill(
                    format!("accept-pill-{}", call.id),
                    agent,
                    d.child_session.clone(),
                    rc,
                ))
            },
        )
        .when_some(
            accepted
                .filter(|d| d.objective.is_some())
                .and(call.input.as_ref().and_then(AcceptArgs::of)),
            |el, args| {
                el.child(
                    div()
                        .flex_none()
                        .font_family(rc.mono.clone())
                        .text_color(p.dim)
                        .child(args.short_commit()),
                )
            },
        )
        // A question waiting for the user, or how they left it.
        .when_some(
            is_question(call)
                .then(|| match call.view() {
                    _ if call.running() => Some(("waiting for you", p.running)),
                    ResultView::Answers(AnswersView::Declined) => Some(("declined", p.dim)),
                    ResultView::Answers(AnswersView::Cancelled) => Some(("cancelled", p.dim)),
                    _ => None,
                })
                .flatten(),
            |el, (note, tone)| {
                let selector = format!("tool-meta-{}", call.id);
                el.child(
                    div()
                        .flex_none()
                        .font_family(rc.mono.clone())
                        .text_color(tone)
                        .debug_selector(move || selector)
                        .child(note),
                )
            },
        )
        .when_some(
            match call.view() {
                ResultView::Accept(view) => Some(view),
                _ => None,
            },
            |el, view| {
                let selector = format!("tool-meta-{}", call.id);
                el.child(
                    div()
                        .flex_none()
                        .font_family(rc.mono.clone())
                        .text_color(if view.needs_attention() {
                            p.running
                        } else {
                            p.dim
                        })
                        .debug_selector(move || selector)
                        .child(view.row_note()),
                )
            },
        )
        .when(adds > 0 || dels > 0, |el| {
            el.child(
                h_flex()
                    .gap_1()
                    .font_family(rc.mono.clone())
                    .when(adds > 0, |el| {
                        el.child(div().text_color(p.success).child(format!("+{adds}")))
                    })
                    .when(dels > 0, |el| {
                        el.child(div().text_color(p.danger).child(format!("-{dels}")))
                    }),
            )
        })
        // A generic call's result size, where an edit shows its line counts.
        .when_some(
            generic.then(|| tool_cards::result_meta(call)).flatten(),
            |el, meta| {
                let selector = format!("tool-meta-{}", call.id);
                el.child(
                    div()
                        .flex_none()
                        .font_family(rc.mono.clone())
                        .text_color(p.dim)
                        .debug_selector(move || selector)
                        .child(meta),
                )
            },
        )
        .when_some(exit, |el, code| {
            let selector = format!("tool-exit-{}", call.id);
            el.child(
                if code == 0 {
                    kit::chip("exit 0", p)
                } else {
                    kit::tone_chip(format!("exit {code}"), p.danger)
                }
                .debug_selector(move || selector),
            )
        })
        // The delegate's name lives only here (desktop session pill); once the
        // child session is known, the pill opens it.
        .when_some(
            DelegateBrief::parse(call).and_then(|b| b.target),
            |el, target| el.child(delegate_pill(call, target, rc)),
        )
}

/// The trailing slot of a tool row: the status, which an expandable row swaps for
/// the expand chevron on hover, and the click that toggles the card.
fn tool_row_trailing(
    el: Stateful<Div>,
    call: &ToolCall,
    rc: &RenderCtx,
    status: AnyElement,
    (expandable, open, fetch_args): (bool, bool, bool),
) -> Stateful<Div> {
    let p = &rc.p;
    let (id, weak) = (call.id.clone(), rc.weak.clone());
    if !expandable {
        el.child(status)
    } else {
        el.group(TOOL_ROW_GROUP)
            .child(
                div()
                    .relative()
                    .flex_none()
                    .size(kit::rpx(13.))
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .group_hover(TOOL_ROW_GROUP, |s| s.invisible())
                            .child(status),
                    )
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .invisible()
                            .group_hover(TOOL_ROW_GROUP, |s| s.visible())
                            .child(kit::icon(
                                if open {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                },
                                13.,
                                p.dim,
                            )),
                    ),
            )
            .on_click(move |_, _, cx| {
                toggle_expanded(&weak, id.clone(), cx);
                if fetch_args {
                    let id = id.clone();
                    let _ =
                        weak.update(cx, |this, cx| this.load_tool_content(&id, "arguments", cx));
                }
            })
    }
}

pub(super) fn render_tool(call: &ToolCall, rc: &RenderCtx) -> AnyElement {
    let p = &rc.p;
    let hover = p.card_hover.opacity(0.55);
    let open = rc.expanded.contains(&call.id);
    let expandable = !call.diffs.is_empty()
        || !call.output().trim().is_empty()
        || call.image.is_some()
        || !call.args().rows.is_empty();
    let status = tool_status(call, rc);
    // Every call opens as a card attached to its row: its own card, or the
    // generic one, under the same header strip.
    let attached = open && expandable;
    let generic = !has_own_card(call);
    // Opening an edit whose arguments a load shortened fetches them, so its
    // diff can be built (desktop `editNeedsFullArguments`).
    let fetch_args = !open
        && rc.tool_fetch.content
        && call.is_edit()
        && call.truncated_args.is_some()
        && call.fetch.is_none();
    let strip = (open && expandable)
        .then(|| truncation_strip(call, rc))
        .flatten();
    let row_selector = format!("tool-row-{}", call.id);
    // The HUD shows a tool call as a one-line chip: a faint white fill that
    // is as wide as its text, with no border (design D15).
    let chip = rc.density.is_compact() && !attached;
    let progress = if open {
        None
    } else {
        tool_progress(call, rc.tool_inventory.as_deref())
    };
    let url = fetch_url(call).filter(|_| is_fetch(call) && progress.is_none());
    let row = h_flex()
        .id(SharedString::from(format!("tool-{}", call.id)))
        .debug_selector(move || row_selector)
        .gap_2()
        .px_1p5()
        .min_h(kit::rpx(if rc.density.is_compact() { 26. } else { 29. }))
        .when(!attached, |el| {
            el.rounded(kit::rpx(rc.density.chip_radius()))
        })
        .when(chip, |el| el.bg(p.chip).max_w_full())
        // Open + attached: the row becomes the card's header strip.
        .when(attached, |el| {
            el.bg(p.card.opacity(0.88))
                .border_b_1()
                .border_color(p.border.opacity(0.8))
        })
        .when(expandable, |el| {
            el.cursor_pointer().hover(move |s| s.bg(hover))
        })
        .text_xs()
        .child(
            div()
                .w(kit::rpx(20.))
                .flex_none()
                .flex()
                .justify_center()
                .child(kit::icon(tool_icon(call), 14., p.dim)),
        )
        .child(
            div()
                .flex_none()
                .font_medium()
                .text_color(p.text.opacity(0.88))
                .child(tool_label(call)),
        )
        .child(match url {
            // A fetch's URL opens in the browser; the rest of the row toggles.
            Some(url) => h_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .id(SharedString::from(format!("fetch-link-{}", call.id)))
                        .min_w_0()
                        .truncate()
                        .font_family(rc.mono.clone())
                        .text_color(p.dim)
                        .cursor_pointer()
                        .hover(|s| s.underline())
                        .child(compact(&url))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            cx.open_url(&url);
                        }),
                )
                .into_any_element(),
            None => div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_family(rc.mono.clone())
                .text_color(p.dim)
                .child(tool_row_preview(progress, || {
                    // An acceptance names the delegation it merges.
                    accepted_delegation(call, rc)
                        .and_then(|d| d.objective.clone())
                        .unwrap_or_else(|| tool_preview(call, &rc.cwd))
                }))
                .into_any_element(),
        })
        .map(|el| tool_row_meta(el, call, rc))
        .map(|el| tool_row_trailing(el, call, rc, status, (expandable, open, fetch_args)));
    let card_selector = format!("tool-card-{}", call.id);
    if attached {
        return tool_card_frame(p)
            .debug_selector(move || card_selector)
            .child(row)
            .children(strip)
            // The card's text selects and copies as one piece.
            .child(selectable::block(
                SharedString::from(format!("sel-{}", call.id)),
                attached_content(call, rc),
            ))
            // GPUI clips children to rectangles, so tinted diff rows would show
            // square corners past the rounded border: paint the transcript
            // background over them (inner radius = 8 - 1px border). The
            // border itself paints after the children, on top.
            .child(kit::corner_mask(7., p.bg))
            .into_any_element();
    }
    // Collapsed, a failed call shows a line of its error under the row.
    let preview = (!open)
        .then(|| {
            tool_cards::shell_preview(call, rc)
                .or_else(|| tool_cards::accept_preview(call, rc))
                .or_else(|| {
                    generic
                        .then(|| tool_cards::error_preview(call, rc))
                        .flatten()
                })
        })
        .flatten();
    v_flex()
        .when(rc.density.is_compact(), |el| el.items_start())
        .child(row)
        .children(preview)
        .into_any_element()
}

/// "Output shortened" with "Show full output" (desktop
/// `session-tool-truncated`): a windowed load cut this call's result or
/// arguments, and the agent can return them whole.
pub(super) fn truncation_strip(call: &ToolCall, rc: &RenderCtx) -> Option<AnyElement> {
    use crate::session::ContentFetch;

    let (part, bytes, noun) = match (call.truncated_result, call.truncated_args) {
        (Some(bytes), _) => ("result", bytes, "output"),
        (None, Some(bytes)) => ("arguments", bytes, "parameters"),
        (None, None) => return None,
    };
    let p = &rc.p;
    let id = call.id.clone();
    let weak = rc.weak.clone();
    let load = move |id: String| {
        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            let id = id.clone();
            let _ = weak.update(cx, |this, cx| this.load_tool_content(&id, part, cx));
        }
    };
    let action: AnyElement = match &call.fetch {
        Some(ContentFetch::Loading(_)) => h_flex()
            .gap_1p5()
            .child(kit::spinner(
                SharedString::from(format!("tc-spin-{}", call.id)),
                12.,
                p.muted,
            ))
            .child(format!("Loading full {noun}…"))
            .into_any_element(),
        _ if !rc.tool_fetch.content => div().into_any_element(),
        Some(ContentFetch::Failed(_)) => kit::flat_btn(
            SharedString::from(format!("tc-retry-{}", call.id)),
            true,
            true,
            p,
        )
        .h(kit::rpx(24.))
        .child("Try again")
        .on_click(load(id))
        .into_any_element(),
        None => kit::flat_btn(
            SharedString::from(format!("tc-load-{}", call.id)),
            true,
            true,
            p,
        )
        .h(kit::rpx(24.))
        .child(kit::icon(IconName::ChevronsDown, 13., p.text))
        .child(format!("Show full {noun}"))
        .on_click(load(id))
        .into_any_element(),
    };
    let error = match &call.fetch {
        Some(ContentFetch::Failed(error)) => Some(error.clone()),
        _ => None,
    };
    Some(
        v_flex()
            .gap_1()
            .px_2p5()
            .py_1p5()
            .text_xs()
            .text_color(p.muted)
            .child(
                h_flex()
                    .gap_2()
                    .child(kit::icon(IconName::Scissors, 12., p.dim))
                    .child(div().flex_1().min_w_0().child(format!(
                        "{} shortened · {} in full",
                        if part == "result" {
                            "Output"
                        } else {
                            "Parameters"
                        },
                        crate::util::human_size(bytes)
                    )))
                    .child(action),
            )
            .children(error.map(|e| div().text_color(p.danger).child(e)))
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests;
