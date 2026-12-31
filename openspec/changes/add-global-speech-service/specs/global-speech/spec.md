# Global speech

## Purpose

Let every profile use the same explicitly selected speech targets to transcribe a recording, dictate an unsent draft or synthesize speech.

## ADDED Requirements

### Requirement: Application configuration owns speech

`services.speech` SHALL be an optional application `config.toml` table, absent by default. `services.speech.enable` is a boolean, true when omitted in a present table. Absence or false disables speech. `services.speech.transcription` and `services.speech.synthesis` are independent optional tables, absent by default. An enabled service MUST have at least one. Invalid types, unknown keys or invalid target settings put only speech in `error`.

#### Scenario: Speech activation and isolation
- **WHEN** speech is absent, explicitly disabled, configured for either direction alone, configured for both, or invalid
- **THEN** the service is respectively disabled, disabled, ready, ready or in error; disabled settings are not evaluated and chat and titles still work
- **AND** `ready` plus the static operation list does not establish which direction is configured; clients never probe with private media
- **AND** profile selection, explicit profile files and profile reload cannot enable, override or restart speech; application changes take effect on restart

### Requirement: Targets are explicit

`services.speech.transcription.provider` and `services.speech.synthesis.provider` SHALL name existing provider bindings. `services.speech.transcription.model` and `services.speech.synthesis.model` SHALL name the intended models. Each is a nonblank string, required without a default in its table, except that backend-selected Codex transcription MUST omit `model`. `services.speech.synthesis.voice` is an optional nonblank preset name, defaulting to the provider's default.

#### Scenario: Validate the selected targets
- **WHEN** a provider is unknown, a required model is missing, a name is blank, Codex transcription specifies a model, or a transcription table includes a voice
- **THEN** startup reports the invalid speech setting without trying an alternate model
- **AND** a valid Codex transcription binding, including an alias, sends no invented model selector

### Requirement: Only explicit calls leave the application

On ACP stdio and WebSocket `speech` SHALL register `transcribe` and `synthesize` through `_querymt/services/list` and `_querymt/services/call`. Calls require neither session nor profile. Each call MUST use only its configured provider binding, not the current chat model, a mesh substitute or an operation supplied destination. Discovery, activation and profile changes MUST NOT send test media. No speech request, result or draft SHALL be added to chat history by the service.

#### Scenario: Same destinations across profiles
- **WHEN** clients on both transports call from different profiles or before opening a session, including local chat with cloud transcription
- **THEN** only explicitly requested data reaches the appropriate configured destination; no session, history, title, configuration or credential is returned or appended
- **AND** with no host registry or on an older agent, lack of the method or registration means unavailable, never a fallback to chat

### Requirement: Transcription accepts one recording at a time

`transcribe` input SHALL be `{data,mimeType,segment}`. `data` is standard base64 of one complete nonempty PCM WAV recording, `mimeType` is `audio/wav`, and `segment` is a nonnegative integer starting at zero, optional and defaulting to zero for a single recording. The service MUST reject invalid base64, empty or mismatched media, incomplete WAVs, more than 10 MiB decoded, unknown fields and invalid numbers before provider dispatch. Output SHALL be `{segment,text,final:true}`.

#### Scenario: One recording in one reply
- **WHEN** a client sends a valid recording, then tries malformed, oversized and mislabelled inputs
- **THEN** the successful response echoes the segment and contains recognized text under `output`; invalid inputs return `-32602` and cause no provider calls

### Requirement: Dictation delivers text during capture

A headless dictation client SHALL accept live-paced audio frames, cut at speech pauses with a finite maximum segment duration even without pauses, and submit complete numbered recordings through `transcribe` while capture continues. Silence alone MUST NOT trigger requests. Stop SHALL flush remaining speech once and drain accepted work. Results are final for each segment, not a signal that capture ended. The draft stays editable and unsent.

#### Scenario: Text before stop
- **WHEN** a multi-phrase recording with natural pauses is fed at speaking speed to each of the configured local and cloud test targets
- **THEN** at least two distinct finalized results arrive before Stop, and Stop includes the last unfinished phrase once without requiring trailing silence
- **AND** one whole-versus-segmented comparison per real model measures missing or changed words and cut-to-text delay; the running service confirms early results

#### Scenario: Continuous speech and silence
- **WHEN** speech lasts longer than the maximum without a pause, followed by extended silence
- **THEN** a segment is submitted before the speaker stops, no samples are repeated at forced cuts and the silence produces no additional requests

### Requirement: Draft ownership and failure

The client SHALL keep one bounded transient draft per capture, order results by segment and report gaps without deleting successful text or silently retrying. Keep failed WAVs only in local memory while retry is offered, never persist them, and discard them on success, cancellation or abandonment. Cancel SHALL stop submission, discard the draft and pending audio, and ignore late replies. It cannot retract audio already sent.

#### Scenario: Retry without duplicate words
- **WHEN** a middle segment fails and is explicitly retried, with delayed or duplicate replies
- **THEN** the retry uses the same WAV, successful segments stay in order, the gap is reported and filled once, and the recovered slot releases its audio without adding a chat message

#### Scenario: Cancel a draft
- **WHEN** capture is cancelled with completed, in-flight and unsent segments, then a new capture starts
- **THEN** no queued audio is sent and no old text enters the new draft, even if a previous request completes
- **AND** cancellation or abandonment releases all retry recordings

### Requirement: One-shot synthesis

`synthesize` SHALL accept only `{text}` with nonblank text of at most 16 KiB UTF-8. Output SHALL contain `{data,mimeType}` with standard base64 of a complete decodable audio file and its actual media type. Empty, invalid or mislabelled provider output MUST NOT succeed. No reference voice, conversation or recording is supplied.

#### Scenario: Listen to a synthesized result
- **WHEN** a client submits text to a configured synthesis target with its preset or default voice
- **THEN** generation uses the exact configured model even when another model is the default; missing or unavailable selection fails without fallback
- **AND** the reply decodes as the declared audio type and contains speech; invalid input is rejected before sending and invalid provider output is a failed call

### Requirement: Failures and lifetime are bounded

Speech SHALL bound actual outstanding work, input, returned audio and caller wait. On disconnect discard pending replies; on shutdown close admission and request cancellation. Even after timeout or disconnect a job MUST retain capacity until it finishes or cancellation is confirmed. Use existing service errors with actionable messages, not raw diagnostics, recordings, transcripts or credentials. A failed operation MUST NOT disable a sibling direction or switch destinations.

#### Scenario: Unavailable and failed operations
- **WHEN** an agent lacks one direction, a plugin lacks the requested operation, access is denied or a provider fails
- **THEN** a missing configured direction rejects the call with `-32602`, a disabled or failed service returns `-32603` with `unavailable`, and execution failure returns `-32603` with `failed`; later usable calls still work

#### Scenario: Bounded speech lifetime
- **WHEN** requests saturate the service, time out, a client disconnects mid-call or the process stops
- **THEN** saturation persists while abandoned jobs still run, new calls cannot build an indefinite queue, and capacity returns only on completion or confirmed cancellation
- **AND** unrelated calls are not cancelled and no late reply reaches another connection
