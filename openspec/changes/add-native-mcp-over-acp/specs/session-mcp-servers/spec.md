# Spec Delta

## ADDED Requirements

### Requirement: Native setup is connection bound
After negotiation, local `session/new`, cold `session/load` and `session/resume` SHALL accept `mcpServers` with `type: "acp"`, nonempty `name` and opaque nonempty string `serverId`. Validate the whole request under existing setup and tool policy before effects. Stock `qmtcode` trusts connected ACP clients without login or mesh ownership. Never resolve routes from stored config, metadata, a default bridge or the latest prompter.

#### Scenario: Mixed list fails atomically
- **WHEN** a setup includes an invalid native ID, duplicate name across transports, conflicting registration or a native declaration blocked by existing setup policy alongside valid servers
- **THEN** the request fails before starting servers or changing the session; malformed declarations return `-32602`

#### Scenario: Cold setup declares a ready server
- **WHEN** a permitted client offers `{"type":"acp","name":"project","serverId":"p7"}` on new, cold load or cold resume
- **THEN** discovery can reach that provider before setup returns and successful setup makes its admitted tools available without creating an MCP process or endpoint

### Requirement: Preserve ordinary setup replacement
A running load SHALL NOT install or remove tools. Running resume SHALL retain shared whole-set replacement of ordinary client declarations, including native ones. Connection identity counts as a native setting. Changed sets require idle and take effect atomically before queued prompts start. Successful setup updates attribution eligibility only on the requesting connection; failed setup grants no eligibility.

#### Scenario: Identical strings on different connections
- **WHEN** another authorized client resumes an idle session with the same native name and ID on its own connection
- **THEN** the new route is discovered on that connection, not reused from the old provider; a subsequent identical resume there does not reconnect a healthy route

#### Scenario: Load is not a provider update
- **WHEN** a second client loads a running session offering another native server
- **THEN** the existing route remains the only installed one and a changed resume during a turn fails without changing it

### Requirement: Separate registrations from session references
A provider's `serverId` SHALL identify one registration for the lifetime of that ACP connection. QueryMT SHALL allow reuse of the same registration across authorized sessions and reject detectable rebinding, including after removal. Dropping one reference SHALL NOT release other references. Provider release invalidates the registration; closing the channel invalidates all its registrations. A new connection starts with none.

#### Scenario: Shared registration survives one omission
- **WHEN** two sessions share one registration and one resumes with an empty list
- **THEN** only that session loses the offering, the other still calls it, and redeclaring the ID as a different server on this connection fails

#### Scenario: Registration becomes unavailable
- **WHEN** a provider returns outer `-32002` for a registration shared across sessions
- **THEN** all its outstanding calls are retired and new ones refused, the released ID cannot be rebound, and other registrations including equal IDs on other connections are unaffected

### Requirement: Keep the native route local
Native offerings SHALL NOT pass to another mesh node, a fork, a delegation or a restored actor implicitly. Remote resume SHALL report `unsupported_remote` for each requested native server. Other unsupported targets SHALL reject native declarations before forwarding, materializing or allocating work. Ending an actor SHALL retire its references even if the session ID is reused.

#### Scenario: Fork and delegation do not inherit
- **WHEN** a session with native tools forks or delegates, including to a child announced via `subagent_update`
- **THEN** neither child sees or invokes the parent's native tools and an explicit native declaration on the unmaterialized fork request fails rather than being silently lost

#### Scenario: Remote and restored sessions have no route
- **WHEN** a client resumes a remote session with a native server or reopens an unloaded local session without redeclaring it
- **THEN** the remote response reports the skip without forwarding the declaration, and the reopened actor has no prior native tools

### Requirement: Negotiate additive provider access separately
Supported stock connections SHALL list `querymt/session/attachMcpProvider` and `querymt/session/detachMcpProvider` together in `_querymt/capabilities` under `methods` after initialization. This QueryMT extension uses existing ACP trust and endpoint guards, not a new grant or custom host. It SHALL NOT perform session attachment, subscribe to events, change interaction routing or confer prompt, load or resume rights.

#### Scenario: Stock clients discover both methods
- **WHEN** a second connected client queries `_querymt/capabilities` on a supported stock connection without credentials or a provider-specific setup step
- **THEN** it sees both normalized names and can invoke `_querymt/session/attachMcpProvider` and `_querymt/session/detachMcpProvider` for its own offering on an idle live local actor

#### Scenario: No implied extension
- **WHEN** a connection supporting only the draft binding attempts `_querymt/session/attachMcpProvider`
- **THEN** both names are absent and attach returns `-32601` without disabling ordinary native setup

#### Scenario: Reject unavailable targets
- **WHEN** an existing endpoint guard blocks the request, the target is unknown, unloaded or remote, or the actor changes during attach
- **THEN** the request fails without disclosing session details, loading a cold actor, forwarding to a peer, publishing a route or acquiring control; unknown, unloaded and remote targets all return the same `-32002` error without `data`

### Requirement: Add and subtract only the requesting provider reference
Attach SHALL take `{sessionId, server}` and return `{attachmentId}` after native discovery and publication. Detach SHALL take `{sessionId, attachmentId}` and return `{}` only for the supplying connection, live actor, registration and exact attachment generation. Both require idle. Resume never replaces independent attachments. Name conflicts, duplicates, stale handles and failed discovery leave the set unchanged.

#### Scenario: Attachment refusal reports only tool policy
- **WHEN** the session tool configuration refuses the attachment at admission or at the recheck before publication
- **THEN** attach returns `-32002` with only the stable `data.reason` of `tool_policy_denied` and publishes no route; other `-32002` attachment failures omit `data`

#### Scenario: Provider joins without taking control
- **WHEN** a second connected provider B attaches to A's live idle session and A later resumes with an empty list
- **THEN** B's tools coexist with all prior tools until resume removes only the ordinary client list; B and base servers remain, A keeps interactions, and B receives no transcript or permission delivery by attaching

#### Scenario: Provider reference is not setup
- **WHEN** B only attaches and a call is approved on A
- **THEN** discovery and invocation go to B without `sessionId` or `toolCallId`; a provider requiring attribution can reject with outer `-32602` and QueryMT neither retries nor loads the session for B

#### Scenario: Detach cannot remove another offering
- **WHEN** a different connection copies B's handle, a server name collides, or a stale detach arrives after actor replacement
- **THEN** the request fails with no change; B's valid detach on the original live actor removes only its attachment and an old handle cannot detach a future one

#### Scenario: Concurrent provider mutation
- **WHEN** attach or detach races a turn, resume, another attachment or connection loss before commit
- **THEN** a busy turn rejects the mutation, competing idle changes serialize or fail without lost updates, queued prompts see a committed set and a dead connection publishes nothing
