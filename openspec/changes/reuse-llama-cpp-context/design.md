# Design

## Context

See `proposal.md` for the motivation and the measurements.

What the provider does today:

- Every target context is created by `crates/providers/llama-cpp/src/lora.rs` `new_target_context`. It is called from `src/generation.rs` `generate` and `generate_streaming_with_thinking`, from `src/tools/prefill.rs` `prefill_for_tool_generation` (a text branch and a multimodal branch) and from `src/mtp.rs` `run_mtp`. A test in `lora.rs` counts these call sites.
- Each of them tokenizes the prompt, decodes it from position 0 in batches of `n_batch`, generates, and drops the context.
- `src/provider.rs` `LlamaCppProvider::chat_stream` runs each request on a new `std::thread::spawn`. When the model was fitted to memory the thread first takes the `GenerationGate`, because the fit budgets memory for one context.
- A streaming request notices that its consumer is gone only once per generated token (`tx.is_closed()` in `src/tools/streaming.rs`), never while the prompt is decoded.
- `src/lib.rs` holds one loaded model per factory in `model_cache: Mutex<Option<CachedModel>>`. Provider instances built for the same model share its `Arc<LlamaModel>`, adapters and gate through `CachedModel`.
- `llama_cpp_2::context::LlamaContext<'a>` borrows its model and is `Send` but not `Sync`, so it cannot sit in a struct next to the `Arc<LlamaModel>` it borrows from.

What llama.cpp's server does (the vendored copy in the `llama-cpp-rs` fork, `llama-cpp-sys-2/llama.cpp/tools/server`):

- `server-context.cpp` keeps the tokens of each slot and takes the common prefix of a new prompt (`get_common_prefix`), creates checkpoints of the state that cannot be rewound before a batch is decoded (`create_checkpoint`), and places them at 4 and `4 + n_ubatch` tokens before the prompt end and at user-message starts.
- `server-slot-sched.cpp` `server_prompt::get_reuse` decides between the live state, a checkpoint and a full run.
- `common/common.cpp` `common_context_can_seq_rm` probes whether a context can drop the end of a sequence.

Both recipe models measured in the proposal are `qwen35` GGUFs with `ssm.*` and `full_attention_interval` metadata: hybrid models, which need checkpoints.

The fork already wraps `kv_cache_seq_rm`, `kv_cache_seq_pos_min`, `kv_cache_seq_pos_max`, `state_seq_get` and `state_seq_set` with `LlamaStateSeqFlags::PARTIAL_ONLY`, `LlamaModel::is_recurrent` and `is_hybrid`. It does not wrap `llama_model_n_swa`, `common_context_can_seq_rm`, or `common_speculative_get_state` and `common_speculative_set_state`.

## Goals / Non-Goals

**Goals:**
- The same decisions as the server for the same inputs, so that its fixes and its reasoning carry over. Port, do not redesign.
- A reuse decision that is tested without model weights. CI for `qmt-llama-cpp` has none.
- No request ever holds two contexts on a fitted model.
- Step 1 (no speculative decoding) is complete and shippable before step 2 starts.

**Non-Goals:**
- A scheduler with several slots, a prompt RAM cache, KV shifting, slot files. They are the server's answers to many clients; the provider has one context per model.
- Message-aware checkpoint placement. It needs token spans of each message from the template path, which the provider does not have.

## Decisions

### D1. Port the server's slot, with one slot per loaded model

A kept context is the context, the tokens it holds (prompt and generated), its checkpoints, and the options it was created with. It is prepared for a request by these steps, in the server's order:

```mermaid
flowchart TD
    A[Tokenize the prompt] --> B[n = tokens shared with the kept tokens]
    B --> C{n covers the whole prompt?}
    C -- yes --> D[n = n - 1]
    C -- no --> E
    D --> E[Plan reuse: port of get_reuse]
    E --> F{Live state usable?}
    F -- yes --> I
    F -- no --> G{Checkpoint at or before n?}
    G -- yes --> H[Restore it, n = its token count]
    G -- no --> J[Clear the context, n = 0]
    H --> I[Drop checkpoints that cover unshared tokens]
    J --> I
    I --> K[Remove positions from n on, cut the kept tokens to n]
    K --> L[Decode the remaining tokens, taking checkpoints]
    L --> M[Generate, appending each kept token]
```

*Alternative: a cheaper rule ("keep the context, drop everything after the common prefix").* It fails on the models in use: a hybrid model's recurrent state cannot be cut back, so the removal is refused and nothing would be reused.

### D2. The reuse plan is a pure function, and the context sits behind a small trait

`plan_reuse(n_prefix, has_new_tokens, n_swa, pos_min, checkpoints)` is a line-for-line port of `server_prompt::get_reuse`, including its sliding-window threshold and the rule that a checkpoint must leave at least one token to process. Checkpoint bookkeeping (create, drop when too close, drop when invalid) is ported the same way from `create_checkpoint` and the loop that erases invalidated checkpoints, with the server's minimum step of 8,192 tokens as a constant.

The steps of D1 run against a trait with the few operations they need (remove a position range, minimum position, save and restore the partial state, decode a batch). `LlamaContext` implements it. A fake implements it for tests: it records calls, holds a token list, and refuses to remove a range when it is set up as "cannot rewind". Scenario tests then run the production preparation code without weights.

*Alternative: test only with real models.* Those tests cannot run in CI and would leave the decision logic, where a mistake gives plausible but wrong text, without coverage.

### D3. A worker thread per loaded model owns the kept context

`CachedModel` gains a handle to a worker thread that holds its own `Arc` clones of the target model, the draft model and the adapters, and the kept context as a local that borrows from them. Requests are sent to it as jobs; the job receives the kept slot and the `Models` view. When `CachedModel` is replaced and the last provider instance is gone, the channel closes, the worker returns, and its locals drop in order: context first, model after.

A request takes the worker when it is free. On a fitted model the `GenerationGate` already makes requests wait their turn. On an unfitted model a request that finds the worker busy runs as today, on its own thread with its own context, and does not touch the slot.

A worker that panicked is replaced on the next request; the slot starts empty.

*Alternative: store the context in `CachedModel` with its lifetime extended to `'static`.* It needs `unsafe` and a hand-kept drop order between the context and the model.
*Alternative: change `llama-cpp-2` so a context owns an `Arc` of its model.* It changes the fork's public API for every user of the crate.

### D4. One preparation path replaces the text-path call sites

The text branches of `generate`, `generate_streaming_with_thinking` and `prefill_for_tool_generation` call one function that returns a prepared context, the position to continue from, and the reused and processed counts. Their own tokenize-create-decode code goes away, and the call-site count test in `lora.rs` is updated. The multimodal branches keep their code and are reached only through the bypass of D6.

Sampling is unchanged: samplers are built per request from the request's options and do not read the context's history.

### D5. Capability comes from the server's probe

When a kept context is created the provider asks, once, whether it can drop the end of a sequence, through a new wrapper of `common_context_can_seq_rm`, and reads the model's sliding-window size through a new wrapper of `llama_model_n_swa`. Checkpoints are taken when the answer is "whole sequences only" or "bounded", or when the window is non-zero and `swa_full` is off. This is the server's `do_checkpoint` condition.

*Alternative: infer it from `is_recurrent` and `is_hybrid`.* It would work for today's models but diverges from the server as soon as a new memory type appears.

### D6. Checkpoints are placed at the prompt tail

While a prompt is decoded the batch is split so that a checkpoint is taken `4 + n_ubatch` and 4 tokens before the prompt end, as the server does. A re-rendered conversation usually differs from the kept tokens within the last few tokens of the previous prompt (the generation prompt, or reasoning that is not kept in history), and these two checkpoints are what make the next step cheap. Each request leaves its own pair, so a growing conversation collects checkpoints at every earlier prompt end; when the history is rewritten further back, the newest one before the edit is used.

*Alternative: also place checkpoints at user-message starts, as the server does.* It needs the token position of each message. The tail pair of every earlier request already lands close to those positions.

### D7. The kept context is identified by its options

The key is everything that shapes a context: effective `n_ctx`, `n_batch`, `n_ubatch`, thread counts, `flash_attention`, KV cache types, `swa_full`, adapter paths and scales, and the speculative settings. A request with another key drops the kept context and keeps its own. When `n_ctx` is not fixed by config or by the fit, `prefill_bounds` sizes the context to the request; the key then matches any kept context that is large enough.

Sampling options, `max_tokens` and `reasoning_effort` are not in the key.

### D8. A request that cannot reuse releases the kept context first

Requests with media, with `backend_sampling = true`, with `cache_prompt = false`, and (until step 2) with speculative decoding run their existing code on the worker after the kept context is dropped. The fit measures memory for one context (`provider.rs` `GenerationGate`), so creating a second one beside the kept one could exhaust device memory.

### D9. Usage follows the `Usage` contract

`querymt::Usage` counts each token in exactly one field. `cache_read` is the number of kept tokens after preparation; `input_tokens` is the number decoded. A bypassed request reports the whole prompt as `input_tokens`.

### D10. The consumer is checked between prompt batches

The preparation path checks `tx.is_closed()` before each prompt batch. The kept tokens are extended after each batch that decoded, so a stopped request leaves a state that matches its tokens. A decode or generation error drops the kept context, because its state is unknown.

With `n_batch = 4096` a batch of a 27B model takes tens of seconds, so this shortens a cancel but does not make it immediate.

### D11. Speculative decoding keeps the pair

Step 2 keeps the `llama_cpp_2::speculative::MtpSpeculative`, which owns the target and the draft context. The server keeps one speculative object for all requests in the same way.

- A checkpoint holds the target's partial state, the draft's partial state and the speculative state bytes, as the server's `common_prompt_checkpoint` does (`data_tgt`, `data_dft`, `data_spec`).
- Restoring sets all three, then removes later positions from both contexts. If the draft cannot be restored, both contexts are cleared and the whole prompt is processed.
- Prompt batches are decoded with an output at every position and passed to `MtpSpeculative::process`, as `run_mtp` does today, then `begin` is called with the full prompt.
- At the end of a run both contexts are cut back to the last committed position, with the `clear_from` that `run_mtp` already uses for rejected drafts, and the kept tokens are the committed ones.

The fork gains `MtpSpeculative::state` and `set_state` over `common_speculative_get_state` and `common_speculative_set_state`. The first task of step 2 checks on the 27B recipe what that state holds for MTP and that `begin` can start a second request on the same object. If it cannot, the fork gets a way to take the two contexts back out of an `MtpSpeculative`, and the provider rebuilds the object around the kept contexts for each request; the rest of the design is unchanged.

### D12. Options are named after the server's flags

`cache_prompt` and `ctx_checkpoints` mean what `--cache-prompt` and `--ctx-checkpoints` mean, with the same defaults. Both are fields of `src/config.rs` `LlamaCppConfig`, which denies unknown fields and derives its JSON schema. Neither is part of `ModelCacheKey`: they do not change how a model is loaded.

## Risks / Trade-offs

- **A stale state gives plausible but wrong text.** → The decision logic is a port, covered by scenario tests on the fake (D2); the requirement "The context holds exactly the prompt before generation" is asserted on the fake's token list; live checks compare a greedy run with and without the cache; `cache_prompt = false` is the way out.
- **Replies are not bit-identical to a full run.** The server's README says logits can differ between batch sizes. → Live checks report differences in the first 64 greedy tokens; they are recorded, and a difference is investigated before the step is called done.
- **Memory stays allocated between requests.** → It is one context, the amount the fit already budgets; documented with the option that turns it off. An idle release is left out until its need is measured.
- **Checkpoint size is unknown for these models.** → The first live task records the bytes per checkpoint for both recipe models; `ctx_checkpoints` bounds the count; the total is logged at debug level.
- **Another request on the same model replaces the kept tokens** (a second session, a delegate, a title request). → It keeps the shared system prompt and tools when they match. More slots are a non-goal until measured.
- **A template that prints the time changes the prompt start.** → Nothing is reused when it changes. The provider's `strftime_now` is only as fine-grained as the template's format string.
- **The change depends on a new revision of the `llama-cpp-rs` fork.** → The fork additions are small, land first, and each step names its own.
- **Images turn reuse off for the rest of a conversation**, since every later prompt carries them. → Stated as a non-goal; the server's handling of media chunks in the kept tokens is the follow-up.

## Migration Plan

No data or config migration. Reuse is on by default after the upgrade. To go back, set `cache_prompt = false` on the provider; a release that reverts the change needs no cleanup.

## Open Questions

- How large is one checkpoint for a `qwen35` model at the recipes' context sizes, and is the default of 32 right for a 48 GB machine? Measured in the live task of step 1; the answer can change the documented advice, not the design.
- Is an idle release worth adding? Decided after the memory held between requests has been observed in use.
