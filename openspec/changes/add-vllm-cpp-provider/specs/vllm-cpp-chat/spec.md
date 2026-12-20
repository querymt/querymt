# Spec Delta

## Purpose

Defines how the `vllm_cpp` provider serves chat: the request it sends to the native engine, streaming and blocking replies, tool calls and replies cut at a limit, usage, cancellation, waiting for a free slot, error classification and unsupported operations.

## ADDED Requirements

### Requirement: Conversations are sent as chat requests
The provider SHALL send a conversation to the native engine as an OpenAI-style chat request. The configured `system` text (string, optional, in `[providers.config]`) SHALL be the first message when set. User and assistant text, assistant tool calls (call id, name and argument string) and tool results (call id and text) SHALL follow in conversation order.

#### Scenario: Conversation is sent in order
- **WHEN** `system = "Be brief."` is configured and the conversation is a user message, an assistant message with the tool call `lookup` (id `call-7`, arguments `{"x":1}`), and a tool result for `call-7` with the text `answer`
- **THEN** the request holds four messages in this order: system `Be brief.`, the user text, an assistant message with one tool call with id `call-7`, name `lookup` and arguments `{"x":1}`, and a tool message with call id `call-7` and content `answer`

### Requirement: Reasoning and opaque items are not replayed
Reasoning and opaque provider items in the conversation history SHALL NOT be sent to the native engine. Their presence SHALL NOT fail the request, so a conversation that began on another provider can continue on `vllm_cpp`.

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

### Requirement: Sampling options
The provider SHALL accept in `[providers.config]`: `max_tokens` (integer, at least 1, default 4096), the output-token cap of a reply; `temperature` (number, 0 to 2, optional); and `top_p` (number, greater than 0 and at most 1, optional). Unset `temperature` and `top_p` SHALL leave the native default. A value outside its range SHALL be rejected with an error naming the key when the provider is opened.

#### Scenario: Out-of-range sampling option is rejected
- **WHEN** `temperature = 3.0` is configured, or `top_p = 0`, or `max_tokens = 0`
- **THEN** opening fails with an error naming the offending key

### Requirement: Per-request options
A per-request `max_tokens` SHALL replace the configured output cap for that request. A per-request `reasoning_effort` SHALL be ignored without failing the request.

#### Scenario: Per-request output cap overrides the configured one
- **WHEN** `max_tokens = 512` is configured and a request carries `max_tokens = 16`
- **THEN** the request sent to the native engine has an output cap of 16

#### Scenario: Reasoning effort is ignored
- **WHEN** a request carries `reasoning_effort = "high"`
- **THEN** the request is sent as if no reasoning effort were given

### Requirement: The output cap follows the native cap
The native engine caps new tokens at 4,096, or at the value of the environment variable `VT_SERVER_MAX_NEW_TOKENS` when it is set (0 removes the cap). An output cap above the native cap SHALL be lowered to it before the request is sent, and the lowered value SHALL be the request's effective output cap.

#### Scenario: Output cap above the native cap is lowered
- **WHEN** a request carries `max_tokens = 20000` and `VT_SERVER_MAX_NEW_TOKENS` is not set
- **THEN** the request sent to the native engine has an output cap of 4,096, and 4,096 is the effective output cap of the request

### Requirement: Streaming delivers text and reasoning as produced
A streaming chat SHALL deliver the reply's text as text deltas and the reasoning the native engine separates as thinking deltas, in the order the native engine produces them.

#### Scenario: Text and reasoning are streamed apart
- **WHEN** the native engine produces a delta with reasoning `think` and then a delta with content `hi`
- **THEN** the stream delivers a thinking delta `think` and then a text delta `hi`

### Requirement: A reply ends with one usage event and one done event
A reply that ends normally SHALL deliver exactly one usage event, when the native engine reported usage, and then exactly one done event with the finish reason. Nothing SHALL follow the done event. When the native engine did not report usage, the reply SHALL still complete, without a usage event.

#### Scenario: Usage precedes the single done
- **WHEN** the native engine ends a reply with finish reason `stop` and usage of 12 prompt tokens and 3 completion tokens
- **THEN** the stream delivers one usage event with 12 input tokens and 3 output tokens, then one done event with finish reason `stop`, and then ends

#### Scenario: Missing usage still completes
- **WHEN** the native engine ends a reply with finish reason `stop` and no usage
- **THEN** the stream delivers no usage event and one done event with finish reason `stop`

### Requirement: A failed reply ends with an error
When the native engine fails after output was delivered, the stream SHALL end with an error and SHALL NOT deliver a done event.

#### Scenario: Native failure after output ends the stream with an error
- **WHEN** the native engine delivers a text delta and then returns a runtime failure
- **THEN** the stream delivers the text delta, then an error, and no done event

### Requirement: Blocking chat returns the same reply
A blocking chat SHALL return the reply the streaming form would have delivered for the same request: its text, reasoning, completed tool calls, usage and finish reason.

#### Scenario: Blocking chat returns the assembled reply
- **WHEN** the native engine produces reasoning `think`, content `hi`, finish reason `stop` and usage of 12 prompt tokens and 3 completion tokens for a blocking chat
- **THEN** the returned output has the text `hi`, the reasoning `think`, finish reason `stop`, 12 input tokens and 3 output tokens

### Requirement: Tools are offered with automatic choice
When a request offers tools, the provider SHALL send them to the native engine with automatic tool choice. When a request offers none, the request sent SHALL carry no tools and no tool choice, also when the history holds tool calls.

#### Scenario: No tools means no tool fields
- **WHEN** a request offers no tools, with tool calls and results in its history
- **THEN** the request sent to the native engine has neither a tool list nor a tool choice

### Requirement: Tool calls are streamed and completed
For each call the model makes, a streaming chat SHALL deliver a start event with the call's index, id and name, then the argument text as deltas, and, when the reply ends, a completed call whose arguments are a complete JSON object.

#### Scenario: Tool call is streamed and completed
- **WHEN** a request offers the tool `lookup`, and the native engine streams a call with id `c1`, name `lookup` and the argument fragments `{"x":` and `1}`, then finish reason `tool_calls` with usage below every limit
- **THEN** the stream delivers a start event for index 0 with id `c1` and name `lookup`, two argument deltas, a usage event, a completed call with arguments `{"x":1}`, and a done event with finish reason `tool_calls`

### Requirement: Invalid tool calls are errors
A call to a tool that the request did not offer SHALL end the reply with an error naming the tool. A reply that was not cut at a limit and holds a call whose arguments are not a complete JSON object SHALL end with a response-format error. In both cases no call SHALL be completed, and no repair of the arguments SHALL be attempted.

#### Scenario: Call to a tool that was not offered is an error
- **WHEN** a request offers the tool `lookup` and the native engine streams a call named `delete_all`
- **THEN** the reply ends with an error naming `delete_all`, and no call is completed

#### Scenario: Malformed arguments in a complete reply are an error
- **WHEN** the native engine ends a reply with finish reason `tool_calls`, usage below every limit, and a call whose arguments are `{"x":`
- **THEN** the reply ends with a response-format error, and no call is completed

### Requirement: A tool reply cut at a limit is detected
The native engine reports finish reason `tool_calls` whenever it parsed a tool call, also when generation stopped at a limit. The provider SHALL treat such a reply as cut at a limit when its output tokens reached the request's effective output cap, or its input plus output tokens reached the configured `max_model_len`, or usage is missing and a call's arguments are not a complete JSON object.

#### Scenario: Reply at the context limit finishes as length
- **WHEN** `max_model_len = 1024`, the effective output cap is 64, and the native engine ends a reply with finish reason `tool_calls`, 1,000 prompt tokens, 24 completion tokens and one call with arguments `{"x":1}`
- **THEN** the call is completed and the reply ends with finish reason `length`

#### Scenario: Tool reply below both limits finishes as tool calls
- **WHEN** `max_model_len = 1024`, the effective output cap is 64, and the native engine ends a reply with finish reason `tool_calls`, 999 prompt tokens, 24 completion tokens and one call with arguments `{"x":1}`
- **THEN** the call is completed and the reply ends with finish reason `tool_calls`

### Requirement: A cut tool reply ends as length and keeps its complete calls
A tool reply cut at a limit SHALL end with finish reason `length`. Its calls whose arguments are a complete JSON object SHALL be completed. A call whose arguments are not a complete JSON object SHALL NOT be completed and SHALL NOT be an error.

#### Scenario: Reply cut inside tool arguments finishes as length
- **WHEN** the effective output cap is 16 and the native engine ends a reply with finish reason `tool_calls`, 16 completion tokens, and one call whose arguments are `{"path":"/tmp/a`
- **THEN** the reply ends with finish reason `length`, and no call is completed

#### Scenario: Call completed before the cut is kept
- **WHEN** the effective output cap is 64 and the native engine ends a reply with finish reason `tool_calls`, 64 completion tokens, a first call with arguments `{"x":1}` and a second call with arguments `{"y":`
- **THEN** the first call is completed, the second is not, and the reply ends with finish reason `length`

### Requirement: Usage
The provider SHALL ask the native engine for usage on every request and SHALL report its prompt tokens as input tokens and its completion tokens as output tokens. Reasoning, cache-read and cache-write token counts SHALL be reported as 0: the native engine does not count them.

#### Scenario: Usage maps prompt and completion tokens
- **WHEN** the native engine reports 127 prompt tokens and 9 completion tokens
- **THEN** the reply's usage has 127 input tokens, 9 output tokens, and 0 reasoning, cache-read and cache-write tokens

### Requirement: Cancellation stops generation without waiting
Dropping a reply stream, or dropping a blocking chat call before it returns, SHALL stop the native generation at its next output event. The drop SHALL return without waiting for the native engine, so it never blocks a worker of the plugin's async runtime. The engine SHALL stay usable for later requests.

#### Scenario: Dropped stream stops generation
- **WHEN** a reply stream is dropped after its first text delta while the native engine is still generating
- **THEN** the native engine is told to stop at its next output event

#### Scenario: Dropping does not wait for the native engine
- **WHEN** a reply stream is dropped while the native engine is inside a step that takes 2 seconds
- **THEN** the drop returns in less than 100 milliseconds

#### Scenario: Cancelled blocking chat stops generation
- **WHEN** a blocking chat call is dropped while the native engine is still generating
- **THEN** the native engine is told to stop at its next output event, and the drop returns without waiting for it

### Requirement: A slow consumer does not block the native engine
A consumer that stops reading a reply stream without dropping it SHALL NOT block the native engine. Output events SHALL be buffered until they are read; the buffer is bounded by the reply's effective output cap.

#### Scenario: Paused consumer does not block generation
- **WHEN** a consumer reads nothing from a reply stream while the native engine produces 10,000 output events
- **THEN** the native engine finishes the reply without waiting for the consumer, and the consumer can read all events afterwards

### Requirement: Requests wait for a free slot
At most `max_num_seqs` generations SHALL run on one engine at the same time, counted across all providers that share the engine. A further request SHALL wait until a slot is free and SHALL be served in arrival order; it SHALL NOT fail because the engine is busy.

#### Scenario: Extra request waits for a free slot
- **WHEN** `max_num_seqs = 1`, one generation is running and a second request arrives
- **THEN** the second request starts only after the first generation has ended, and completes normally

### Requirement: Cancelled requests and slots
A waiting request that is cancelled SHALL never start a generation. A cancelled generation SHALL keep its slot until the native engine has returned from it.

#### Scenario: Cancelled waiting request never starts
- **WHEN** `max_num_seqs = 1`, one generation is running, a second request is waiting and is then dropped
- **THEN** no generation is started for the second request, and a third request is served after the first

#### Scenario: Cancelled generation keeps its slot until the native engine returns
- **WHEN** `max_num_seqs = 1` and a running generation's stream is dropped while the native engine is inside a step
- **THEN** a waiting request starts only after the native engine has returned from the cancelled generation

### Requirement: Context refusals are context-window errors
A prompt that the native engine refuses because it reaches or exceeds the context limit SHALL be reported as a provider failure of kind `context_window_exceeded`, carrying the native message.

#### Scenario: Prompt over the context is a context-window error
- **WHEN** the native engine refuses a request with a message containing `maximum model length of 128`, or `This model's maximum context length is 128 tokens`
- **THEN** the call fails with a provider failure of kind `context_window_exceeded` whose message contains the native message

### Requirement: Other native failures are classified
Any other request the native engine rejects as invalid, including the operator limit `VT_SERVER_MAX_PROMPT_CHARS`, SHALL be reported as a provider failure of kind `invalid_request`. A native runtime failure, an unclassified native failure, and a native finish reason of `abort` or `error` SHALL be reported as a provider failure of kind `unknown_permanent`.

#### Scenario: Operator prompt limit is an invalid request
- **WHEN** the native engine refuses a request with a message naming `VT_SERVER_MAX_PROMPT_CHARS`
- **THEN** the call fails with a provider failure of kind `invalid_request`

#### Scenario: Native runtime failure is a permanent provider error
- **WHEN** the native engine returns a runtime failure with the message `device lost`
- **THEN** the call fails with a provider failure of kind `unknown_permanent` whose message contains `device lost`

### Requirement: Undecodable output and panics are contained
Native output that the provider cannot decode SHALL end the reply with a response-format error and stop the generation. A panic inside generation SHALL end the reply with a provider error that says so; it SHALL NOT propagate to the host, and the provider SHALL stay usable.

#### Scenario: Undecodable native output is a response format error
- **WHEN** the native engine delivers an output event that is not JSON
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
With the public checkpoint `Qwen/Qwen3-0.6B` and an unpatched native library, the provider SHALL stream a reply, refuse an overlong prompt as a context-window error and keep working afterwards, stop a cancelled stream, serve two requests at once, and complete a tool round trip. Live tests verify this; they are ignored unless `QMT_RUN_LIVE_VLLM_CPP=1` is set.

#### Scenario: Real model streams one usage and one done
- **WHEN** the model is asked a short question with `max_tokens = 64` through the streaming form
- **THEN** the stream delivers text, exactly one usage event and then exactly one done event

#### Scenario: Real overlong prompt is a context-window error
- **WHEN** the model is loaded with `max_model_len = 128` and a request's prompt is longer than 128 tokens
- **THEN** the call fails with a provider failure of kind `context_window_exceeded`, and a following short request is answered

#### Scenario: Real cancelled stream frees the engine
- **WHEN** a stream with `max_tokens = 512` is dropped after its first delta, with `max_num_seqs = 1`
- **THEN** a following request is answered within 30 seconds

#### Scenario: Real concurrent requests both complete
- **WHEN** two requests are sent at the same time to a provider with `max_num_seqs = 1`, and again with `max_num_seqs = 2`
- **THEN** both replies complete with finish reason `stop` in both runs

#### Scenario: Real tool round trip
- **WHEN** the model is offered a tool `get_weather` with a `city` string parameter and asked for the weather in Paris, and the completed call's result is sent back
- **THEN** the first reply completes a call to `get_weather` whose arguments are a JSON object, with finish reason `tool_calls`, and the second reply is text with finish reason `stop`
