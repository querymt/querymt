# Chosen by us

| Decision | Why and trade-off |
| --- | --- |
| One `speech` registration with two optional targets and two public operations | Uses the existing application lifecycle, authorization by operation and error envelope. Different providers can handle input and output. `ready` and the static operation list do not establish which direction is configured. |
| Accept complete PCM WAV files first; use mono 16 kHz signed 16-bit little-endian PCM for dictation | One interoperable, self-describing input; no codec negotiation, unfinalized headers or transcoding service. A client with a different capture format must prepare a WAV before submitting it. |
| Reuse prompt byte limits and the earlier synthesis text bound; keep admission and deadlines in speech | Bounds base64 expansion, slow recognizers and returned media without adding application settings or changing other services. |
| Cut on pauses in a reusable headless caller, with a forced cut for continuous speech | Real text before Stop using ordinary file recognizers. More calls and possible boundary errors, so compare against whole recordings before proceeding. No unstable hypotheses or duplex transport. |
| One outstanding segment per draft, ordered numbers, final flag and local capture identity | Straightforward backpressure, retries without duplicate insertion and no server-side draft. No promise of exactly-once billing after a lost reply. |
| Keep Stop and Cancel local; tie in-flight RPC work to connection lifetime | The caller owns capture, unsent audio and text. No server capture session, cancellation API or broadcast of private text. Already submitted work can finish. |
| Original recording in the existing prompt; explicit transcription sends a copy from replay | Preserves replay without moving audio or adding a second store or lookup endpoint. Re-upload costs bytes but unambiguously selects the recording. |
| Replay effective voice context only at the original resolved provider and model | Follow-up questions work like image follow-ups, without giving a different destination, summarizer or title model the recording. Unknown provenance is not permission. |
| Default-off per-model audio input capability, separate from ACP acceptance and STT | Provider names, image capability and successful transcription are not proof a chat model hears sound. Old and unverified adapters refuse rather than lose data. |
| Voice-only turns do not count for titles | Preserves text-only eligibility and avoids using an answer as a substitute for the user's spoken prompt. |
| Explicit provider bindings, backend-selected Codex exception, optional preset voice and one-shot synthesis | Matches existing request semantics. No invented model name, implicit chat fallback, voice design or cloning. |

## Context and boundaries

`crates/agent-core/src/model.rs` `validate_prompt_blocks` currently skips audio and `convert_prompt_blocks` emits `[Audio attachment: ...]`. `crates/agent-kernel/src/agent/handle/send_agent_lifecycle.rs` `handle_initialize` advertises images and embedded context, not audio. `crates/querymt/src/lib.rs` `LLMProvider::transcribe` and `speech` already exist but default to unsupported. `crates/querymt/src/stt/mod.rs` `SttRequest` contains a whole recording and `SttResponse` one text. A multipart upload is not a stream of recognition results.

Keep the three destinations separate: chat receives a voice message, the explicitly configured recognizer receives only the selected recording or phrase, and the synthesizer receives only requested text. A local chat profile does **not** make cloud transcription local. Tell users this before enabling it. Model discovery, opening history, resuming, compaction and title generation do not invoke the speech service. Do not send audio to find out whether a target supports it.

## First gate: recognition quality

Before expanding the backend, use the same authorized synthetic WAV fixtures (for example `scripts/speak` with Kokoro `af_heart`) and reference words on local Izwi `Qwen3-ASR-0.6B` and cloud xAI `grok-voice-transcribe-2.0`. These are candidates, not verified installations or entitlements. Check availability first, without changing accounts or installing models. Use the existing provider path or a minimal port of the missing unary adapter, not a substitute recognizer.

Run one comparison per real model: the same samples whole and at audio-clock speed through the real cutter. Confirm early results through the running service for each model, without repeating paid comparisons per transport. Deterministic fixtures prove stdio and WebSocket behavior, not recognition quality. Include silence, pauses around names and numbers, sustained speech and a final phrase without a pause. For each target record the actual provider/model, ordered segment boundaries, normalized reference versus whole and split word deletions, substitutions and insertions, duplicated boundary words, cut-to-result delays, number of replies before Stop and final flush delay. Keep diagnostics private and sanitized. If recognition is clearly worse (especially repeated missing words or changed meaning), results arrive only after Stop, or either target is inaccessible, stop and report before relying on this design. Do not quietly switch targets or call a prerecorded batch a live test.

## Service and ACP

Register once in `crates/agent/examples/qmtcode.rs` beside `session_title::registration`. Follow `crates/agent/src/session_title.rs` `registration` and `crates/agent/src/global_services/service.rs` `GlobalService`. Parse only the service's table, after registry activation. Resolve providers through the shared plugin registry and existing credential handling, following `crates/agent-kernel/src/session/provider.rs` `build_local_provider_snapshot` for explicit, non-mesh routing. Local construction can still contact a configured cloud endpoint. Do not import a profile's model, system prompt, credentials or tools. Pass the configured model on the actual speech request, not just as a chat factory setting. Reuse initialized providers within the service, allowing retry after initialization failure.

```toml
[services.speech.transcription]
provider = "izwi"
model = "Qwen3-ASR-0.6B"

[services.speech.synthesis]
provider = "izwi"
model = "Qwen3-TTS-12Hz-0.6B-Base-4bit"
```

This illustrates configuration, not verified model availability. Remove either table to leave that direction unconfigured. For Codex transcription use only `provider = "codex"`; use implementation identity, not a literal alias comparison. Keep the provider's existing authentication, account selection and backend-selected model.

After ACP initialization the following are the same JSON-RPC messages on stdio (one line per message) and WebSocket (one text message each). Replace angle-bracketed values with the specified data. Check `_querymt/capabilities` for the methods and then the registration; never probe with audio. Calls do not require a session. `ready` and both listed operations describe the service, not whether a particular direction is configured. Handle the existing call errors for an unconfigured direction or unavailable service; never probe with private media.

```json
{"jsonrpc":"2.0","id":1,"method":"_querymt/services/list","params":{}}
{"jsonrpc":"2.0","id":2,"method":"_querymt/services/call","params":{"service":"speech","operation":"transcribe","input":{"mimeType":"audio/wav","data":"<base64 WAV>","segment":0}}}
{"jsonrpc":"2.0","id":2,"result":{"output":{"segment":0,"text":"First phrase","final":true}}}
{"jsonrpc":"2.0","id":3,"method":"_querymt/services/call","params":{"service":"speech","operation":"synthesize","input":{"text":"First phrase"}}}
{"jsonrpc":"2.0","id":3,"result":{"output":{"mimeType":"audio/wav","data":"<base64 returned WAV>"}}}
```

Use a new request ID for each submission. For a single recording omit `segment` or use zero. Request a self-contained output file; return the actual verified MIME, not a guessed WAV label for raw samples or an error document. Reject unavailable directions and invalid inputs through `crates/agent/src/global_services/acp.rs` `wire_error`. No service-specific error fields. Keep audio, base64, text, provider response bodies and credentials out of errors and logs.

## Dictation without a new stream protocol

Deliver a non-UI Rust segmenter and headless ACP driver with the backend work, not merely a description of a future client. The driver accepts successive PCM frames and uses the same operations as a future composer. It owns capture identity, silence detection, numbering, ordered insertion, Stop and Cancel. The service owns validation, bounded recognition and one reply per invocation. There is no separate start or end RPC.

Start with short energy windows and a short pre-roll so leading sounds survive. After speech, close at about 500 ms of quiet; force a cut at 12 seconds of uninterrupted speech. These are internal starting values for the first gate, not settings. Avoid overlap, empty uploads and lost boundary samples. Finalize each WAV header before sending. Continue accepting frames while a call is outstanding; use a bounded queue and surface backpressure rather than silently dropping speech. A complete-recording upload split only after Stop fails acceptance.

```mermaid
sequenceDiagram
    participant D as Dictation caller
    participant S as Speech service
    participant R as Configured recognizer
    loop While capturing
        D->>S: transcribe(segment, complete WAV)
        S->>R: One recording
        R-->>S: Text
        S-->>D: segment, text, final=true
    end
    D->>D: Stop flushes remaining speech through the same path
```

A result belongs to one local capture and one segment number. An explicit retry keeps its position and uses a fresh RPC ID. Replace that slot, never append a duplicate or let stale replies overwrite a newer result. Preserve successful text on failure and show the gap. Keep the failed slot's WAV only in the bounded local draft while retry is offered. Discard it on success, cancellation or abandonment; never persist it or accumulate a separate retry queue. A future non-final result could revise the same slot; today every result is final. Cancel invalidates the capture, drops its draft and queued audio, and ignores outstanding replies even after a new capture starts. It does not cancel the user's chat turn or recall delivered bytes.

## Lifetime and provider paths

Reuse the bounded work and disconnect tests from #1128 (`crates/agent/src/speech/mod.rs` `admit`, `run`, `speech_disconnect_cancels_in_flight_requests` at `63edf6a33`). Start with its four concurrent calls and one 300-second deadline including provider creation, reject saturation, and bound returned audio to the same 10 MiB as a recording. This is a resource ceiling, not the dictation latency goal. Process shutdown closes admission and requests cancellation. In `crates/providers/izwi/src/provider.rs`, `on_izwi_rt` spawns work that can outlive a dropped waiter. Hold admission for the actual job until it finishes or cancellation is confirmed, even after timeout or disconnect. Dropping an RPC stops delivery, not necessarily execution.

`crates/agent-acp/src/stdio.rs` `call_ext_method` and `crates/agent-acp/src/shared.rs` `dispatch_rpc_message_with_context` return one reply. No generic streaming gap remains for this approach. `crates/agent/src/acp/websocket.rs` `EmbeddedAcpConnection` spawns requests and already owns connection cancellation. Tie speech call futures to their transport lifetime there and on stdio EOF, including the serving WebSocket path. If detached dispatch prevents cancellation, race dispatch against the existing connection cancellation at that boundary, scoped to the speech call. Do not add a connection argument to every global service or cancel other clients' work. Profile reload must not restart speech.

`crates/querymt/src/plugin/host/native.rs` `NativeProviderProxy` already carries unary audio; `crates/querymt/src/plugin/extism_impl/host/mod.rs` `transcribe` and `speech` handle Wasm calls. Check both host paths against current dev before porting #1128's multipart construction, refresh, model selection, MIME and error tests. `crates/providers/izwi/src/provider.rs` `transcribe` and `speech` already call the local runtime. Verify exact ASR selection and that `build_generation_request` selects the configured nondefault synthesis model at `runtime.generate`, not just at `ensure_model_loaded`. Fail on missing or unavailable selection rather than using a default. Check `crates/providers/openai/src/api.rs` `openai_stt_request` and `openai_parse_tts`; port missing xAI and Codex calls from `crates/providers/xai/src/lib.rs` `stt_request` and `crates/providers/codex/src/api.rs` `codex_stt_request` on #1128. Keep finalized upload headers and actual JWT/account refresh behavior without exposing credentials. Omit the old speech profile lists, defaults, dedicated routes and March remote provider protocol.

## Voice messages

```json
{"jsonrpc":"2.0","id":4,"method":"session/prompt","params":{"sessionId":"<open session>","prompt":[{"type":"audio","mimeType":"audio/wav","data":"<base64 WAV>"}]}}
```

In `querymt-agent-core`, validate declared type, bounded decoded length and WAV structure at admission, not by guessing formats in generic media normalization. Use `inline_attachment` in `crates/agent-core/src/model.rs` for `MediaKind::Audio`. Preserve ordered blocks and original bytes. `crates/agent-kernel/src/agent/session_actor.rs` `validate_model_image_support` illustrates the admission point, **not** the policy: unknown image support is permissive, unknown audio support must not be. Bind ordinary and queued audio at submission to the resolved provider destination and model. `QueuedPrompt` does not currently retain that choice; carry it internally through dequeue and retries. Refuse before forwarding if the destination changes, even to another capable model. Reject active-turn audio steering before acceptance: `MessagePart::Steering` is separate from the admitted prompt. Do not queue it instead or change text steering.

Add a default-false `audio_input` declaration to non-exhaustive `ChatCapabilities` in `crates/querymt/src/chat/mod.rs`. It describes acceptance of this voice format on this resolved chat target only. Omit false on serialization and default missing to false; verify old/new native and Wasm round trips. Do not change plugin exports or assume a provider's transcription support implies chat input. If the existing codecs cannot carry it compatibly, stop for interface review rather than silently breaking installed plugins.

| Initial path | Evidence required before claiming support |
| --- | --- |
| llama.cpp | Try `ggml-org/gemma-4-e2b-it-q8` or `ggml-org/gemma-4-e4b-it-q8` with the exact matching audio-capable projector. Record model artifact, projector and runtime revision, `support_audio()` and an answer to a sound-only challenge. `crates/providers/llama-cpp/src/multimodal.rs` `audio_bitmap` checks projector and file; `crates/providers/llama-cpp/src/provider.rs` `capabilities` currently does not declare audio. A catalog entry is insufficient. |
| mistral.rs | Try `mistralai/Voxtral-Mini-3B-2507` only if the installed runtime supports that artifact. `crates/providers/mrs/src/messages.rs` `apply_message_to_request` handles inline audio but the builder or `model_kind` alone proves nothing. Verify the loaded model understands sound and preserves the submitted content; otherwise leave undeclared. |
| OpenAI Responses, xAI and Codex chat | `crates/providers/openai/src/api.rs` currently drops audio in media conversion; `crates/providers/xai/src/lib.rs` and `crates/providers/codex/src/api.rs` reject it. Keep these paths negative, even if the same provider transcribes files. |

### Effective history and destination

On dev, `crates/agent-kernel/src/agent/session_actor.rs:3050` checks the submitted image prompt against model metadata and allows unknown support. Images then go through `crates/agent-core/src/projection.rs:172` and `crates/agent-core/src/model.rs:210`: each retained prompt becomes ordered inline media, including on later requests, without an origin check. Use that history path for voice, not its permissive policy. Start from the turn's effective history (`crates/agent-core/src/history.rs:21`), after undo and the compaction cut, not from load snapshots, raw replay records or a scan of stored audio. Preserve order across turns and within each mixed prompt. Keep public `RequestTarget` construction unchanged: only internal chat projection may include sound. Other projections omit it. In chat, replace omitted active-context audio with an explicit request-only notice at its position, never a purported transcript. Recheck the final request before dispatch, including retries, middleware changes and routing changes; no audio through an automatic fallback.

Use the existing persisted user prompt message ID as the turn anchor, not a client input ID, journal sequence, timestamp or matching assistant reply. `session_actor.rs:3822` builds the persisted prompt from the admitted blocks, and SQLite preserves message identity for replay and undo. Atomically bind a small, optional internal destination stamp to that prompt on write. Reuse trusted identity from the resolved dispatch path: canonical provider and exact model, with the route, protocol or endpoint discriminator needed to prevent two distinct destinations comparing equal. Keep secrets out of the stamp. `crates/agent-kernel/src/session/provider.rs:1815` prefers stated output provenance but can guess missing origin from settings or prior output; do not use that fallback for sound. Require a positively identified destination for new voice admission. For historical audio, unknown, missing or ambiguous identity, or an adapter that no longer accepts audio, means omit and identify the reason. Persist and restore the stamp with the prompt through reopen and supported undo/redo; branch or copy operations must not turn it into authorization in another conversation.

Use optional storage metadata on the existing prompt row, keyed by its ID; SQLite needs a narrow additive nullable column and compatible reads/writes. Do not overload the assistant-only source fields or add required ACP, public Rust or generated fields. Do not backfill old rows from current settings. Older agents need not replay voice to chat; a reader or import path that cannot preserve metadata must treat it as unknown while keeping the audio replayable. Test this before shipping; do not introduce a second recording store or redesign history.

### Size and compact before dispatch

Dev's `crates/agent-kernel/src/agent/execution/transitions.rs:233` projects the model request; at `:285` it estimates the projected messages, and `:363` checks fit. `crates/agent-services/src/session/pruning.rs:269` has a generic decoded-bytes/4 audio heuristic, but current ACP audio reaches this path as marker text. For each admitted attachment in the actual final request, use a side-effect-free target audio-token estimate, or a conservative target-specific bound based on decoded WAV duration: round up validated samples per channel divided by sample rate times a verified upper token rate, then add per-clip encoder/framing cost, with a nonzero minimum. Account for runtime resampling, padding and supported WAV variants in the bound. Sum every included clip, including a restored current prompt; do not count base64 as tokens or substitute a marker cost. Only count omitted clips as ordinary notice text. If a target has no defensible estimate, do not claim support; fail clearly instead of guessing at dispatch.

Feed the full audio-aware request estimate into request fit before any chat call, including after middleware/tail assembly and each rebuild. Do not let a previous provider count or incremental baseline erase audio cost: use the full estimate for audio-bearing requests unless a complete count is known for the relevant request, never add the same clip twice. Preserve existing non-audio costs, output reserve and policy checks. A near-limit test must show that otherwise-fitting text with multiple included recordings crosses the automatic ceiling before the oversized chat call. Recompute after compaction and fail clearly if the retained prompt alone cannot fit; never truncate, silently omit or redirect it. Keep the 10 MiB per-attachment and 20 MiB combined prompt admission limits separate from context sizing.

Retain the complete ordered current prompt in live turn state. If early automatic compaction cuts it from history, restore it once by message ID in each rebuilt model-facing request for that live turn, only at the admitted target; fail clearly if unavailable. Do not rewrite stored blocks or restore any earlier cut prompt. End this exception with the live turn.

Exclude sound from `crates/agent-kernel/src/session/compaction.rs:491`, summary fitting and handoffs even when the summarizer resolves to the same target. Attach a durable, agent-generated coverage note to the summary when speech is excluded, for example: "Voice recordings were retained for replay; their spoken content was not summarized." Preserve the note through fitting and subsequent compactions rather than asking the summarizer to remember it. Never claim the spoken words survive in the summary. `crates/agent-kernel/src/session/load_snapshot.rs` and `crates/agent-sqlite/src/session/sqlite_storage/session_store.rs:797` already recover prompt blocks for client replay. The user can explicitly send the selected block's exact bytes to `transcribe`, then choose whether to supply the resulting text to chat. Keep `crates/agent/src/session_title/text.rs` `select` and `has_text` on stored visible text, never on projected notices.

## Risks and rollout

- Phrase cuts can harm accuracy and increase per-request costs. The first gate decides whether to proceed. Report unsupported formats or insufficient access; never infer support from a plugin loading.
- Repeated voice context increases wire traffic and context use. Retain the transport envelope limits, verify provider-specific estimates, and leave existing attachments unchanged. The additive provenance metadata needs compatibility coverage; no audio migration, new recording store, frontend or transport.
- No new dependencies or feature flags planned. Use current `querymt-agent` `dashboard-server`, `oauth`, `remote` paths and check builds without them. Keep provider `native` and `extism` (`wasm32-wasip1`) contracts and check Python, mobile and desktop consumers. Disable the service by removing its section or setting `enable = false`; this does not disable ordinary chat attachments. Older agents may show a marker instead of hearing audio, so clients check initialization before sending.
