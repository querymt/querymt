# Design

## Context

This replaces the unmerged change `add-session-titles` ([#1322](https://github.com/querymt/querymt/pull/1322)), which configured a title model per profile inside the agent runtime. It builds on `add-global-services`. Differences from #1322 are listed in `deviations.md`.

## Decisions

### D1. One service with the providers of the process

`querymt_agent::session_title::registration()` is part of the catalog in `qmtcode`. The service resolves its model with a `SessionProvider` of its own over the shared `AgentInfra`, before any profile replaces the plugin registry. It asks for a local provider, so neither the chat model nor a mesh peer stands in for a missing one. Provider keys come from the normal provider setup; the section holds none.

Settings are `provider`, `model` and optional `reasoning_effort`. Other keys are errors, and `enabled` gets a message that names `enable`. An error marks only this service.

### D2. Events and spend go through the owning runtime

The runtime that owns a session numbers its events, so the service cannot write them itself. `GlobalService::runtime_started` gives a service the weak handle of each hosted runtime. The default does nothing. The service uses the runtime a session is open in, else the runtime of its profile, as `querymt/session/setTitle` does.

### D3. Start after the recorded end of a turn

The service listens to the event stream of each hosted runtime, as the scheduler does, and starts after `RunCompleted` with outcome `completed`. By then the turn is stored and the reply is sent; the run lease is not used. The kernel has no stage after that point, and adding one would exceed its line budget.

The attempt is spent in the database before the request, so a failure, restart or later turn does not repeat it. Only sessions without parent, fork origin or peer origin have an attempt. Sessions stored before the migration have none left.

### D4. Bounded, visible text

At most 4,096 Unicode characters are sent: the text of the user's prompts and the final answers. The first attempt uses the turn that ended; `regenerate` uses up to three recent turns, newest first, without undone or compacted ones. Text is read through the normal history, which resolves content stored outside the message row. A prompt made by a slash command counts with its expanded text, as it is stored.

The request has no tools, a 15 second limit and an output limit where the provider honors one. It streams when the provider can, because some only stream. The answer must be complete and one line of 1 to 80 characters; outer quotes are removed.

### D5. Two titles and a revision

`sessions` gets `generated_title`, `title_revision` and `title_attempted`. The shown title is the name, else the generated title, else the initial prompt. Each change of the name or generated title advances the revision, and a generated title is stored only against the revision it was requested for. Background titles do not change the activity time.

The search index holds the shown name in its existing `name` column, so only the update trigger changes.

### D6. Desktop

After connecting, the desktop reads `querymt/services/list` when it is advertised. The button is enabled only if `session_title` is `ready` and offers `regenerate`. Results use the same path as a manual edit, including the guard against older replies.

```mermaid
sequenceDiagram
    participant C as Client
    participant R as Owning runtime
    participant S as session_title service
    participant D as Session store
    participant M as Title model
    R-->>C: Prompt reply
    R-->>S: RunCompleted
    S->>D: Spend the attempt, read the revision
    S->>M: Bounded text
    C->>R: setTitle (optional)
    R->>D: Save the name, advance the revision
    M-->>S: Title and usage
    S->>D: Save if the revision is unchanged
    S->>R: Publish the shown title if it changed
    R-->>C: session_info_update
```

## Risks / Trade-offs

- Visible text can be sensitive, and one setting covers all profiles. The service is off by default and the documentation says what is sent.
- If the event stream overflows, the service misses turns. A later turn of such a session then gets the attempt.
- A crash after the attempt is spent leaves the initial prompt as the title until the user regenerates it.
- As with earlier migrations, going back to an older binary is not supported.
