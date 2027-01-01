# Chosen by us

| Decision | Why and trade-off |
| --- | --- |
| One `speech` registration with two optional targets and two public operations | Uses the existing application lifecycle, authorization by operation and error envelope. Different providers can handle input and output. `ready` and the static operation list do not establish which direction is configured. |
| Accept complete PCM WAV files first; use mono 16 kHz signed 16-bit little-endian PCM for dictation | One interoperable, self-describing input; no codec negotiation, unfinalized headers or transcoding service. A client with a different capture format must prepare a WAV before submitting it. |
| Reuse prompt byte limits and the earlier synthesis text bound; keep admission and deadlines in speech | Bounds base64 expansion, slow recognizers and returned media without adding application settings or changing other services. |
| The app owns capture, pause cuts and its transient draft | Ordinary segment requests provide text before Stop without a backend cutter or driver. Backpressure, ordering, retries, Stop and Cancel are app responsibilities. Already submitted work can finish. |
| Original recording in the existing prompt; explicit transcription sends a copy from replay | Preserves replay without moving audio or adding a second store or lookup endpoint. Re-upload costs bytes but unambiguously selects the recording. |
| Replay effective voice context to the current audio-capable chat target | Retained recordings follow the current selection across provider or model switches and reopen. Incapable targets receive an omission note for earlier and steered recordings. For summaries, use the summarizer's own capability. |
| Default-off per-model audio input capability, separate from WAV admission and STT | Provider names, image capability and successful transcription are not proof a chat model hears sound. The normal turn checks the resolved capability for new recordings without dropping the stored prompt. |
| Native transcription, independent synthesis binding, explicit models and optional synthesis preset | Izwi is verified. Refuse HTTP STT, with no implicit fallback, voice design or cloning. |

## Context and boundaries

`crates/agent-core/src/model.rs` `validate_prompt_blocks` currently skips audio and `convert_prompt_blocks` emits `[Audio attachment: ...]`. `crates/agent-kernel/src/agent/handle/send_agent_lifecycle.rs` `handle_initialize` advertises images and embedded context, not audio. `crates/querymt/src/lib.rs` `LLMProvider::transcribe` and `speech` already exist but default to unsupported. `crates/querymt/src/stt/mod.rs` `SttRequest` contains a whole recording and `SttResponse` one text. Each transcription call takes a whole segment and returns one result.

Keep the three destinations separate: chat receives voice attachments, the local recognizer receives only the explicitly selected recording or phrase, and the configured synthesizer receives only requested text. Disclose that after switching chat providers or models, the next request can resend original recordings still in effective context to the newly selected capable chat target, including a cloud chat target. Reopening alone sends no media. Local transcription does not make chat or synthesis local. A capable summarizer can also receive sound; a separate summarizer that cannot hear omits the recordings, so its summary cannot cover their spoken content. None of these paths invokes the speech service implicitly.

## Manual validation and prior evidence

Verify recognition manually with synthetic speech and the configured native model. A whole-versus-segmented comparison measures word changes, duplicated boundaries, early results and final flush timing. Deterministic service tests do not establish recognition quality. Izwi `Qwen3-ASR-0.6B` has been tested; mistral.rs is a candidate, not established support.

Prior evidence includes an Izwi whole-versus-segmented trial, early results through running `qmtcode`, and one-shot Izwi Kokoro synthesis with independent WAV decoding. #1515 at `f75674347d096b89286cfbf80f39d6de7e0ee42d` is the starting implementation, not evidence for the reductions in this revision. Its offline checks did not repeat the live runs. Cloud transcription remains unverified and is a separate approval, not a gate for drafts 1 or 2.

## Service and ACP

Register once in `crates/agent/examples/qmtcode.rs` beside `session_title::registration`. Follow `crates/agent/src/session_title.rs` `registration` and `crates/agent/src/global_services/service.rs` `GlobalService`. Parse only the service's table, after registry activation. Resolve only the configured bindings through the shared plugin registry and use `build_local_provider_snapshot` for explicit, non-mesh routing. Require a native transcription provider and an explicit model for either binding. Refuse HTTP STT, including via aliases, before authentication or media dispatch, with a not-supported-yet error and no fallback. A native provider must implement STT to succeed. Synthesis uses the configured provider's existing path; local construction alone does not guarantee local synthesis. Do not import a profile's model, system prompt, credentials or tools. Pass the configured model on the speech request. Share initialization per target using `OnceCell::get_or_try_init` so failure can be retried.

```toml
[services.speech.transcription]
provider = "izwi"
model = "Qwen3-ASR-0.6B"

[services.speech.synthesis]
provider = "izwi"
model = "Qwen3-TTS-12Hz-0.6B-Base-4bit"
```

This illustrates configuration with Izwi, not a provider restriction or a guarantee that the named models are installed. A native binding can be selected by its alias. Remove either table to leave that direction unconfigured, or set `enable = false` under `[services.speech]` to disable both. Restart after changes to application settings. A synthesis preset is optional; omitting it uses the provider's default voice.

After ACP initialization the following are the same JSON-RPC messages on stdio (one line per message) and WebSocket (one text message each). Replace angle-bracketed values with the specified data. Check `_querymt/capabilities` for the methods and then the registration; never probe with audio. Calls do not require a session. `ready` and both listed operations describe the service, not whether a particular direction is configured. Handle the existing call errors for an unconfigured direction or unavailable service; never probe with private media.

```json
{"jsonrpc":"2.0","id":1,"method":"_querymt/services/list","params":{}}
{"jsonrpc":"2.0","id":2,"method":"_querymt/services/call","params":{"service":"speech","operation":"transcribe","input":{"mimeType":"audio/wav","data":"<base64 WAV>","segment":0}}}
{"jsonrpc":"2.0","id":2,"result":{"output":{"segment":0,"text":"First phrase","final":true}}}
{"jsonrpc":"2.0","id":3,"method":"_querymt/services/call","params":{"service":"speech","operation":"synthesize","input":{"text":"First phrase"}}}
{"jsonrpc":"2.0","id":3,"result":{"output":{"mimeType":"audio/wav","data":"<base64 returned WAV>"}}}
```

Use a new request ID for each submission. For a single recording omit `segment` or use zero. The synthesis response above illustrates a provider that returns WAV, not an output-format requirement. Validate complete incoming PCM WAV up to 10 MiB decoded. Synthesis text is nonblank and limited to 16 KiB UTF-8; require nonempty output up to 10 MiB and relay the provider's MIME without parsing WAV headers or guessing a type. Use existing service errors, preserving the actionable configuration or provider cause while excluding credentials, media, transcripts and raw response bodies.

## Dictation without a new stream protocol

The app owns recording, pause detection, cuts, backpressure, queueing, retries, Stop and Cancel. There is no Rust cutter or draft driver in the backend. The app can cut after about 500 ms of quiet and force a cut at 12 seconds of continuous speech; these are not backend settings. For each completed segment, the backend validates one WAV, performs bounded recognition and echoes the segment in one reply. There is no start or end RPC.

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

An app retry keeps the segment and WAV, uses a fresh RPC ID and replaces the same draft slot. Stop flushes and drains app work; Cancel discards it and ignores late replies. Cancel cannot recall bytes already delivered, cancel a chat turn or require the provider to stop.

## Lifetime and provider paths

Run all `services/call` requests independently on stdio; no speech-specific switch, WebSocket wrapper or requirement to cancel each provider on disconnect. Use existing WebSocket dispatch. Bound speech to four concurrent jobs and a 300-second caller wait including initialization; reject saturation. Hold capacity while actual work runs even if the caller stops waiting. Shutdown closes admission. Profile reload does not restart speech.

Reuse the existing unary provider calls and model selection. Fail on a missing or unavailable model instead of adding a fallback. No speech-specific language adaptation, synthesis tracing or redundant TTS selection is required. Neither draft changes plugin host code, Wasm forwarding, or cloud provider paths. Omit the old speech profile lists, defaults, dedicated routes and March remote provider protocol.

## Voice messages

```json
{"jsonrpc":"2.0","id":4,"method":"session/prompt","params":{"sessionId":"<open session>","prompt":[{"type":"audio","mimeType":"audio/wav","data":"<base64 WAV>"}]}}
```

Use one incoming recording check in `querymt-agent-core` for both chat and `speech.transcribe`: validate MIME, bounded decoded length and complete PCM WAV structure. Chat also enforces its combined attachment limit. Invalid recordings fail admission before storage or inference; image checks are unchanged.

For a valid recording in the incoming prompt, persist the prompt and check `audio_input` immediately after the normal turn resolves its provider and model. Keep ordinary initialization, retries and cancellation, and report provider initialization failures as their actual errors. If the resolved target cannot hear, emit the error and end the turn with `InvalidPromptContent`: "The selected model can't hear recordings. Choose one that can, or send text." Do not dispatch a text-only substitute or invoke transcription. Keep the prompt and recording in chat so a later capable model can receive it while it remains in effective context. Do not treat earlier recordings as newly submitted or add a queue check.

Steering admission neither loads a provider nor checks audio support. Project the valid steer for the running target: original ordered inline audio when capable, the existing omission note in place of each recording otherwise. Keep the original in effective history.

Add a default-false `audio_input` declaration to non-exhaustive `ChatCapabilities` in `crates/querymt/src/chat/mod.rs`. It describes acceptance of this voice format on this resolved chat target only. Omit false on serialization and default missing to false; verify old/new native and Wasm round trips. Do not change plugin exports or assume a provider's transcription support implies chat input. If the existing codecs cannot carry it compatibly, stop for interface review rather than silently breaking installed plugins.

| Initial path | Evidence required before claiming support |
| --- | --- |
| llama.cpp | Set `audio_input` from the loaded projector's `support_audio()`, with no model-name allowlist or separate projector size check. The earlier Gemma 4 E4B `UD-Q4_K_XL` and `mmproj-F16.gguf` hearing and follow-up results do not validate the revised implementation or other model/projector pairs. |
| mistral.rs | Try `mistralai/Voxtral-Mini-3B-2507` only if the installed runtime supports that artifact. `crates/providers/mrs/src/messages.rs` `apply_message_to_request` handles inline audio but the builder or `model_kind` alone proves nothing. Verify the loaded model understands sound and preserves the submitted content; otherwise leave undeclared. |
| OpenAI Responses, xAI and Codex chat | `crates/providers/openai/src/api.rs` currently drops audio in media conversion; `crates/providers/xai/src/lib.rs` and `crates/providers/codex/src/api.rs` reject it. Keep these paths negative, even if the same provider transcribes files. |

### Effective history and destination

Use the same effective-history path as images, not permissive handling of unknown image support. Start after undo and the compaction cut, not from snapshots, raw replay records or a scan of stored audio. Project original ordered inline media across turns and within mixed prompts to the current capable target, even on a provider or model switch or after reopen. An older recording stored as a structured audio block needs no provenance; a text marker remains text. For an incapable or unknown target, replace earlier effective recordings and recordings in steering with the existing short request-only notice at their positions. A new audio prompt instead ends the turn without model dispatch if the target cannot hear. Use one audio flag on `RequestTarget` for the actual recipient; do not add a voice-specific routing layer.

Reuse existing stored prompt blocks and message IDs. Do not add destination pinning, identity stamps, extra route or hook comparisons, special history paging or title handling, or SQLite migration 0050. No new required wire fields, backfill, second recording store or kernel growth; keep the existing production kernel line limit.

### Size and compact before dispatch

Use the existing `estimate_audio` path in `crates/agent-services/src/session/pruning.rs` to estimate retained WAVs by duration at 32 tokens per second. The ordinary request-fit and compaction paths account for the projected attachments; omission notes count as text. Estimate post-compaction history for the main request using the main model's audio capability. No provider cost API, projector size check or alternate request-fit path. The estimate does not change the 10 MiB per-attachment and 20 MiB combined input limits.

At the shared compaction boundary, preserve the last prompt or steering message in effective history if it contains a picture, recording or embedded file and no assistant message follows it. Keep the whole message, with its original ID, ordered blocks and bytes, exactly once immediately after the summary, including on reload. Exclude it from the summary input unless it is the only message in effective history. Use effective history so declined or undone input cannot reappear; repeated compaction keeps at most one copy. Leave text-only compaction unchanged. Use the existing context-budget error if a single input is too large to fit. This is shared attachment handling, not a voice-specific rebuild from stored replay.

Compaction and handoff summaries project audio using the summarizer's own capability, not the chat model's. Only when the summary request includes recordings and the summary target can hear, add: "Write down word for word what the user says in each recording, because the recordings are not kept." Here "not kept" means the recordings being summarized are not carried forward as attachments in the compacted context; stored originals remain available for replay. This instruction does not guarantee verbatim transcription. A separate summarizer without audio support omits the recordings and cannot summarize their spoken content. Verify immediate compaction with real audio, both with a typed question and with the question spoken, and verify an answered recording separately through its summary.

Reuse existing stored prompt blocks and replay paths for client access. Users can explicitly send the selected block's exact bytes to `transcribe` and choose whether to supply that text to chat. Do not add a separate history API or title mechanism.

## Risks and rollout

- Phrase cuts can harm accuracy and add work. Manual validation measures that trade-off; never infer recognition or hearing from a plugin loading.
- Repeated voice context increases wire traffic and context use. Retain transport envelope limits and check the existing duration estimate in ordinary context accounting. No recording migration, second store, frontend or transport.
- No new dependencies or feature flags planned. Use current `querymt-agent` `dashboard-server`, `oauth`, `remote` paths and check builds without them. Keep provider `native` and `extism` (`wasm32-wasip1`) contracts and check Python, mobile and desktop consumers. Disable the service by removing its section or setting `enable = false`; this does not disable ordinary chat attachments. Older agents may show a marker instead of hearing audio, so clients check initialization before sending.
