# Proposal

## Why

The llama.cpp provider builds a new context for every request and processes the whole prompt from position 0. An agent request starts at about 8,100 tokens (system prompt plus 19 tool definitions), so every step of a turn pays for all of them again. In measured sessions on a 27B recipe, three steps of one turn took 129 s, 115 s and 147 s while adding 281 and 129 prompt tokens, and every request reported `cache_read = 0`. The same recipe answers a 100-token prompt in 6 s.

llama.cpp's own server does not have this cost: it keeps the context between requests and processes only the tokens that differ. This change brings that behavior to the provider.

## What Changes

- The provider keeps one context per loaded model between requests, with the tokens it holds. A request processes only the part of its prompt that the kept context does not already hold.
- Models whose state cannot be rewound (recurrent and hybrid models such as the `qwen35` family, and sliding-window models) reuse from checkpoints, as llama.cpp's server does. Both recipe models measured above are of this kind.
- Two new provider options, named after the server's flags:
  - `cache_prompt` (boolean, default `true`) turns reuse on or off.
  - `ctx_checkpoints` (integer, default `32`) limits the checkpoints kept; `0` keeps none.
- Reported usage separates reused tokens from processed ones: `cache_read` is the reused count and `input_tokens` the processed count. **BREAKING** for consumers that read `input_tokens` of a llama.cpp response as the prompt size; the prompt size is `input_tokens + cache_read`, as for other providers.
- The context stays allocated while its model stays loaded, where today it is freed after each request. **BREAKING** in memory behavior: `cache_prompt = false` restores the old behavior.
- A streaming request whose consumer has gone stops between prompt batches, and what it processed stays reusable.
- The work lands in two steps inside this change:
  1. Requests without speculative decoding. Speculative requests keep today's behavior and never share a context with the kept one.
  2. Speculative decoding (`speculative.type = "mtp"`): the target and draft contexts are kept and restored together.

## Non-goals

- Reuse for requests that carry images or audio. They are processed whole, as today.
- Reuse with `backend_sampling = true`. Those requests are processed whole, as today.
- More than one kept context per model, a RAM cache of older prompts (`--cache-ram`), and reuse of shifted chunks after a mid-prompt edit (`--cache-reuse`).
- Releasing the kept context after an idle time, and saving it to disk.
- Setting the two options from a recipe. The recipe option allow-list is unchanged.
- Making the first request of a session faster, and changing how the agent builds its prompt.

## Capabilities

### New Capabilities

- `llama-cpp-context-reuse`: how the llama.cpp provider keeps a context between requests, decides what a request can reuse, uses checkpoints for models that cannot be rewound, reports reused tokens, and when it falls back to processing the whole prompt. Covers requests with and without speculative decoding.

### Modified Capabilities

None. `llama-cpp-model-loading` and `llama-cpp-lora-adapters` keep their requirements: load options still identify a loaded model, and adapters are still applied to every generation context.

## Impact

- `qmt-llama-cpp` (features `api`, `common`, `native`; no wasm build, the package is native only):
  - `src/config.rs` `LlamaCppConfig` gains `cache_prompt` and `ctx_checkpoints` (provider JSON/TOML config and its JSON schema).
  - `src/provider.rs` `CachedModel` and `LlamaCppProvider` gain the kept context; `chat`, `chat_stream` and completion send work to it.
  - `src/generation.rs`, `src/tools/prefill.rs`, `src/tools/generation.rs`, `src/tools/streaming.rs` stop creating a context per request on their text paths.
  - `src/mtp.rs` keeps its contexts in step 2.
- `llama-cpp-2` (the `querymt/llama-cpp-rs` fork, git dependency of `qmt-llama-cpp`): new safe wrappers for the model's sliding-window size and for the "can part of a sequence be removed" probe in step 1, and for the speculative state in step 2. The dependency revision in `Cargo.lock` moves.
- Provider wire shape: `Usage.input_tokens` and `Usage.cache_read` of llama.cpp responses change meaning as described above. No change to the Extism plugin contract, ACP payloads, the session database, Python bindings or typeshare types.
- `querymt-agent-runtime`: no code change. Its consumers already read `cache_read` with `input_tokens` (task 5.2 lists them).
- `querymt-cli` (`src/chat.rs`): the `Tokens usage (in/out)` log line now shows `input_tokens + cache_read` as the input, and the cached count when it is not zero. It read `input_tokens` alone.
- `querymt-agent-services` (`src/export/atif.rs`): the ATIF export now writes `prompt_tokens = input_tokens + cache_read` and `cached_tokens = cache_read` per step, and `total_cached_tokens` sums them. It read `input_tokens` alone and left `cached_tokens` empty. This changes the numbers of exports of llama.cpp sessions made after this change; exports of other providers change only where they report `cache_read`.
- `querymt-gpui`: no UI work.
- Docs: `docs/docs/core/available-providers.md` (the two options, memory note). `CHANGELOG.md`: an "Unreleased" entry with both **BREAKING** notes.
