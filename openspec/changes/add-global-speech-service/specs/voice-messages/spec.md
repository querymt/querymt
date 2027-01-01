# Voice messages

## Purpose

Let a user send sound as a chat message, ask follow-up questions of the selected capable model, and replay or explicitly transcribe the original recording.

## ADDED Requirements

### Requirement: Audio belongs to the prompt

On ACP stdio and WebSocket, advertise `promptCapabilities.audio` and accept ordered `session/prompt` audio blocks without requiring the speech service. Each block MUST carry `mimeType: audio/wav` and standard base64 `data` containing a complete nonempty PCM WAV. Audio counts toward the 10 MiB per-attachment and 20 MiB combined decoded limits. Use the same `querymt-agent-core` WAV check as `speech.transcribe`; reject invalid or oversized input before storage or inference.

#### Scenario: Send sound with or without text
- **WHEN** a client sends a voice-only prompt or interleaves audio and text to a supported model while speech is disabled
- **THEN** the model adapter gets the original bytes with their actual media type in prompt order, not a filename, marker or transcript; no speech request is made

#### Scenario: Reject invalid sound at admission
- **WHEN** input is empty, corrupt, mislabelled, exceeds either decoded limit or uses an unsupported container
- **THEN** the client receives an actionable input error without a partial message, provider request or transcription
- **AND** valid recordings at the limits are accepted subject to the existing transport envelope

### Requirement: Acceptance depends on the selected chat target

Use one `audio_input` capability, defaulting to false. llama.cpp SHALL use the loaded projector's `support_audio()` without a model-name allowlist. Check audio at turn start and steering as for images, with no extra enqueue check. Accept it at capable targets, including in steering. At unsupported or unknown targets, reject the entire new input with a reason before accepting it for the turn. Do not send a text-only substitute or transcribe it implicitly.

#### Scenario: Prove a model hears the recording
- **WHEN** a verified model with its required audio components receives a question whose answer depends on the sound
- **THEN** the answer distinguishes different recordings with identical accompanying text, in both ordinary and streaming chat

#### Scenario: Refuse an unsupported target
- **WHEN** a user attaches sound to a text-only model, an image-only projector, an undeclared plugin or an adapter that would drop audio
- **THEN** the agent explains that the selected target cannot take sound and offers explicit transcription or a capable model; it sends neither the recording nor just the remaining text

#### Scenario: Queued sound follows ordinary turn admission
- **WHEN** a queued prompt with audio starts a turn, including after a selection change
- **THEN** the current capable target receives the complete ordered prompt; an unsupported or unknown target gets no part of the prompt

#### Scenario: Audio steering uses the selected target's capability
- **WHEN** a client steers an active turn with audio, alone or with text
- **THEN** a capable target receives the original ordered blocks through ordinary steering; at an unsupported or unknown target the agent rejects the steering input before acceptance, without changing text-only steering

### Requirement: Earlier sound follows effective context

One audio flag on `RequestTarget` SHALL control projection. A capable target receives original ordered effective recordings, including after switches or reopen. An incapable or unknown target gets a short request-only note instead. Disclose that switching providers or models can resend earlier recordings still in effective context, including to a capable cloud chat target. Do not rewrite stored recordings or revive inactive history.

#### Scenario: Same-target text follow-up hears earlier sound
- **WHEN** the user sends a recording saying "My dog is called Rex", the first answer does not reveal the name, and the user asks by text "What is my dog called?" at the same resolved provider and model
- **THEN** the later request includes the original audio bytes in order before the question and the model answers from the recording, not from a marker, synthesized transcript or earlier answer

#### Scenario: Same-target follow-up after reopening
- **WHEN** the agent restarts, reopens the conversation and sends the text follow-up to the same resolved provider and model with earlier voice prompts still in effective context
- **THEN** the later request includes the same original audio bytes, in turn and block order, so the model can answer from sound without transcription or reattachment

#### Scenario: Capable provider switch keeps earlier sound
- **WHEN** the provider changes to another capable destination and the user continues in text
- **THEN** the selected provider receives earlier structured recordings still in effective context, including older blocks, in their original order with their original bytes

#### Scenario: Capable model switch keeps earlier sound after reopening
- **WHEN** the conversation is reopened and the user continues in text with a different capable model
- **THEN** the selected model receives the same original recordings in effective context, with no transcript or duplicate attachment

#### Scenario: Unavailable targets omit earlier sound
- **WHEN** an incapable or unknown target receives a later text request, including after a switch or reopen
- **THEN** earlier effective recordings are replaced by short explicit request-only notes; no recording bytes reach the target and the stored originals stay unchanged

#### Scenario: Inactive history does not reenter chat
- **WHEN** a recording is outside effective context after undo or compaction
- **THEN** even a capable target cannot receive that recording again through chat projection; explicit stored replay remains separate

### Requirement: Included recordings count before dispatch

The existing request-fit path SHALL count every included WAV using the existing duration estimate of 32 tokens per second, in addition to non-audio context and output reserve. Do not add a provider cost API or budget included sound as encoded text.

#### Scenario: Multiple recordings trigger timely compaction
- **WHEN** a follow-up would fit without recordings, but multiple earlier recordings and a current recording that the target would receive push it over the automatic compaction ceiling
- **THEN** ordinary request fit counts each included recording and triggers compaction before an oversized dispatch

### Requirement: Compaction retains unanswered attachment input

Compaction SHALL keep the last effective prompt or steer if it contains a picture, recording or embedded file and no assistant message follows it. Keep the whole message exactly once immediately after the summary, including after reload. Exclude it from summarization unless it is the only effective message. Use ordinary projection and capability checks for the next request.

#### Scenario: Unanswered attachment survives compaction and reload
- **WHEN** compaction runs with an unanswered last prompt or steer containing an attachment
- **THEN** it retains the message with its original ID, block order and bytes, immediately after the summary, with no duplication on repeated compaction or reload
- **AND** the summary input excludes the message unless it is the only effective message

#### Scenario: Answered, declined and text-only input keep existing compaction behavior
- **WHEN** compaction encounters an answered picture, a declined turn or only text history
- **THEN** an answered picture is not retained by the unanswered-input rule, declined input does not reappear, and text-only history follows the existing compaction rules

#### Scenario: A single input still exceeds the context budget
- **WHEN** a single attachment input is too large to fit
- **THEN** the existing context-budget error still applies

#### Scenario: A picture that triggers compaction reaches the next request
- **WHEN** a new picture prompt triggers compaction immediately before dispatch
- **THEN** the next model request contains that entire prompt exactly once with the original picture bytes

#### Scenario: Compact before first dispatch
- **WHEN** an unanswered recording with a typed question triggers immediate compaction before the main request to a capable model
- **THEN** that request receives the whole prompt with its original recording, and the answer reflects what was spoken without a supplied transcript

#### Scenario: Compact before answering a spoken question
- **WHEN** a recording containing a spoken question, without accompanying text, triggers immediate compaction before the main request to a capable model
- **THEN** that request receives the original recording and answers the spoken question correctly without a supplied transcript

### Requirement: Summaries use the summarizer's audio capability

Compaction and handoff SHALL use the summary target's audio capability. Only when a capable target receives recordings in the summary request, include: "Write down word for word what the user says in each recording, because the recordings are not kept." This refers to compacted context, not stored originals. Do not transcribe implicitly.

#### Scenario: An answered recording is summarized for a later question
- **WHEN** a capable summarizer compacts a recording that already received an assistant answer, and the user asks a later typed question about the recording
- **THEN** the summary request includes the recording and the spoken-word instruction; the saved summary preserves the relevant spoken content and the model answers the later question from that summary, without resending the recording

#### Scenario: A separate summarizer cannot hear
- **WHEN** a separate summary target cannot accept audio, even though chat can
- **THEN** its summary request omits recordings and receives neither the spoken-word instruction nor an implicit transcript; original recordings remain available for explicit replay

### Requirement: Stored sound remains available for explicit transcription

Admitted sound SHALL remain a structured replay block. Reopening, paging, model changes and compaction MUST NOT rewrite the original audio or invoke transcription. A user can explicitly transcribe a selected recording and choose to supply that text to chat.

#### Scenario: Reopen and transcribe the original
- **WHEN** a client reopens a session, selects one audio block and explicitly sends that block to `speech` for transcription
- **THEN** the configured recognizer receives exactly the selected recording and the client receives text without adding a chat turn or overwriting the recording
- **AND** older stored audio remains replayable; a historical text marker alone stays text and is never presented as playable audio
