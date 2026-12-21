//! Allowlist scrubbing of OpenTelemetry spans and logs.
//!
//! QueryMT's instrumentation records working directories, file paths, host
//! names, error text and log messages next to the counts and timings that make
//! a trace useful. That detail is right for a developer's own collector, but it
//! must not reach the project's public collector (`otel.query.mt`).
//!
//! [`ScrubbingSpanExporter`] and [`ScrubbingLogProcessor`] sit in front of the
//! OTLP exporters and rewrite every record on the way out. The policy is
//! **deny by default**:
//!
//! - numbers and booleans pass;
//! - a string passes only for a key with a rule (see `rule`), and only when the
//!   value has the expected shape (an identifier, a short token, a model name
//!   that is not a file path, a built-in tool name, ...);
//! - span and event names are rebuilt from static parts: `chat {model}` and
//!   `execute_tool {tool}` keep the name only when it is safe;
//! - event names (the text of a `tracing` event), error descriptions and log
//!   bodies are dropped;
//! - the number of dropped values is recorded as `qmt.telemetry.scrubbed`, so a
//!   backend can see that something was removed without seeing what.
//!
//! Which destination gets scrubbed is the caller's decision;
//! [`is_querymt_endpoint`] answers it for an OTLP endpoint URL.

use std::borrow::Cow;
use std::collections::HashSet;
use std::fmt;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use opentelemetry::logs::{AnyValue, LogRecord as _, Logger as _, LoggerProvider as _};
use opentelemetry::trace::Status;
use opentelemetry::{Array, InstrumentationScope, KeyValue, StringValue, Value};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::logs::{LogProcessor, SdkLogRecord, SdkLogger, SdkLoggerProvider};
use opentelemetry_sdk::trace::{SpanData, SpanExporter};

/// Attribute that counts the values removed from a span or log record.
pub const SCRUBBED_ATTRIBUTE: &str = "qmt.telemetry.scrubbed";

/// Whether `endpoint` is QueryMT's own collector (`otel.query.mt`).
///
/// Only that destination is scrubbed: a developer's own collector keeps full
/// detail.
pub fn is_querymt_endpoint(endpoint: &str) -> bool {
    let rest = endpoint
        .split_once("://")
        .map_or(endpoint, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host_port = authority.rsplit('@').next().unwrap_or_default();
    let host = host_port.split(':').next().unwrap_or_default();
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    host == "query.mt" || host.ends_with(".query.mt")
}

// ─── Policy ────────────────────────────────────────────────────────────────────

/// What may be exported for a string attribute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rule {
    /// A random or generated identifier (session id, tool call id, ...).
    Id,
    /// A short token from a closed vocabulary (an outcome, an operation, ...).
    Vocab,
    /// A model name, unless it is a path to a local file.
    Model,
    /// A tool name: built-in names verbatim, anything else is `other`.
    Tool,
    /// A provider name; `mcp:<server>` is reduced to `mcp`.
    Provider,
    /// The source location of a log call: relative paths only.
    SourcePath,
    /// Never exported.
    Drop,
}

/// Keys whose string values are generated identifiers.
const ID_KEYS: &[&str] = &[
    "session.id",
    "session_id",
    "gen_ai.conversation.id",
    "parent_session_id",
    "child_session_id",
    "source_session_id",
    "delegation_id",
    "tool_call_id",
    "gen_ai.tool.call.id",
    "gen_ai.response.id",
    "request_id",
    "attachment_id",
    "previous_attachment_id",
    "recovered_attachment_id",
    "workspace_id",
    "turn_id",
    "batch_id",
    "message_id",
    "cursor_id",
    "run_id",
];

/// Keys whose string values come from a closed vocabulary.
const VOCAB_KEYS: &[&str] = &[
    "gen_ai.operation.name",
    "gen_ai.provider.name",
    "gen_ai.request.reasoning.level",
    "gen_ai.response.finish_reasons",
    "finish_reason",
    "rpc.system.name",
    "rpc.method",
    "source",
    "tool_source",
    "strategy",
    "outcome",
    "operation",
    "reason",
    "mode",
    "execution_origin",
    "error.type",
    "exception.type",
    "event_name",
    "phase",
    "language",
    "auth.source",
    "llm_transport",
    "disposition",
    "variant",
    "cost_model",
    "estimator_family",
    "channel",
    "delivery",
    "failure_kind",
    "retry_decision",
    "result",
    "trigger",
    "mime_type",
    "probe.method",
    "probe.outcome",
    "querymt.tool.execution",
    "querymt.tool.args_repairs",
    "qmt.cache.prefix_change",
    "http.request.method",
    "scroll.owner",
    "scroll.curve",
    "thread.name",
    "level",
    "target",
    "code.namespace",
    "code.function",
    "code.function.name",
    "code.module.name",
];

/// Built-in tool names, exported verbatim. Anything else (an MCP server's tool,
/// a provider-defined tool) is reported as `other`. The agent crates test that
/// every built-in tool is listed here.
pub const KNOWN_TOOL_NAMES: &[&str] = &[
    "accept_delegation_result",
    "browse",
    "complete_task",
    "create_task",
    "delegate",
    "delete_file",
    "edit",
    "find_symbol_references",
    "get_function",
    "get_symbol",
    "glob",
    "index",
    "knowledge_consolidate",
    "knowledge_ingest",
    "knowledge_list_unconsolidated",
    "knowledge_query",
    "knowledge_stats",
    "language_query",
    "ls",
    "mdq",
    "multiedit",
    "question",
    "read_task",
    "read_tool",
    "replace_symbol",
    "repo_knowledge_get",
    "repo_knowledge_list",
    "repo_knowledge_query",
    "repo_knowledge_stats",
    "search_text",
    "session_history",
    "shell",
    "skill",
    "todoread",
    "todowrite",
    "update_task",
    "web_fetch",
    "write_file",
];

fn rule(key: &str) -> Rule {
    match key {
        "gen_ai.request.model" | "gen_ai.response.model" | "model" => Rule::Model,
        "tool_name" | "gen_ai.tool.name" | "tool" => Rule::Tool,
        "provider" | "provider_id" => Rule::Provider,
        "code.filepath" | "code.file.path" => Rule::SourcePath,
        k if ID_KEYS.contains(&k) => Rule::Id,
        k if VOCAB_KEYS.contains(&k) => Rule::Vocab,
        k if k.starts_with("service.") || k.starts_with("telemetry.sdk.") => Rule::Vocab,
        _ => Rule::Drop,
    }
}

fn known_tools() -> &'static HashSet<&'static str> {
    static TOOLS: OnceLock<HashSet<&'static str>> = OnceLock::new();
    TOOLS.get_or_init(|| KNOWN_TOOL_NAMES.iter().copied().collect())
}

/// A generated identifier: short, no separators that make a path, no spaces.
fn is_id(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':' | '(' | ')' | '"')
        })
}

/// A short single-word token. Rejects sentences, absolute paths and Windows paths.
fn is_vocab(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && !value.starts_with(['/', '~'])
        && !value.contains(char::is_whitespace)
        && !value.contains(['\\', '\n', '\r'])
        && !value.contains("://")
}

/// A model name is a registry-style identifier (`gpt-5`, `openai/gpt-5`,
/// `hf:owner/repo`); a local file path is not.
fn is_model_name(value: &str) -> bool {
    const FILE_SUFFIXES: &[&str] = &[".gguf", ".bin", ".safetensors", ".onnx", ".pt", ".ggml"];
    let lower = value.to_ascii_lowercase();
    (1..=128).contains(&value.len())
        && !value.starts_with(['/', '~', '.'])
        && !value.contains(char::is_whitespace)
        && !value.contains(['\\', '\n', '\r'])
        && !lower.starts_with("file:")
        && !FILE_SUFFIXES.iter().any(|s| lower.ends_with(s))
}

fn source_path(value: &str) -> Option<String> {
    let relative = !value.starts_with(['/', '~'])
        && !value.contains(['\\', ':'])
        && !value.contains(char::is_whitespace)
        && value.len() <= 200;
    if relative {
        return Some(value.to_owned());
    }
    // An absolute path is a build or registry location: keep the file name only.
    let name = value.rsplit(['/', '\\']).next().unwrap_or_default();
    (!name.is_empty() && !name.contains(char::is_whitespace)).then(|| name.to_owned())
}

/// The exported form of a string for `key`, or `None` to drop it.
fn scrub_str(key: &str, value: &str) -> Option<String> {
    match rule(key) {
        Rule::Id => is_id(value).then(|| value.to_owned()),
        Rule::Vocab => is_vocab(value).then(|| value.to_owned()),
        Rule::Model => Some(if is_model_name(value) {
            value.to_owned()
        } else {
            "local".to_owned()
        }),
        Rule::Tool => Some(if known_tools().contains(value) {
            value.to_owned()
        } else {
            "other".to_owned()
        }),
        Rule::Provider => {
            if value == "mcp" || value.starts_with("mcp:") {
                Some("mcp".to_owned())
            } else {
                is_vocab(value).then(|| value.to_owned())
            }
        }
        Rule::SourcePath => source_path(value),
        Rule::Drop => None,
    }
}

/// The exported form of a span name. Static names (`agent.tool.invoke`) pass;
/// the two generated forms are rebuilt from safe parts; the rest is `span`.
fn scrub_span_name(name: &str) -> Cow<'static, str> {
    let plain = !name.is_empty()
        && name.len() <= 96
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
    if plain {
        return Cow::Owned(name.to_owned());
    }
    if let Some(model) = name.strip_prefix("chat ") {
        let model = scrub_str("gen_ai.request.model", model).unwrap_or_else(|| "local".into());
        return Cow::Owned(format!("chat {model}"));
    }
    if let Some(rest) = name.strip_prefix("execute_tool ") {
        // `execute_tool shell git` and `execute_tool skill name` name what the
        // user ran, so only the tool itself is kept.
        let tool = rest.split_whitespace().next().unwrap_or_default();
        let tool = scrub_str("gen_ai.tool.name", tool).unwrap_or_else(|| "other".into());
        return Cow::Owned(format!("execute_tool {tool}"));
    }
    Cow::Borrowed("span")
}

/// Event names that are fixed by the instrumentation. The name of any other
/// event is the text of a `tracing` event message, so it is replaced.
const KNOWN_EVENT_NAMES: &[&str] = &["gen_ai.request.attempt", "exception"];

fn scrub_event_name(name: &str) -> Cow<'static, str> {
    KNOWN_EVENT_NAMES
        .iter()
        .find(|known| **known == name)
        .map_or(Cow::Borrowed("log"), |known| Cow::Borrowed(*known))
}

// ─── Metric labels ─────────────────────────────────────────────────────────────

static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Record whether telemetry is going to a scrubbed destination. Set once at
/// startup by whoever installs the exporters.
pub fn set_active(active: bool) {
    ACTIVE.store(active, Ordering::Relaxed);
}

/// Whether telemetry is going to a scrubbed destination.
pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// The value to use for the metric label `key`. Metric data cannot be rewritten
/// at the exporter, so call sites that label a metric with a tool, model or
/// provider name pass the value through here: unchanged for a developer's own
/// collector, scrubbed (`other` when nothing safe remains) for `otel.query.mt`.
pub fn label<'a>(key: &str, value: &'a str) -> Cow<'a, str> {
    if !is_active() {
        return Cow::Borrowed(value);
    }
    Cow::Owned(scrub_str(key, value).unwrap_or_else(|| "other".to_owned()))
}

// ─── Spans ─────────────────────────────────────────────────────────────────────

fn scrub_string_value(key: &str, value: &StringValue) -> Option<Value> {
    scrub_str(key, value.as_str()).map(|s| Value::String(s.into()))
}

/// Scrub one attribute list in place; returns how many values were removed.
fn scrub_attributes(attributes: &mut Vec<KeyValue>) -> i64 {
    let mut removed = 0_i64;
    let mut kept = Vec::with_capacity(attributes.len());
    for kv in attributes.drain(..) {
        let key = kv.key.as_str().to_owned();
        match kv.value {
            Value::String(ref s) => match scrub_string_value(&key, s) {
                Some(value) => kept.push(KeyValue::new(kv.key.clone(), value)),
                None => removed += 1,
            },
            Value::Array(Array::String(ref items)) => {
                let items: Vec<StringValue> = items
                    .iter()
                    .filter_map(|s| scrub_str(&key, s.as_str()))
                    .map(StringValue::from)
                    .collect();
                if items.is_empty() {
                    removed += 1;
                } else {
                    kept.push(KeyValue::new(
                        kv.key.clone(),
                        Value::Array(Array::String(items)),
                    ));
                }
            }
            // Numbers and booleans carry no text.
            _ => kept.push(kv),
        }
    }
    *attributes = kept;
    removed
}

/// Scrub one finished span: its name, attributes, events, links and status.
pub fn scrub_span(span: &mut SpanData) {
    let mut removed = scrub_attributes(&mut span.attributes);
    span.name = scrub_span_name(&span.name);
    for event in &mut span.events.events {
        removed += scrub_attributes(&mut event.attributes);
        event.name = scrub_event_name(&event.name);
    }
    for link in &mut span.links.links {
        removed += scrub_attributes(&mut link.attributes);
    }
    // The description of an error is free text (often an error message).
    if let Status::Error { description } = &mut span.status
        && !description.is_empty()
    {
        *description = Cow::Borrowed("");
        removed += 1;
    }
    if removed > 0 {
        span.attributes
            .push(KeyValue::new(SCRUBBED_ATTRIBUTE, removed));
    }
}

/// The resource without what identifies the machine or user: only `service.*`
/// and `telemetry.sdk.*` strings survive (so `host.name` does not), numbers pass.
pub fn scrub_resource(resource: &Resource) -> Resource {
    let attributes: Vec<KeyValue> = resource
        .iter()
        .filter_map(|(key, value)| {
            let kv = KeyValue::new(key.clone(), value.clone());
            let mut one = vec![kv];
            scrub_attributes(&mut one);
            one.pop()
        })
        .collect();
    let builder = Resource::builder_empty().with_attributes(attributes);
    match resource.schema_url() {
        Some(url) => builder.with_schema_url(Vec::<KeyValue>::new(), url.to_owned()),
        None => builder,
    }
    .build()
}

/// A span exporter that scrubs every batch before handing it to `E`.
pub struct ScrubbingSpanExporter<E> {
    inner: E,
}

impl<E> ScrubbingSpanExporter<E> {
    pub fn new(inner: E) -> Self {
        Self { inner }
    }
}

impl<E> fmt::Debug for ScrubbingSpanExporter<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScrubbingSpanExporter")
            .finish_non_exhaustive()
    }
}

impl<E: SpanExporter> SpanExporter for ScrubbingSpanExporter<E> {
    fn export(
        &self,
        mut batch: Vec<SpanData>,
    ) -> impl std::future::Future<Output = OTelSdkResult> + Send {
        batch.iter_mut().for_each(scrub_span);
        self.inner.export(batch)
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        self.inner.shutdown_with_timeout(timeout)
    }

    fn force_flush(&self) -> OTelSdkResult {
        self.inner.force_flush()
    }

    fn set_resource(&mut self, resource: &Resource) {
        self.inner.set_resource(&scrub_resource(resource));
    }
}

// ─── Logs ──────────────────────────────────────────────────────────────────────

fn scrub_any(key: &str, value: &AnyValue) -> Option<AnyValue> {
    match value {
        AnyValue::Int(_) | AnyValue::Double(_) | AnyValue::Boolean(_) => Some(value.clone()),
        AnyValue::String(s) => scrub_str(key, s.as_str()).map(|s| AnyValue::String(s.into())),
        AnyValue::ListAny(items) => {
            let items: Vec<AnyValue> = items.iter().filter_map(|v| scrub_any(key, v)).collect();
            (!items.is_empty()).then(|| AnyValue::ListAny(Box::new(items)))
        }
        // Bytes, maps and any future kind carry no vetted text.
        _ => None,
    }
}

/// Rebuild a log record from its allowed parts: severity, time, target, trace
/// context and allowlisted attributes. The body is never exported, and neither
/// is the event name (it contains the source path of the log call).
fn scrub_log_record(logger: &SdkLogger, record: &SdkLogRecord) -> SdkLogRecord {
    let mut out = logger.create_log_record();
    if let Some(time) = record.timestamp() {
        out.set_timestamp(time);
    }
    if let Some(time) = record.observed_timestamp() {
        out.set_observed_timestamp(time);
    }
    if let Some(severity) = record.severity_number() {
        out.set_severity_number(severity);
    }
    if let Some(text) = record.severity_text() {
        out.set_severity_text(text);
    }
    if let Some(target) = record.target()
        && is_vocab(target)
    {
        out.set_target(target.clone());
    }
    if let Some(context) = record.trace_context() {
        out.set_trace_context(context.trace_id, context.span_id, context.trace_flags);
    }
    let mut removed = 0_i64;
    for (key, value) in record.attributes_iter() {
        match scrub_any(key.as_str(), value) {
            Some(value) => out.add_attribute(key.clone(), value),
            None => removed += 1,
        }
    }
    // The body, and any event name, are removed by construction.
    if record.body().is_some() {
        removed += 1;
    }
    if removed > 0 {
        out.add_attribute(SCRUBBED_ATTRIBUTE, removed);
    }
    out
}

/// A log processor that replaces every record by its scrubbed form. Install it
/// after any processor that normalizes the record and before the exporter.
pub struct ScrubbingLogProcessor {
    logger: SdkLogger,
    // Keeps the provider that created `logger` alive; it has no processors.
    _provider: SdkLoggerProvider,
}

impl ScrubbingLogProcessor {
    pub fn new() -> Self {
        let provider = SdkLoggerProvider::builder().build();
        Self {
            logger: provider.logger("qmt-telemetry-scrub"),
            _provider: provider,
        }
    }
}

impl Default for ScrubbingLogProcessor {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for ScrubbingLogProcessor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScrubbingLogProcessor")
            .finish_non_exhaustive()
    }
}

impl LogProcessor for ScrubbingLogProcessor {
    fn emit(&self, record: &mut SdkLogRecord, _scope: &InstrumentationScope) {
        *record = scrub_log_record(&self.logger, record);
    }

    fn force_flush(&self) -> OTelSdkResult {
        Ok(())
    }

    fn shutdown_with_timeout(&self, _timeout: Duration) -> OTelSdkResult {
        Ok(())
    }

    fn event_enabled(
        &self,
        _level: opentelemetry::logs::Severity,
        _target: &str,
        _name: Option<&str>,
    ) -> bool {
        // A transform alone must not enable logging without an exporting processor.
        false
    }
}

#[cfg(test)]
mod tests;
