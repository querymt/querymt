# Voice messages and a global speech service

## Why

A person may want a model to hear a recording, or want words to appear in an unsent draft while speaking. Today the agent turns prompt audio into a text marker; existing provider transcription and synthesis calls are not a shared ACP service. These are different destinations for sensitive data.

## What Changes

- **Draft 2, stacked on draft 1 (breaking for previous audio marker behavior):** treat voice as an ordered chat attachment. Reject invalid WAVs at admission. For a valid recording in a new prompt, use the normal turn's resolved provider. If the model cannot hear it, end the turn with an actionable error and keep the prompt and recording in chat. Provider initialization failures keep their original error. A later capable target can receive the stored recording while it remains in effective context. Steering neither loads a provider nor checks audio support at admission: the running target receives ordered audio if capable or a request-only omission note otherwise, without losing the original. Use existing context accounting and keep originals for replay. Compaction keeps the last unanswered prompt or steer containing a picture, recording or embedded file whole after the summary. For recordings that are summarized, ask a capable summarizer to preserve the spoken words; a summarizer without audio support omits those recordings.
- **Draft 1, additive configuration and discovery:** register `speech` once alongside `session_title`. Optional `[services.speech]` in application `config.toml` selects transcription and synthesis independently. Missing or disabled means off. No profile can turn it on or change its destinations.
- Use existing `_querymt/services/call` for transcription through a native provider that implements STT and independently configured one-shot synthesis. Izwi is verified; other native providers, including mistral.rs, are candidates only. The app owns dictation and submits one bounded request per numbered segment. Neither operation creates a chat turn. HTTP transcription, including aliases, is not supported yet; reject it without an auth or media probe or fallback. Cloud transcription is deferred to separate approval and verification.

## Non-goals

No frontend or backend capture, cutter, queue or draft driver; no waveform, playback, automatic transcription, live conversation, continuous recognition ABI, voice cloning, new model manager, separate speech registry or remote speech protocol. No changes to the earlier speech PR. Desktop integration belongs to a separate design effort.

## Capabilities

### New Capabilities

- `global-speech`: explicitly routed transcription, incremental dictation and synthesis over the application service interface.
- `voice-messages`: sending original sound to a selected chat model, preserving it and controlling subsequent use.

### Modified Capabilities

None. Reuse existing global service, title eligibility, attachment, effective-history and plugin interfaces.

## Impact

- `querymt-agent` (`qmtcode`, speech service), `querymt-agent-acp` (stdio and shared dispatch), `querymt-agent-core` (prompt conversion), `querymt-agent-kernel` (admission, projection and summary dispatch); verify `querymt-agent-sqlite` replay. Core behavior is not conditional on `dashboard` or `remote`.
- `qmt-izwi` is the tested native speech provider for draft 1; `querymt` chat capability and `qmt-llama-cpp` for draft 2 verified audio chat. No cloud transcription adapter, plugin-host change, new Cargo feature or dependency in either draft.
- Additive, default-off audio input declaration on existing chat capabilities, distinct from speech operations. Check public Rust construction, serialized capabilities, generated bindings and old plugins before shipping. ACP uses the existing audio block and global envelopes; no new required public field or method family. Keep STT/TTS DTOs, plugin exports, hook and middleware interfaces and Python API unchanged. Keep existing stored prompt blocks and message IDs; no destination stamps, migration 0050, audio backfill, second recording store or broad history redesign. Do not grow the production kernel or raise its line limit.
- Document data destinations, tested model and format combinations, limitations and the behavior changes under Unreleased. Validate downstream `querymt-gpui`, Python and mobile consumers without UI changes.
