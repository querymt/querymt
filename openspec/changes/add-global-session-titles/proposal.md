# Session titles from one global service

## Why

A new session is named after its clipped first prompt. `add-session-rename` lets users type a better title; nothing writes one. Profiles describe agents, so a title model set per profile would have to be repeated in each of them.

## What Changes

- Register the first global service, `session_title`, in `qmtcode`. `[services.session_title]` in the application `config.toml` names one provider and model for the sessions of every profile. Without the section nothing changes.
- After the first successful interactive turn of a new unnamed root session, ask that model once for a title, in the background.
- Add the public operation `regenerate`, called through the existing `querymt/services/call`.
- Keep a generated title below the manual name. A manual title always wins; resetting it shows the generated title, else the initial prompt.
- Add a **Regenerate title** button to the **Edit title** row of QueryMT Desktop.
- Record title requests as spend of the session under a new purpose, `session_title`.

**Data egress:** turning the service on sends the beginning of every eligible session to the configured model, including sessions of profiles that use local models only.

## Capabilities

### New Capabilities

- `session-titles`: generation, storage, regeneration and desktop use of session titles.

### Modified Capabilities

None. `session-rename` keeps its method and contract; the default that a reset reveals can now be a generated title.

## Impact

- `querymt-agent`: the service, and one defaulted method on the unreleased `GlobalService` trait that tells a service about started runtimes.
- `querymt-agent-core`, `querymt-agent-sqlite`: two defaulted `SessionStore` methods, three fields on `SessionTitle`, migration `0049_generated_session_titles`.
- `querymt-agent-protocol-types`: a new `AttemptPurpose` value. Readers that reject unknown purposes must be updated.
- `querymt-gpui`: menu row, pending mark, notices.

No new ACP method, dependency, kernel code or profile setting. Tauri desktop, `qmacp` and mesh peers are unchanged.
