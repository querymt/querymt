## ADDED Requirements

### Requirement: Conversation order and system prompts
The provider SHALL send OpenAI-style chat with one leading system message for a nonempty `providers.config.system` list. Join strings and object `text` values with blank lines, ignoring optional `cache` hints. Preserve user and assistant text, tool calls (id, name, argument string) and tool results (id, text) in order. Skip reasoning and opaque items without failing a transferred conversation.

#### Scenario: Conversation is sent in order
- **WHEN** a user prompt follows `system = ["Be brief."]`, then `lookup` (id `call-7`, arguments `{"x":1}`) returns `answer`
- **THEN** the four messages are system, user, assistant with the original call and tool result `answer` linked to `call-7`

#### Scenario: Several system prompts become one system message
- **WHEN** `system` holds the string `Be brief.` and an object with the text `Use tools.` and a cache hint
- **THEN** the request starts with exactly one system message whose content is `Be brief.`, an empty line and `Use tools.`, and the request holds no cache hint

#### Scenario: Reasoning in history is not replayed
- **WHEN** the conversation contains an assistant message with reasoning `thought` and text `answer`
- **THEN** the request's assistant message has the content `answer` and no reasoning

### Requirement: Unsupported input is rejected
A message with an attachment, a tool result with an attachment, and a tool-change message SHALL each be rejected as an invalid request before anything is sent to the native engine.

#### Scenario: Attachment is rejected
- **WHEN** a user message contains an image
- **THEN** the call fails with an invalid-request error that says attachments are not supported, and no generation starts

#### Scenario: Tool-change message is rejected
- **WHEN** the conversation contains a tool-change message
- **THEN** the call fails with an invalid-request error naming the provider `vllm_cpp`

### Requirement: Sampling defaults
Both chat forms SHALL accept `[providers.config]` integers `max_tokens` (at least 1, default 4096), `top_k` (0 to 2147483647; 0 disables), `seed` (0 to 4294967295) and numbers `temperature` (0 to 2), `top_p` (above 0 through 1), `min_p` (0 to 1), `repeat_penalty` (finite positive), `presence_penalty` and `frequency_penalty` (-2 to 2). Other defaults are native. Reject invalid types or ranges at open naming the key. Sampling changes SHALL NOT reload the engine.

#### Scenario: Out-of-range sampling option is rejected
- **WHEN** `temperature = 3.0` is configured, or `top_p = 0`, or `max_tokens = 0`
- **THEN** opening fails with an error naming the offending key

#### Scenario: Sampling values reach both chat forms
- **WHEN** two providers on the same model use respectively no new keys and `top_k = 20`, `min_p = 0.05`, `seed = 42`, `repeat_penalty = 1.1`, `presence_penalty = -1.0`, `frequency_penalty = 0.5`
- **THEN** the first sends none of those fields, the second sends all six, with `repeat_penalty` sent as `repetition_penalty`, and there is only one load

#### Scenario: Invalid sampling values name the key
- **WHEN** a provider is opened separately with a negative or overflowing integer, `min_p = 1.1`, `repeat_penalty = 0`, either additive penalty outside [-2, 2], or a wrong type
- **THEN** each opening fails before a load and identifies the offending setting

### Requirement: Per-request options
The provider SHALL send a per-request `max_tokens` instead of the configured value without clamping to a native cap. Ignore per-request `reasoning_effort` without error.

#### Scenario: Per-request output cap overrides the configured one
- **WHEN** requests override `max_tokens = 512` with 16 and 20000, including one with `reasoning_effort = "high"`
- **THEN** native receives 16 and 20000 unchanged, even above its own cap, and no reasoning effort

### Requirement: Template arguments are passed through
The provider SHALL pass `providers.config.chat_template_kwargs` (optional table) unchanged except to merge `providers.config.enable_thinking` (optional boolean) once. Both unset means no field. Conflicting values, non-boolean shorthand or reserved table keys (`messages`, `tools`, `chat_template`, `tokenize`) SHALL fail opening naming the offending settings.

#### Scenario: Template arguments are passed through
- **WHEN** the table sets `enable_thinking = false`, or both the table and shorthand are unset
- **THEN** every request carries the false value inside the table in the first case and omits the entire field in the second

#### Scenario: Reserved template argument is rejected
- **WHEN** `chat_template_kwargs = { messages = [] }` is configured
- **THEN** opening fails with an error naming `chat_template_kwargs` and `messages`

#### Scenario: Thinking shorthand preserves other arguments
- **WHEN** `enable_thinking = false` is used alone or with other template arguments, including an equal duplicate
- **THEN** both chat forms send one false value inside the template arguments, preserve the other keys and reuse the engine

#### Scenario: Conflicting thinking settings are rejected
- **WHEN** the shorthand conflicts with the table or the shorthand is a string
- **THEN** opening fails naming both conflicting keys or the mistyped shorthand respectively

### Requirement: Stream content and framing
The provider SHALL emit text and separate thinking deltas in native order. The empty finished event ends the reply without content. A native `:` ping produces neither output nor error. Only the first pre-output ping opens with in-progress metadata; thereafter use structured deltas, completed items and a single response terminal without synthetic text, tool fragments or usage.

#### Scenario: Text and reasoning are streamed apart
- **WHEN** the native engine produces a delta with reasoning `think` and then a delta with content `hi`
- **THEN** the stream delivers a thinking delta `think` and then a text delta `hi`

#### Scenario: Terminal empty event ends the reply
- **WHEN** native sends text `hi`, two `:` pings, finish `stop` and an empty finished event
- **THEN** only `hi` and one `stop` done event arrive, without error

#### Scenario: Prefill opens once without committing output
- **WHEN** two keep-alives arrive before any output
- **THEN** one metadata event lets the host return a cancellable stream before the first token; the final reply retains the real reasoning, text, completed calls, usage and finish reason

### Requirement: Usage and termination
Always request usage. The provider SHALL accept usage after the finish chunk and report it once if present, before the single done event. Map prompt/completion to input/output; reasoning and cache counts are zero. In structured mode emit one terminal with finish and any usage instead. Nothing follows the terminal. Missing finish SHALL produce a response-format error without a done event.

#### Scenario: Usage after the finish chunk is reported
- **WHEN** native sends `stop`, then empty choices with 12 prompt and 3 completion tokens, then the empty terminal
- **THEN** one usage event reports 12 input, 3 output and zero reasoning and cache counts, followed by a single `stop` done event and nothing else

#### Scenario: Stream that ends without a finish reason is an error
- **WHEN** the native engine sends a content delta and then the empty finished event, with no finish reason in between
- **THEN** the reply ends with a response-format error and no done event

#### Scenario: Missing usage still completes
- **WHEN** the native engine ends a reply with finish reason `stop` and no usage
- **THEN** the stream delivers no usage event and one done event with finish reason `stop`

### Requirement: Finish reasons and failures
The provider SHALL pass through `stop` and `length`, map `repetition` to `other` and report unrecognized values as `unknown` with a warning, not a failure. Failure after output SHALL end in error without a done event.

#### Scenario: Repetition finish is reported as other
- **WHEN** the native engine ends a reply with finish reason `repetition`
- **THEN** the reply ends with one done event with finish reason `other`

#### Scenario: Unknown finish value is reported as unknown
- **WHEN** the native engine ends a reply with finish reason `paused`
- **THEN** the reply ends with one done event with finish reason `unknown`, and a warning naming `paused` is logged

#### Scenario: Native failure after output ends the stream with an error
- **WHEN** the native engine delivers a text delta and then returns a runtime failure
- **THEN** the stream delivers the text delta, then an error, and no done event

### Requirement: Blocking chat returns the same reply
A blocking chat SHALL return the reply the streaming form would have delivered for the same request: its text, reasoning, completed tool calls, usage and finish reason.

#### Scenario: Blocking chat returns the assembled reply
- **WHEN** the native engine produces reasoning `think`, content `hi`, finish reason `stop` and usage of 12 prompt tokens and 3 completion tokens for a blocking chat
- **THEN** the returned output has the text `hi`, the reasoning `think`, finish reason `stop`, 12 input tokens and 3 output tokens

### Requirement: Automatic tools and streamed calls
When tools are offered the provider SHALL send them with automatic choice; otherwise omit both fields even with tool history. Stream each call's index, id and name, then argument deltas. Complete calls only at the end. An unoffered tool SHALL end the reply with an error naming it and no completed calls.

#### Scenario: No tools means no tool fields
- **WHEN** a request offers no tools, with tool calls and results in its history
- **THEN** the request sent to the native engine has neither a tool list nor a tool choice

#### Scenario: Tool call is streamed and completed
- **WHEN** a request offers the tool `lookup`, and the native engine streams a call with id `c1`, name `lookup` and the argument fragments `{"x":` and `1}`, then finish reason `tool_calls` and usage
- **THEN** the stream delivers a start event for index 0 with id `c1` and name `lookup`, two argument deltas, a usage event, a completed call with arguments `{"x":1}`, and a done event with finish reason `tool_calls`

#### Scenario: Call to a tool that was not offered is an error
- **WHEN** a request offers the tool `lookup` and the native engine streams a call named `delete_all`
- **THEN** the reply ends with an error naming `delete_all`, and no call is completed

### Requirement: Complete and cut tool calls
Native may report `tool_calls` even at a limit. The provider SHALL retain that reason only when every call has a complete JSON object, otherwise report `length` regardless of usage or token counts. Complete each intact call even in a cut reply; never complete, repair or raise an error for an incomplete one.

#### Scenario: Reply cut inside tool arguments finishes as length
- **WHEN** the native engine ends a reply with finish reason `tool_calls` and one call whose arguments are `{"path":"/tmp/a`
- **THEN** the reply ends with finish reason `length`, and no call is completed

#### Scenario: Complete tool reply at the output cap finishes as tool calls
- **WHEN** a request carries `max_tokens = 64` and the native engine ends the reply with finish reason `tool_calls`, usage of 64 completion tokens and one call with arguments `{"x":1}`
- **THEN** the call is completed and the reply ends with finish reason `tool_calls`

#### Scenario: Incomplete arguments without usage finish as length
- **WHEN** the native engine ends a reply with finish reason `tool_calls`, no usage, and one call whose arguments are `{"x":`
- **THEN** the reply ends with finish reason `length`, no call is completed, and no error is delivered

#### Scenario: Call completed before the cut is kept
- **WHEN** the native engine ends a reply with finish reason `tool_calls`, a first call with arguments `{"x":1}` and a second call with arguments `{"y":`
- **THEN** the first call is completed, the second is not, and the reply ends with finish reason `length`

### Requirement: Cancellation and paused streams
Dropping a stream or unfinished blocking call SHALL return immediately without blocking a runtime worker, stop generation at the next native event (including a keepalive) and leave the engine reusable. A paused reader SHALL NOT block native: buffer up to one reply until read.

#### Scenario: Dropped stream stops generation
- **WHEN** a reply stream is dropped after its first text delta while the native engine is still generating
- **THEN** the native engine is told to stop at its next native event

#### Scenario: Dropping does not wait for the native engine
- **WHEN** a reply stream is dropped while the native engine is inside a step that has not returned
- **THEN** the drop returns while the native engine is still inside that step

#### Scenario: Cancelled blocking chat stops generation
- **WHEN** a blocking chat call is dropped while the native engine is still generating
- **THEN** the native engine is told to stop at its next native event, and the drop returns without waiting for it

#### Scenario: Keep-alive frame lets a cancel stop prompt processing
- **WHEN** a reply stream is dropped before any output, and the native engine then sends an event with the text `:`
- **THEN** the native engine is told to stop at that event

#### Scenario: Paused consumer does not block generation
- **WHEN** a consumer reads nothing from a reply stream while the native engine produces 10,000 output events
- **THEN** the native engine finishes the reply without waiting for the consumer, and the consumer can read all events afterwards

### Requirement: Generation slots
Across providers sharing one engine, at most `max_num_seqs` generations SHALL run. Queue further requests in arrival order rather than fail. Cancelled waiters never start. Active cancellations hold the slot until native returns. A failed thread start SHALL return a provider error and release the slot.

#### Scenario: Extra request waits for a free slot
- **WHEN** `max_num_seqs = 1`, one generation is running and a second request arrives
- **THEN** the second request starts only after the first generation has ended, and completes normally

#### Scenario: Cancelled waiting request never starts
- **WHEN** `max_num_seqs = 1`, one generation is running, a second request is waiting and is then dropped
- **THEN** no generation is started for the second request, and a third request is served after the first

#### Scenario: Cancelled generation keeps its slot until the native engine returns
- **WHEN** `max_num_seqs = 1` and a running generation's stream is dropped while the native engine is inside a step
- **THEN** a waiting request starts only after the native engine has returned from the cancelled generation

#### Scenario: Failed thread start frees the slot
- **WHEN** `max_num_seqs = 1` and the thread for a generation cannot be started
- **THEN** the call fails with a provider error that says so, and the next request is served

### Requirement: Native request failures
The provider SHALL preserve native messages and classify prompts reaching or exceeding the window as `context_window_exceeded`. Other invalid requests, including an operator prompt limit or unknown parser, are `invalid_request`.

#### Scenario: Prompt over the context is a context-window error
- **WHEN** the native engine refuses a request with a message containing `maximum model length of 128`, or `This model's maximum context length is 128 tokens`
- **THEN** the call fails with a provider failure of kind `context_window_exceeded` whose message contains the native message

#### Scenario: Operator prompt limit is an invalid request
- **WHEN** the native engine refuses a request with a message naming `VT_SERVER_MAX_PROMPT_CHARS`
- **THEN** the call fails with a provider failure of kind `invalid_request`

#### Scenario: Unknown parser name is an invalid request
- **WHEN** the native engine refuses a request as invalid with the message `unknown tool parser "nope" (not a registered parser)`
- **THEN** the call fails with a provider failure of kind `invalid_request` whose message contains `unknown tool parser "nope"`

### Requirement: Generation errors and panics
Native runtime or unclassified failures and `abort` or `error` finishes SHALL be `unknown_permanent`. Malformed native output is a response-format error; stop generation on undecodable events. Return other unlisted errors as provider errors with native text. A panic SHALL end the reply with a provider error naming the panic, never propagate to the host or prevent later chat.

#### Scenario: Native runtime failure is a permanent provider error
- **WHEN** the native engine returns a runtime failure with the message `device lost`
- **THEN** the call fails with a provider failure of kind `unknown_permanent` whose message contains `device lost`

#### Scenario: Malformed native output error is a response format error
- **WHEN** the native engine returns an error that says its output was not valid UTF-8
- **THEN** the call fails with a response-format error

#### Scenario: Unlisted native error is a provider error
- **WHEN** the native engine returns an error of a kind this specification has no rule for
- **THEN** the call fails with a provider error whose message starts with `vllm_cpp:` and contains the error's text

#### Scenario: Undecodable native output is a response format error
- **WHEN** the native engine delivers an output event that is neither JSON, nor the keep-alive text `:`, nor the empty finished event
- **THEN** the reply ends with a response-format error, the native engine is told to stop, and no done event is delivered

#### Scenario: Panic in generation is reported
- **WHEN** generation panics
- **THEN** the reply ends with a provider error that names a panic, and the provider answers the next request

### Requirement: Unsupported operations are refused
Text completion, embeddings, transcription and speech requests to a `vllm_cpp` provider SHALL fail with a not-implemented error.

#### Scenario: Embedding and completion requests are not implemented
- **WHEN** a `vllm_cpp` provider receives an embedding request or a text completion request
- **THEN** each fails with a not-implemented error naming `vllm_cpp`

### Requirement: Real-model chat behaviour
With `Qwen/Qwen3-0.6B`, an unpatched native library and `chat_template_kwargs = { enable_thinking = false }`, the provider SHALL satisfy the following live cases. Ignore these tests unless `QMT_RUN_LIVE_VLLM_CPP=1` is set.

#### Scenario: Real model streams one usage and one done
- **WHEN** the model is asked a short question with `max_tokens = 64` through the streaming form
- **THEN** the stream delivers text, exactly one usage event and then exactly one done event

#### Scenario: Real overlong prompt is a context-window error
- **WHEN** the model is loaded with `max_model_len = 128` and a request's prompt is longer than 128 tokens
- **THEN** the call fails with a provider failure of kind `context_window_exceeded`, and a following short request is answered

#### Scenario: Real cancelled stream frees the engine
- **WHEN** a stream with `max_tokens = 512` is dropped after its first delta, with `max_num_seqs = 1`
- **THEN** a following request is answered

#### Scenario: Real concurrent requests both complete
- **WHEN** two requests are sent at the same time to a provider with `max_num_seqs = 1`, and again with `max_num_seqs = 2`
- **THEN** both replies complete with finish reason `stop` in both runs

#### Scenario: Real tool round trip
- **WHEN** no `tool_parser` is set, the model is offered a tool `get_weather` with a `city` string parameter and asked for the weather in Paris, and the completed call's result is sent back
- **THEN** the first reply completes exactly one call to `get_weather` whose arguments are a JSON object, with finish reason `tool_calls`, and the second reply is text with finish reason `stop`

#### Scenario: Real prefill cancellation permits another turn
- **WHEN** a user cancels a long prompt before its first token with no runtime environment overrides
- **THEN** the stream opens on keepalive metadata, cancellation is observed during prefill, and a following short request is answered on the same engine

#### Scenario: Embedded chat has no hidden reply ceiling
- **WHEN** the requested output exceeds 4096 tokens with sufficient context and no operator cap
- **THEN** generation can pass 4096 tokens; if the model stops early, only direct evidence that native applied no clamp counts as proof

#### Scenario: Real cut tool reply finishes as length
- **WHEN** the model is offered a tool `write_file` with `path` and `content` string parameters and asked to write a text of about 200 words with it, with `max_tokens = 24`
- **THEN** the reply ends with finish reason `length`, and no call is completed
