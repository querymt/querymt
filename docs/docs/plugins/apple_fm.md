# Apple Foundation Models (`apple_fm`)

`qmt-apple-fm` gives QueryMT access to the on-device language model of Macs with
Apple Intelligence (Apple's Foundation Models framework). It runs fully offline once the
model is downloaded, needs no API key and costs nothing per request. All generation
happens on the device; the provider makes no network requests.

## Requirements

- Apple silicon Mac (`aarch64-apple-darwin`).
- macOS 26 or later to run. Apple Intelligence must be enabled in
  System Settings > Apple Intelligence & Siri, and the model must be downloaded.
- To build the plugin: Xcode 26 or later (the Swift toolchain). The optional Spotlight
  search needs the macOS 27 SDK (Xcode 27) and the `spotlight` cargo feature.

The plugin builds and loads on every platform the workspace targets. On Linux, Windows,
Intel Macs and macOS before 26, listing models returns an empty list and creating a
provider fails with "Apple Foundation Models need macOS 26 or later on Apple silicon".

## Quick start

```toml
# apple_fm-example
[[providers]]
name = "apple_fm"
path = "oci://ghcr.io/querymt/apple-fm"

[providers.config]
model = "system"
temperature = 0.4
sampling = { top_p = 0.9, seed = 42 }
max_tokens = 800
wait_until_ready = true
wait_timeout_secs = 600
system = "Answer briefly."
```

Models: `system` (general purpose) and `content-tagging` (Apple's content-tagging use
case). Custom model names are not accepted.

## Configuration reference

Keys go under `[providers.config]` (or `[agent.parameters]`). Unknown keys are rejected.

| Key | Type | Default | Notes |
|---|---|---|---|
| `model` | string | `system` | `system` or `content-tagging`. |
| `adapter_path` | string | unset | Local Apple adapter file loaded onto the `system` model; `~` is expanded. Not allowed with `content-tagging`. A missing or incompatible adapter fails creation. |
| `temperature` | float | framework default | Finite, >= 0. |
| `sampling` | `"greedy"` or table | framework default | `{ top_k = <int >= 1>, seed = <u64> }` or `{ top_p = <float in (0, 1]>, seed = <u64> }`. `seed` is optional. Only one of `top_k` and `top_p`. |
| `max_tokens` | integer | unset | >= 1. A per-request `max_tokens` overrides it for that request. |
| `json_schema` | table | unset | `{ name, description?, schema?, strict? }`. See [Structured output](#structured-output). |
| `wait_until_ready` | bool | `false` | Wait for a model that is still downloading. See [Availability](#availability-and-waiting). |
| `wait_timeout_secs` | integer | `300` | 1 to 86400. How long one request waits for the model. |
| `spotlight` | table | unset | `{ scopes = [...], limit = 25 }`. See [Spotlight search](#spotlight-search-macos-27). |
| `system` | string or array | unset | System prompt, used as the model's instructions. Set by the builder's `system()`; multiple parts are joined with a blank line. |

`reasoning_effort` is not supported and is ignored. Token usage is not reported (the
framework does not expose per-request counts).

## Availability and waiting

Provider creation checks the model:

- Device not eligible, Apple Intelligence off, macOS older than 26, a bad adapter: creation
  fails at once with an actionable message (for example "Apple Intelligence is turned off.
  Enable it in System Settings > Apple Intelligence & Siri.").
- Model still downloading: creation fails with "still downloading or not ready", unless
  `wait_until_ready = true`. Then creation succeeds and every request first polls the model
  every 2 seconds, up to `wait_timeout_secs`, and fails with a not-ready error if the time
  runs out. Cancelling a waiting request ends the wait at once. An ineligible device is never
  waited for.

Listing models returns `system` and `content-tagging` only when the model is ready, and an
empty list otherwise; listing does not fail. Listing needs no `model` in the provider
config, so `apple_fm` appears in the model pickers of the agent and desktop app as soon as
it is registered in `providers.toml`.

## Context window and recommended uses

The on-device model has a small context window: 4096 tokens on macOS 26, and the value of
`SystemLanguageModel.contextSize` on macOS 27 (8192 observed on 27.2). The provider reports
it as the model's context window (a plugin built with Xcode 26.0 to 26.3, whose SDK lacks
`contextSize`, reports 4096 on every OS). A conversation that does not fit fails with a
context-window-exceeded error, which compaction handles.

Use it for short tasks: summaries, tagging, extraction, quick questions, lightweight agent
profiles. It is not a good default coding model: agent system prompts plus tool schemas
use up much of the window, and the model is weak at multi-part questions.

With the QueryMT agent, give `apple_fm` a profile with a short explicit `tools` list that
holds only the tools the task needs. An empty list (`tools = []`) does not remove the
agent's built-in tools: in a test it offered all 34 of them, and the request failed with
"still exceeds its context budget after automatic compaction". The tools offered also
steer this small model. With only `read_tool` offered and the instructions "Answer in one
short sentence.", it often called the tool for general questions, or answered "I cannot
..." or "I am a foundation model created by Apple." to prompts such as "Name a color". The
same happened when the same instructions and tool definition were passed to Apple's
framework directly, without QueryMT. These answers are normal responses with finish reason
`Stop` (a tool call ends its turn with `ToolCalls`), not errors or guardrail refusals.

## Conversation handling

Every request is generated from its full history alone, in a fresh session; the provider
keeps no state. System prompts become the model's instructions. Earlier user, assistant,
tool-call and tool-result messages are replayed as prior turns, and the last user or
tool-result message is the prompt. Reasoning items from other providers are dropped.
Image, audio and other binary input is rejected (text only), as are an empty history, a
history that ends with an assistant turn, and a tool result whose call id matches no earlier
call.

## Tool calling

Function tools are offered to the model. When the model calls one, generation stops and the
output holds exactly one function-call item (new `call_...` id, tool name, JSON arguments)
with finish reason `ToolCalls`. The provider never runs tools; the agent runs the tool, with
its normal approval flow, and sends the result in the next request. At most one call is
returned per turn. If the model calls two tools at once, the first call that reaches the
provider is returned and the other can be made in a later turn.

### Supported schema subset

Tool parameter schemas and `json_schema.schema` support objects with `properties` and
`required`, arrays (`minItems`, `maxItems`), strings, string `enum` (and `const`), numbers,
integers, booleans, `$ref` to `$defs`/`definitions`, and `anyOf`. `["T","null"]` and `anyOf`
with a null branch make a property optional, as does leaving it out of `required`.

| Keywords | Handling |
|---|---|
| `oneOf`, `allOf`, `not`, `if`, `then`, `else`, `patternProperties`, `prefixItems`, schema-valued `additionalProperties`, multi-type arrays other than `[T,"null"]`, `enum`/`const` on non-string types, a definition name present in both `$defs` and `definitions`, more than 1024 inlined `$ref`s to definitions that are not objects, string enums or `anyOf` | Rejected. A tool schema fails the request (invalid request naming the tool and keyword, before any generation); `json_schema` fails provider creation. |
| `pattern`, `format`, `minimum`, `maximum`, `minLength`, `maxLength`, `multipleOf`, `uniqueItems`, `default`, `examples` | Ignored (logged at debug level). The agent validates tool arguments again. |

## Structured output

`json_schema` (the same key the builder's `schema()` sets) constrains every response through
Apple's guided generation. With `schema` present, each response is one JSON value matching
it, returned as the message text. With only a `name`, output is free text.

```toml
[providers.config.json_schema]
name = "tags"
schema = { type = "object", properties = { title = { type = "string" }, tags = { type = "array", items = { type = "string" } } }, required = ["title", "tags"] }
```

When streaming with a schema, the finished JSON value is sent as one text delta.

## Streaming and cancellation

Streaming requests emit text deltas. Apple's framework yields cumulative snapshots; the
provider sends only the new suffix and skips repeated snapshots, so the deltas repeat no
text and their concatenation equals the non-streaming response text. This holds as long as
each snapshot extends the text emitted before it, which is all that has been observed. If a
snapshot ever diverged from the emitted text, the provider would send only the text past
the common prefix and log a warning; deltas already sent are not retracted, so the
concatenated deltas could then differ from the final text. A tool call is streamed as a tool-use start, one input delta
with the full arguments, and a tool-use completion. Every stream ends with exactly one done
chunk with the finish reason. No usage chunk is sent, and Spotlight sources are not reported
for streamed requests.

Cancelling a request, or dropping its stream, cancels the on-device generation promptly and
ends the request with a cancellation error. A new request on the same provider does not wait
for the old one.

A response cut off by `max_tokens` finishes with reason `Length` (detected by counting the
response tokens, macOS 26.4 or later with a plugin built by Xcode 26.4 or later; otherwise it
finishes with `Stop`). Guardrail violations and refusals end the response
with reason `ContentFilter` and any text generated so far; they are not errors.

## Errors

| Framework failure | QueryMT error |
|---|---|
| Context window exceeded | provider failure of kind context-window-exceeded (not retried) |
| Rate limited, concurrent requests | rate-limited (retryable) |
| Unsupported language or locale, unsupported guide | invalid request |
| Decoding failure, assets unavailable, other | provider error |
| Cancellation | cancelled |

Apple rate-limits processes that are not in the foreground. Running as a background daemon
may therefore produce rate-limit errors; they are reported as retryable.

### Observed behaviour as a background daemon

Checked on 2026-12-09 on macOS 27.2.1 (build 26B131), Apple silicon, Xcode 27.2, with a
debug build of the plugin and `qmtcode`. `qmtcode --acp-ws` ran as a launchd job in the
user's login session (a background process, not a foreground app), with the `apple_fm`
provider and model `system`, and was driven over ACP with `qmacp`, one fresh session per
request. The agent profile offered only `read_tool`. 58 requests completed without an
error, each with a normal response:

- 12 consecutive short requests, one at a time: all 12 completed.
- 30 consecutive requests asking for a three-sentence answer: all 30 completed.
- A burst of 16 simultaneous requests (separate sessions): all 16 completed, all within
  11 seconds.

Neither `rateLimited` nor `concurrentRequests` occurred, so the daemon logs show no
rate-limit error and the retry path was not exercised live. The mapping of both failures to
the retryable rate-limit error is covered by the unit tests only. Rate limiting may still
appear under heavier or longer load, or on other OS builds; this check does not rule it out.
Many answers were short refusals ("I cannot ...") from the model. They finished normally
(finish reason `Stop`) and are not errors. They also occur in the foreground and depend on
the tool definition offered, not on running in the background (see
[Context window](#context-window-and-recommended-uses)).

One further request, made before the profile was restricted to `read_tool`, failed for an
unrelated reason: with `tools = []` the agent offered its 34 built-in tools, the model called
one, and the request then exceeded the context budget even after compaction.

## Spotlight search (macOS 27+)

```toml
# apple_fm-example
[providers.config]
model = "system"

[providers.config.spotlight]
scopes = ["~"]
limit = 25
```

With a `spotlight` table the model can search the local Spotlight index during generation
(Apple's `SpotlightSearchTool`). The search runs inside the framework and does not appear as
a function call. Needs macOS 27 or later at run time and a plugin built with the `spotlight`
cargo feature (macOS 27 SDK); otherwise creation fails with "Spotlight search requires
macOS 27 or later". `scopes` is a non-empty array of existing directories (`~` expanded);
`limit` is 1 to 100 (default 25).

Sources the search returned are listed, in order and without duplicates, in the output
extension `apple_fm.spotlight_sources` (array of strings): the file path or URL of each
result, or its file name when the framework returns no path. Streamed requests report no
sources.

!!! warning "`scopes` is advisory"
    `scopes` is passed to Apple's search tool, but the framework may not enforce it, and
    the provider cannot filter the results itself. **Files outside the configured scopes
    may be found, reach the model and appear in its answer and in
    `apple_fm.spotlight_sources`.** Do not rely on `scopes` to keep files private from the
    model. On macOS 27.2.1 (the same happens with the reference `spottr` tool) the
    framework returned a file outside `scopes`, and returned only file names, not paths,
    so `apple_fm.spotlight_sources` held names such as `notes.txt`. For this reason the
    `spotlight` feature is off by default and the published plugin is built without it.

## Building and licensing notes

`cargo build -p qmt-apple-fm` on Apple silicon builds the Swift shim with `xcrun swift build`
(Xcode 26+). `QMT_APPLE_FM_SKIP_SWIFT=1` skips it (the crate then behaves as on Linux). The
plugin links the OS copy of the Swift runtime and weak-links FoundationModels, so it loads on
older macOS. Hosts that enable hardened-runtime library validation need the plugin signed
like other native plugins.
