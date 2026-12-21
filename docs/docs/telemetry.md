# Telemetry

QueryMT collects telemetry to help the project maintainers understand how the
software is used and to diagnose issues. This page explains what is collected,
where it is sent, and how you can control it.

The telemetry subsystem lives in `querymt-utils` and is shared by both the
**CLI** (`qmt`) and the **Agent** (`qmtcode`).

---

## What QueryMT Collects

QueryMT uses [OpenTelemetry](https://opentelemetry.io/) (OTLP over gRPC) to
export two kinds of signals: **traces** and **logs**.

### Traces (spans)

Traces are structured timing and execution-flow records. Each operation is
wrapped in a named *span* that captures when it started, how long it took, and
a small set of metadata fields (counts, identifiers, status). Spans are
organised hierarchically so that a single user action (e.g. a chat prompt)
produces a tree of child spans describing every step that was executed.

#### CLI spans (`qmt`)

| Span name | Description |
|---|---|
| `cli.providers` | Listing configured providers |
| `cli.models` | Listing available models |
| `cli.embed` | Generating embeddings |
| `cli.update` | Updating provider plugins |
| `cli.chat.pipe` | Processing a piped / single-shot chat prompt |
| `cli.chat.interactive` | Running an interactive REPL session |

#### Agent spans (`qmtcode`)

**Execution**

| Span name | Description |
|---|---|
| `agent.prompt.execute` | Top-level prompt execution |
| `agent.execution.turn` | A single execution turn |
| `agent.execution.history_load` | Loading session history |
| `agent.execution.driver_create` | Building the middleware driver for the turn |
| `agent.execution.provider_init` | Resolving the run's model (provider and its profile) after the prompt is stored and before the run starts; a child of `agent.prompt.execute`, not of `agent.execution.turn` (builds the provider on first use) |
| `agent.execution.context_init` | Building the initial conversation context |
| `agent.provider.build` | Cold provider build for the turn (once per turn; later steps reuse it) |
| `agent.llm.call_with_retry` | Retry wrapper; `operation` is `provider_init` or `chat` |
| `agent.tools.collect` | Collecting and hashing tool definitions (`tool_count`, `tools_bytes`) |
| `agent.hooks.context` | Running context hooks before the request |
| `agent.request.cache_breakpoints` | Applying cache hints to the request messages (debug level) |
| `agent.accounting.open` | Opening the durable accounting record before dispatch |
| `providers.registry.load` | (Re)parsing the models.dev registry (`reason`: `cold` or `changed`, `bytes`, `parse_ms`) |
| `http_adapter.credential_refresh` | Refreshing the provider credential |
| `http_adapter.prepare_request` | Building the HTTP request (`http.request.body.size`) |
| `http_adapter.send` | Sending the request, up to response headers |
| `agent.execution.middleware.*` | Middleware stages (`turn_start`, `step_start`, `after_llm`, `turn_end`, `stopped`; debug level) |

**Tool calls**

| Span name | Description |
|---|---|
| `agent.tool.execute` | Executing a single tool call (exported as `execute_tool {tool}`) |
| `agent.tool.invoke` | Invoking a single tool (includes `tool_source`: `builtin`, `mcp`, or `provider`) |
| `agent.tool.permission` | Evaluating tool permissions |
| `agent.tool.permission_wait` | Waiting for user permission |
| `agent.tool.side_effects` | Processing tool side-effects (debug level) |
| `agent.tool.snapshot.*` | Workspace snapshot operations (`prepare`, `diff`, `metadata`) |
| `agent.tools.store_all_results` | Persisting tool results |

**Snapshots**

| Span name | Description |
|---|---|
| `agent.snapshot.pre_turn.ensure` | Ensuring a snapshot exists before a turn |
| `agent.snapshot.pre_turn.resolve` | Resolving the snapshot state |
| `agent.snapshot.pre_turn.track` | Tracking snapshot changes |

**ACP protocol**

| Span name | Description |
|---|---|
| `acp.initialize` | Initializing the ACP connection |
| `acp.authenticate` | Authenticating a client |
| `acp.new_session` | Creating a new session |
| `acp.prompt` | Handling a prompt request |
| `acp.cancel` | Cancelling an in-flight prompt |
| `acp.load_session` | Loading a stored session |
| `acp.list_sessions` | Listing sessions |
| `acp.fork_session` | Forking a session |
| `acp.resume_session` | Resuming a session |
| `acp.set_session_model` | Changing the session model |
| `acp.set_session_mode` | Changing the session mode |
| `acp.set_session_config_option` | Updating a session config option |
| `acp.ext_method` | Handling an extension JSON-RPC method |

Every ACP request span is marked as an error (`error.type = rpc_error`, plus
`rpc.response.status_code`) when the handler returns an error. The error text
is not exported.

**MCP OAuth logins** (`_querymt/auth/*` with provider id `mcp:<server>`)

| Span name | Description |
|---|---|
| `auth.mcp.start` | Starting a login (`provider_id`, `server`, `sources`, `scopes_requested`) |
| `auth.mcp.discover` | Discovering the authorization server's metadata |
| `auth.mcp.register` | Dynamic client registration (`preregistered`: a stored client is reused) |
| `auth.mcp.callback` | Exchanging the authorization code (`channel`: `loopback` or `paste`) |
| `auth.mcp.logout` | Removing stored credentials |

A failed operation sets the span status to error and `error.type` to one of
`unknown_server`, `conflicting_server`, `empty_provider`, `metadata`,
`metadata_http_403`, `registration`, `registration_http_403`, `token_exchange`,
`missing_issuer`, `scope_exceeded` (a token wider than `strict_scopes` allows),
`credential_store`, `http`, `url` or `other`. Spans never carry URLs, codes or
tokens; the full cause chain is logged once per failure (`error` for server or
agent failures, `warn` for configuration mistakes such as an unknown server).

The counter `querymt.auth.mcp.login{operation, outcome, error.type}` counts
these operations (`operation`: `start`, `callback`, `logout`; `outcome`: `ok` or
`error`).
| `acp.ext_notification` | Handling an extension notification |

**UI / Dashboard**

| Span name | Description |
|---|---|
| `ui.init` | UI initialisation |
| `ui.handle_list_sessions` | Building the session list view |
| `ui.handle_list_sessions.remote_merge` | Merging remote sessions into the list |

**Middleware**

| Span name | Description |
|---|---|
| `middleware.driver` | One middleware's hook call, with its `name` and `phase` (debug level) |
| `middleware.dedup_check.analyze` | Duplicate-content analysis |
| `middleware.dedup_check.update_index` | Updating the dedup index |
| `middleware.dedup_check.turn_end` | Dedup end-of-turn bookkeeping |

#### GenAI trace conventions

Agent spans follow the
[OpenTelemetry GenAI conventions](https://github.com/open-telemetry/semantic-conventions-genai/tree/e07f4ebacb08f56db8c4c882d117720333fbca04).

| Exported span name | Kind | Description |
|---|---|---|
| `invoke_agent` | INTERNAL | Prompt execution |
| `chat {model}` | CLIENT | Inference, including compaction and delegation summarization |
| `execute_tool {tool}` | INTERNAL | Tool calls |

Metadata includes known providers, models, request settings, response IDs,
finish reasons, token usage, errors, and tool status. Input totals include cache
read/write tokens; output totals include reasoning tokens, with breakdowns when available.

#### Request attempts

A `chat {model}` span covers every attempt of one model request. It carries the
integer attribute `gen_ai.request.attempt` (the number of attempts started) and
one `gen_ai.request.attempt` event per attempt that ended, in order, with the
same attribute on the event. Retries after provider errors, transport failures
and streams that broke all count. The event of a failed attempt also carries
`error.type`; the error message is not exported. A cancelled attempt adds no
event, and a reply requested again at a higher output cap is a new request with
its own span. Provider setup retries (`agent.llm.call_with_retry` with
`operation = provider_init`) are not attempts of a request.

A compaction request is a `chat {model}` span too and carries the same
attribute and events. Its attempts are the requests of one compaction: a retry
after a provider error and a request for a new summary after a rejected one both
count, so `gen_ai.request.attempt` is the number of the last request sent. A
request that timed out is not retried; its event does not carry `error.type`
(the timeout is recorded as the span's error).

A compaction span names the model the request ran on (`[agent.execution.compaction]`
`model`, else the session's) and the session that started the compaction, never a
session read from the history. Its retry-wait events are written to that session.

When available, `gen_ai.conversation.id` and its `session.id` alias identify the
current session. Delegates use their own session ID.
`gen_ai.agent.id` identifies the configured agent, not the session, and is
not globally unique.

Built-in skill and shell tools may add `gen_ai.skill.name`,
`process.executable.name`, or `process.exit.code`, and refine the tool span name.

Normal chat adds `gen_ai.conversation.compacted=true` when the request retains
a verified compaction summary.

Unavailable fields are omitted. For streaming, these are measured in seconds from
the first generation request (request setup and retry waits count; provider
construction does not):

| Attribute | Meaning |
|---|---|
| `llm.time_to_first_byte` | The response headers arrived |
| `gen_ai.response.time_to_first_chunk` | The first stream chunk of any kind, including metadata |
| `llm.time_to_first_token` | The first chunk carrying model output (text, reasoning or tool-call data) |
| `qmt.stream.chunk_count`, `qmt.stream.wait_ms`, `qmt.stream.process_ms`, `qmt.stream.max_gap_ms` | Aggregates: time waiting on the network vs. handling chunks locally, and the longest gap between chunks |

`llm.time_to_first_token` is the client-side time. It is intentionally not named
`gen_ai.server.time_to_first_token`, which the GenAI conventions reserve for
server-side measurements. Otelite reads `llm.time_to_first_token` for its TTFT column.

#### What metadata is attached to spans

Spans may carry lightweight metadata such as:

- **Session ID** — identifies which session the work belongs to.
- **Timing fields** — durations of sub-operations (e.g. `view_fetch_ms`, `remote_merge_ms`, `total_ms`).
- **Counts** — e.g. `message_count`, `files_checked`, `duplicates_found`.
- **Tool source** — `tool_source`: whether a tool is `builtin`, `mcp` or `provider` (`blocked` on `agent.tool.execute` when the call was refused).
- **Boolean flags** — e.g. `is_error`, `granted`, `cache_hit`.

!!! important
    The GenAI semantic attributes do not capture prompts, responses, tool
    arguments/results, file contents, or API keys. Telemetry sent to
    `otel.query.mt` is additionally scrubbed (see
    [What is removed before export](#what-is-removed-before-export)). Telemetry
    sent to your own collector is not scrubbed, and verbose logging there can
    include payload previews, so use it only with appropriate data controls.

#### What is removed before export

When the destination is QueryMT's own collector (`otel.query.mt`, the default),
every span, span event, log record and the resource pass an **allowlist** filter
before they leave the process. Nothing is exported unless it is known to be safe,
so new instrumentation cannot leak by accident. The filter does not run when
`OTEL_EXPORTER_OTLP_ENDPOINT` points elsewhere: your own collector keeps full
detail, which is meant for debugging. This is decided per signal, in the agent
and in the desktop app alike: a signal whose own variable
(`OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`, ...) or the general one names
`otel.query.mt` (with or without a scheme) is filtered. An empty variable counts
as unset.

| Kept | Removed or replaced |
|---|---|
| Numbers and booleans (counts, sizes, durations, flags) | Working directories, worktree and checkout paths, file paths and root directories |
| Session, delegation and tool-call IDs (generated identifiers) | Host name (`host.name` and the node-info `hostname`), peer labels and relay names |
| Closed-vocabulary values (outcome, mode, operation, error type, RPC method) | Error text: span error descriptions, `rpc.error`, `session.error`, exception messages |
| Provider names and model names | Local model files: a model that is a file path is exported as `local` |
| Names of the tools QueryMT ships (built-in, delegation, skill, repository and mesh tools) | Other tool names (MCP tools, provider tools, tools an application adds) are exported as `other`; `execute_tool shell <cmd>` and `execute_tool skill <name>` lose the command and skill name |
| Source location of log calls (relative paths) | Absolute source paths are reduced to the file name |
| Severity, timestamp, target and trace context of logs | Log message bodies and the text of events recorded on spans (replaced by `log`) |
| Resource: `service.name`, `service.version`, `service.instance.id`, `process.pid` and the SDK's `telemetry.sdk.*` values | Every other resource attribute, including anything `OTEL_RESOURCE_ATTRIBUTES` adds (also under `service.*`) |
| | Hook, MCP server and agent names, function and symbol names from the code index, the desktop app's agent endpoint |

MCP logins are exported with provider `mcp`, without the server name. Metric
labels (`tool`, `gen_ai.request.model`, `gen_ai.provider.name`) follow the same
rules.

Each span and log record that lost something carries the integer attribute
`qmt.telemetry.scrubbed`: how many values were removed or replaced, counting a
rewritten span or event name, a value replaced by `other` or `local`, each
dropped element of a list, and a log body or event name. A backend can tell
that data was withheld without seeing it; a record without it lost nothing. Invite ids and membership tokens are
never recorded in spans, for any destination.

The desktop app (`querymt-gpui`) applies the same filter, from the same crate
(`querymt-telemetry-scrub`), when its usage data choice sends to `otel.query.mt`.

### Metrics

The agent exports counters and histograms through the same OTLP endpoint as traces and
logs (periodic export; `QMT_NO_TELEMETRY` disables them as well).

**Latency histograms** (seconds; attributes `gen_ai.operation.name`,
`gen_ai.provider.name`, `gen_ai.request.model`):

| Metric | Extra attributes | Meaning |
|---|---|---|
| `gen_ai.client.operation.duration` | `error.type` on failure (`cancelled` or `_OTHER`) | One logical model request, retries included |
| `qmt.gen_ai.client.time_to_first_byte` | | Request dispatch to response headers (streaming only) |
| `qmt.gen_ai.client.time_to_first_token` | | Request dispatch to the first model-output chunk (streaming only) |
| `qmt.agent.step.overhead` | `phase=pre_request` | Agent time between starting a step and dispatching its request |

| Metric | Attributes | Meaning |
|---|---|---|
| `querymt.tool.args_repaired` | `tool`, `rule` | One increment per argument repair actually applied before validation. `rule` is `alias`, `wrap`, `json_string`, `int_string` or `scalar_to_array`. |
| `querymt.tool.calls` | `tool`, `repaired`, `outcome` | One increment per tool call. `repaired` is `true` when at least one repair was applied. `outcome` is `success`, `error` (the tool ran or its pipeline failed) or `rejected` (never ran: conflicting spellings, hook block, validation failure or middleware rejection). |

Repairs are counted once per call, when its arguments are prepared: both the
normalisation of the model's arguments and the normalisation of a pre-tool hook
replacement count, but scheduling, middleware review, execution and re-normalising an
already canonical value do not. A repaired call is also marked on its
`execute_tool` span with `querymt.tool.args_repairs`, the list of applied rule
names (never argument values).

Rule counters alone cannot tell whether a repair helped, because a call can be
repaired and still fail. Use `querymt.tool.calls` for that:

```text
# repaired calls that ran fine vs. repaired calls that still failed, per tool
sum by (tool, outcome) (querymt_tool_calls_total{repaired="true"})

# share of repaired calls that did not succeed
sum(querymt_tool_calls_total{repaired="true", outcome!="success"})
  / sum(querymt_tool_calls_total{repaired="true"})

# which repairs fire most
sum by (tool, rule) (increase(querymt_tool_args_repaired_total[7d]))
```

(Metric names are shown in Prometheus form; other backends may render dots
differently.)

**Retention.** QueryMT does not retain metrics itself. Counters are cumulative and
kept for as long as your collector/backend keeps them; choose a window of at least
seven days to compare release periods. Failure and volume figures that must be
independent of telemetry come from the session execution records (stored tool
results, with `is_error` and the effective arguments), which live as long as the
session history. If the metrics backend is unavailable, report repair outcomes as
unavailable instead of inferring them from failed calls.

### Logs

Application log messages at the configured level and above are exported
alongside traces. These include operational events such as:

- Provider plugin downloads and cache status
- Tool invocation outcomes (name only, not arguments or full results)
- Connection lifecycle events (WebSocket open/close, mesh peer activity)
- Warnings and errors

At the default level (`info`) logs are limited to high-level operational
events. Lowering the level to `debug` or `trace` will include more verbose
output such as streaming-chunk sizes and abbreviated tool-result previews.

Logs sent to `otel.query.mt` have **no message body**: only severity, time,
target, trace context and allowlisted structured fields (see
[What is removed before export](#what-is-removed-before-export)). Logs sent to
your own collector are complete.

### Payload metadata

Every telemetry payload includes:

| Field | CLI value | Agent value |
|---|---|---|
| Service name | `querymt-cli` | `qmtcode` |
| Service version | Build version at compile time | Build version at compile time |
| Instance ID, process ID | Random per process, PID | Random per process, PID |
| Host name | Own collector only | Own collector only |

---

## Where Telemetry Is Sent

By default, both traces and logs are exported via gRPC to the QueryMT
project's OpenTelemetry collector:

```
https://otel.query.mt
```

This is a standard [OTLP/gRPC](https://opentelemetry.io/docs/specs/otlp/#otlpgrpc)
endpoint. You can redirect telemetry to your own collector by setting the
`OTEL_EXPORTER_OTLP_ENDPOINT` environment variable (see below).

---

## How to Control Telemetry

### Environment variables

| Variable | Default | Description |
|---|---|---|
| `QMT_NO_TELEMETRY` | *(unset)* | Set to **any value** to disable all OTLP export. Only local console logging remains active. |
| `QMT_TELEMETRY_LEVEL` | `info` | Filter level for exported traces and logs. Accepts standard levels: `trace`, `debug`, `info`, `warn`, `error`. |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | `https://otel.query.mt` | OTLP collector endpoint (gRPC). |
| `OTEL_EXPORTER_OTLP_{TRACES,LOGS,METRICS}_ENDPOINT` | *(unset)* | Collector for one signal; wins over `OTEL_EXPORTER_OTLP_ENDPOINT` for that signal. |
| `RUST_LOG` | `error` | Console output filter. Independent of the OTLP telemetry level. |

### Disabling telemetry entirely

```sh
export QMT_NO_TELEMETRY=1
```

When this variable is set (to any value), **no data is sent to any remote
endpoint**. The only active logging layer is the local console formatter,
controlled by `RUST_LOG`.

### Sending telemetry to your own collector

```sh
export OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4317
```

Any OTLP-compatible collector (Jaeger, Grafana Alloy, the OpenTelemetry
Collector, etc.) will work.

### Adjusting verbosity

```sh
# Only export warnings and errors
export QMT_TELEMETRY_LEVEL=warn

# Include debug-level spans and logs (more verbose)
export QMT_TELEMETRY_LEVEL=debug
```

#### Spans that need debug level

Per-step bookkeeping spans are only exported at `debug` or more verbose, so a
default trace describes work (model requests, tool calls) and not internals:
`middleware.driver`, `agent.execution.middleware.turn_start`,
`.step_start`, `.after_llm`, `.turn_end`, `.stopped`,
`agent.tool.side_effects`, `agent.request.cache_breakpoints`,
`model_inventory.get_snapshot` and `function_index.remove_file`. Model request,
`execute_tool` and `agent.tool.invoke` spans are unchanged.

#### Actor dispatch spans

The actor framework (`kameo`) creates a span for every message an actor handles.
There are very many, most under a millisecond, so unless `QMT_TELEMETRY_LEVEL`
names the `kameo` target, `kameo` is limited to `warn` (like `iroh`). Spans
created while a message is handled are still exported. To export the dispatch
spans again:

```sh
export QMT_TELEMETRY_LEVEL=info,kameo=info
```

A stricter global level such as `warn` or `error` already applies to both.

The console filter (`RUST_LOG`) is independent — you can keep the console
quiet while still exporting detailed telemetry, or vice versa:

```sh
# Verbose console, minimal telemetry
export RUST_LOG=debug
export QMT_TELEMETRY_LEVEL=error

# Quiet console, detailed telemetry
export RUST_LOG=error
export QMT_TELEMETRY_LEVEL=debug
```
