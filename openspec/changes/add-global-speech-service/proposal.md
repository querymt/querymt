# Voice messages and a global speech service

## Why

A person may want a model to hear a recording, or want words to appear in an unsent draft while speaking. Today the agent turns prompt audio into a text marker; existing provider transcription and synthesis calls are not a shared ACP service. These are different destinations for sensitive data.

## What Changes

- **BREAKING (previous audio marker behavior):** ordinary and queued voice messages deliver sound to the capable chat destination selected at submission. Reject changed or unsupported targets and active-turn audio steering rather than sending text alone. Earlier recordings are heard again in order, even after reopening, while in effective context and only by the same resolved provider and model. Other destinations receive an explicit omission notice, not sound. Count all included sound toward context fit before dispatch. Compaction retains replay bytes and discloses that speech was not summarized; users can explicitly transcribe a recording and choose to supply that text.
- **Additive configuration and discovery:** register `speech` once alongside `session_title`. Optional `[services.speech]` in application `config.toml` selects transcription and synthesis independently. Missing or disabled means off. No profile can turn it on or change its destinations.
- Use existing `_querymt/services/call` for explicit transcription and one-shot synthesis. Dictation sends completed phrases during capture and returns numbered text results before Stop. Neither operation creates a chat turn.
- Verify the same synthetic speech whole and segmented on both real local and cloud targets before building on that approach. A provider accepting an upload is not evidence of live dictation or audio chat.

## Non-goals

No frontend, microphone controls, waveform, playback, automatic transcription, live conversation, continuous recognition ABI, voice cloning, new model manager, separate speech registry or remote speech protocol. No changes to the earlier speech PR. Desktop integration belongs to a separate design effort.

## Capabilities

### New Capabilities

- `global-speech`: explicitly routed transcription, incremental dictation and synthesis over the application service interface.
- `voice-messages`: sending original sound to a selected chat model, preserving it and controlling subsequent use.

### Modified Capabilities

None. Reuse existing global service, title eligibility, attachment, effective-history and plugin interfaces.

## Impact

- `querymt-agent` (`qmtcode`, service, headless dictation driver, WebSocket), `querymt-agent-acp` (stdio and shared dispatch), `querymt-agent-core` (prompt conversion), `querymt-agent-kernel` (admission, projection and summary dispatch); verify `querymt-agent-sqlite` replay. Core behavior is not conditional on `dashboard` or `remote`.
- `querymt`, `qmt-llama-cpp` and `qmt-mrs` (native chat capability), `qmt-izwi` (native speech), `qmt-xai`, `qmt-codex` and `qmt-openai` (HTTP provider paths, `native` and `extism`). Reuse existing operations; port only missing request handling and tests. No new Cargo feature or dependency planned.
- Additive, default-off audio input declaration on existing chat capabilities, distinct from speech operations. Check public Rust construction, serialized capabilities, generated bindings and old plugins before shipping. ACP uses the existing audio block and global envelopes; no new required public field or method family. Keep STT/TTS DTOs, plugin exports, hook and middleware interfaces and Python API unchanged. Add optional internal provenance to persisted prompt records (narrow SQLite migration); no audio backfill, second recording store or broad history redesign.
- Document data destinations, tested model and format combinations, limitations and the behavior changes under Unreleased. Validate downstream `querymt-gpui`, Python and mobile consumers without UI changes.
