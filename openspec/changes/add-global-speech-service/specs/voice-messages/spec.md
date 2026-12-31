# Voice messages

## Purpose

Let a user send sound as a chat message and later replay or explicitly transcribe that same recording without replacing it with text.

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

### Requirement: Keep the recording without forwarding old sound

An admitted voice message SHALL remain a structured prompt block. Session reload, older history, model changes and compaction MUST NOT modify the stored bytes or media type. Audio may be used for the submitting turn at its chosen target, not implicitly for later turns, summaries or another destination. Request-only omissions SHALL be identified as such, never as recognized content.

#### Scenario: Compact before first dispatch
- **WHEN** automatic compaction removes the current voice prompt from effective history before the first chat call
- **THEN** the summary receives no sound and only that live turn's selected destination receives the admitted audio once in the rebuilt prompt; if the recording is unavailable the turn fails clearly instead of continuing without it

#### Scenario: Switch and compact without resending
- **WHEN** a user changes to a non-audio model after a voice message, continues in text and compacts
- **THEN** later chat and summary requests contain no earlier sound, the missing audio is identified in context and summary coverage, and a new voice submission fails explicitly on the non-audio target
- **AND** reopening or paging history still yields the original recording; load and compaction invoke no transcription

#### Scenario: Reopen and transcribe the original
- **WHEN** a client reopens a session, selects one audio block and explicitly sends that block to `speech` for transcription
- **THEN** the configured recognizer receives exactly the selected recording and the client receives text without adding a chat turn or overwriting the recording
- **AND** older stored audio blocks remain replayable without automatic forwarding; a historical text marker alone stays text and is never presented as playable audio

### Requirement: Titles use eligible text only

Automatic and explicit title generation SHALL NOT send sound, encoded bytes, audio markers or an automatic transcript. A voice-only prompt and its answer SHALL NOT supply a title turn or consume the automatic attempt. A mixed prompt follows the existing visible text, eligibility and manual-name rules. Explicit transcription alone MUST NOT trigger generation.

#### Scenario: Voice is not a title prompt
- **WHEN** a new session opens with only audio and the user asks to regenerate its title
- **THEN** no title request runs, regeneration reports insufficient text and the next eligible completed textual turn can still supply the automatic title
- **AND** with mixed prompts, both automatic and explicit requests contain only eligible visible text and no sound or audio marker
