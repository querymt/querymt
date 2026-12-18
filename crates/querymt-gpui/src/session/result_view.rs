//! What the transcript shows of a tool call's arguments and result (design
//! D1, D3, D6, D7, D9).
//!
//! Pure and UI-free. [`ResultView::of`] decides the shape of a result and
//! parses it once, when the result arrives (`ToolCall::set_output`);
//! [`ArgsView::of`] does the same for the arguments. Rendering only draws
//! the prepared data. Highlight colours are not part of it: the UI derives
//! them from the text, language and theme.

use serde_json::Value;

use super::accept::{self, AcceptView};
use super::ansi::StyledText;
use super::fit::{self, Fitted};
use super::patch::{self, TurnPatch};
use super::question::{self, AnswersView, Question};

/// Shape detection looks no further than this many bytes; larger results
/// stay text (shell envelopes excepted: they are cut by the agent).
pub const MAX_PARSE_BYTES: usize = 1024 * 1024;

#[cfg(test)]
thread_local! {
    static OF_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A tool result, shaped for the card that shows it.
#[derive(Clone, Debug)]
pub enum ResultView {
    Text(TextView),
    Shell(ShellView),
    Json(JsonView),
    /// A unified or Git patch, one section per file.
    Patch(TurnPatch),
    Search(SearchView),
    Paths(PathsView),
    /// The structural outline of a file (the `index` tool).
    Outline(OutlineView),
    /// The outcome of `accept_delegation_result`, read from its text.
    Accept(AcceptView),
    /// The answers to the `question` tool, or its decline or cancel.
    Answers(AnswersView),
}

impl Default for ResultView {
    fn default() -> Self {
        ResultView::Text(TextView::default())
    }
}

/// A result shown as text: terminal colours applied, the columns of
/// tab-separated lines aligned, and where each line's wrapped rows continue.
#[derive(Clone, Debug, Default)]
pub struct TextView {
    pub styled: StyledText,
    /// One per line of `styled`: the byte offset its wrapped rows continue
    /// under (the last column of a tab-separated row, else two characters
    /// past its indentation), 0 for none.
    pub hangs: Vec<usize>,
}

impl TextView {
    /// `text` as a terminal shows it; `align`: line up its tab-separated
    /// columns (bounded results only).
    fn of(text: &str, align: bool) -> Self {
        let aligned = align.then(|| fit::align_tabs(text)).flatten();
        let styled = StyledText::parse(aligned.as_ref().map_or(text, |(t, _)| t.as_str()));
        let hangs = (0..styled.line_count())
            .map(|ix| {
                aligned
                    .as_ref()
                    .and_then(|(_, hangs)| hangs.get(ix).copied().flatten())
                    .unwrap_or_else(|| fit::hang_of(styled.line(ix)))
            })
            .collect();
        Self { styled, hangs }
    }
}

/// The `{exit_code, stdout, stderr}` envelope of the shell tool.
#[derive(Clone, Debug, Default)]
pub struct ShellView {
    pub stdout: StyledText,
    pub stderr: StyledText,
    pub exit: Option<i64>,
    /// The last non-empty line of stderr, else of stdout.
    pub preview: Option<String>,
    /// What the result says besides the output, shown below it: the
    /// envelope's `note` (a timeout) and the text after the envelope (the
    /// agent's truncation notice). The notice names the full-output file
    /// when one was saved, or the error saving it; with discarded overflow
    /// storage it names neither and the full output is not recoverable.
    pub notes: Vec<String>,
    /// The envelope laid out as JSON, when the tool is not the shell: a tool
    /// without a card of its own shows its result as it came.
    pub json: Option<Fitted>,
}

impl ShellView {
    /// stdout, then stderr, as plain text: what Copy puts on the clipboard.
    pub fn copy_text(&self) -> String {
        let mut text = self.stdout.text.clone();
        if !self.stderr.is_empty() {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&self.stderr.text);
        }
        text
    }

    pub fn has_output(&self) -> bool {
        !self.stdout.is_empty() || !self.stderr.is_empty()
    }
}

#[derive(Clone, Debug)]
pub struct JsonView {
    /// The value laid out for [`fit::RESULT_WIDTH`] columns.
    pub layout: Fitted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HitKind {
    Match,
    Context,
    /// The `--` between two context groups.
    Gap,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub line: Option<u64>,
    pub text: String,
    pub kind: HitKind,
    /// The reference type and symbol of a `find_references` hit.
    pub label: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchFile {
    pub path: String,
    pub hits: Vec<Hit>,
}

impl SearchFile {
    pub fn matches(&self) -> usize {
        self.hits
            .iter()
            .filter(|h| h.kind == HitKind::Match)
            .count()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchView {
    pub files: Vec<SearchFile>,
    /// The tool's summary or "Results capped" line, without the parentheses.
    pub summary: Option<String>,
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathEntry {
    pub path: String,
    pub depth: usize,
    pub dir: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PathsView {
    /// The root line of an `ls` result.
    pub root: Option<String>,
    pub entries: Vec<PathEntry>,
    pub summary: Option<String>,
    pub truncated: bool,
}

/// One item of an outline: its label (a declaration, on one line), the
/// lines it spans and how deep it is nested (1: a top-level item).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutlineEntry {
    pub label: String,
    pub start: u64,
    pub end: u64,
    pub depth: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutlineSection {
    /// `imports`, `types`, `functions`, `tests`, … as the tool names it.
    pub name: String,
    pub entries: Vec<OutlineEntry>,
}

/// The `index` tool's outline: `path:` and `language:`, then sections of
/// `- label [start-end]` items, nested by indent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutlineView {
    pub path: String,
    pub language: String,
    pub sections: Vec<OutlineSection>,
}

impl OutlineView {
    pub fn items(&self) -> usize {
        self.sections.iter().map(|s| s.entries.len()).sum()
    }

    /// The last line any item reaches: about the length of the file.
    pub fn last_line(&self) -> u64 {
        self.sections
            .iter()
            .flat_map(|s| &s.entries)
            .map(|e| e.end)
            .max()
            .unwrap_or(0)
    }
}

impl ResultView {
    /// The view of `text`, the result of tool `name` of ACP kind `kind`
    /// (`failed`: the call failed, and `text` is its error).
    /// The name and kind break ties: a `glob` or `ls` name admits a path
    /// list without a summary, kind `search` or a search tool a hit list
    /// without one.
    pub fn of(name: &str, kind: &str, failed: bool, text: &str) -> Self {
        #[cfg(test)]
        OF_CALLS.with(|c| c.set(c.get() + 1));

        let trimmed = text.trim();
        let lower = strip_run(name);
        let shell = is_shell_tool(kind, name);
        // Larger results stay text unparsed, except the envelope of the
        // shell tool, which the agent bounds.
        let parse = text.len() <= MAX_PARSE_BYTES;
        if (parse || shell)
            && trimmed.starts_with('{')
            && let Some((value, rest)) = if shell {
                leading_json(trimmed)
            } else {
                serde_json::from_str::<Value>(trimmed)
                    .ok()
                    .map(|value| (value, ""))
            }
            && let Some(mut envelope) = shell_envelope(&value)
        {
            let rest = rest.trim();
            if !rest.is_empty() {
                envelope.notes.push(rest.to_owned());
            }
            if !shell {
                envelope.json = Some(fit::json(&value, fit::RESULT_WIDTH));
            }
            return ResultView::Shell(envelope);
        }
        // The questions' answers, and a decline or cancel, which fails the
        // call but is the user's choice, not an error.
        if lower == question::TOOL
            && parse
            && let Some(view) = AnswersView::parse(text, failed)
        {
            return ResultView::Answers(view);
        }
        // A failed call shows its error as text, whatever the text looks
        // like; so does a shell call (kind `execute`) without the envelope:
        // the shell card shows text (design D2).
        if !failed && !shell && parse {
            if lower == accept::TOOL
                && let Some(view) = AcceptView::parse(text)
            {
                return ResultView::Accept(view);
            }
            if (trimmed.starts_with('{') || trimmed.starts_with('['))
                && let Some(json) = json_view(trimmed)
            {
                return ResultView::Json(json);
            }
            let name = lower.as_str();
            if name == "index"
                && let Some(outline) = parse_outline(text)
            {
                return ResultView::Outline(outline);
            }
            if let Some(patch) = patch::from_unified(text) {
                return ResultView::Patch(patch);
            }
            let search_tool = matches!(name, "search_text" | "find_references" | "grep");
            if let Some(search) = parse_search(text, search_tool || kind == "search") {
                return ResultView::Search(search);
            }
            if let Some(paths) = parse_paths(text, matches!(name, "glob" | "ls")) {
                return ResultView::Paths(paths);
            }
        }
        ResultView::Text(TextView::of(text, parse))
    }

    /// How many times [`ResultView::of`] ran on this thread (tests).
    #[cfg(test)]
    pub fn of_calls() -> usize {
        OF_CALLS.with(std::cell::Cell::get)
    }

    pub fn exit(&self) -> Option<i64> {
        match self {
            ResultView::Shell(shell) => shell.exit,
            _ => None,
        }
    }
}

/// `value` lowercased and trimmed, without a leading `run ` (ACP titles
/// such as `Run bash`).
pub fn strip_run(value: &str) -> String {
    let lower = value.trim().to_lowercase();
    lower
        .strip_prefix("run ")
        .unwrap_or(&lower)
        .trim()
        .to_string()
}

/// Whether a call of ACP `kind` and tool `name` (or title) is a shell call:
/// the one rule the parser and the transcript's shell card share.
pub fn is_shell_tool(kind: &str, name: &str) -> bool {
    matches!(strip_run(kind).as_str(), "execute" | "shell")
        || matches!(strip_run(name).as_str(), "shell" | "execute" | "bash")
}

/// The JSON value `text` starts with, and the text after it. A long shell
/// result is the envelope followed by the agent's truncation notice.
fn leading_json(text: &str) -> Option<(Value, &str)> {
    let mut values = serde_json::Deserializer::from_str(text).into_iter::<Value>();
    let value = values.next()?.ok()?;
    Some((value, &text[values.byte_offset()..]))
}

fn shell_envelope(value: &Value) -> Option<ShellView> {
    let out = value.get("stdout").and_then(Value::as_str);
    let err = value.get("stderr").and_then(Value::as_str);
    if out.is_none() && err.is_none() {
        return None;
    }
    let stdout = StyledText::parse(out.unwrap_or_default());
    let stderr = StyledText::parse(err.unwrap_or_default());
    let preview = stderr
        .last_non_empty_line()
        .or_else(|| stdout.last_non_empty_line())
        .map(|l| l.trim().to_owned());
    let notes = value
        .get("note")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|note| !note.is_empty())
        .map(|note| vec![note.to_owned()])
        .unwrap_or_default();
    Some(ShellView {
        stdout,
        stderr,
        exit: value.get("exit_code").and_then(Value::as_i64),
        preview,
        notes,
        json: None,
    })
}

fn json_view(trimmed: &str) -> Option<JsonView> {
    let value: Value = serde_json::from_str(trimmed).ok()?;
    if !matches!(value, Value::Object(_) | Value::Array(_)) {
        return None;
    }
    Some(JsonView {
        layout: fit::json(&value, fit::RESULT_WIDTH),
    })
}

/// A scalar as shown: strings as they are, the rest as JSON.
pub fn scalar_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// `(inner, truncated)` of a summary line `(…)` whose parts are `parts`.
fn summary_of(line: &str, shape: impl Fn(&[&str]) -> bool) -> Option<(String, bool)> {
    let inner = line.strip_prefix('(')?.strip_suffix(')')?;
    let parts: Vec<&str> = inner.split(", ").collect();
    if !shape(&parts) {
        return None;
    }
    // The cut is kept as the flag, not in the text: the cards say it only
    // in developer mode.
    let truncated = parts.last() == Some(&"truncated");
    let shown = if truncated {
        &parts[..parts.len() - 1]
    } else {
        &parts[..]
    };
    Some((shown.join(", "), truncated))
}

fn counted(part: &str, words: &[&str]) -> bool {
    part.split_once(' ').is_some_and(|(n, word)| {
        !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) && words.contains(&word)
    })
}

/// `(F files, M matches[, truncated])` of search_text.
fn search_summary(line: &str) -> Option<(String, bool)> {
    summary_of(line, |p| {
        matches!(p.len(), 2 | 3)
            && counted(p[0], &["file", "files"])
            && counted(p[1], &["matches"])
            && p.get(2).is_none_or(|t| *t == "truncated")
    })
}

/// `(N matches[, truncated])` of glob, `(N entries[, truncated])` of ls.
fn paths_summary(line: &str, word: &str) -> Option<(String, bool)> {
    summary_of(line, |p| {
        matches!(p.len(), 1 | 2)
            && counted(p[0], &[word])
            && p.get(1).is_none_or(|t| *t == "truncated")
    })
}

/// `12:text` (a match) or `12-text` (context).
fn hit_prefix(line: &str) -> Option<(u64, HitKind, &str)> {
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let kind = match line.as_bytes().get(digits)? {
        b':' => HitKind::Match,
        b'-' => HitKind::Context,
        _ => return None,
    };
    Some((line[..digits].parse().ok()?, kind, &line[digits + 1..]))
}

const REFS_CAPPED: &str = "Results capped. Narrow paths or reduce symbols to see more.";

/// A `find_references` hit: `  <type> <symbol>:<line> <text>`.
fn reference_hit(line: &str) -> Option<Hit> {
    let rest = line.strip_prefix("  ")?;
    if rest.starts_with(char::is_whitespace) {
        return None;
    }
    let (kind, rest) = rest.split_once(' ')?;
    if kind.is_empty() || !kind.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return None;
    }
    let (target, text) = rest.split_once(' ').unwrap_or((rest, ""));
    let (symbol, line_no) = target.rsplit_once(':')?;
    if symbol.is_empty() {
        return None;
    }
    Some(Hit {
        line: Some(line_no.parse().ok()?),
        text: text.to_owned(),
        kind: HitKind::Match,
        label: Some(format!("{kind} {symbol}")),
    })
}

/// Grep-style output: search_text blocks, or find_references. Every line
/// must fit. `lenient` admits a result without the summary.
fn parse_search(text: &str, lenient: bool) -> Option<SearchView> {
    let mut view = SearchView::default();
    let mut file: Option<SearchFile> = None;
    let mut refs = false;
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if view.summary.is_some() {
            if line.is_empty() || line.starts_with("TIP:") {
                continue;
            }
            return None;
        }
        if line.is_empty() {
            view.files.extend(file.take());
            continue;
        }
        if let Some((summary, truncated)) = search_summary(line) {
            view.files.extend(file.take());
            view.summary = Some(summary);
            view.truncated = truncated;
            continue;
        }
        if line == REFS_CAPPED {
            view.files.extend(file.take());
            view.truncated = true;
            continue;
        }
        match file.as_mut() {
            None => {
                if line == "--" || line.starts_with(' ') || hit_prefix(line).is_some() {
                    return None;
                }
                file = Some(SearchFile {
                    path: line.to_owned(),
                    hits: Vec::new(),
                });
            }
            Some(f) => {
                let hit = if line == "--" && !refs {
                    Hit {
                        line: None,
                        text: String::new(),
                        kind: HitKind::Gap,
                        label: None,
                    }
                } else if let Some(hit) = reference_hit(line) {
                    refs = true;
                    hit
                } else if !refs && let Some((n, kind, text)) = hit_prefix(line) {
                    Hit {
                        line: Some(n),
                        text: text.to_owned(),
                        kind,
                        label: None,
                    }
                } else {
                    return None;
                };
                f.hits.push(hit);
            }
        }
    }
    view.files.extend(file.take());
    if view.files.iter().any(|f| f.hits.is_empty()) {
        return None;
    }
    match (view.summary.is_some(), view.files.is_empty()) {
        (true, _) => Some(view),
        (false, false) if lenient => Some(view),
        _ => None,
    }
}

/// A path per line (glob) or a depth-numbered tree (ls). `named` is set for
/// the glob and ls tools, which admit a list without its summary.
fn parse_paths(text: &str, named: bool) -> Option<PathsView> {
    let lines: Vec<&str> = text.lines().map(|l| l.trim_end_matches('\r')).collect();
    let last = lines.last()?;
    let (body, summary, ls) = match (
        paths_summary(last, "entries"),
        paths_summary(last, "matches"),
    ) {
        (Some(s), _) => (&lines[..lines.len() - 1], Some(s), true),
        (_, Some(s)) => (&lines[..lines.len() - 1], Some(s), false),
        _ if named => (&lines[..], None, false),
        _ => return None,
    };
    let mut view = PathsView::default();
    if let Some((summary, truncated)) = summary {
        view.summary = Some(summary);
        view.truncated = truncated;
    }
    if ls || (view.summary.is_none() && is_tree(body)) {
        let root = body.first().filter(|l| l.ends_with('/'))?;
        view.root = Some(root.to_string());
        for line in &body[1..] {
            let (depth, name) = line.split_once(' ')?;
            if depth.is_empty() || !depth.bytes().all(|b| b.is_ascii_digit()) || name.is_empty() {
                return None;
            }
            view.entries.push(PathEntry {
                dir: name.ends_with('/'),
                path: name.trim_end_matches('/').to_owned(),
                depth: depth.parse().ok()?,
            });
        }
    } else {
        for line in body {
            if !looks_like_path(line) {
                return None;
            }
            view.entries.push(PathEntry {
                dir: line.ends_with('/'),
                path: line.trim_end_matches('/').to_owned(),
                depth: 0,
            });
        }
        // Nothing but glob's own `(0 matches)` is an empty list; without
        // that summary, no paths is not a path list.
        if view.entries.is_empty() && view.summary.is_none() {
            return None;
        }
    }
    Some(view)
}

/// An `ls` body without its summary: a root line, then depth-numbered lines.
/// `[12]` or `[12-30]` at the end of `line`: the line before it, and the range.
fn outline_range(line: &str) -> Option<(&str, u64, u64)> {
    let open = line.strip_suffix(']')?.rfind('[')?;
    let range = &line[open + 1..line.len() - 1];
    let (start, end) = match range.split_once('-') {
        Some((s, e)) => (s.parse().ok()?, e.parse().ok()?),
        None => {
            let n = range.parse().ok()?;
            (n, n)
        }
    };
    Some((line[..open].trim_end(), start, end))
}

/// Joins the lines of a declaration that spans several (a signature with one
/// parameter per line) into one: no space inside brackets, no trailing comma
/// before a closing one.
fn fold_label(parts: &[&str]) -> String {
    let mut out = String::new();
    for part in parts.iter().map(|p| p.trim()).filter(|p| !p.is_empty()) {
        let closes = part.starts_with([')', ']', '>', '}']);
        if closes && out.ends_with(',') {
            out.pop();
        }
        if !out.is_empty() && !closes && !out.ends_with(['(', '[', '<', '{']) {
            out.push(' ');
        }
        out.push_str(part);
    }
    out
}

/// The `index` tool's outline; `None` when any line does not fit it.
fn parse_outline(text: &str) -> Option<OutlineView> {
    let mut lines = text.lines().map(|l| l.trim_end_matches('\r'));
    let path = lines.next()?.strip_prefix("path: ")?.trim().to_owned();
    let language = lines.next()?.strip_prefix("language: ")?.trim().to_owned();
    let mut sections: Vec<OutlineSection> = Vec::new();
    // The lines of an item whose range has not come yet, and its depth.
    let mut open: Option<(usize, Vec<&str>)> = None;
    for line in lines {
        if let Some((depth, parts)) = open.as_mut() {
            parts.push(line);
            if let Some((last, start, end)) = outline_range(line) {
                *parts.last_mut()? = last;
                let label = fold_label(parts);
                let depth = *depth;
                sections.last_mut()?.entries.push(OutlineEntry {
                    label,
                    start,
                    end,
                    depth,
                });
                open = None;
            }
            continue;
        }
        if line.trim().is_empty() {
            continue;
        }
        if !line.starts_with(' ') {
            let name = line.strip_suffix(':')?;
            if name.is_empty() || name.contains(char::is_whitespace) {
                return None;
            }
            sections.push(OutlineSection {
                name: name.to_owned(),
                entries: Vec::new(),
            });
            continue;
        }
        let indent = line.len() - line.trim_start_matches(' ').len();
        let item = line[indent..].strip_prefix("- ")?;
        if indent == 0 || indent % 2 != 0 || sections.is_empty() {
            return None;
        }
        let depth = indent / 2;
        match outline_range(item) {
            Some((label, start, end)) => sections.last_mut()?.entries.push(OutlineEntry {
                label: label.to_owned(),
                start,
                end,
                depth,
            }),
            None => open = Some((depth, vec![item])),
        }
    }
    if open.is_some() {
        return None;
    }
    Some(OutlineView {
        path,
        language,
        sections,
    })
}

fn is_tree(body: &[&str]) -> bool {
    body.len() > 1
        && body[0].ends_with('/')
        && body[1..].iter().all(|l| {
            l.split_once(' ')
                .is_some_and(|(d, _)| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
        })
}

fn looks_like_path(line: &str) -> bool {
    !line.is_empty()
        && line.len() < 4096
        && line.trim() == line
        && !line.chars().any(|c| c.is_control())
}

/// The arguments of a tool call, one row per top-level key.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ArgsView {
    pub rows: Vec<ArgRow>,
    /// The input laid out as JSON for [`fit::ARGS_WIDTH`] columns; empty
    /// without arguments.
    pub fitted: Fitted,
    /// The questions of a `question` call; empty for other input.
    pub questions: Vec<Question>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArgRow {
    /// The humanised label.
    pub label: String,
    pub value: ArgValue,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArgValue {
    /// A scalar or a single-line string.
    Inline(String),
    /// A multi-line string, with the sibling `path` / `file_path` argument,
    /// which names its language.
    Block { text: String, path: Option<String> },
    /// An object or array, indented.
    Json(String),
}

impl ArgsView {
    pub fn of(input: Option<&Value>) -> Self {
        let rows = match input {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Object(map)) => {
                let path = ["path", "file_path"]
                    .iter()
                    .find_map(|k| map.get(*k).and_then(Value::as_str))
                    .map(str::to_owned);
                map.iter()
                    .map(|(key, value)| ArgRow {
                        label: humanize(key),
                        value: arg_value(value, &path),
                    })
                    .collect()
            }
            Some(other) => vec![ArgRow {
                label: "Input".into(),
                value: arg_value(other, &None),
            }],
        };
        let fitted = match input {
            Some(value) if !rows.is_empty() => fit::json(value, fit::ARGS_WIDTH),
            _ => Fitted::default(),
        };
        let questions = input.map(question::questions).unwrap_or_default();
        Self {
            rows,
            fitted,
            questions,
        }
    }
}

fn arg_value(value: &Value, path: &Option<String>) -> ArgValue {
    match value {
        Value::String(s) if s.contains('\n') => ArgValue::Block {
            text: s.clone(),
            path: path.clone(),
        },
        Value::Object(_) | Value::Array(_) => ArgValue::Json(
            serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string()),
        ),
        other => ArgValue::Inline(scalar_text(other)),
    }
}

/// `mcp_foo-bar.baz` → `Foo bar baz`: no `mcp` or `run ` prefix, separators
/// as spaces, the first letter upper case. `Tool call` when nothing is left.
pub fn humanize(value: &str) -> String {
    let mut s = value.trim();
    if s.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("mcp")) {
        s = &s[3..];
        s = s.strip_prefix(['_', ':', '.', '/', '-']).unwrap_or(s);
    }
    if s.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("run"))
        && s[3..].starts_with(char::is_whitespace)
    {
        s = s[3..].trim_start();
    }
    let words: Vec<&str> = s
        .split(|c: char| matches!(c, '_' | '.' | ':' | '/' | '-') || c.is_whitespace())
        .filter(|w| !w.is_empty())
        .collect();
    let joined = words.join(" ");
    let mut chars = joined.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => "Tool call".into(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn view(name: &str, kind: &str, text: &str) -> ResultView {
        ResultView::of(name, kind, false, text)
    }

    #[test]
    fn mcp_tool_returning_a_json_object() {
        let text = r#"{"number": 7, "title": "Crash", "labels": ["bug"]}"#;
        let ResultView::Json(json) = view("github__get_issue", "other", text) else {
            panic!("not JSON");
        };
        assert_eq!(
            json.layout.text,
            r#"{ "number": 7, "title": "Crash", "labels": ["bug"] }"#
        );
    }

    #[test]
    fn search_kind_with_grep_style_output() {
        let text = "src/a.rs\n12:let x = 1;\n(1 file, 1 matches)";
        let ResultView::Search(search) = view("grep_tool", "search", text) else {
            panic!("not a search");
        };
        assert_eq!(search.files.len(), 1);
        assert_eq!(search.files[0].path, "src/a.rs");
        assert_eq!(search.summary.as_deref(), Some("1 file, 1 matches"));
    }

    #[test]
    fn unrecognised_text_stays_text() {
        assert!(matches!(view("t", "other", "Done."), ResultView::Text(_)));
        // Log lines with a `12:` prefix are not hits.
        for text in [
            "12: starting\n13: done",
            "12:30 meeting\nsrc/a.rs\n13: x",
            "src/a.rs\nnot a hit\n(1 file, 1 matches)",
            "ok\n(2 matches)\nmore",
        ] {
            assert!(
                matches!(view("t", "search", text), ResultView::Text(_)),
                "{text:?}"
            );
            assert!(matches!(view("t", "other", text), ResultView::Text(_)));
        }
        // Without a summary these are only text unless the kind says search.
        let log = "build\n12: starting\n13- done";
        assert!(matches!(view("t", "other", log), ResultView::Text(_)));
        // Without a summary, only a search kind admits hits, and a
        // `Done.` under a glob name is a path, not text, by design.
        let bare = "src/a.rs\n12:let x = 1;";
        assert!(matches!(view("t", "other", bare), ResultView::Text(_)));
        assert!(matches!(view("t", "search", bare), ResultView::Search(_)));
    }

    #[test]
    fn two_files_with_matches_and_context() {
        let text =
            "src/a.rs\n10-fn f() {\n11:    foo();\n12-}\n\nsrc/b.rs\n3:foo\n(2 files, 2 matches)";
        let ResultView::Search(search) = view("search_text", "search", text) else {
            panic!("not a search");
        };
        assert_eq!(search.files.len(), 2);
        let a = &search.files[0];
        assert_eq!(a.matches(), 1);
        assert_eq!(
            a.hits
                .iter()
                .map(|h| (h.line, h.kind.clone()))
                .collect::<Vec<_>>(),
            vec![
                (Some(10), HitKind::Context),
                (Some(11), HitKind::Match),
                (Some(12), HitKind::Context)
            ]
        );
        assert_eq!(search.files[1].matches(), 1);
        assert_eq!(search.summary.as_deref(), Some("2 files, 2 matches"));
        assert!(!search.truncated);
    }

    #[test]
    fn context_gaps_are_kept() {
        let text = "a.rs\n1:x\n--\n9:y\n(1 file, 2 matches)";
        let ResultView::Search(search) = view("search_text", "search", text) else {
            panic!("not a search");
        };
        assert_eq!(search.files[0].hits[1].kind, HitKind::Gap);
    }

    #[test]
    fn truncated_search() {
        let text = "a.rs\n1:x\n(40 files, 500 matches, truncated)";
        let ResultView::Search(search) = view("search_text", "search", text) else {
            panic!("not a search");
        };
        assert!(search.truncated);
        // The cut is the flag; the cards say it only to developers.
        assert_eq!(search.summary.as_deref(), Some("40 files, 500 matches"));
    }

    #[test]
    fn find_references_output() {
        let text = "src/a.rs\n  reference foo:12 let x = foo();\n  definition Foo::bar:3 00003| fn bar()\n\nResults capped. Narrow paths or reduce symbols to see more.";
        let ResultView::Search(search) = view("find_references", "search", text) else {
            panic!("not a search");
        };
        let hits = &search.files[0].hits;
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].label.as_deref(), Some("reference foo"));
        assert_eq!(hits[0].line, Some(12));
        assert_eq!(hits[1].label.as_deref(), Some("definition Foo::bar"));
        assert!(search.truncated);
    }

    #[test]
    fn glob_result() {
        let ResultView::Paths(paths) = view("glob", "search", "src/a.rs\nsrc/ui/b.rs\n(2 matches)")
        else {
            panic!("not paths");
        };
        assert_eq!(paths.entries.len(), 2);
        assert_eq!(paths.entries[1].path, "src/ui/b.rs");
        assert_eq!(paths.summary.as_deref(), Some("2 matches"));
        assert!(paths.root.is_none());
        // The summary alone admits a list under any tool name.
        assert!(matches!(
            view("other", "other", "a.rs\n(1 matches)"),
            ResultView::Paths(_)
        ));
        // Without it, only a glob or ls name does.
        assert!(matches!(
            view("other", "other", "a.rs\nb.rs"),
            ResultView::Text(_)
        ));
        assert!(matches!(
            view("glob", "search", "a.rs\nb.rs"),
            ResultView::Paths(_)
        ));
    }

    #[test]
    fn ls_tree() {
        let text = "/w/p/\n0 src/\n1 main.rs\n0 Cargo.toml\n(3 entries, truncated)";
        let ResultView::Paths(paths) = view("ls", "search", text) else {
            panic!("not paths");
        };
        assert_eq!(paths.root.as_deref(), Some("/w/p/"));
        assert_eq!(
            paths.entries,
            vec![
                PathEntry {
                    path: "src".into(),
                    depth: 0,
                    dir: true
                },
                PathEntry {
                    path: "main.rs".into(),
                    depth: 1,
                    dir: false
                },
                PathEntry {
                    path: "Cargo.toml".into(),
                    depth: 0,
                    dir: false
                },
            ]
        );
        assert!(paths.truncated);
        let ResultView::Paths(empty) = view("ls", "search", "/w/p/\n(0 entries)") else {
            panic!("not paths");
        };
        assert!(empty.entries.is_empty());
        // glob's own empty summary is an empty list.
        let ResultView::Paths(none) = view("glob", "search", "(0 matches)") else {
            panic!("an empty glob is an empty path list");
        };
        assert!(none.entries.is_empty());
    }

    const OUTLINE: &str = "path: /w/src/store/accounts.rs
language: rust

imports:
  - use std::collections::HashMap [13]

types:
  - pub struct Accounts { [71-84]
    - pub by_provider: HashMap<String, AccountEntry> [72]
    - refresh_after_pending: bool [83]

impls:
  - impl AgentsStore [222-241]
    - pub fn model_usage(
        &self,
        agent: &str,
        model: &super::Model,
    ) -> Option<(Option<UsageLevel>, Vec<String>)> [226-240]
    - pub fn total(xs: [u8; 4]) -> u8 [242]
";

    #[test]
    fn index_output_is_an_outline() {
        let ResultView::Outline(outline) = view("index", "other", OUTLINE) else {
            panic!("an outline");
        };
        assert_eq!(outline.path, "/w/src/store/accounts.rs");
        assert_eq!(outline.language, "rust");
        let names: Vec<_> = outline.sections.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["imports", "types", "impls"]);
        assert_eq!(
            outline.sections[1].entries[0],
            OutlineEntry {
                label: "pub struct Accounts {".into(),
                start: 71,
                end: 84,
                depth: 1
            }
        );
        assert_eq!(outline.sections[1].entries[1].depth, 2);
        assert_eq!(outline.sections[1].entries[1].start, 72);
        assert_eq!(outline.sections[1].entries[1].end, 72);
        // A signature over several lines becomes one.
        let impls = &outline.sections[2].entries;
        assert_eq!(
            impls[1].label,
            "pub fn model_usage(&self, agent: &str, model: &super::Model) \
             -> Option<(Option<UsageLevel>, Vec<String>)>"
        );
        assert_eq!(
            (impls[1].start, impls[1].end, impls[1].depth),
            (226, 240, 2)
        );
        // Brackets in a label are not its range.
        assert_eq!(impls[2].label, "pub fn total(xs: [u8; 4]) -> u8");
        assert_eq!(outline.items(), 7);
        assert_eq!(outline.last_line(), 242);
    }

    #[test]
    fn outline_only_for_index_and_its_shape() {
        // Another tool's output of the same shape stays text.
        assert!(matches!(
            view("other_tool", "other", OUTLINE),
            ResultView::Text(_)
        ));
        // A line the format does not have: text.
        let odd = format!("{OUTLINE}  stray line\n");
        assert!(matches!(view("index", "other", &odd), ResultView::Text(_)));
        // An item that never gets its range: text.
        let cut = "path: a.rs\nlanguage: rust\n\nfunctions:\n  - fn f(\n    x: u8,\n";
        assert!(matches!(view("index", "other", cut), ResultView::Text(_)));
        // A file without items is still an outline.
        let ResultView::Outline(empty) = view("index", "other", "path: a.rs\nlanguage: text\n")
        else {
            panic!("an outline");
        };
        assert_eq!(empty.items(), 0);
    }

    #[test]
    fn git_diff_output() {
        let text = "diff --git a/src/a.rs b/src/a.rs\nindex 111..222 100644\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,2 +1,2 @@\n fn a() {}\n-let x = 1;\n+let x = 2;\n";
        let ResultView::Patch(patch) = view("shell_like", "other", text) else {
            panic!("not a patch");
        };
        assert_eq!(patch.files.len(), 1);
        assert_eq!(patch.files[0].path, "src/a.rs");
        assert_eq!((patch.files[0].added, patch.files[0].removed), (1, 1));
        assert!(patch.files[0].sections[0].text.starts_with("diff --git"));
        // Plain `---`/`+++` patches work too.
        let plain = "--- a/x.txt\n+++ b/x.txt\n@@ -1 +1 @@\n-a\n+b\n";
        assert!(matches!(view("t", "other", plain), ResultView::Patch(_)));
    }

    #[test]
    fn shell_envelope() {
        let text = json!({"exit_code": 2, "stdout": "a\n\x1b[31mb\x1b[0m\n", "stderr": "warn\nerror: x\n"})
            .to_string();
        let ResultView::Shell(shell) = view("shell", "execute", &text) else {
            panic!("not a shell result");
        };
        assert_eq!(shell.exit, Some(2));
        assert_eq!(shell.stdout.text, "a\nb");
        assert_eq!(shell.preview.as_deref(), Some("error: x"));
        // Shell output without the envelope stays text, whatever its shape:
        // the shell card shows it.
        for bare in [r#"{"ok":true}"#, "a.rs\n(1 matches)"] {
            assert!(matches!(
                view("shell", "execute", bare),
                ResultView::Text(_)
            ));
            assert!(matches!(view("bash", "other", bare), ResultView::Text(_)));
            // Titled as ACP sends them: the card's rule, any case.
            for name in ["run bash", "Run Bash", " RUN shell "] {
                assert!(matches!(view(name, "other", bare), ResultView::Text(_)));
            }
            assert!(matches!(
                view("x", "Run execute", bare),
                ResultView::Text(_)
            ));
        }
    }

    // Past the limit a result is text, unparsed; only the shell tool's
    // envelope, which the agent bounds, is still read.
    #[test]
    fn results_over_the_limit_stay_text() {
        let big = "x".repeat(MAX_PARSE_BYTES);
        let object = json!({"data": big}).to_string();
        assert!(object.len() > MAX_PARSE_BYTES);
        assert!(matches!(
            view("github__get_issue", "other", &object),
            ResultView::Text(_)
        ));
        let envelope = json!({"exit_code": 0, "stdout": big, "stderr": ""}).to_string();
        assert!(matches!(
            view("github__get_issue", "other", &envelope),
            ResultView::Text(_)
        ));
        assert!(matches!(
            view("shell", "execute", &envelope),
            ResultView::Shell(_)
        ));
    }

    #[test]
    fn truncated_shell_envelope_keeps_its_card() {
        // The agent keeps the end of a long result and appends a notice after
        // the envelope.
        let envelope = json!({"exit_code": 101, "stdout": "[40 earlier lines / 300 bytes omitted]\nCompiling x\n", "stderr": "error: boom\n"}).to_string();
        let text = format!(
            "{envelope}\n\n[Output truncated: showing last 41 lines / 60 bytes of 81 lines / 360 bytes total. Full output saved to: /tmp/qmt-tool-outputs/s/c.txt]"
        );
        let ResultView::Shell(shell) = view("shell", "execute", &text) else {
            panic!("not a shell result");
        };
        assert_eq!(shell.exit, Some(101));
        assert_eq!(shell.preview.as_deref(), Some("error: boom"));
        // The notice after the envelope stays, with the full output's path.
        assert_eq!(shell.notes.len(), 1);
        assert!(shell.notes[0].starts_with("[Output truncated:"));
        assert!(shell.notes[0].contains("Full output saved to: /tmp/qmt-tool-outputs/s/c.txt"));
        // Other tools do not get the lenient parse.
        assert!(!matches!(
            view("github__get_issue", "other", &text),
            ResultView::Shell(_)
        ));
    }

    #[test]
    fn shell_notes_keep_the_timeout_and_a_failed_overflow_save() {
        let envelope = json!({"exit_code": -1, "stdout": "partial\n", "stderr": "", "timed_out": true, "note": "killed after 5s (timeout_secs); the output is partial"}).to_string();
        let ResultView::Shell(shell) = view("shell", "execute", &envelope) else {
            panic!("not a shell result");
        };
        assert_eq!(
            shell.notes,
            vec!["killed after 5s (timeout_secs); the output is partial".to_owned()]
        );

        let text = format!(
            "{envelope}\n\n[Output truncated: showing last 1 lines / 7 bytes of 9 lines / 70 bytes total. (Failed to save overflow: disk full)]"
        );
        let ResultView::Shell(shell) = view("shell", "execute", &text) else {
            panic!("not a shell result");
        };
        assert_eq!(shell.notes.len(), 2);
        assert!(shell.notes[1].contains("(Failed to save overflow: disk full)"));

        // An envelope alone has no notes.
        let plain = json!({"exit_code": 0, "stdout": "a\n", "stderr": ""}).to_string();
        let ResultView::Shell(shell) = view("shell", "execute", &plain) else {
            panic!("not a shell result");
        };
        assert!(shell.notes.is_empty());
    }

    #[test]
    fn failed_build_preview() {
        let text = json!({"exit_code": 101, "stdout": "Compiling x\n", "stderr": "warning: unused\nerror: could not compile querymt-gpui\n"}).to_string();
        let ResultView::Shell(shell) = view("shell", "execute", &text) else {
            panic!("not a shell result");
        };
        assert_eq!(
            shell.preview.as_deref(),
            Some("error: could not compile querymt-gpui")
        );
        // Without stderr the last stdout line is used.
        let text =
            json!({"exit_code": 1, "stdout": "step 1\nstep 2 failed\n", "stderr": ""}).to_string();
        let ResultView::Shell(shell) = view("shell", "execute", &text) else {
            panic!("not a shell result");
        };
        assert_eq!(shell.preview.as_deref(), Some("step 2 failed"));
    }

    #[test]
    fn copy_shell_output() {
        let text = json!({"exit_code": 0, "stdout": "\u{1b}[32ma\u{1b}[0m\nb\n", "stderr": "c\n"})
            .to_string();
        let ResultView::Shell(shell) = view("shell", "execute", &text) else {
            panic!("not a shell result");
        };
        assert_eq!(shell.copy_text(), "a\nb\nc");
    }

    #[test]
    fn mixed_arguments() {
        let input = json!({"query": "foo", "limit": 5, "body": "line 1\nline 2", "filter": {"state": "open"}, "path": "src/a.rs"});
        let args = ArgsView::of(Some(&input));
        let labels: Vec<_> = args.rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(labels, ["Query", "Limit", "Body", "Filter", "Path"]);
        assert_eq!(args.rows[0].value, ArgValue::Inline("foo".into()));
        assert_eq!(args.rows[1].value, ArgValue::Inline("5".into()));
        assert_eq!(
            args.rows[2].value,
            ArgValue::Block {
                text: "line 1\nline 2".into(),
                path: Some("src/a.rs".into())
            }
        );
        assert!(
            matches!(&args.rows[3].value, ArgValue::Json(t) if t.contains("\"state\": \"open\""))
        );
    }

    #[test]
    fn no_arguments() {
        assert!(ArgsView::of(Some(&json!({}))).rows.is_empty());
        assert!(ArgsView::of(None).rows.is_empty());
        assert!(ArgsView::of(Some(&Value::Null)).rows.is_empty());
    }
}
