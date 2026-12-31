# Voice messages

## Purpose

Let a user send sound as a chat message, ask follow-up questions of the same model, and replay or explicitly transcribe the original recording.

## ADDED Requirements

### Requirement: Audio belongs to the prompt

On ACP stdio and WebSocket the agent SHALL advertise `promptCapabilities.audio` and accept `session/prompt` with an ordered `audio` block containing `data` (standard base64) and `mimeType` (`audio/wav`, complete nonempty PCM WAV). The existing 10 MiB per attachment and 20 MiB combined decoded prompt limits SHALL include audio. Invalid or oversized input MUST fail before storage or inference. Speech service activation is not required.

#### Scenario: Send sound with or without text
- **WHEN** a client sends a voice-only prompt or interleaves audio and text to a supported model while speech is disabled
- **THEN** the model adapter gets the original bytes with their actual media type in prompt order, not a filename, marker or transcript; no speech request is made

#### Scenario: Reject invalid sound at admission
- **WHEN** input is empty, corrupt, mislabelled, exceeds either decoded limit or uses an unsupported container
- **THEN** the client receives an actionable input error without a partial message, provider request or transcription
- **AND** valid recordings at the limits are accepted subject to the existing transport envelope

### Requirement: Acceptance depends on the selected chat target

Ordinary and queued voice messages SHALL be bound to the actual chat destination selected at submission. The agent MUST check the resolved model and adapter for audio input, not infer it from provider name, image support, transcription or ACP. Reject unknown or unsupported capability and any changed destination before forwarding, never substitute text or another target. Reject active-turn audio steering before acceptance.

#### Scenario: Prove a model hears the recording
- **WHEN** a verified model with its required audio components receives a question whose answer depends on the sound
- **THEN** the answer distinguishes different recordings with identical accompanying text, in both ordinary and streaming chat

#### Scenario: Refuse an unsupported target
- **WHEN** a user attaches sound to a text-only model, an image-only projector, an undeclared plugin or an adapter that would drop audio
- **THEN** the agent explains that the selected target cannot take sound and offers explicit transcription or a capable model; it sends neither the recording nor just the remaining text

#### Scenario: Queue only for the selected destination
- **WHEN** a queued voice prompt reaches dispatch
- **THEN** it proceeds at the original capable destination; a switch to another capable model or to an incapable one causes a clear refusal without forwarding any part of the prompt

#### Scenario: Reject audio steering
- **WHEN** a client tries to steer an active turn with audio, alone or with text
- **THEN** the agent rejects the submission before acceptance without inserting a marker or creating a queued turn; text-only steering still works

### Requirement: Earlier sound follows effective context at the same destination

The agent SHALL persist verified destination provenance with each admitted voice prompt. Later chat requests in the same conversation MUST include the original audio blocks in order when they remain in effective context and the resolved provider and model both match and still accept audio. A different or unverified destination MUST receive an explicit omission notice in place of sound. Undone or compacted history MUST NOT be revived from stored replay records.

#### Scenario: Same-target text follow-up hears earlier sound
- **WHEN** the user sends a recording saying "My dog is called Rex", the first answer does not reveal the name, and the user asks by text "What is my dog called?" at the same resolved provider and model
- **THEN** the later request includes the original audio bytes in order before the question and the model answers from the recording, not from a marker, synthesized transcript or earlier answer

#### Scenario: Same-target follow-up after reopening
- **WHEN** the agent restarts, reopens the conversation and sends the text follow-up to the same resolved provider and model with earlier voice prompts still in effective context
- **THEN** the later request includes the same original audio bytes, in turn and block order, so the model can answer from sound without transcription or reattachment

#### Scenario: Different provider omits earlier sound
- **WHEN** the provider destination changes but the model identifier is unchanged, and the user continues in text
- **THEN** even an audio-capable new provider receives no earlier sound, only an explicit omission notice along with the remaining context

#### Scenario: Different model omits earlier sound
- **WHEN** the provider is unchanged but the resolved model changes, and the user continues in text
- **THEN** even an audio-capable new model receives no earlier sound, only an explicit omission notice along with the remaining context

#### Scenario: Unknown provenance and inactive history do not authorize replay
- **WHEN** an active stored recording has missing or ambiguous provenance, or a voice prompt is outside effective context after undo or compaction
- **THEN** the active recording with unknown provenance is omitted with a notice, and no sound or prompt is resurrected from inactive history; retries and routing changes do not bypass either rule

### Requirement: Included recordings count before dispatch

Request fit MUST count every included recording as audio using the target's media cost or a conservative duration-based estimate, in addition to the non-audio context and output reserve. Apply this accounting before dispatch and automatic compaction decisions, and recompute it on rebuild. Do not budget included audio as text markers or encoded text.

#### Scenario: Multiple recordings trigger timely compaction
- **WHEN** a follow-up would fit without recordings, but multiple earlier recordings and a current recording that the target would receive push it over the automatic compaction ceiling
- **THEN** the agent accounts for each recording and compacts before sending the over-limit chat request; after rebuilding, it rechecks fit and fails clearly if the retained current prompt still does not fit

### Requirement: Compaction does not summarize sound

No audio SHALL be forwarded to a summarizer, hidden transcription, title model or fallback. Compaction MUST retain original recorded bytes and media type for replay and preserve a summary notice identifying that spoken content was not summarized. The current ordered prompt MUST survive early automatic compaction for its live turn at its admitted target without restoring older cut prompts.

#### Scenario: Compact before first dispatch
- **WHEN** automatic compaction removes the current voice prompt from effective history before the first chat call
- **THEN** the summary receives no sound and only the admitted target receives the complete current prompt once in the rebuilt request; if the prompt is unavailable the turn fails clearly instead of continuing without it

#### Scenario: Compaction discloses that speech was not summarized
- **WHEN** manual or automatic compaction cuts a voice prompt, even if the summarizer is the original chat target
- **THEN** summaries and handoffs receive no audio or automatic transcript, the summary retains the explicit coverage notice, and later chat does not get the cut recording
- **AND** replay still yields the exact bytes and media type; the notice does not claim the spoken words were preserved in the summary

### Requirement: Stored sound remains available for explicit transcription

Admitted sound SHALL remain a structured replay block. Reopening, paging, model changes and compaction MUST NOT rewrite the original audio or invoke transcription. A user can explicitly transcribe a selected recording and choose to supply that text to chat.

#### Scenario: Reopen and transcribe the original
- **WHEN** a client reopens a session, selects one audio block and explicitly sends that block to `speech` for transcription
- **THEN** the configured recognizer receives exactly the selected recording and the client receives text without adding a chat turn or overwriting the recording
- **AND** older stored audio without provenance remains replayable; a historical text marker alone stays text and is never presented as playable audio

### Requirement: Titles use eligible text only

Automatic and explicit title generation SHALL NOT send sound, encoded bytes, audio markers or an automatic transcript. A voice-only prompt and its answer SHALL NOT supply a title turn or consume the automatic attempt. A mixed prompt follows the existing visible text, eligibility and manual-name rules. Explicit transcription alone MUST NOT trigger generation.

#### Scenario: Voice is not a title prompt
- **WHEN** a new session opens with only audio and the user asks to regenerate its title
- **THEN** no title request runs, regeneration reports insufficient text and the next eligible completed textual turn can still supply the automatic title
- **AND** with mixed prompts, both automatic and explicit requests contain only eligible visible text and no sound or audio marker
