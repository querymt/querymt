//! Session transcript model: folds ACP `session/update` notifications (both the
//! replay sent during `session/load` and live updates) into display items.
//!
//! Pure data, no UI. Every mutated item gets a fresh `rev` so the view can
//! re-measure only what changed.

use std::collections::HashMap;

use serde_json::Value;

use crate::usage::{Accounting, Breakdown};

// A monotonic clock on every target: `std::time::Instant::now` panics in
// the browser build.
#[cfg(not(target_family = "wasm"))]
pub(crate) use std::time::Instant;
#[cfg(target_family = "wasm")]
pub(crate) use web_time::Instant;

pub(crate) mod accept;
pub(crate) mod ansi;
pub(crate) mod commands;
pub(crate) mod failure;
pub(crate) mod fit;
#[cfg(test)]
mod golden;
pub(crate) mod open;
mod overlay;
pub mod patch;
mod projection;
pub(crate) mod question;
pub(crate) mod quotes;
pub(crate) mod result_view;
mod view;
#[cfg(test)]
mod view_tests;
pub(crate) mod worktree_reply;

use projection::Projection;
use result_view::{ArgsView, ResultView};
use std::sync::Arc;
pub use view::next_client_id;

#[derive(Clone, Debug)]
pub struct Diff {
    pub path: String,
    pub old: Option<String>,
    pub new: String,
    /// 1-based line where this hunk starts in the old / new file, when known.
    pub old_start: Option<usize>,
    pub new_start: Option<usize>,
    /// `old` / `new` are just the edited snippet (not whole files): show every line.
    pub snippet: bool,
}

impl Diff {
    fn whole_file(path: String, old: Option<String>, new: String) -> Self {
        Self {
            path,
            old,
            new,
            old_start: None,
            new_start: None,
            snippet: false,
        }
    }
}

/// Tools whose arguments describe a file change we can render as a diff.
const EDIT_TOOLS: [&str; 4] = ["edit", "multiedit", "replace_symbol", "write_file"];

/// One `H kind old=a,b new=c,d +x -y` line of an edit receipt.
struct ReceiptHunk {
    old_start: usize,
    old_count: usize,
    new_start: usize,
    new_count: usize,
}

/// Per-path hunks of a compact edit receipt (`OK paths=… / P path / H …`).
fn parse_receipt(output: &str) -> HashMap<String, Vec<ReceiptHunk>> {
    let mut files: HashMap<String, Vec<ReceiptHunk>> = HashMap::new();
    let mut lines = output.trim().lines();
    if !lines.next().is_some_and(|l| l.starts_with("OK paths=")) {
        return files;
    }
    let mut current: Option<String> = None;
    for line in lines {
        let line = line.trim();
        if let Some(path) = line.strip_prefix("P ") {
            current = Some(normalize_path(path));
            files.entry(normalize_path(path)).or_default();
        } else if let (Some(rest), Some(path)) = (line.strip_prefix("H "), &current) {
            let field = |key: &str| -> Option<(usize, usize)> {
                let v = rest.split_whitespace().find_map(|t| t.strip_prefix(key))?;
                let (a, b) = v.split_once(',')?;
                Some((a.parse().ok()?, b.parse().ok()?))
            };
            if let (Some((old_start, old_count)), Some((new_start, new_count))) =
                (field("old="), field("new="))
            {
                files.entry(path.clone()).or_default().push(ReceiptHunk {
                    old_start,
                    old_count,
                    new_start,
                    new_count,
                });
            }
        }
    }
    files
}

fn normalize_path(path: &str) -> String {
    path.trim().trim_start_matches('/').to_string()
}

fn str_field(v: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| v.get(*k).and_then(Value::as_str))
        .map(str::to_owned)
}

fn tool_file_path(v: &Value) -> Option<String> {
    str_field(v, &["path", "filePath", "file_path", "file"]).filter(|p| !p.is_empty())
}

/// (old, new) of an edit-like object; `None` when it has neither side.
fn replacement_pair(v: &Value) -> Option<(String, String)> {
    let old = str_field(
        v,
        &["old_string", "oldString", "old_str", "oldText", "old_text"],
    );
    let new = str_field(
        v,
        &["new_string", "newString", "new_str", "newText", "new_text"],
    );
    if old.is_none() && new.is_none() {
        return None;
    }
    Some((old.unwrap_or_default(), new.unwrap_or_default()))
}

fn line_count(s: &str) -> usize {
    if s.is_empty() {
        0
    } else {
        s.trim_end_matches('\n').split('\n').count()
    }
}

/// Diffs for a completed edit tool call that returned no ACP `diff` block, built
/// from its arguments; line numbers come from the receipt when it matches.
fn synthesized_diffs(call: &ToolCall) -> Vec<Diff> {
    let name = call.name().to_lowercase();
    if call.running() || call.failed() || !EDIT_TOOLS.contains(&name.as_str()) {
        return vec![];
    }
    let Some(input) = call.input.as_ref().filter(|v| v.is_object()) else {
        return vec![];
    };
    let result = call.output.trim();
    let ok = result.is_empty()
        || result.starts_with("OK ")
        || (name == "replace_symbol" && result.starts_with("Updated "))
        || (name == "write_file" && result.starts_with('{'));
    if !ok {
        return vec![];
    }
    let parent = tool_file_path(input).unwrap_or_else(|| "file".into());
    if name == "write_file" {
        let content = str_field(input, &["content", "contents"]).unwrap_or_default();
        if content.is_empty() {
            return vec![];
        }
        return vec![Diff {
            path: parent,
            old: None,
            new: content,
            old_start: None,
            new_start: Some(1),
            snippet: true,
        }];
    }
    let items: Vec<(String, (String, String))> = match input
        .get("edits")
        .or_else(|| input.get("replacements"))
        .and_then(Value::as_array)
    {
        Some(items) => items
            .iter()
            .filter_map(|it| {
                Some((
                    tool_file_path(it).unwrap_or_else(|| parent.clone()),
                    replacement_pair(it)?,
                ))
            })
            .collect(),
        None => replacement_pair(input)
            .map(|pair| (parent.clone(), pair))
            .into_iter()
            .collect(),
    };
    let mut diffs: Vec<Diff> = items
        .into_iter()
        .map(|(path, (old, new))| Diff {
            path,
            old: Some(old),
            new,
            old_start: None,
            new_start: None,
            snippet: true,
        })
        .collect();
    // Anchor hunks to real line numbers when the receipt lists one hunk per edit
    // with matching sizes (receipts are in file order; edits usually are too).
    let receipts = parse_receipt(result);
    for (path, hunks) in receipts {
        let mine: Vec<usize> = diffs
            .iter()
            .enumerate()
            .filter(|(_, d)| normalize_path(&d.path) == path)
            .map(|(i, _)| i)
            .collect();
        if mine.len() != hunks.len() {
            continue;
        }
        let fits = mine.iter().zip(&hunks).all(|(&i, h)| {
            line_count(diffs[i].old.as_deref().unwrap_or_default()) == h.old_count
                && line_count(&diffs[i].new) == h.new_count
        });
        if !fits {
            continue;
        }
        for (&i, h) in mine.iter().zip(&hunks) {
            diffs[i].old_start = Some(h.old_start);
            diffs[i].new_start = Some(h.new_start);
        }
    }
    diffs
}

#[derive(Clone, Debug, Default)]
pub struct ToolCall {
    pub id: String,
    /// Identity of this build of the call: unique for the life of the
    /// process and never reused, unlike the address of its `Arc`. A call that
    /// changes is built again with a new `uid`, so caches keyed by it cannot
    /// match a later call by accident. `0` for a call not built by the
    /// projection.
    pub uid: u64,
    pub title: String,
    pub kind: String,
    pub status: String,
    pub input: Option<Value>,
    /// The result text; written through [`ToolCall::set_output`] so the
    /// view derived from it is computed once, never per frame.
    output: String,
    /// What the card shows of `output` (design D1); shared, so changing
    /// one call of a work group does not copy a large result.
    view: Arc<ResultView>,
    /// What the card shows of `input`; written through
    /// [`ToolCall::set_input`].
    args: Arc<ArgsView>,
    /// A windowed load shortened the result: its full size in bytes.
    /// `session/toolContent` returns the complete text.
    pub truncated_result: Option<u64>,
    /// A windowed load shortened string arguments: their full size in bytes.
    pub truncated_args: Option<u64>,
    /// Fetching the complete result or arguments (`session/toolContent`).
    pub fetch: Option<ContentFetch>,
    pub diffs: Vec<Diff>,
    pub locations: Vec<String>,
    /// Lines (added, removed) across `diffs`; computed once when the diffs arrive.
    pub stats: (usize, usize),
    /// `diffs` were derived from the arguments rather than sent by the agent.
    pub synthesized: bool,
    /// Session a delegation spawned, once the agent reports it.
    pub child_session: Option<String>,
    /// What a delegation of this call is doing while it has no child session:
    /// `queued` (waits for a delegation slot) or `executing` (holds one, child
    /// not created yet). `None` once a child is linked, and for agents that do
    /// not report it.
    pub delegation_stage: Option<String>,
    /// The image the call returned, as the agent's preview of it (a file
    /// read of an image). `querymt/session/toolImage` returns the original.
    pub image: Option<ToolImage>,
}

/// A tool's image preview: an ACP `image` content block of a tool call, with
/// what `_meta.querymt.imagePreview` says of the original.
#[derive(Clone)]
pub struct ToolImage {
    pub preview: Arc<gpui_kit::Image>,
    /// Size of the preview in pixels, when the agent reported it.
    pub size: Option<(u32, u32)>,
    /// Size in pixels and bytes of the image the model received.
    pub original: Option<(u32, u32, u64)>,
}

/// Without the image bytes: a call's debug output stays short.
impl std::fmt::Debug for ToolImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolImage")
            .field("preview_bytes", &self.preview.bytes().len())
            .field("size", &self.size)
            .field("original", &self.original)
            .finish()
    }
}

impl ToolImage {
    /// From an ACP `image` content block; `None` for other blocks and for
    /// images that are not valid base64 of a known format.
    pub(crate) fn from_block(block: &Value) -> Option<Self> {
        use base64::Engine as _;
        if block.get("type").and_then(Value::as_str) != Some("image") {
            return None;
        }
        let format = gpui_kit::ImageFormat::from_mime_type(block.get("mimeType")?.as_str()?)?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(block.get("data")?.as_str()?)
            .ok()?;
        let meta = block.pointer("/_meta/querymt/imagePreview");
        let num = |key: &str| meta?.get(key)?.as_u64();
        let dims =
            |w: &str, h: &str| Some((u32::try_from(num(w)?).ok()?, u32::try_from(num(h)?).ok()?));
        Some(Self {
            preview: Arc::new(gpui_kit::Image::from_bytes(format, bytes)),
            size: dims("width", "height"),
            original: dims("originalWidth", "originalHeight")
                .and_then(|(w, h)| Some((w, h, num("originalBytes")?))),
        })
    }
}

/// A fresh [`ToolCall::uid`].
pub(crate) fn next_call_uid() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// `word` as one POSIX shell word: as it is when it needs no quoting, else
/// in single quotes (a `'` inside closes, escapes and reopens them).
fn shell_quote(word: &str) -> String {
    let plain = !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-./=:,+@%".contains(c));
    if plain {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

/// Line counts of a diff: (added, removed).
pub fn diff_stats(d: &Diff) -> (usize, usize) {
    patch::diff_counts(d)
}

/// Progress of fetching a shortened tool call's complete content.
#[derive(Clone, Debug, PartialEq)]
pub enum ContentFetch {
    /// The part being fetched: `result` or `arguments`.
    Loading(&'static str),
    Failed(String),
}

impl ToolCall {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            ..Self::default()
        }
    }

    pub fn output(&self) -> &str {
        &self.output
    }

    /// Stores the result and derives its view, once. Set `title`, `kind` and
    /// `status` first: they break ties between shapes.
    pub fn set_output(&mut self, output: String) {
        self.view = Arc::new(ResultView::of(
            &self.name(),
            &self.kind,
            self.failed(),
            &output,
        ));
        self.output = output;
    }

    /// Stores the arguments and derives their view, once.
    pub fn set_input(&mut self, input: Option<Value>) {
        self.args = Arc::new(ArgsView::of(input.as_ref()));
        self.input = input;
    }

    pub fn view(&self) -> &ResultView {
        &self.view
    }

    pub fn args(&self) -> &ArgsView {
        &self.args
    }

    #[cfg(test)]
    pub fn with_output(mut self, output: impl Into<String>) -> Self {
        self.set_output(output.into());
        self
    }

    pub fn running(&self) -> bool {
        matches!(self.status.as_str(), "pending" | "in_progress" | "")
    }

    /// An edit tool, whose diff is built from its arguments.
    pub fn is_edit(&self) -> bool {
        EDIT_TOOLS.contains(&self.name().to_lowercase().as_str())
    }

    pub fn failed(&self) -> bool {
        self.status == "failed"
    }

    /// Short tool name: `Run shell` -> `shell`.
    pub fn name(&self) -> String {
        let name = self.title.strip_prefix("Run ").unwrap_or(&self.title);
        if name.is_empty() {
            "tool".into()
        } else {
            name.to_string()
        }
    }

    /// Exit code of a shell result, when the output is the usual JSON envelope.
    pub fn exit_code(&self) -> Option<i64> {
        self.view.exit()
    }

    /// Full shell command (all lines), when there is one. A call with an
    /// argument vector (`args`) runs `command` with those arguments, not a
    /// shell script: they follow it, each quoted for the shell so its
    /// boundaries survive a copy and paste.
    pub fn command(&self) -> Option<String> {
        let input = self.input.as_ref()?;
        let command = input.get("command")?.as_str()?;
        let Some(args) = input.get("args").and_then(Value::as_array) else {
            return Some(command.to_owned());
        };
        let mut line = shell_quote(command);
        for arg in args.iter().filter_map(Value::as_str) {
            line.push(' ');
            line.push_str(&shell_quote(arg));
        }
        Some(line)
    }

    /// The most telling argument: command, path, pattern, …
    pub fn summary(&self) -> String {
        let Some(input) = &self.input else {
            return self.locations.first().cloned().unwrap_or_default();
        };
        for key in [
            "command",
            "path",
            "file_path",
            "pattern",
            "query",
            "url",
            "name",
            "symbol",
            "prompt",
        ] {
            if let Some(v) = input.get(key).and_then(Value::as_str) {
                return v.lines().next().unwrap_or_default().to_string();
            }
        }
        if let Some(paths) = input.get("paths").and_then(Value::as_array) {
            return paths
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ");
        }
        let text = input.to_string();
        if text == "{}" || text == "null" {
            String::new()
        } else {
            text.chars().take(160).collect()
        }
    }
}

/// One entry of a work group: a reasoning step or a tool call.
#[derive(Clone, Debug)]
pub enum WorkEntry {
    Thought(Thought),
    /// Shared, so copying a work group (every transcript snapshot does)
    /// copies pointers; [`Arc::make_mut`] copies one call when it changes.
    Tool(std::sync::Arc<ToolCall>),
}

impl WorkEntry {
    pub fn id(&self) -> &str {
        match self {
            WorkEntry::Thought(t) => &t.id,
            WorkEntry::Tool(call) => &call.id,
        }
    }
}

/// One reasoning part of an assistant message. The agent tags each provider
/// summary with its own part id (`<item>:summary:<n>`); chunks of the same
/// part append, a new part starts a new thought (desktop `canMergeStreamChunk`).
#[derive(Clone, Debug)]
pub struct Thought {
    /// Unique key: the message id, plus the part id when there is one.
    pub id: String,
    pub part: Option<String>,
    pub text: String,
}

impl Thought {
    fn new(message: String, part: Option<String>, text: String) -> Self {
        let id = match &part {
            Some(part) => format!("{message}/{part}"),
            None => message,
        };
        Self { id, part, text }
    }

    /// A provider reasoning summary rather than raw reasoning (desktop
    /// `isReasoningSummaryPart`: a `summary` segment in the part id).
    pub fn is_summary(&self) -> bool {
        self.part.as_deref().is_some_and(|part| {
            part.split([':', '/'])
                .any(|seg| seg.eq_ignore_ascii_case("summary"))
        })
    }
}

/// A file or image the user sent with a prompt (image bytes are kept for thumbnails).
#[derive(Clone, Debug, PartialEq)]
pub struct UserAttachment {
    pub name: String,
    pub mime: String,
    pub size: Option<u64>,
    /// Base64 payload, present for inline images.
    pub data: Option<String>,
}

impl UserAttachment {
    pub fn is_image(&self) -> bool {
        self.mime.starts_with("image/")
    }

    /// From an ACP `image` / `resource` / `resource_link` content block.
    fn from_block(block: &Value) -> Option<Self> {
        let s = |p: &str| block.pointer(p).and_then(Value::as_str).map(str::to_owned);
        let size = block.pointer("/_meta/querymt/size").and_then(Value::as_u64);
        match block.get("type").and_then(Value::as_str)? {
            "image" => Some(Self {
                name: s("/_meta/querymt/filename").unwrap_or_else(|| "image".into()),
                mime: s("/mimeType").unwrap_or_else(|| "image/png".into()),
                size,
                data: s("/data"),
            }),
            "resource" | "resource_link" => {
                let uri = s("/_meta/querymt/filename")
                    .or_else(|| s("/resource/uri"))
                    .or_else(|| s("/name"))
                    .or_else(|| s("/uri"))
                    .unwrap_or_else(|| "file".into());
                let name = uri.rsplit('/').next().unwrap_or(&uri).to_string();
                let mime = s("/resource/mimeType")
                    .or_else(|| s("/mimeType"))
                    .unwrap_or_default();
                let data = mime
                    .starts_with("image/")
                    .then(|| s("/resource/blob"))
                    .flatten();
                Some(Self {
                    name,
                    mime,
                    size,
                    data,
                })
            }
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub enum ItemKind {
    User {
        /// What the user typed. For a prompt command: `/name arguments`.
        text: String,
        attachments: Vec<UserAttachment>,
        local: bool,
        /// Set when the agent recorded this message as a slash command.
        command: Option<UserCommand>,
    },
    Agent {
        /// What the agent sent, unchanged.
        text: String,
        /// Where the text to show starts (see [`Item::reply`]).
        body: usize,
    },
    /// Consecutive reasoning steps and tool calls between two replies, shown as
    /// one collapsible work group (like the desktop app).
    Work(Vec<WorkEntry>),
    Notice {
        text: String,
        error: bool,
        /// Explanation lines: shown as a card with `text` as its title
        /// (e.g. which usage limit was reached and when it resets).
        detail: Vec<String>,
    },
    /// Context-compaction boundary (desktop `SessionCompactionDivider`).
    Compaction(Box<Compaction>),
    /// A prompt sent here that failed: why, and Retry (by its client
    /// prompt id).
    Failure {
        client_prompt_id: String,
        failure: std::sync::Arc<failure::PromptFailure>,
    },
    /// A slash command the agent runs itself: the reply of a command, or a
    /// prompt that names one and has no answer yet.
    Command {
        /// Command name without the slash.
        name: String,
        /// The trimmed text after the name; empty when there is none.
        arguments: String,
        /// The reply text (a JSON object or array indented) or the sending
        /// error; empty while `Running`.
        output: String,
        state: CommandState,
        /// The reply of a successful `/worktree` command as a card (design
        /// D8); `output` stays the text Copy puts on the clipboard.
        reply: Option<Arc<worktree_reply::WorktreeReply>>,
    },
}

/// Progress of a command row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandState {
    /// Sent; the agent has not answered yet.
    Running,
    Done,
    /// The agent refused or failed it (an error code), or sending failed.
    Failed,
}

/// The slash command behind a user message: what the model received instead
/// of what the user typed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserCommand {
    /// Command name without the slash.
    pub name: String,
    /// What the user typed after the name; empty when there was nothing.
    pub arguments: String,
    /// The expanded prompt the model received.
    pub expansion: String,
}

/// Lifecycle of a context compaction (ACP `compaction_update.status`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CompactionStatus {
    #[default]
    InProgress,
    Completed,
    Failed,
    Cancelled,
}

/// One context compaction, shown as a divider in the transcript.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Compaction {
    pub id: String,
    pub status: CompactionStatus,
    /// Summary that replaced the compacted context (streams while running).
    pub summary: String,
    pub error: Option<String>,
    /// Context tokens when the compaction started.
    pub tokens_before: Option<u64>,
    /// Context tokens after it completed.
    pub tokens_after: Option<u64>,
    /// `Some(instructions)` when the user started it with `/compact`; the
    /// string is empty when there were none. `None` for automatic compactions.
    pub requested: Option<String>,
}

pub const COMPACTING_LABEL: &str = "Compacting context…";

/// `12`, `950`, `12.5k`, `120k` (desktop `formatTokens`).
fn format_tokens(value: u64) -> String {
    if value < 1000 {
        return value.to_string();
    }
    let k = value as f64 / 1000.;
    if k >= 100. {
        format!("{}k", k.round())
    } else {
        let k = (k * 10.).round() / 10.;
        if k.fract() == 0. {
            format!("{k:.0}k")
        } else {
            format!("{k:.1}k")
        }
    }
}

impl Compaction {
    pub fn title(&self) -> &'static str {
        match self.status {
            CompactionStatus::InProgress => COMPACTING_LABEL,
            CompactionStatus::Completed => "Context compacted",
            CompactionStatus::Failed => "Compaction failed",
            CompactionStatus::Cancelled => "Compaction cancelled",
        }
    }

    /// Secondary text next to the title: token counts, or the failure reason.
    pub fn detail(&self) -> Option<String> {
        match self.status {
            CompactionStatus::InProgress => self
                .tokens_before
                .map(|b| format!("{} tokens in context", format_tokens(b))),
            CompactionStatus::Failed => self.error.clone().filter(|e| !e.is_empty()),
            CompactionStatus::Cancelled => None,
            CompactionStatus::Completed => match (self.tokens_before, self.tokens_after) {
                (Some(b), Some(a)) => Some(format!(
                    "{} → {} tokens",
                    format_tokens(b),
                    format_tokens(a)
                )),
                (None, Some(a)) => Some(format!("{} tokens remaining", format_tokens(a))),
                _ => None,
            },
        }
    }
}

/// When something happened, in milliseconds since the epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub ms: i64,
    /// This device noticed it then: the agent has not said when it happened.
    pub seen: bool,
}

impl Stamp {
    pub fn seen(ms: i64) -> Self {
        Self { ms, seen: true }
    }

    /// A time the agent gave, if it is one.
    pub fn host(ms: Option<i64>) -> Option<Self> {
        let ms = ms.filter(crate::clock::valid)?;
        Some(Self { ms, seen: false })
    }
}

/// When a message was written; all `None` for other rows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ItemTimes {
    /// The agent got the user's message, or finished its own.
    pub at: Option<Stamp>,
    /// The agent took a user message that waited for it.
    pub taken: Option<(Taken, Stamp)>,
}

/// How the agent took a message that waited.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Taken {
    /// Steering: the run read it.
    Read,
    /// Queued: it started a run.
    Started,
}

/// The end of a turn, on the agent's clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Finished {
    /// What happened then, for the tooltip.
    pub what: &'static str,
    pub at: i64,
    /// How long the run took.
    pub took: Option<i64>,
}

/// What the closing row of a turn says about the turn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TurnEnd {
    /// Lines added and removed, and files changed.
    pub changes: (usize, usize, usize),
    pub finished: Option<Finished>,
}

#[derive(Clone, Debug)]
pub struct Item {
    pub key: String,
    pub rev: u64,
    pub times: ItemTimes,
    pub kind: ItemKind,
}

impl Item {
    /// The shown part of an agent reply: all of it, except an agent-message
    /// header right after tool calls (`projection::project_turn` decides).
    pub fn reply(&self) -> Option<&str> {
        match &self.kind {
            ItemKind::Agent { text, body } => Some(&text[*body..]),
            _ => None,
        }
    }

    /// [`Self::reply`] without leading blanks. After a header it starts at a
    /// line already, whose indentation belongs to the text.
    pub fn reply_start(&self) -> Option<&str> {
        match &self.kind {
            ItemKind::Agent { text, body: 0 } => Some(text.trim_start()),
            _ => self.reply(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanEntry {
    pub content: String,
    pub status: String,
}

/// Plan id of the agent's todo list (`todowrite`).
#[cfg_attr(
    target_family = "wasm",
    allow(dead_code, reason = "read by the desktop-only quick panel")
)]
pub const TODO_PLAN_ID: &str = "querymt-todos";

/// An `items` plan of a listed session (`_meta["querymt/plans"]` of a
/// `session/list` entry, or `plans` of `querymt/session/plansChanged`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ListedPlan {
    pub id: String,
    pub entries: Vec<PlanEntry>,
}

impl ListedPlan {
    /// The `items` plans of a `plans` array, in order. A value that is not
    /// an array, elements of another `type` and malformed entries leave
    /// nothing behind.
    pub fn parse_all(plans: Option<&Value>) -> Vec<ListedPlan> {
        let Some(plans) = plans.and_then(Value::as_array) else {
            return Vec::new();
        };
        plans
            .iter()
            .filter(|p| p.get("type").and_then(Value::as_str) == Some("items"))
            .map(|p| ListedPlan {
                id: p
                    .get("planId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                entries: p
                    .get("entries")
                    .and_then(Value::as_array)
                    .map(|entries| {
                        entries
                            .iter()
                            .map(|e| PlanEntry {
                                content: e
                                    .get("content")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_string(),
                                status: e
                                    .get("status")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_string(),
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            })
            .collect()
    }
}

/// A session's progress: its todo entries and how many are completed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanDigest {
    pub done: usize,
    pub total: usize,
    pub entries: Vec<PlanEntry>,
}

#[cfg_attr(
    target_family = "wasm",
    allow(dead_code, reason = "read by the desktop-only quick panel")
)]
impl PlanDigest {
    /// Digest of one plan's entries; no entries, no digest.
    pub fn from_entries(entries: &[PlanEntry]) -> Option<Self> {
        if entries.is_empty() {
            return None;
        }
        Some(Self {
            done: entries.iter().filter(|e| e.status == "completed").count(),
            total: entries.len(),
            entries: entries.to_vec(),
        })
    }

    /// Digest of a session's plans: `querymt-todos` if present, else the
    /// first one. An empty plan counts as none.
    pub fn from_plans(plans: &[ListedPlan]) -> Option<Self> {
        let plan = plans
            .iter()
            .find(|p| p.id == TODO_PLAN_ID)
            .or_else(|| plans.first())?;
        Self::from_entries(&plan.entries)
    }

    pub fn is_finished(&self) -> bool {
        self.done == self.total
    }

    /// The first entry in progress.
    pub fn current(&self) -> Option<&PlanEntry> {
        self.entries.iter().find(|e| e.status == "in_progress")
    }

    /// The first `n` pending entries.
    pub fn upcoming(&self, n: usize) -> Vec<&PlanEntry> {
        self.entries
            .iter()
            .filter(|e| e.status == "pending")
            .take(n)
            .collect()
    }

    /// Unfinished entries (in progress or pending) a card does not show
    /// when it shows `shown` lines. Completed entries are never counted.
    pub fn hidden(&self, shown: usize) -> usize {
        (self.total - self.done).saturating_sub(shown)
    }
}

#[cfg(test)]
mod plan_digest_tests {
    use super::{ListedPlan, PlanDigest, PlanEntry, TODO_PLAN_ID};
    use serde_json::json;

    fn entries(statuses: &[&str]) -> Vec<PlanEntry> {
        statuses
            .iter()
            .enumerate()
            .map(|(i, s)| PlanEntry {
                content: format!("step {i}"),
                status: (*s).into(),
            })
            .collect()
    }

    fn plan(id: &str, statuses: &[&str]) -> ListedPlan {
        ListedPlan {
            id: id.into(),
            entries: entries(statuses),
        }
    }

    #[test]
    fn progress_of_a_todo_plan() {
        let digest = PlanDigest::from_plans(&[plan(
            TODO_PLAN_ID,
            &["completed", "in_progress", "pending", "pending"],
        )])
        .unwrap();
        assert_eq!((digest.done, digest.total), (1, 4));
        assert!(!digest.is_finished());
    }

    #[test]
    fn empty_plan_shows_no_progress() {
        assert_eq!(PlanDigest::from_plans(&[plan(TODO_PLAN_ID, &[])]), None);
        assert_eq!(PlanDigest::from_plans(&[]), None);
    }

    #[test]
    fn the_todo_plan_wins_over_the_first_one() {
        let digest = PlanDigest::from_plans(&[
            plan("other", &["completed", "completed"]),
            plan(TODO_PLAN_ID, &["pending"]),
        ])
        .unwrap();
        assert_eq!((digest.done, digest.total), (0, 1));
        let digest = PlanDigest::from_plans(&[
            plan("other", &["completed", "completed"]),
            plan("second", &["pending"]),
        ])
        .unwrap();
        assert_eq!((digest.done, digest.total), (2, 2));
        assert!(digest.is_finished());
    }

    #[test]
    fn upcoming_and_hidden_on_a_six_entry_plan() {
        let digest = PlanDigest::from_entries(&entries(&[
            "completed",
            "completed",
            "in_progress",
            "pending",
            "pending",
            "pending",
        ]))
        .unwrap();
        assert_eq!(digest.current().unwrap().content, "step 2");
        let upcoming = digest.upcoming(2);
        assert_eq!(
            upcoming
                .iter()
                .map(|e| e.content.as_str())
                .collect::<Vec<_>>(),
            ["step 3", "step 4"]
        );
        // current + two upcoming are shown; one pending entry is left.
        assert_eq!(digest.hidden(3), 1);
        assert_eq!(digest.hidden(10), 0);
        assert_eq!(digest.upcoming(5).len(), 3);
    }

    #[test]
    fn only_items_plans_are_parsed() {
        let plans = ListedPlan::parse_all(Some(&json!([
            { "type": "markdown", "planId": "m", "markdown": "# x" },
            { "type": "items", "planId": "querymt-todos", "entries": [
                { "content": "a", "status": "completed", "priority": "high" },
                { "content": "b", "status": "pending" }
            ] }
        ])));
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].id, TODO_PLAN_ID);
        assert_eq!(
            plans[0].entries,
            entries_named(&[("a", "completed"), ("b", "pending")])
        );
        assert!(ListedPlan::parse_all(Some(&json!("nope"))).is_empty());
        assert!(ListedPlan::parse_all(None).is_empty());
    }

    fn entries_named(items: &[(&str, &str)]) -> Vec<PlanEntry> {
        items
            .iter()
            .map(|(c, s)| PlanEntry {
                content: (*c).into(),
                status: (*s).into(),
            })
            .collect()
    }
}

/// A message sent while a turn runs (steer / queue), shown in the activity
/// dock's waiting-messages bubble until the agent applies or starts it.
/// Mirrors desktop's `PendingSessionInput`.
#[derive(Clone, Debug, Default)]
pub struct PendingInput {
    pub input_id: String,
    /// `steer` or `queue` (the agent may turn a steer into a queue).
    pub delivery: String,
    /// `sending`, `accepted`, `queued`, …
    pub state: String,
    pub text: String,
    pub attachments: usize,
    pub discard_pending: bool,
    pub at: Option<Stamp>,
}

/// The open session as the UI reads it: a projection of the session core
/// (`Projection`: the reducer, the rows and their caches) plus the header
/// fields mapped from the core's header and the client-only state.
///
/// All conversation state is written through [`SessionView::feed`] and the
/// prompt and input methods in `view.rs`; the public fields below are either
/// copied from the core's header after a change or plain client state the UI
/// and the store set directly. `items` and the turn tables are reached
/// through `Deref` to the projection.
#[derive(Default)]
pub struct SessionView {
    pub agent_id: String,
    pub session_id: String,
    pub cwd: String,
    pub title: String,
    pub loading: bool,
    pub error: Option<String>,
    /// Copyable diagnostic report behind `error` (request, raw agent error).
    pub error_details: Option<String>,
    /// Runtime phase (`idle`, `starting`, `model`, `tools`, `waiting`).
    pub phase: String,
    /// A prompt sent from this client is in flight.
    pub prompting: bool,
    pub plan: Vec<PlanEntry>,
    /// Context window (used, size) in tokens, as shown: the core's
    /// measurement, else the last measured `used` against the current
    /// model's size (after a model change, until the next request).
    pub usage: Option<(u64, u64)>,
    /// The last context measurement of the session, kept across a model
    /// change (the core drops it) and taken from the load summary.
    pub last_used: Option<u64>,
    /// The core's current measurement `(used, size)`.
    measured: Option<(u64, u64)>,
    /// Context size of the current model, as the agent reports it.
    context_limit: Option<u64>,
    /// Latest-request / session-total token breakdown.
    pub breakdown: Option<Breakdown>,
    /// API-spend accounting.
    pub accounting: Option<Accounting>,
    /// Time of the ended runs, from the core's `active_time`.
    pub active_work_ms: f64,
    /// Host epoch ms the active run started, while one runs (the core's
    /// `active_time.active_since_ms`).
    pub active_started_at: Option<f64>,
    pub mode: Option<String>,
    pub model: Option<String>,
    /// Mesh node serving `model`, from the model option's
    /// `_meta.querymt.modelEntry.node_id`; `None`: the agent's own.
    pub model_node: Option<String>,
    /// Session config options, kept current through the core.
    pub options: Vec<Value>,
    /// Slash commands the agent advertises for this session, from the core's
    /// header. Set on every header refresh, so an empty update clears them.
    pub slash_commands: Vec<querymt_agent_session_core::view::SlashCommandView>,
    /// `availableModes` from `session/load`, for agents without a `mode` config option.
    pub modes: Vec<(String, String)>,
    /// Config option ids with a change in flight.
    pub pending_options: std::collections::HashSet<String>,
    /// Older turns exist beyond the loaded window.
    pub history_more: bool,
    /// `history.before` cursor for `_querymt/session/history` (older turns).
    pub history_before: Option<String>,
    /// An older-history page is being fetched.
    pub history_loading: bool,
    pub history_error: Option<String>,
    /// `active_run_id` of the running turn; steering must name it as
    /// `expected_run_id`.
    pub run_id: Option<String>,
    /// Messages sent mid-turn that the agent hasn't applied or started yet.
    pub pending_inputs: Vec<PendingInput>,
    /// Workspace undo frames (`querymt/session/undoStack`), oldest first.
    pub undo_stack: Vec<UndoFrame>,
    /// A workspace undo or redo is in flight.
    pub undo_pending: bool,
    /// Notice to append once the transcript has (re)loaded, e.g. after an undo.
    pub after_load_notice: Option<String>,
    /// The agent serves this session read-only (`_meta.querymt.sessionAccess`).
    pub access: Option<SessionAccess>,
    /// The session's owner node and whether the agent is attached to it, as
    /// the last load said (`_meta.querymt.remoteAttachment`); `None` for a
    /// local session or a load that did not say.
    pub remote_link: Option<RemoteLink>,
    /// The session's delegations with a child session, by delegation id
    /// (`_meta.querymt.delegationId` of each `subagent_update`): what an
    /// `accept_delegation_result` call names. Rebuilt when the subagents
    /// change; the same `Arc` otherwise.
    pub delegations: Arc<HashMap<String, accept::DelegationRef>>,
    /// Inputs waiting for the next flush (a burst of chunks is one batch), or
    /// for a background load to finish; always applied in arrival order.
    queue: Vec<querymt_agent_session_core::input::SessionInput>,
    /// A large load is being decoded off the UI thread; inputs queue behind it.
    hydrating: bool,
    /// A flush of the queue is already scheduled.
    flush_scheduled: bool,
    proj: Projection,
}

impl std::ops::Deref for SessionView {
    type Target = Projection;
    fn deref(&self) -> &Projection {
        &self.proj
    }
}

impl std::ops::DerefMut for SessionView {
    fn deref_mut(&mut self) -> &mut Projection {
        &mut self.proj
    }
}

/// Why a session can only be read (desktop `SessionAccessInfo`): its
/// worktree was handed off or archived.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionAccess {
    pub reason: Option<String>,
    pub owner_session_id: Option<String>,
}

impl SessionAccess {
    /// `_meta.querymt.sessionAccess` of a `session/load` response; only an
    /// explicit read-only grant counts.
    pub fn parse(response: &Value) -> Option<Self> {
        let access = response.pointer("/_meta/querymt/sessionAccess")?;
        (access.get("mode").and_then(Value::as_str) == Some("read_only")).then(|| {
            let s = |k: &str| {
                access
                    .get(k)
                    .and_then(Value::as_str)
                    .filter(|v| !v.trim().is_empty())
                    .map(str::to_owned)
            };
            Self {
                reason: s("reason"),
                owner_session_id: s("ownerSessionId"),
            }
        })
    }

    /// Notice shown in place of the composer (desktop `describeSessionAccess`).
    pub fn describe(&self) -> &'static str {
        match self.reason.as_deref() {
            Some("workspace_archived") => {
                "This worktree was archived, so this conversation is read-only. To delete the \
                 checkout, run /worktree remove from another session."
            }
            Some("owner_transferred") => {
                "This worktree was handed off, so this conversation is read-only."
            }
            _ if self.owner_session_id.is_some() => {
                "This worktree was handed off, so this conversation is read-only."
            }
            _ => "This conversation is read-only.",
        }
    }
}

/// A remote session's connection to its owner node, as its load reported it
/// (`_meta.querymt.remoteAttachment`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteLink {
    pub node_id: String,
    pub node_label: Option<String>,
    /// Set while the agent serves the session from its local copy.
    pub detached: Option<Detached>,
}

/// A load served from the local copy because the owner did not answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Detached {
    /// How long after the load the agent refuses connects (`retryAfterMs`).
    pub retry_after: Option<std::time::Duration>,
    /// When the load that reported this arrived.
    pub loaded_at: Instant,
    /// A manual reconnect found the owner still unreachable.
    pub still_unreachable: bool,
}

impl RemoteLink {
    /// `_meta.querymt.remoteAttachment` of a `session/load` response. An
    /// unknown `state` is not guessed: it parses as `None`.
    pub fn parse(response: &Value) -> Option<Self> {
        let attachment = response.pointer("/_meta/querymt/remoteAttachment")?;
        let text = |key: &str| {
            attachment
                .get(key)
                .and_then(Value::as_str)
                .filter(|value| !value.trim().is_empty())
                .map(str::to_owned)
        };
        let detached = match attachment.get("state").and_then(Value::as_str)? {
            "attached" => None,
            "detached" => Some(Detached {
                retry_after: attachment
                    .get("retryAfterMs")
                    .and_then(Value::as_u64)
                    .map(std::time::Duration::from_millis),
                loaded_at: Instant::now(),
                still_unreachable: false,
            }),
            _ => return None,
        };
        Some(Self {
            node_id: text("nodeId")?,
            node_label: text("nodeLabel"),
            detached,
        })
    }

    /// The node as the user knows it: its label, else its id.
    pub fn node_name(&self) -> &str {
        self.node_label.as_deref().unwrap_or(&self.node_id)
    }
}

/// Where a fork from one turn branches, and what it keeps (desktop
/// `SessionForkTarget`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForkTarget {
    pub message_id: String,
    pub prompt: String,
    pub response: String,
    /// The fork point is the reply itself, so the fork keeps it.
    pub includes_response: bool,
}

/// One frame of the workspace undo stack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndoFrame {
    /// User turn the undo went back to.
    pub message_id: String,
    /// The undo that produced this frame failed part-way: it deleted no
    /// history, and redo only recovers the state from before it.
    pub restore_failed: bool,
}

impl UndoFrame {
    /// Frames of an `undo_stack` array in an undo/redo/undoStack response.
    pub fn parse_stack(response: &Value) -> Vec<Self> {
        response
            .get("undo_stack")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|f| {
                Some(Self {
                    message_id: f.get("message_id")?.as_str()?.to_string(),
                    restore_failed: f
                        .get("restore_failed")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                })
            })
            .collect()
    }
}

/// A `select` config option, flattened for the composer.
#[derive(Clone, Debug)]
pub struct SelectOption {
    pub id: String,
    pub current: String,
    /// (value, label)
    pub choices: Vec<(String, String)>,
}

impl SelectOption {
    pub fn current_label(&self) -> String {
        self.choices
            .iter()
            .find(|(v, _)| *v == self.current)
            .map(|(_, l)| l.clone())
            .unwrap_or_else(|| self.current.clone())
    }
}

/// Text and attachments of a user prompt's content blocks.
fn prompt_parts(blocks: &[Value]) -> (String, Vec<UserAttachment>) {
    let mut text = String::new();
    let mut attachments = Vec::new();
    for block in blocks {
        if let Some(a) = UserAttachment::from_block(block) {
            attachments.push(a);
        } else if block.get("type").and_then(Value::as_str) == Some("text") {
            text.push_str(
                block
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            );
        }
    }
    (text, attachments)
}

fn content_text(content: &Value) -> String {
    match content.get("type").and_then(Value::as_str) {
        Some("text") => content
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod diff_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn multiedit_receipt_anchors_line_numbers() {
        let call = ToolCall {
            title: "Run multiedit".into(),
            kind: "edit".into(),
            status: "completed".into(),
            input: Some(json!({
                "file_path": "/x/a.rs",
                "edits": [
                    { "old_string": "a\nb\n", "new_string": "a\nc\nd\n" },
                    { "old_string": "z", "new_string": "" }
                ]
            })),
            ..ToolCall::new("t")
        }
        .with_output("OK paths=1 edits=2 added=2 deleted=1\nP /x/a.rs\nH replace old=10,2 new=10,3 +2 -1\nH replace old=40,1 new=41,0 +0 -1");
        let diffs = synthesized_diffs(&call);
        assert_eq!(diffs.len(), 2);
        assert_eq!(
            (diffs[0].old_start, diffs[0].new_start),
            (Some(10), Some(10))
        );
        assert_eq!(
            (diffs[1].old_start, diffs[1].new_start),
            (Some(40), Some(41))
        );
        assert!(diffs.iter().all(|d| d.snippet));
    }

    #[test]
    fn failed_or_running_edits_have_no_diff() {
        let mut call = ToolCall {
            title: "Run edit".into(),
            kind: "edit".into(),
            status: "completed".into(),
            input: Some(json!({ "file_path": "a", "old_string": "x", "new_string": "y" })),
            ..ToolCall::new("t")
        }
        .with_output("old_string not found in content");
        assert!(synthesized_diffs(&call).is_empty());
        call.set_output(String::new());
        call.status = "in_progress".into();
        assert!(synthesized_diffs(&call).is_empty());
        call.status = "completed".into();
        assert_eq!(synthesized_diffs(&call).len(), 1);
    }
}

#[cfg(test)]
pub(crate) mod undo_tests {
    use super::{RemoteLink, UndoFrame};
    use serde_json::{Value, json};

    /// Edit tool call `id` changing `path` from `old` to `new`.
    pub(crate) fn edit(id: &str, path: &str, old: &str, new: &str) -> serde_json::Value {
        json!({ "sessionUpdate": "tool_call", "toolCallId": id, "title": "edit",
            "kind": "edit", "status": "completed",
            "content": [{ "type": "diff", "path": path, "oldText": old, "newText": new }] })
    }

    #[test]
    fn read_only_access_is_parsed_from_a_load() {
        use super::SessionAccess;
        let load = |access: serde_json::Value| {
            SessionAccess::parse(&json!({ "_meta": { "querymt": { "sessionAccess": access } } }))
        };
        let handed = load(
            json!({ "mode": "read_only", "reason": "owner_transferred", "ownerSessionId": "h1" }),
        )
        .unwrap();
        assert_eq!(handed.owner_session_id.as_deref(), Some("h1"));
        assert!(handed.describe().contains("handed off"));
        let archived =
            load(json!({ "mode": "read_only", "reason": "workspace_archived" })).unwrap();
        assert!(archived.describe().contains("archived"));
        // Only an explicit read-only grant counts.
        assert_eq!(load(json!({ "mode": "read_write" })), None);
        assert_eq!(SessionAccess::parse(&json!({})), None);
    }

    fn remote_response(attachment: Value) -> Value {
        json!({ "_meta": { "querymt": { "remoteAttachment": attachment } } })
    }

    #[test]
    fn remote_link_parses_detached_with_retry() {
        let link = RemoteLink::parse(&remote_response(json!({
            "state": "detached",
            "reason": "owner_unreachable",
            "nodeId": "12D3KooWabc",
            "nodeLabel": "nas",
            "retryAfterMs": 60000,
        })))
        .expect("a detached link");
        assert_eq!(link.node_name(), "nas");
        let detached = link.detached.expect("detached");
        assert_eq!(
            detached.retry_after,
            Some(std::time::Duration::from_secs(60))
        );
        assert!(!detached.still_unreachable);
    }

    #[test]
    fn remote_link_parses_attached() {
        let link = RemoteLink::parse(&remote_response(json!({
            "state": "attached",
            "nodeId": "12D3KooWabc",
        })))
        .expect("an attached link");
        assert_eq!(link.detached, None);
        assert_eq!(link.node_name(), "12D3KooWabc", "no label: the id names it");
    }

    #[test]
    fn remote_link_ignores_unknown_state() {
        let unknown = remote_response(json!({ "state": "hibernating", "nodeId": "n" }));
        assert_eq!(RemoteLink::parse(&unknown), None);
        let no_node = remote_response(json!({ "state": "detached" }));
        assert_eq!(RemoteLink::parse(&no_node), None);
    }

    #[test]
    fn remote_link_absent_for_local_session() {
        assert_eq!(RemoteLink::parse(&json!({})), None);
        assert_eq!(
            RemoteLink::parse(&json!({ "_meta": { "querymt": {} } })),
            None
        );
    }

    #[test]
    fn undo_stack_is_parsed_from_responses() {
        let frames = UndoFrame::parse_stack(&json!({ "undo_stack": [
            { "message_id": "u1", "restore_failed": false },
            { "message_id": "u2", "restore_failed": true },
            { "restore_failed": false },
        ] }));
        assert_eq!(frames.len(), 2);
        assert!(frames[1].restore_failed);
    }
}

#[cfg(test)]
mod command_tests {
    use super::ToolCall;
    use serde_json::json;

    fn command(input: serde_json::Value) -> Option<String> {
        let mut call = ToolCall::default();
        call.set_input(Some(input));
        call.command()
    }

    // A shell script is shown as sent; an argument vector follows its
    // program, each argument one shell word.
    #[test]
    fn command_of_a_script_and_of_an_argument_vector() {
        assert_eq!(
            command(json!({"command": "cargo test | tail -n 5"})).as_deref(),
            Some("cargo test | tail -n 5")
        );
        assert_eq!(
            command(json!({"command": "echo", "args": ["hello world", "it's", "", "-n", "a=b"]}))
                .as_deref(),
            Some(r#"echo 'hello world' 'it'\''s' '' -n a=b"#)
        );
        assert_eq!(
            command(json!({"command": "/bin/my tool", "args": []})).as_deref(),
            Some("'/bin/my tool'")
        );
    }
}

#[cfg(test)]
mod format_tests {
    use super::format_tokens;

    #[test]
    fn token_format() {
        assert_eq!(format_tokens(950), "950");
        assert_eq!(format_tokens(12500), "12.5k");
        assert_eq!(format_tokens(18000), "18k");
        assert_eq!(format_tokens(120400), "120k");
    }
}
