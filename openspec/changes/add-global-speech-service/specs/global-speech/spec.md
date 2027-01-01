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

Each configured direction MUST name a provider binding and a model via nonblank `provider` and `model` fields. Synthesis may also specify a nonblank `voice` preset; otherwise use the provider's default.

#### Scenario: Validate the selected targets
- **WHEN** a provider is unknown, a required model is missing, a name is blank, or a transcription table includes a voice
- **THEN** startup reports the invalid speech setting without trying an alternate model
- **AND** a valid native STT binding or alias uses the explicitly selected ASR model

### Requirement: Transcription uses native providers only

Transcription SHALL use a native provider implementing STT. HTTP transcription, including aliases, MUST be rejected as not supported yet without auth, media probes or fallback. Synthesis remains independent.

#### Scenario: Refuse HTTP transcription without a probe
- **WHEN** transcription selects an HTTP binding, including through an alias
- **THEN** speech reports that HTTP transcription is not supported yet without resolving credentials, probing with media or trying another target

### Requirement: Only explicit calls leave the application

On ACP stdio and WebSocket `speech` SHALL register `transcribe` and `synthesize` through `_querymt/services/list` and `_querymt/services/call`. Calls require neither session nor profile. Each call MUST use only its configured provider binding, not the current chat model, a mesh substitute or an operation supplied destination. Discovery, activation and profile changes MUST NOT send test media. No speech request, result or draft SHALL be added to chat history by the service.

#### Scenario: Same destinations across profiles
- **WHEN** clients on both transports call from different profiles or before opening a session, including local transcription with an independently configured synthesizer
- **THEN** only explicitly requested data reaches the appropriate configured destination; no session, history, title, configuration or credential is returned or appended
- **AND** with no host registry or on an older agent, lack of the method or registration means unavailable, never a fallback to chat

### Requirement: Transcription accepts one recording at a time

`transcribe` input SHALL be `{data,mimeType,segment}`. `data` is standard base64 of one complete nonempty PCM WAV recording, `mimeType` is `audio/wav`, and `segment` is a nonnegative integer starting at zero, optional and defaulting to zero for a single recording. The service MUST reject invalid base64, empty or mismatched media, incomplete WAVs, more than 10 MiB decoded, unknown fields and invalid numbers before provider dispatch. Output SHALL be `{segment,text,final:true}`.

#### Scenario: One recording in one reply
- **WHEN** a client sends a valid recording, then tries malformed, oversized and mislabelled inputs
- **THEN** the successful response echoes the segment and contains recognized text under `output`; invalid inputs return `-32602` and cause no provider calls

### Requirement: The app owns dictation

Capture, pause cuts, backpressure, queueing, retries, Stop and Cancel are app responsibilities. The backend SHALL NOT own a recording session, cutter or dictation draft. It accepts one ordinary bounded request per completed segment, independently of capture state.

#### Scenario: Text before stop
- **WHEN** an app submits numbered complete recordings while capture continues
- **THEN** each successful request yields one final reply with the submitted segment number, without waiting for Stop or creating a chat turn

### Requirement: One-shot synthesis

`synthesize` SHALL accept only `{text}` with nonblank text of at most 16 KiB UTF-8. Output SHALL contain `{data,mimeType}` with standard base64 of nonempty provider audio of at most 10 MiB decoded and the provider-reported MIME. Do not require WAV headers on output or guess a media type. No reference voice, conversation or recording is supplied.

#### Scenario: Listen to a synthesized result
- **WHEN** a client submits text to a configured synthesis target with its preset or default voice
- **THEN** generation uses the exact configured model even when another model is the default; missing or unavailable selection fails without fallback
- **AND** the reply carries the provider audio and its reported MIME; invalid input is rejected before sending, and empty or oversized output is a failed call

### Requirement: Failures and lifetime are bounded

Speech SHALL allow at most four concurrent jobs across both directions and bound caller wait to 300 seconds per call, including setup. Close admission on shutdown. Jobs retain capacity until completion or confirmed cancellation; disconnect need not cancel provider work.

#### Scenario: Bounded speech lifetime
- **WHEN** requests saturate the service, time out, a client disconnects mid-call or the process stops
- **THEN** saturation persists while abandoned jobs still run, new calls cannot build an indefinite queue, and capacity returns only on completion or confirmed cancellation
- **AND** unrelated calls are not cancelled and no late reply reaches another connection

### Requirement: Service requests are independent

Run all `services/call` requests independently on stdio and use existing WebSocket dispatch. Use existing errors and preserve actionable configuration and provider causes without exposing credentials, media, transcripts or raw responses. A failure MUST NOT disable a sibling direction or switch destinations.

#### Scenario: Unavailable and failed operations
- **WHEN** an agent lacks one direction, a plugin lacks the requested operation, access is denied or a provider fails
- **THEN** a missing configured direction rejects the call with `-32602`, a disabled or failed service returns `-32603` with `unavailable`, and execution failure returns `-32603` with `failed`; later usable calls still work
