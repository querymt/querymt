# llama-cpp-context-reuse Specification

## Purpose

Defines how the llama.cpp provider keeps a context between requests so that a request processes only the part of its prompt the context does not already hold, including for models whose state cannot be rewound and for speculative decoding, and when it processes the whole prompt instead.

## Requirements

### Requirement: Prompt cache option
The llama.cpp provider SHALL accept the option `cache_prompt`, a boolean with default `true` (in `providers.toml`: `config.cache_prompt` of the provider's `[[providers]]` entry). With `true` the provider keeps a context between requests and reuses it. With `false` every request processes its whole prompt in a context of its own that is freed when the request ends. A value that is not a boolean SHALL fail the provider's configuration with an error naming `cache_prompt`.

#### Scenario: Prompt cache is on by default
- **WHEN** a provider is configured without `cache_prompt`
- **THEN** its second request with the same prompt start reuses tokens of the first

#### Scenario: Prompt cache turned off
- **WHEN** a provider is configured with `cache_prompt = false` and two requests with the same prompt follow each other
- **THEN** both report `cache_read = 0`, and no context is held after either

#### Scenario: Prompt cache value is not a boolean
- **WHEN** a provider is configured with `cache_prompt = "yes"`
- **THEN** the configuration is rejected with an error naming `cache_prompt`

### Requirement: Checkpoint limit option
The llama.cpp provider SHALL accept the option `ctx_checkpoints`, a non-negative integer with default `32` (in `providers.toml`: `config.ctx_checkpoints`), the largest number of checkpoints kept with a kept context. `0` keeps none. A negative, fractional or non-numeric value SHALL fail the provider's configuration with an error naming `ctx_checkpoints`. The option has no effect when `cache_prompt` is `false`.

#### Scenario: Checkpoint limit default
- **WHEN** a provider is configured without `ctx_checkpoints`
- **THEN** up to 32 checkpoints are kept

#### Scenario: Checkpoint limit of zero
- **WHEN** a provider is configured with `ctx_checkpoints = 0`
- **THEN** no checkpoint is ever kept

#### Scenario: Checkpoint limit is not a non-negative integer
- **WHEN** a provider is configured with `ctx_checkpoints = -1` or `ctx_checkpoints = "many"`
- **THEN** the configuration is rejected with an error naming `ctx_checkpoints`

### Requirement: A request reuses the shared prompt start
With the prompt cache on, a request SHALL NOT process again the leading tokens of its prompt that the kept context already holds from earlier requests, and SHALL process the rest. At least the last token of every prompt SHALL be processed. Tokens the model generated in an earlier request count as held.

#### Scenario: Next step of a conversation
- **GIVEN** a request with a prompt of 8,238 tokens has completed
- **WHEN** the next request's prompt starts with those 8,238 tokens and adds 281
- **THEN** at most the 281 new tokens and the tokens after the latest usable checkpoint are processed, and the rest is reused

#### Scenario: First request on a model
- **WHEN** the first request arrives after the model was loaded
- **THEN** the whole prompt is processed and nothing is reused

#### Scenario: Prompt that shares nothing
- **WHEN** a request's prompt differs from the kept tokens at its first token
- **THEN** the whole prompt is processed

#### Scenario: Same prompt sent twice
- **WHEN** a request repeats the prompt of the request before it
- **THEN** at least one token is processed, and the reply is generated from the full prompt

### Requirement: The context holds exactly the prompt before generation
Whatever was reused, when generation starts the context SHALL hold the request's prompt tokens in order and nothing else. Tokens of an earlier request that the new prompt does not share SHALL have no effect on the reply.

#### Scenario: History edited before the end
- **GIVEN** a kept context holding a prompt of 12,000 tokens
- **WHEN** a request's prompt matches the first 8,100 tokens and then differs
- **THEN** generation starts from a context that holds only the request's prompt, with none of the earlier tokens after position 8,100

#### Scenario: Shorter prompt than the kept one
- **WHEN** a request's prompt is a strict start of the kept tokens
- **THEN** generation starts from a context that holds the request's prompt and nothing after it

### Requirement: Models that cannot be rewound reuse from a checkpoint
For a model whose context cannot drop the end of a sequence (recurrent, hybrid, and sliding-window models without `swa_full`), the provider SHALL take checkpoints while it processes a prompt and SHALL resume a later request from the newest checkpoint that lies at or before the shared prompt start. Without such a checkpoint the whole prompt SHALL be processed. When checkpoints are enabled (`ctx_checkpoints > 0`) and the context's state can be saved, each prompt SHALL leave a checkpoint within `n_ubatch + 4` tokens of its end; a state that cannot be saved leaves the existing checkpoints as they are, and a later request without a usable checkpoint processes its whole prompt.

#### Scenario: Hybrid model continues a conversation
- **GIVEN** a hybrid model and a completed request with a prompt of 8,238 tokens
- **WHEN** the next request's prompt starts with those tokens
- **THEN** processing resumes from a checkpoint no more than `n_ubatch + 4` tokens before position 8,238

#### Scenario: Hybrid model with no usable checkpoint
- **GIVEN** a hybrid model whose kept checkpoints all lie after the shared prompt start
- **WHEN** the request is prepared
- **THEN** the whole prompt is processed and the reply is still generated

#### Scenario: Hybrid model without checkpoints
- **GIVEN** a hybrid model and `ctx_checkpoints = 0`
- **WHEN** a request's prompt differs from the kept tokens before their end
- **THEN** the whole prompt is processed

#### Scenario: Model that can be rewound takes no checkpoint
- **WHEN** a request runs on a model whose context can drop the end of a sequence
- **THEN** no checkpoint is taken, and the next request reuses the whole shared prompt start

### Requirement: Checkpoints stay within the limit and stay valid
The provider SHALL keep at most `ctx_checkpoints` checkpoints for a kept context. When the limit is reached it SHALL drop a checkpoint that lies within 8,192 tokens of the one before it, and otherwise the oldest. A checkpoint that covers tokens the current prompt does not share SHALL be dropped when the request is prepared.

#### Scenario: Limit reached during a long conversation
- **GIVEN** `ctx_checkpoints = 4` and four kept checkpoints
- **WHEN** a request takes a new checkpoint
- **THEN** four checkpoints are kept, and the new one is among them

#### Scenario: Checkpoint past an edit is dropped
- **GIVEN** checkpoints at token counts 7,700, 8,200 and 11,900
- **WHEN** a request's prompt shares only the first 8,100 tokens
- **THEN** the checkpoints at 8,200 and 11,900 are dropped and the one at 7,700 is used

### Requirement: Usage reports reused and processed tokens
A response's usage SHALL report the reused prompt tokens as `cache_read` and the processed prompt tokens as `input_tokens`. Their sum SHALL equal the number of tokens in the request's prompt.

#### Scenario: Usage of a request that reused
- **WHEN** a request with a prompt of 8,519 tokens reuses 8,234 of them
- **THEN** its usage reports `cache_read = 8234` and `input_tokens = 285`

#### Scenario: Usage of a request that reused nothing
- **WHEN** a request with a prompt of 8,238 tokens reuses nothing
- **THEN** its usage reports `cache_read = 0` and `input_tokens = 8238`

### Requirement: A request with other context options gets a new kept context
A kept context SHALL be reused only by a request whose context options equal those it was created with: context size, batch sizes, thread counts, `flash_attention`, KV cache types, `swa_full`, the LoRA adapters and their scales, and the speculative settings. A request with other options SHALL release the kept context, process its whole prompt in a new one, and keep the new one.

#### Scenario: KV cache type changed between requests
- **WHEN** a request arrives with `kv_cache_type_k = "q4_0"` after one with `q8_0` on the same model
- **THEN** the whole prompt is processed, and the following request with `q4_0` reuses

#### Scenario: Adapter scale changed between requests
- **WHEN** a request arrives with another `scale` for a configured LoRA adapter
- **THEN** the whole prompt is processed with the new scale

#### Scenario: Sampling options changed between requests
- **WHEN** a request differs from the one before it only in `temperature`, `top_p`, `max_tokens` or `reasoning_effort`
- **THEN** the shared prompt start is reused

### Requirement: A context without a fixed size is reused while it is large enough
When `n_ctx` is neither configured nor chosen by the memory fit, the context size follows each request. A kept context SHALL then be reused by a request whose prompt and `max_tokens` fit in it, and SHALL be released and replaced by a larger kept context when they do not.

#### Scenario: Unsized context large enough for the request
- **GIVEN** `n_ctx` is not set and the kept context has 8,192 positions
- **WHEN** a request needs 6,000 positions for its prompt and `max_tokens`
- **THEN** the kept context is reused

#### Scenario: Unsized context too small for the request
- **GIVEN** `n_ctx` is not set and the kept context has 4,096 positions
- **WHEN** a request needs 6,000 positions for its prompt and `max_tokens`
- **THEN** the kept context is released and a larger one is created and kept

### Requirement: Requests the prompt cache does not cover
A request that carries images or audio, or runs with `backend_sampling = true`, SHALL process its whole prompt in a context of its own, as without the prompt cache, and SHALL report `cache_read = 0`. The kept context SHALL be released before that context is created, so that the provider never holds two contexts for one request.

#### Scenario: Request with an image
- **WHEN** a request carries an image while a context is kept
- **THEN** the kept context is released, the whole prompt is processed, and the usage reports `cache_read = 0`

#### Scenario: Request with backend sampling
- **WHEN** a request runs with `backend_sampling = true`
- **THEN** the whole prompt is processed and no context is kept after it

### Requirement: One kept context per loaded model
The provider SHALL keep at most one context per loaded model, shared by every session and provider instance that uses that model. A request from another conversation SHALL reuse what its prompt shares with the kept tokens and replace the rest. A request that arrives while the kept context is in use SHALL NOT change it: it waits its turn when the model was fitted to memory, and otherwise runs in a context of its own that is not kept.

#### Scenario: Two conversations share a system prompt
- **GIVEN** a kept context from conversation A whose prompt starts with 8,100 tokens of system prompt and tools
- **WHEN** conversation B sends a request with the same 8,100 tokens and its own messages
- **THEN** B reuses up to those 8,100 tokens, and the kept context then holds B's prompt

#### Scenario: Provider built again for the same model
- **WHEN** the same model is selected again and a new provider instance is built for it
- **THEN** its first request reuses the context kept by the earlier instance

#### Scenario: Request while the kept context is busy on an unfitted model
- **GIVEN** a model loaded with `fit = false` and a request in progress
- **WHEN** a second request arrives
- **THEN** it runs at once in a context of its own, reports `cache_read = 0`, and the kept context is unchanged by it

### Requirement: A kept context lives as long as its model
The provider SHALL hold a kept context until its model is unloaded or replaced by another model, or until a request releases it under the requirements above. It SHALL release the kept context before the model it belongs to.

#### Scenario: Another model is loaded
- **WHEN** the provider loads a different model
- **THEN** the context kept for the earlier model is released with it

#### Scenario: Idle time
- **WHEN** no request arrives for an hour and the model stays loaded
- **THEN** the next request with the same prompt start still reuses

### Requirement: Cancelled and failed requests leave a correct state
When the consumer of a streaming request goes away, the provider SHALL stop before the next prompt batch or generated token, and the tokens processed so far SHALL stay reusable. When a request fails while it processes or generates, the kept context SHALL be released, and the next request SHALL process its whole prompt.

#### Scenario: Stream dropped during prompt processing
- **GIVEN** a streaming request whose prompt takes several batches
- **WHEN** its consumer goes away after the first batch
- **THEN** no further batch is processed, and a following request with the same prompt reuses the first batch

#### Scenario: Stream dropped during generation
- **WHEN** the consumer of a streaming request goes away while the reply is generated
- **THEN** generation stops, and a following request reuses the prompt and the tokens generated so far that its prompt shares

#### Scenario: Request fails while processing
- **WHEN** processing a prompt batch fails
- **THEN** the request returns the error, and the next request reports `cache_read = 0`

### Requirement: Speculative decoding reuses with its draft state
A request with speculative decoding (any `speculative.type`: `mtp`, `dflash` or `dflash2`) SHALL reuse under the same rules. The target and the draft state SHALL be kept, checkpointed and restored together, so that after preparation both stand at the same position. Draft tokens the target rejected SHALL NOT remain in the kept state.

#### Scenario: Speculative request continues a conversation
- **GIVEN** a completed speculative request with a prompt of 8,238 tokens
- **WHEN** the next speculative request's prompt starts with those tokens
- **THEN** it reuses as a request without speculative decoding would, and its usage reports the reused tokens as `cache_read`

#### Scenario: Rejected drafts are not kept
- **GIVEN** a speculative request during which the target rejected draft tokens
- **WHEN** the next request is prepared
- **THEN** the kept tokens are the prompt and the accepted reply tokens only

#### Scenario: Draft state cannot be restored
- **WHEN** a checkpoint's draft state cannot be restored for a speculative request
- **THEN** the whole prompt is processed for target and draft, and the reply is still generated

#### Scenario: Switching speculative decoding on or off
- **WHEN** a request with `speculative` follows one without it on the same model, or the other way round
- **THEN** the kept context is released and the whole prompt is processed

#### Scenario: DFlash request continues a conversation
- **GIVEN** a completed request with `speculative = { type = "dflash", model = <a DFlash draft> }`
- **WHEN** the next request's prompt starts with that request's prompt and reply
- **THEN** it reports the shared tokens as `cache_read`, and its reply equals the reply of the same request run without a kept context at temperature 0

#### Scenario: Changing the speculative type releases the kept context
- **WHEN** a request with `speculative.type = "dflash"` follows one with `speculative.type = "mtp"` on the same target model
- **THEN** the kept context is released and the whole prompt is processed
