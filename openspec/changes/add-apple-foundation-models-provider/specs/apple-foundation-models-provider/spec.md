# Spec Delta

## Purpose

Defines the `apple_fm` provider. It gives QueryMT clients Apple's on-device Foundation Models (Apple Intelligence) language model: platform and model availability, configuration, conversation replay, function tools, structured output, streaming, error mapping and the optional Spotlight search tool.

## ADDED Requirements

### Requirement: Provider identity and models
The plugin SHALL register a provider factory named `apple_fm`. Model listing SHALL return `system` and `content-tagging` when the on-device model is available, and an empty list otherwise. Custom model names SHALL NOT be accepted. Generation SHALL run only on the local device; the provider SHALL make no network requests.

#### Scenario: Models listed on a ready Mac
- **WHEN** models are listed on an Apple silicon Mac running macOS 26 or later with Apple Intelligence enabled and the model downloaded
- **THEN** the list is exactly `system` and `content-tagging`

#### Scenario: No models listed when unavailable
- **WHEN** models are listed on a machine where the on-device model is unavailable for any reason
- **THEN** the list is empty and listing does not fail

#### Scenario: Unknown model rejected
- **WHEN** a provider is configured with `model = "gpt-4o"`
- **THEN** provider creation fails with an error naming `model`, the value and the accepted names

### Requirement: Platform availability
The plugin SHALL build and load on every platform the workspace builds for. On a platform without the framework (not macOS, not Apple silicon, or macOS older than 26), provider creation SHALL fail with an error that names the missing requirement. Loading the plugin SHALL NOT crash the host process on any platform.

#### Scenario: Provider creation fails on Linux
- **WHEN** an `apple_fm` provider is created on Linux
- **THEN** creation fails with an error stating that Apple Foundation Models need macOS 26 or later on Apple silicon

#### Scenario: Plugin loads on older macOS
- **WHEN** the plugin library is loaded by a host running macOS 15
- **THEN** the library loads, model listing returns an empty list, and provider creation fails with an error stating that macOS 26 or later is required

### Requirement: Model readiness
At provider creation, an ineligible device or Apple Intelligence being off SHALL fail creation with an actionable message. A model that is still downloading SHALL fail creation unless `wait_until_ready` is `true`.

#### Scenario: Apple Intelligence turned off
- **WHEN** a provider is created while Apple Intelligence is disabled
- **THEN** creation fails with an error telling the user to enable it in System Settings > Apple Intelligence & Siri

#### Scenario: Model downloading without waiting
- **WHEN** a provider is created while the model is still downloading and `wait_until_ready` is unset
- **THEN** creation fails with an error stating that the model is still downloading or not ready

#### Scenario: Ineligible device not waited for
- **WHEN** a provider with `wait_until_ready = true` is created on a device that is not eligible for Apple Intelligence
- **THEN** creation fails immediately with an error stating the device is not eligible

### Requirement: Waiting for a downloading model
With `wait_until_ready = true` and the model downloading, creation SHALL succeed and each request SHALL wait for readiness before generating, up to `wait_timeout_secs`. A request still waiting when the time runs out SHALL fail with a not-ready error. Cancelling a waiting request SHALL end the wait.

#### Scenario: Request waits for the model
- **WHEN** a request is sent with `wait_until_ready = true` while the model is downloading and the model becomes ready within `wait_timeout_secs`
- **THEN** the request generates normally after the model becomes ready

#### Scenario: Wait times out
- **WHEN** a request waits longer than `wait_timeout_secs` for the model
- **THEN** the request fails with an error stating that the model did not become ready within the configured time

#### Scenario: Cancelled while waiting
- **WHEN** a request that is waiting for the model is cancelled
- **THEN** the wait stops at once and the request ends as cancelled

### Requirement: Model and adapter configuration
The provider SHALL accept, in `[providers.config]` or `[agent.parameters]`, `model` (string, `system` or `content-tagging`, default `system`) and `adapter_path` (string, optional). `adapter_path` names a local Apple adapter file loaded onto the `system` model; `~` SHALL be expanded. Unknown keys SHALL be rejected.

#### Scenario: Model defaults to system
- **WHEN** a provider config sets no `model`
- **THEN** requests use the general-purpose `system` model

#### Scenario: Missing adapter file rejected
- **WHEN** `adapter_path` names a file that does not exist
- **THEN** provider creation fails with an error naming `adapter_path` and the path

#### Scenario: Adapter with content-tagging rejected
- **WHEN** `adapter_path` is set together with `model = "content-tagging"`
- **THEN** provider creation fails with an error stating that adapters apply only to the `system` model

#### Scenario: Incompatible adapter rejected
- **WHEN** `adapter_path` names a file the installed model cannot load (wrong format or an adapter built for another model version)
- **THEN** provider creation fails with an error naming `adapter_path`, and the host keeps running

#### Scenario: Unknown provider key rejected
- **WHEN** a provider config contains a key the provider does not define, for example `top_k = 40` at the top level
- **THEN** parsing the provider config fails with an error naming the unknown key

### Requirement: Readiness configuration
The provider SHALL accept `wait_until_ready` (bool, default `false`) and `wait_timeout_secs` (integer seconds, 1 to 86400, default 300). A `wait_timeout_secs` outside that range SHALL fail provider creation with an error naming the key and the range.

#### Scenario: Wait timeout out of range
- **WHEN** `wait_timeout_secs = 0` is configured
- **THEN** provider creation fails with an error naming `wait_timeout_secs` and the range 1 to 86400

### Requirement: Generation settings
The provider SHALL accept `temperature` (float ≥ 0, finite, optional), `max_tokens` (integer ≥ 1, optional) and `sampling`. `sampling` is `"greedy"`, `{ top_k = <int ≥ 1>, seed = <u64, optional> }` or `{ top_p = <float in (0, 1]>, seed = <u64, optional> }`; omitted means the framework default. An out-of-range value SHALL fail provider creation with an error naming the key.

#### Scenario: Greedy sampling is deterministic
- **WHEN** the same prompt is sent twice to a provider with `sampling = "greedy"`
- **THEN** both responses are identical

#### Scenario: Top-p out of range rejected
- **WHEN** `sampling = { top_p = 1.5 }` is configured
- **THEN** provider creation fails with an error naming `sampling.top_p` and the range (0, 1]

#### Scenario: Both top-k and top-p rejected
- **WHEN** `sampling = { top_k = 40, top_p = 0.9 }` is configured
- **THEN** provider creation fails with an error stating that only one of `top_k` and `top_p` may be set

#### Scenario: Negative temperature rejected
- **WHEN** `temperature = -0.5` is configured
- **THEN** provider creation fails with an error naming `temperature`

### Requirement: Per-request options
The provider SHALL report streaming support and honouring of the per-request `max_tokens` option in its chat capabilities, and SHALL NOT report `reasoning_effort`. A per-request `max_tokens` SHALL override the configured `max_tokens` for that request only. A response cut off by the token cap SHALL finish with reason `Length`.

#### Scenario: Per-request max tokens override
- **WHEN** a provider configured with `max_tokens = 500` receives a request with the per-request option `max_tokens = 20`
- **THEN** that response is capped at 20 tokens, finishes with reason `Length` if cut off, and the next request without the option uses 500 again

#### Scenario: Reasoning effort ignored
- **WHEN** a request sets `reasoning_effort = high`
- **THEN** the request succeeds and the option has no effect

### Requirement: Stateless conversation replay
Every request SHALL be generated from its full message history alone; no state SHALL carry over between requests. System messages SHALL become the model's instructions, joined in order. Earlier user, assistant, tool-call and tool-result messages SHALL be replayed as prior turns, and the last user or tool-result message SHALL be the prompt.

#### Scenario: Earlier turns inform the answer
- **WHEN** the history is the user turn `My name is Ada.`, an assistant reply, and the user turn `What is my name?`
- **THEN** the response answers `Ada`

#### Scenario: Requests are independent
- **WHEN** two requests with unrelated histories are sent one after another to the same provider
- **THEN** the second response does not reflect the content of the first request

#### Scenario: System messages become instructions
- **WHEN** the history has the system message `Answer in French.` and the user turn `Say hello.`
- **THEN** the response is in French

### Requirement: Unsupported message content
Image, audio and other binary input SHALL fail the request with an invalid-request error naming the unsupported content type. Reasoning items from earlier assistant turns SHALL be omitted when the history is replayed. An empty history, or one whose last message is an assistant turn, SHALL fail with an invalid-request error.

#### Scenario: Image input rejected
- **WHEN** a user message contains an image
- **THEN** the request fails with an invalid-request error stating that the provider accepts text only

#### Scenario: Reasoning from another provider ignored
- **WHEN** the history contains an assistant turn with a reasoning item produced by another provider
- **THEN** the request succeeds and the reasoning text is not shown to the model

#### Scenario: History ending with an assistant turn rejected
- **WHEN** the last message of the history is an assistant message
- **THEN** the request fails with an invalid-request error stating that the conversation must end with a user or tool-result message

### Requirement: Function tool calls returned to the caller
Tools in a request SHALL be offered to the model. When the model calls one, generation SHALL stop and the output SHALL hold exactly one function-call item with a new call id, the tool name and JSON arguments, finishing with reason `ToolCalls`. The provider SHALL NOT run function tools itself.

#### Scenario: Model calls a tool
- **WHEN** a request offers the tool `get_weather` with a required string property `city` and the user asks `What is the weather in Oslo?`
- **THEN** the output has one function-call item named `get_weather` whose arguments are a JSON object with a string `city`, the finish reason is `ToolCalls`, and the tool has not been run

#### Scenario: Tool result continues the conversation
- **WHEN** the next request's history adds that function call and a tool-result message `12°C, cloudy` with the matching call id
- **THEN** the model answers from the tool result and the response finishes with reason `Stop`

#### Scenario: One tool call per turn
- **WHEN** the model would call two tools in the same turn
- **THEN** the output holds only the first call, and the second can be made in a later turn

#### Scenario: No tools offered when tools are disabled
- **WHEN** a request carries no tools
- **THEN** the model is offered no function tools and the output holds no function-call item

### Requirement: Tool result matching
A tool-result message SHALL be matched to the function call with the same call id earlier in the history. A tool result whose call id matches no earlier call SHALL fail the request with an invalid-request error naming the call id.

#### Scenario: Orphan tool result rejected
- **WHEN** the history contains a tool-result message with call id `call_x` and no earlier function call with that id
- **THEN** the request fails with an invalid-request error naming `call_x`

### Requirement: Tool and output schema support
Tool parameter and structured-output schemas SHALL support objects with properties and `required`, arrays, strings, string `enum`, numbers, integers, booleans, `$ref` to `$defs` and `anyOf`. An unsupported structural keyword in a tool's parameters SHALL fail the request with an invalid-request error naming the tool and keyword. Validation-only keywords SHALL be ignored.

#### Scenario: Unsupported schema keyword rejected
- **WHEN** a request offers a tool `edit` whose parameters use `oneOf`
- **THEN** the request fails with an invalid-request error naming the tool `edit` and the keyword `oneOf`, and no generation runs

#### Scenario: Validation-only keyword ignored
- **WHEN** a tool's string property has `"pattern": "^[a-z]+$"`
- **THEN** the request proceeds and the tool is offered without the pattern constraint

#### Scenario: Optional property may be omitted
- **WHEN** a tool has the properties `path` (required) and `limit` (not required)
- **THEN** a call made by the model always has `path` and may omit `limit`

### Requirement: Structured output
The provider SHALL accept `json_schema` (optional table: `name` string, `description` optional string, `schema` optional JSON Schema object, `strict` optional bool), set in config or with the builder's `schema`. When `schema` is present, every response SHALL be one JSON value matching it, returned as message text. A schema outside the supported subset SHALL fail provider creation naming `json_schema` and the keyword.

#### Scenario: Response matches the requested schema
- **WHEN** `json_schema.schema` is `{ "type": "object", "properties": { "title": { "type": "string" }, "tags": { "type": "array", "items": { "type": "string" } } }, "required": ["title", "tags"] }`
- **THEN** every response text parses as a JSON object with a string `title` and an array of strings `tags`

#### Scenario: Unsupported output schema rejected at creation
- **WHEN** `json_schema.schema` uses `allOf`
- **THEN** provider creation fails with an error naming `json_schema` and the keyword `allOf`

#### Scenario: Schema-less format leaves output free
- **WHEN** `json_schema` is set with a `name` but no `schema`
- **THEN** responses are generated as free text

### Requirement: Streaming
Streaming requests SHALL emit text deltas. While every framework snapshot extends the text emitted before it, no delta SHALL repeat earlier text and the deltas SHALL concatenate to the non-streamed response text; a snapshot that does not extend it SHALL be handled as its scenario states. A tool call SHALL be emitted as a tool-use start, its full arguments as one input delta and a tool-use completion. Every stream SHALL end with exactly one done chunk with the finish reason.

#### Scenario: Deltas reassemble the response
- **WHEN** a streaming request generates a response and every snapshot extends the text emitted before it
- **THEN** no text delta repeats earlier text, the concatenated deltas equal the final response text, and the stream ends with one done chunk with reason `Stop`

#### Scenario: Snapshot that does not extend the emitted text
- **WHEN** the framework yields a snapshot that does not extend the text already emitted
- **THEN** the provider sends only the text past the common prefix as the next delta and logs a warning, deltas already sent are not retracted (so the concatenated deltas may differ from the final text), and the stream still ends with one done chunk

#### Scenario: Streamed tool call
- **WHEN** the model calls a tool during a streaming request
- **THEN** the stream emits a tool-use start with the call id and name, then the arguments, then the tool-use completion, then one done chunk with reason `ToolCalls`

### Requirement: Cancellation
Cancelling a request, or dropping its stream before the end, SHALL stop on-device generation for that request promptly. A cancelled request SHALL end with a cancellation error, not a provider failure.

#### Scenario: Dropped stream stops generation
- **WHEN** a client drops a stream after the first text delta
- **THEN** generation for that request stops, no further deltas are produced, and a new request on the same provider starts without waiting for the old one to finish

### Requirement: Error mapping
Framework failures SHALL map to querymt errors: context overflow to a provider failure of kind context-window-exceeded; rate or concurrent-request limits to a retryable rate-limited error; unsupported language or locale and malformed generated content to invalid-request or provider errors. Guardrail violations and refusals SHALL end the response with finish reason `ContentFilter`.

#### Scenario: Context window exceeded
- **WHEN** a request's history is longer than the on-device model's context window
- **THEN** the request fails with a provider failure of kind context-window-exceeded that is not retried

#### Scenario: Guardrail refusal is not an error
- **WHEN** the framework's safety guardrails block a response
- **THEN** the request succeeds with finish reason `ContentFilter` and any text generated before the block

#### Scenario: Rate limit is retryable
- **WHEN** the framework reports that requests are rate limited
- **THEN** the request fails with a rate-limited error that callers treat as retryable

#### Scenario: Unsupported language
- **WHEN** a prompt is in a language the on-device model does not support
- **THEN** the request fails with an invalid-request error stating that the language or locale is not supported

### Requirement: Usage reporting
The provider SHALL leave token usage unset in its output and streams. It SHALL NOT report estimated or zero token counts as if they were measured.

#### Scenario: No usage reported
- **WHEN** a request completes
- **THEN** the output has no usage, and no usage chunk is streamed

### Requirement: Spotlight search configuration
The provider SHALL accept an optional `spotlight` table with `scopes` (array of directory paths, at least one, `~` expanded, each existing) and `limit` (integer 1 to 100, default 25). An invalid value SHALL fail creation naming the key. Configuring `spotlight` on macOS before 27, or with a build without Spotlight support, SHALL fail creation.

#### Scenario: Spotlight without a scope rejected
- **WHEN** `spotlight = { scopes = [] }` is configured
- **THEN** provider creation fails with an error naming `spotlight.scopes`

#### Scenario: Spotlight scope missing on disk
- **WHEN** `spotlight.scopes` contains a path that does not exist or is not a directory
- **THEN** provider creation fails with an error naming `spotlight.scopes` and the path

#### Scenario: Spotlight limit out of range
- **WHEN** `spotlight = { scopes = ["~/Documents"], limit = 0 }` is configured
- **THEN** provider creation fails with an error naming `spotlight.limit` and the range 1 to 100

#### Scenario: Spotlight on macOS 26
- **WHEN** a provider with a valid `spotlight` table is created on macOS 26
- **THEN** creation fails with an error stating that Spotlight search requires macOS 27 or later

### Requirement: Spotlight search during generation
With `spotlight` configured, the model SHALL be able to search the local Spotlight index during generation, up to `limit` results per search, without the search appearing as a function call. `scopes` SHALL be passed to the search but is advisory: the framework may not enforce it, so files outside the scopes may reach the model. `apple_fm.spotlight_sources` SHALL list each returned result once, in order, as its path or URL, or its file name when none is returned.

#### Scenario: Answer grounded in local files
- **WHEN** `spotlight.scopes = ["~/Documents"]` and the user asks `Which files mention the migration plan?`
- **THEN** the response answers from indexed files, the output holds no function-call item for the search, and `apple_fm.spotlight_sources` lists each result the search returned once, as a path or URL, or as a file name when the framework returns no path

#### Scenario: Scopes are advisory
- **WHEN** a Spotlight-enabled request asks about a matching file that exists only outside the configured scopes
- **THEN** the request succeeds without a function-call item for the search, and if the framework returns that file it may reach the model and appear in `apple_fm.spotlight_sources`; the provider does not filter results by scope

#### Scenario: Streaming requests carry no sources
- **WHEN** a Spotlight-enabled request is streamed
- **THEN** the model can still search, the stream carries only text, tool and done chunks, and no sources are reported

#### Scenario: No sources without Spotlight
- **WHEN** a provider without `spotlight` answers a request
- **THEN** the output has no `apple_fm.spotlight_sources` extension

#### Scenario: Spotlight alongside function tools
- **WHEN** a Spotlight-enabled request also offers function tools and the model calls one of them
- **THEN** the output holds that function call, finishing with reason `ToolCalls`, and `apple_fm.spotlight_sources` lists any sources found before the call
